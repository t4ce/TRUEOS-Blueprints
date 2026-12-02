use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec2, Vec3};
use procedural_hair::{BackHair, BackHairLines, FOLLOWER_DRIFT_HZ, HairCurve, SunAngle, contour};
use trueos::{
    clock,
    vgpu::{Device, RetainedCamera, Ui4Surface},
};

use super::{
    SECOND_NS, back_hair,
    body_tint::{self, BodyTint},
    butterfly::Butterfly,
    dance::Dance,
    dress::{self, Dress},
    eye_highlight_curves::{self, EyeHighlightCurves, Stroke},
    eye_lash_triangles::{self, EyeLashTriangles},
    eye_motion::EyeMotion,
    eye_rim_tint::{self, EyeRimTint},
    eye_sprite::{self, EyeSprite},
    face_expressions::FaceExpressions,
    face_lighting::{self, FaceLighting},
    fire_light::FireLight,
    floor, floor_material,
    foot_contact::FootProbe,
    hair_crosses::{self, HairCrosses},
    hair_stars::{self, HairStars},
    hairband::{self, Hairband},
    hand_contact::HandProbe,
    lico_graph::{DanceClueSnapshot, Observer},
    light_sword,
    light_sword_pose::LightSwordPose,
    lighting_shadow::Shadow,
    live_butterfly::{self, BUTTERFLIES_PER_SKETCH, Birth, FlightLight, LiveButterfly},
    metal_wire,
    mouth_motion::MouthMotion,
    outline_level::OFF_LEVEL,
    pupil::{self, Stage},
    reel::{GROUND_Y, PlacedPose, Reel},
    reel_draw::{ReelDraw, VERTEX_BYTES},
    reel_hair::{LiveHair, Reset as HairReset},
    report,
    saiyajin_aura::{self, Aura},
    saiyajin_cloud,
    saiyajin_pose::SaiyajinPose,
    saiyajin_ride,
    skin_contour::SkinContour,
    skin_study::{self, Lighting, Material},
    skirt_heart,
    sky_controls::LightingExperiments,
    sky_light::{Key, Levels, SkyLight},
    sky_palette,
};
use crate::{
    EyeStyle,
    animation::{Animation, RigPose},
    autobs::{Bounds, Framing, ObserverPose, SAIYAJIN_ORBIT_NS, SAIYAJIN_OUTFIT_CUE_NS},
    cutout::Cutout,
    hair_body::{BodyBack, upper_body_pose},
    light,
    mesh::{
        FINGERNAIL_COUNT, Mesh, NAIL_OUTLINE_VERTICES, body_contact_index_count,
        white_nail_rim_step,
    },
    short_hair::ShortHair,
    short_hair_texture,
    top::{self, Fit, OutfitAppearance, SHOE_VERTEX_ROW, Surface, TopStyle, finish},
};

const LIGHT_SIZE: usize = skin_study::SIZE;
const LIGHT_ROW: usize = floor_material::SWATCH_ROWS;
const TOP_COLUMN: usize = LIGHT_SIZE + eye_sprite::SIZE + 2;
const BODY_TINT_COLUMN: usize = TOP_COLUMN + light::DIFFUSE_WIDTH + 1;
const EYE_RIM_COLUMN: usize = body_tint::BELLY_TILE_EXTENT[0] + 1;
const EYE_ROW: usize = LIGHT_ROW + eye_sprite::SIZE;
const SKY_COLUMN: usize = 0;
const SPARK_COLUMN: usize = SKY_COLUMN + sky_palette::WIDTH;
const SPARK_SIZE: usize = 8;
const DRESS_FIREFLY_COLUMN: usize = SPARK_COLUMN + SPARK_SIZE;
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
const CONTACT_ROW: usize = HAIRBAND_ROW + hairband::HEIGHT;
const HAIR_PALETTE_COLUMN: usize = BODY_MARKS_COLUMN;
const HAIR_PALETTE_ROW: usize = HAIRBAND_ROW + body_tint::MARKS_EXTENT[1] + 1;
const SATIN_COLUMN: usize = HAIR_PALETTE_COLUMN + back_hair::LIVE_PALETTE_WIDTH + 1;
const SHORT_HAIR_COLOR_ROW: usize = HAIR_PALETTE_ROW + 1;
// Keep the cast tiles together in the free rows below the hair palettes.
const EYE_CAST_ROW: usize = 303;
const EYE_CAST_COLUMNS: [usize; 2] = [CROSS_COLUMN, CROSS_COLUMN + eye_sprite::SIZE + 1];
const DRESS_COLUMN: usize = (SWORD_BLADE_SLOT + 1) * 4;
const HEART_METAL_ROW: usize = 1;
const STAR_METAL_ROW: usize = 2;
const ORAL_MATERIAL_ROW: usize = 3;
const MOUTH_COLOR_COLUMN: usize = DRESS_COLUMN;
const TEETH_COLOR_COLUMN: usize = MOUTH_COLOR_COLUMN + LIGHT_SIZE;
const TEETH_ROUGHNESS: f32 = 0.44;
const DRESS_ROUGHNESS: f32 = 0.55;
const DRESS_PROJECTION_PEAK: f32 = 1.12;
const ATLAS_HEIGHT: usize = 512 + hairband::HEIGHT;
const MAX_ATLAS_WIDTH: usize = 1024;
const HAIR_TEXTURE_ROW: usize = ATLAS_HEIGHT + finish::MAX_ROWS;
const TEXTURED_ATLAS_HEIGHT: usize = HAIR_TEXTURE_ROW + short_hair_texture::HEIGHT;
const TEXTURED_ATLAS_WIDTHS: [usize; 1] = [short_hair_texture::WIDTH];
const ATLAS_WIDTHS: [usize; 2] = [576, MAX_ATLAS_WIDTH];
const AURA_COLUMN: usize = ATLAS_WIDTHS[0];
const CLOUD_ROW: usize = saiyajin_aura::HEIGHT;
const FACE_LIGHT_COLUMN: usize = AURA_COLUMN + saiyajin_aura::WIDTH;
const FACE_LIGHT_WIDTHS: [usize; 1] = [MAX_ATLAS_WIDTH];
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
const LIVE_VERTICES: usize = MAX_LIVE_BUTTERFLIES * 3 * live_butterfly::MAX_TRIANGLES;
const FIREFLY_DEPTH_TRAVEL: f32 = 1.6;
const OUTFIT_FIT_PERIOD_NS: u64 = SECOND_NS / 24;
const SUN_SWEEP_TRAVERSE_SECONDS: f64 = 4.0;
const SWORD_FLOOR_POINT: Vec3 = Vec3::new(0.35, GROUND_Y, -0.36);
const SWORD_FRAMING: Framing = Framing {
    target: Vec3::new(0.06, 0.89, -0.12),
    half_span: [0.72, 0.95],
    front_on: false,
};

const _: () = assert!(TOP_COLUMN + light::DIFFUSE_WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!(EYE_RIM_COLUMN + eye_rim_tint::WIDTH <= TOP_COLUMN);
const _: () = assert!(LIGHT_ROW + eye_rim_tint::HEIGHT <= EYE_ROW);
const _: () = assert!(FACE_LIGHT_COLUMN + face_lighting::SIZE <= MAX_ATLAS_WIDTH);
const _: () = assert!(face_lighting::SIZE <= CONTACT_ROW);
const _: () = assert!(saiyajin_cloud::WIDTH <= saiyajin_aura::WIDTH);
const _: () = assert!(DRESS_COLUMN + light::DIFFUSE_WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!(DRESS_COLUMN + metal_wire::RAMP_WIDTH <= SKIN_CONTOUR_COLUMN);
const _: () = assert!(SKIN_CONTOUR_COLUMN < TEXTURED_ATLAS_WIDTHS[0]);
const _: () = assert!(HEART_METAL_ROW < LIGHT_ROW);
const _: () = assert!(STAR_METAL_ROW < LIGHT_ROW);
const _: () = assert!(ORAL_MATERIAL_ROW < LIGHT_ROW);
const _: () = assert!(TEETH_COLOR_COLUMN + LIGHT_SIZE <= SKIN_CONTOUR_COLUMN);
const _: () = assert!(LIGHT_ROW + top::COVERAGE_ROWS <= EYE_ROW);
const _: () = assert!(BODY_TINT_COLUMN + body_tint::WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!(LIGHT_ROW + body_tint::HEIGHT <= EYE_ROW);
const _: () = assert!(body_tint::BELLY_TILE_EXTENT[0] <= LIGHT_SIZE + 1);
const _: () = assert!(LIGHT_ROW + body_tint::BELLY_TILE_EXTENT[1] <= EYE_ROW);
const _: () = assert!(BODY_MARKS_COLUMN + body_tint::MARKS_EXTENT[0] <= ATLAS_WIDTHS[0]);
const _: () = assert!(HAIRBAND_ROW + body_tint::MARKS_EXTENT[1] <= CONTACT_ROW);
const _: () = assert!(HAIRBAND_ROW + hair_crosses::PALETTE_ROWS <= CONTACT_ROW);
const _: () = assert!(HAIR_PALETTE_ROW + back_hair::LIVE_PALETTE_HEIGHT <= CONTACT_ROW);
const _: () = assert!(SATIN_COLUMN + back_hair::SATIN_WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!(EYE_CAST_ROW >= HAIR_PALETTE_ROW + back_hair::LIVE_PALETTE_HEIGHT);
const _: () = assert!(EYE_CAST_ROW > SHORT_HAIR_COLOR_ROW);
const _: () = assert!(EYE_CAST_ROW >= HAIRBAND_ROW + hair_crosses::PALETTE_ROWS);
const _: () = assert!(EYE_CAST_ROW + eye_sprite::SIZE <= CONTACT_ROW);
const _: () = assert!(EYE_CAST_COLUMNS[1] + eye_sprite::SIZE <= ATLAS_WIDTHS[0]);
const _: () = assert!(SPARK_COLUMN + SPARK_SIZE <= ATLAS_WIDTHS[0]);
const _: () = assert!(DRESS_FIREFLY_COLUMN + sky_palette::WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!(EYE_ROW + SPARK_SIZE <= HAIRBAND_ROW);
const _: () = assert!(EYE_ROW + sky_palette::HEIGHT <= HAIRBAND_ROW);
const _: () = assert!(hairband::WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!(finish::ATLAS_WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!((LIVE_OUTLINE_SLOT + MAX_LIVE_BUTTERFLIES) * 4 <= ATLAS_WIDTHS[0]);
const _: () = assert!(AURA_COLUMN >= SPARK_COLUMN + SPARK_SIZE);
const _: () = assert!(AURA_COLUMN >= BODY_TINT_COLUMN + body_tint::WIDTH);
const _: () = assert!(AURA_COLUMN >= DRESS_COLUMN + light::DIFFUSE_WIDTH);
const _: () = assert!(CLOUD_ROW + saiyajin_cloud::HEIGHT <= CONTACT_ROW);
const _: () = assert!(saiyajin_cloud::WIDTH <= saiyajin_aura::WIDTH);
const _: () = assert!(AURA_ATLAS_WIDTHS[0] <= MAX_ATLAS_WIDTH);
const _: () = assert!(short_hair_texture::WIDTH == MAX_ATLAS_WIDTH);
const _: () = assert!(TEXTURED_ATLAS_HEIGHT <= 4096);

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
        let avatar_depth = projection.transform_point3(avatar_center).z;
        // The wings' clip depth is a layering value. Keep the projected light
        // just in front of the avatar and use recession for the distance fade.
        let position = inverse.transform_point3(xy.extend(avatar_depth))
            + back * (0.48 - 0.20 * light.recession);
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
    outfit_ns: Option<u64>,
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
    light_sword_pose: LightSwordPose,
    light_sword: Option<LightSwordScene>,
    saiyajin_pose: SaiyajinPose,
    saiyajin: Option<Saiyajin>,
    saiyajin_return: Option<SaiyajinReturn>,
    aura: Aura,
    lifted_positions: Vec<[f32; 3]>,
    draw: ReelDraw,
    face_lighting: Option<FaceLighting>,
    lighting_shadow: Option<Shadow>,
    lighting_experiments: LightingExperiments,
    shadow_error: Option<i32>,
    source_vertices: Vec<usize>,
    satin_start: usize,
    nail_outlines: Vec<[usize; NAIL_OUTLINE_VERTICES]>,
    satin_ramp: [[u8; 4]; back_hair::SATIN_WIDTH],
    skin_uvs: Vec<[f32; 2]>,
    body_tint: BodyTint,
    eye_rim_tint: EyeRimTint,
    material_slots: Vec<Option<usize>>,
    hairband: Hairband,
    hair_crosses: HairCrosses,
    hair_stars: HairStars,
    short_hair: ShortHair,
    hair_cutout: Cutout,
    hair_texture_enabled: bool,
    eye_curves: EyeHighlightCurves,
    lash_triangles: EyeLashTriangles,
    iris: EyeSprite,
    eyes: EyeMotion,
    mouth: MouthMotion,
    expressions: FaceExpressions,
    pupil: pupil::Transition,
    body_start: usize,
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
    dress: Dress,
    dress_ramp: Vec<u8>,
    dress_firefly_palette: sky_palette::Palette,
    heart_metal_ramp: [[u8; 4]; metal_wire::RAMP_WIDTH],
    star_metal_ramp: [[u8; 4]; metal_wire::RAMP_WIDTH],
    mouth_ramp: Vec<u8>,
    teeth_ramp: Vec<u8>,
    dress_visible: bool,
    top_appearance: OutfitAppearance,
    top_moving: bool,
    next_outfit_fit_ns: u64,
    top_fit: Vec<Fit>,
    top_rows: Vec<f32>,
    top_pixels: Vec<u8>,
    top_ramps: [Vec<u8>; Surface::ALL.len()],
    top_finish: finish::Finish,
    trim_relighting: bool,
    trim_texture_width: Option<usize>,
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
        let feet = FootProbe::new(glb, body_start)?;
        let hands = HandProbe::new(glb, body_start)?;
        let face_lighting = match FaceLighting::load(glb, mesh.material_vertices[0].clone()).await {
            Ok(lighting) => Some(lighting),
            Err(error) => {
                report(format_args!("avatar face lighting unavailable: {error:#}"));
                None
            }
        };
        let eye_curves = EyeHighlightCurves::new()?;
        let lash_triangles = EyeLashTriangles::new(blend_rig.bind_positions(0))?;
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
        let hair_crosses =
            HairCrosses::new(blend_rig.bind_positions(2), mesh.material_vertices[2].start)?;
        let short_hair = ShortHair::new(glb, mesh.material_vertices[2].clone())?;
        let dress = Dress::load().await?;
        let (mut source_vertices, mut compact_indices, [satin_start, nail_start]) =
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
        // each adaptive fan after the fixed body and wardrobe indices.
        compact_indices.drain(nail_triangles.start * 3..nail_triangles.end * 3);
        let hair_cutout_base = eye_rim_base + eye_rim_tint.vertex_count();
        let eye_base = hair_cutout_base + hair_cutout.len();
        let lash_base = eye_base + eye_sprite::VERTEX_COUNT as usize;
        let hairband_base = lash_base + eye_lash_triangles::VERTEX_COUNT as usize;
        let star_base = hairband_base + hairband.len();
        let cross_base = star_base + hair_stars.vertex_count();
        let eye_curves_base = u32::try_from(cross_base + hair_crosses.vertex_count())?;
        let geometry_vertices = eye_curves_base + eye_highlight_curves::VERTEX_COUNT;
        let skin_materials = studying_skin
            .then(|| skin_materials(&motion, mesh))
            .transpose()?;
        let top_fit: Vec<_> = blend_rig.bind_positions(1).map(Fit::at).collect();
        ensure!(
            top_fit.len() == mesh.material_vertices[1].len(),
            "top fit does not match the body mesh"
        );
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
        let trim_vertices = mesh.material_triangles[1].len() * 3;
        let vertex_count = geometry_vertices as usize
            + nail_outlines.len() * NAIL_OUTLINE_VERTICES
            + strand_count * back_hair::LIVE_VERTICES_PER_GUIDE
            + trim_vertices
            + dress.vertex_count()
            + dress.heart().vertex_count()
            + 4 * floor::CONTACTS
            + 2 * stroke_pairs
            + SPARK_VERTICES
            + light_sword::VERTEX_CAPACITY
            + 8 // Aura and cloud billboards.
            + LIVE_VERTICES
            + skin_contours.iter().map(SkinContour::vertex_capacity).sum::<usize>();
        let transient_indices = floor::CONTACTS * 6
            + nail_triangles.len() * 3
            + strand_count * back_hair::LIVE_INDICES_PER_GUIDE
            + stroke_indices
            + SPARK_INDICES
            + light_sword::INDEX_CAPACITY
            + 12 // Aura and cloud billboards.
            + LIVE_VERTICES
            + dress.indices().len()
            + dress.heart().indices().len()
            + skin_contours.iter().map(SkinContour::index_capacity).sum::<usize>();
        let mut indices = Vec::with_capacity(
            (compact_indices.len()
                + hair_cutout.indices().len()
                + eye_sprite::INDEX_COUNT
                + eye_lash_triangles::INDEX_COUNT
                + eye_highlight_curves::INDEX_COUNT
                + hairband.indices().len()
                + hair_stars.indices().len()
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
            light_sword_pose,
            light_sword: None,
            saiyajin_pose,
            saiyajin: None,
            saiyajin_return: None,
            aura: Aura::default(),
            lifted_positions: Vec::new(),
            draw,
            face_lighting,
            lighting_shadow: None,
            lighting_experiments: LightingExperiments::default(),
            shadow_error: None,
            source_vertices,
            satin_start,
            nail_outlines,
            satin_ramp: back_hair::satin_ramp(),
            skin_uvs: vec![[0.0; 2]; mesh.vertex_count()],
            body_tint,
            eye_rim_tint,
            material_slots,
            hairband,
            hair_crosses,
            hair_stars,
            short_hair,
            hair_cutout,
            hair_texture_enabled: true,
            eye_curves,
            lash_triangles,
            iris,
            eyes,
            mouth,
            expressions,
            pupil: pupil::Transition::default(),
            body_start,
            hair_enabled: true,
            upper_body_bind,
            hair,
            drape: Vec::with_capacity(strand_count),
            hair_lines: BackHairLines::default(),
            previous_pose: None,
            feet,
            hands,
            contacts: floor::Atlas::new(1),
            skin_materials,
            skin_contours,
            sky_palette: sky_palette::Palette::new(Key::Neutral),
            dress,
            dress_ramp: light::diffuse_lookup_with_peak(dress::PINK, DRESS_PROJECTION_PEAK),
            dress_firefly_palette: sky_palette::Palette::for_firefly(dress::PINK),
            heart_metal_ramp: metal_wire::ramp(skirt_heart::GOLD),
            star_metal_ramp: metal_wire::ramp(hair_stars::SILVER),
            mouth_ramp: skin_study::color_lookup_rgba(floor_material::MOUTH_SRGB),
            teeth_ramp: skin_study::color_lookup_rgba(floor_material::TEETH_SRGB),
            dress_visible: false,
            top_appearance: OutfitAppearance::from_style(TopStyle::default()),
            top_moving: false,
            next_outfit_fit_ns: 0,
            top_fit,
            top_rows: Vec::new(),
            top_pixels: Vec::new(),
            top_ramps: Default::default(),
            top_finish: finish::Finish::default(),
            trim_relighting: true,
            trim_texture_width: None,
            vertices: Vec::with_capacity(vertex_count * VERTEX_BYTES),
            indices,
            geometry_index_bytes,
            geometry_vertices,
            texture: Vec::new(),
        })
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

    pub(super) fn outfit_appearance(&self) -> OutfitAppearance {
        self.top_appearance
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
        report(format_args!("avatar mode=light-sword source=key-8"));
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
            outfit_ns: None,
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
        self.saiyajin = None;
        self.clock.select(self.dance_clue.is_some(), elapsed_ns);
        self.blend_from_displayed(elapsed_ns);
        let source = if ride_finished { "cloud-ride" } else { "key-2" };
        report(format_args!("avatar mode=saiyajin-exit source={source}"));
    }

    pub(super) fn saiyajin_finished(&self, now_ns: u64) -> bool {
        self.saiyajin_ride_elapsed(now_ns)
            .is_some_and(saiyajin_ride::finished)
    }

    pub(super) fn cue_saiyajin_outfit(&mut self, now_ns: u64) -> bool {
        if let Some(mode) = &mut self.saiyajin
            && mode.outfit_ns.is_none()
            && now_ns.saturating_sub(mode.started_ns) >= SAIYAJIN_OUTFIT_CUE_NS
        {
            mode.outfit_ns = Some(now_ns);
            report(format_args!("avatar saiyajin=outfit"));
            return true;
        }
        false
    }

    pub(super) fn advance_saiyajin(&mut self, now_ns: u64, outfit_moving: bool) {
        if let Some(mode) = &mut self.saiyajin
            && mode.outfit_ns.is_some()
            && mode.wind.is_none()
            && !outfit_moving
            && now_ns.saturating_sub(mode.started_ns) >= SAIYAJIN_ORBIT_NS
        {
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
            return mode.outfit_ns.map_or(1.0, |started| {
                1.0 - ramp(now_ns, started, SAIYAJIN_SKIRT_NS)
            });
        }
        self.saiyajin_return.as_ref().map_or(1.0, |exit| {
            exit.skirt + (1.0 - exit.skirt) * ramp(now_ns, exit.started_ns, SAIYAJIN_SKIRT_NS)
        })
    }

    pub(super) fn set_trim_relighting(&mut self, enabled: bool) -> bool {
        std::mem::replace(&mut self.trim_relighting, enabled) != enabled
    }

    pub(super) fn lighting_experiments_available(&self) -> bool {
        self.face_lighting.is_some()
    }

    pub(super) fn lighting_experiments(&self) -> LightingExperiments {
        self.lighting_experiments
    }

    pub(super) fn set_lighting_experiments(
        &mut self,
        device: Device,
        mut experiments: LightingExperiments,
    ) -> LightingExperiments {
        if experiments.hair_shadow && self.lighting_shadow.is_none() {
            match Shadow::new(device, self.mesh, &self.hair_cutout) {
                Ok(shadow) => self.lighting_shadow = Some(shadow),
                Err(error) => {
                    report(format_args!("avatar hair shadow unavailable: {error:#}"));
                    experiments.hair_shadow = false;
                }
            }
        }
        self.shadow_error = None;
        self.lighting_experiments = experiments;
        experiments
    }

    pub(super) fn toggle_hair_texture(&mut self) -> bool {
        self.hair_texture_enabled = !self.hair_texture_enabled;
        self.hair_texture_enabled
    }

    pub(super) fn toggle_mouth(&mut self, now_ns: u64) {
        let open = self.mouth.toggle(now_ns);
        report(format_args!("avatar mouth open={open}"));
    }

    pub(super) fn request_expression(&mut self) {
        self.expressions.request();
    }

    pub(super) fn set_top(
        &mut self,
        mut appearance: OutfitAppearance,
        moving: bool,
        now_ns: u64,
    ) -> Result<()> {
        let previous = self.top_appearance;
        let motion_changed = moving != self.top_moving;
        // The palette advances on each frame even when the fit is waiting
        // for its next atlas update.
        if moving && !motion_changed && now_ns < self.next_outfit_fit_ns {
            appearance.style = TopStyle {
                shoe_color: appearance.style.shoe_color,
                ..previous.style
            };
        }
        if appearance == previous && !motion_changed {
            return Ok(());
        }
        let style = appearance.style;
        let fit = |style: TopStyle| {
            (
                style.color.is_some(),
                style.left_sleeve,
                style.right_sleeve,
                style.hem,
                style.socks,
                style.bottoms,
                style.shoe_color.is_some(),
                style.chest_emblem,
            )
        };
        let paints_body = |style: TopStyle| style.fabric().is_some() || style.shoe_color.is_some();
        let has_paint = paints_body(style);
        let had_paint = paints_body(previous.style);
        let fit_changed =
            motion_changed || has_paint != had_paint || fit(previous.style) != fit(style);
        if fit_changed {
            let mut finish = if has_paint {
                let build = if moving {
                    finish::Finish::build_motion
                } else {
                    finish::Finish::build
                };
                build(
                    style,
                    &self.top_fit,
                    self.body_start,
                    self.mesh.material_triangles[1]
                        .clone()
                        .filter(|&triangle| !self.mesh.uses_authored_skin_material(triangle)),
                    self.mesh.indices.as_chunks::<3>().0,
                    |triangle| self.body_tint.triangle_tint(triangle),
                )
                .context("clothing atlas exceeds its extent")?
            } else {
                finish::Finish::default()
            };
            self.top_finish.restore_indices(&mut self.indices);
            finish.replace_indices(&mut self.indices, self.geometry_vertices);
            self.top_finish = finish;
            self.trim_texture_width = None;
            self.top_rows.clear();
            if has_paint {
                let lower = style.lower_style();
                self.top_rows.extend(
                    self.top_fit
                        .iter()
                        .map(|fit| fit.coverage_row(style, lower)),
                );
            }
            self.next_outfit_fit_ns = now_ns.saturating_add(OUTFIT_FIT_PERIOD_NS);
        }
        if has_paint != had_paint
            || style.bottoms.is_some() != previous.style.bottoms.is_some()
            || style.color.is_some() != previous.style.color.is_some()
            || style.shoe_color.is_some() != previous.style.shoe_color.is_some()
            || appearance.colors != previous.colors
            || appearance.opacity != previous.opacity
        {
            self.trim_texture_width = None;
            self.top_pixels.clear();
            if has_paint {
                let lighting_ramp = if self.skin_materials.is_some() {
                    skin_study::color_lookup_rgba
                } else {
                    light::diffuse_lookup_rgba
                };
                self.top_ramps = appearance.colors.map(lighting_ramp);
                if appearance.opacity < 1.0 {
                    let [skin, cloth @ .., _shoe] = &mut self.top_ramps;
                    for ramp in cloth {
                        for (pixel, skin) in ramp.chunks_exact_mut(4).zip(skin.chunks_exact(4)) {
                            for (channel, &base) in pixel[..3].iter_mut().zip(&skin[..3]) {
                                let base = f32::from(base);
                                *channel = (base
                                    + (f32::from(*channel) - base) * appearance.opacity)
                                    .round() as u8;
                            }
                        }
                    }
                }
                for row in 0..top::COVERAGE_ROWS {
                    self.top_pixels
                        .extend_from_slice(&self.top_ramps[style.surface_at_row(row) as usize]);
                }
            }
        }
        self.top_moving = moving;
        self.top_appearance = appearance;
        Ok(())
    }

    pub(super) fn framing(&self) -> Framing {
        self.motion_framing
    }

    pub(super) fn portrait_target(&self) -> Vec3 {
        self.portrait_target
    }

    pub(super) fn sync_motion(&mut self, elapsed_ns: u64, butterfly_requested: bool) -> Framing {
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
        if let Some(scene) = &self.light_sword {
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
        sample_camera: impl FnOnce(Mat4, Option<HairFocus>) -> (ObserverPose, RetainedCamera),
        hair_pan: Option<f32>,
        frame: usize,
        elapsed_ns: u64,
        now_ns: u64,
        samples: u8,
        levels: Levels,
        outline_level: u8,
    ) -> Result<(super::RenderWork, ObserverPose, RetainedCamera), i32> {
        let info = surface.info();
        let stage_started = clock::monotonic_nanos();
        let mut phases = super::StageWork::default();
        let (extent, camera_pose, camera) = match self.stage(
            sample_camera,
            hair_pan,
            (info.width, info.height),
            frame,
            elapsed_ns,
            now_ns,
            levels,
            outline_level,
            &mut phases,
        ) {
            Ok(staged) => staged,
            Err(error) => {
                report(format_args!("prepare reel frame {frame}: {error:#}"));
                return Err(-5);
            }
        };
        let stage_ns = clock::monotonic_nanos() - stage_started;
        let gpu_call_ns = self.draw.submit(
            surface,
            &self.vertices,
            &self.indices,
            &self.texture,
            extent,
            samples,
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
        sample_camera: impl FnOnce(Mat4, Option<HairFocus>) -> (ObserverPose, RetainedCamera),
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
        let opening = matches!(motion, Motion::Reel(reel) if reel.is_opening());
        let dance_clue = self
            .dance_clue
            .as_ref()
            .filter(|_| !plask_active && !butterfly && saiyajin.is_none() && sword_scene.is_none());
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
        let sampled = if let Some(scene) = sword_scene {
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
                let half_width = Mat4::from_cols_array(&camera.1.projection).x_axis.x.recip();
                let sample = saiyajin_ride::sample(elapsed, half_width);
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
        let sword = sword_grip.map(|(elapsed, mut grip)| {
            grip.center += pose.world_offset;
            light_sword::sample(elapsed, floor_center, grip)
        });
        phases.pose_ns = clock::monotonic_nanos() - pose_started;
        let hair_started = clock::monotonic_nanos();
        if self.hair_enabled {
            let loop_blend = if opening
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
        let (camera_pose, camera) = ride_camera.unwrap_or_else(|| {
            self.staged_portrait_target = portrait_focus(&pose, self.portrait_hips);
            sample_camera.expect("sample preview camera once")(pose.head_from_bind, hair_focus)
        });
        let cloud = ride.as_ref().filter(|sample| sample.cloud_gain > 0.0);
        let back = super::camera_view_back(camera);
        let sky = &SkyLight::new(back, levels);
        phases.pose_ns += clock::monotonic_nanos() - camera_started;

        let [[left_heel, left_toe], [right_heel, right_toe]] =
            self.feet.sample(pose.positions).map(|foot| foot.points());
        self.live_butterflies
            .retain(|butterfly| !butterfly.has_departed(now_ns));
        let view_projection = Mat4::from_cols_array(&camera.view_projection);
        let eyes = self.eyes.sample(now_ns, &pose);
        let expression = self.expressions.sample(now_ns);
        let aura_center = aura_visible.then(|| {
            let hips = pose.joint_world[self.portrait_hips].w_axis.truncate() + pose.world_offset;
            view_projection
                .transform_point3(Vec3::new(
                    hips.x,
                    GROUND_Y + saiyajin_aura::CENTER_HEIGHT,
                    hips.z,
                ))
                .truncate()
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
        let finish_rows = self.top_finish.rows;
        let textured_hair = self.hair_texture_enabled && hair_power == 0.0;
        let atlas_widths: &[usize] =
            if self.lighting_experiments.face_light || self.lighting_experiments.hair_shadow {
                &FACE_LIGHT_WIDTHS
            } else if textured_hair {
                &TEXTURED_ATLAS_WIDTHS
            } else if aura_visible || cloud.is_some() {
                &AURA_ATLAS_WIDTHS
            } else {
                &ATLAS_WIDTHS
            };
        let mut palette = self.contacts.bake_rows(
            atlas_widths,
            ATLAS_HEIGHT + finish_rows,
            CONTACT_ROW + finish_rows,
        )?;
        if textured_hair {
            palette.set_texture_height(TEXTURED_ATLAS_HEIGHT);
        }
        let contour_uv = (outline_level != OFF_LEVEL).then(|| {
            palette.set(
                SKIN_CONTOUR_COLUMN,
                HEART_METAL_ROW,
                contour::skin_color(outline_level),
            );
            palette.texel_uv(SKIN_CONTOUR_COLUMN, HEART_METAL_ROW)
        });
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
        // Both writers update the occupied patches. Keep their rows in place
        // when assembling the rest of the atlas.
        let retained_trim = self
            .trim_texture_width
            .map(|width| (width, CONTACT_ROW..CONTACT_ROW + finish_rows));
        palette.write_rgba(&mut self.texture, retained_trim);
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
        if self.satin_start < self.source_vertices.len() {
            let powered_ramp;
            let ramp = if hair_power > 0.0 {
                powered_ramp = back_hair::satin_ramp_for(hair_colors[0]);
                &powered_ramp
            } else {
                &self.satin_ramp
            };
            let texels = ramp.as_flattened();
            let start = HAIR_PALETTE_ROW * stride + SATIN_COLUMN * 4;
            self.texture[start..start + texels.len()].copy_from_slice(texels);
        }
        if hair_power > 0.0 {
            let ramp = back_hair::saiyajin_short_ramp(hair_power);
            let texels = ramp.as_flattened();
            let start = SHORT_HAIR_COLOR_ROW * stride + SATIN_COLUMN * 4;
            self.texture[start..start + texels.len()].copy_from_slice(texels);
        }
        self.sky_palette
            .update(sky.key, fire.map(|light| light.colors));
        let skin_palette = &self.sky_palette;
        let top_width = if self.skin_materials.is_some() {
            LIGHT_SIZE
        } else {
            light::DIFFUSE_WIDTH
        };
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
            (TOP_COLUMN, LIGHT_ROW, top_width, self.top_pixels.as_slice()),
            (SKY_COLUMN, EYE_ROW, sky_palette::WIDTH, &skin_palette.rgba),
            (0, HAIRBAND_ROW, hairband::WIDTH, self.hairband.rgba()),
        ] {
            for (row, colors) in pixels.chunks_exact(source_width * 4).enumerate() {
                let start = (start_row + row) * stride + column * 4;
                self.texture[start..start + colors.len()].copy_from_slice(colors);
            }
        }
        for (row, ramp) in self.hair_crosses.palette().iter().enumerate() {
            let pixels = ramp.as_flattened();
            let start = (HAIRBAND_ROW + row) * stride + CROSS_COLUMN * 4;
            self.texture[start..start + pixels.len()].copy_from_slice(pixels);
        }
        let accessory_started = clock::monotonic_nanos();
        self.hairband.shade(
            &mut self.texture,
            stride,
            [0, HAIRBAND_ROW],
            |index| self.short_hair.normal_at(index, pose.normals),
            back,
            sky,
        );
        phases.accessory_ns = clock::monotonic_nanos() - accessory_started;
        let [red, green, blue] = self.top_appearance.nail_color;
        set_swatch(
            &mut self.texture,
            stride,
            floor_material::WHITE_NAIL_SLOT,
            [red, green, blue, 255],
        );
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
        let skin = self
            .skin_materials
            .as_deref()
            .map(|materials| (materials, &lighting));
        let top_light = |index: usize, normal: Vec3| {
            let existing = if let Some((materials, lighting)) = &skin {
                lighting.coordinate(normal, materials[index]) * LIGHT_SIZE as f32
            } else {
                let diffuse = normal.dot(diffuse_direction).clamp(-1.0, 1.0);
                (diffuse + 1.0) * (light::DIFFUSE_WIDTH / 2) as f32 + 0.5
            };
            if let Some((fire, emitter)) = fire.zip(emitter.as_ref()) {
                let position = Vec3::from_array(pose.positions[index]);
                let irradiance = emitter.at(position).direct(normal, Vec3::ONE);
                let energy = sky_palette::luminance(irradiance) * fire.gain;
                let column = if skin.is_some() {
                    skin_study::energy_coordinate(skin_study::AMBIENT + energy) * LIGHT_SIZE as f32
                } else {
                    let diffuse = (energy / (1.0 - light::AMBIENT)).clamp(0.0, 1.0);
                    (diffuse + 1.0) * (light::DIFFUSE_WIDTH / 2) as f32 + 0.5
                };
                existing + (column - existing) * fire.mix
            } else {
                existing
            }
        };
        if finish_rows != 0 {
            let atlas = &mut self.texture[CONTACT_ROW * stride..];
            if self.trim_relighting {
                self.top_finish.write(
                    atlas,
                    width as usize,
                    &self.top_ramps,
                    pose.positions,
                    pose.normals,
                    top_light,
                );
            } else {
                self.top_finish.write_flat(
                    atlas,
                    width as usize,
                    &self.top_ramps,
                    &self.top_appearance.colors,
                    self.top_appearance.opacity,
                    |index| top_light(index, Vec3::from_array(pose.normals[index])),
                );
            }
            self.trim_texture_width = Some(width as usize);
        }
        let skin_started = clock::monotonic_nanos();
        let mouth_opening = self.mouth.amount(now_ns);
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
                (mouth_opening, self.mouth.delta(index, mouth_opening)),
            )
        };
        let hair_start = self.mesh.material_vertices[2].start;
        let hair_position = |index| {
            self.short_hair
                .position_at(hair_start + index, pose.positions)
        };
        let shadow = if self.lighting_experiments.hair_shadow
            && let Some(shadow) = &mut self.lighting_shadow
        {
            let head = pose
                .head_from_bind
                .transform_point3(Vec3::new(0.0, 1.42, -0.015));
            match shadow.prepare(
                head,
                diffuse_direction,
                position_at,
                hair_position,
                &self.hair_cutout,
            ) {
                Ok(()) => {
                    self.shadow_error = None;
                    Some(&*shadow)
                }
                Err(error) => {
                    if self.shadow_error != Some(error) {
                        report(format_args!("avatar hair shadow pass failed: {error}"));
                    }
                    self.shadow_error = Some(error);
                    if error != trueos::vgpu::ERR_BUSY {
                        self.lighting_experiments.hair_shadow = false;
                    }
                    None
                }
            }
        } else {
            None
        };
        let pixel_light = self.lighting_experiments.face_light;
        let mut face_lighting = self
            .face_lighting
            .as_mut()
            .filter(|_| pixel_light || shadow.is_some());
        if let Some(face) = face_lighting.as_deref_mut() {
            let pixels = face.write(
                pose.normals,
                |index| Vec3::from_array(position_at(index)),
                pose.head_from_bind,
                sky,
                back,
                fire.zip(emitter.as_ref())
                    .map(|(fire, emitter)| (emitter, fire.gain, fire.mix)),
                self.skin_materials.is_some(),
                pixel_light,
                |position, normal| shadow.map_or(1.0, |shadow| shadow.visibility(position, normal)),
            );
            for (row, pixels) in pixels.chunks_exact(face_lighting::SIZE).enumerate() {
                let bytes = pixels.as_flattened();
                let start = row * stride + FACE_LIGHT_COLUMN * 4;
                self.texture[start..start + bytes.len()].copy_from_slice(bytes);
            }
        }
        self.vertices.clear();
        let output = &mut self.vertices;
        let mut append = |position: Vec3, uv: [f32; 2]| {
            append_clip_vertex(output, view_projection.transform_point3(position), uv);
        };
        let paints_outfit = self.top_appearance.style.fabric().is_some();
        let hair_uv = |[x, y]: [f32; 2]| {
            [
                x / width as f32,
                (HAIR_TEXTURE_ROW as f32 + y) / height as f32,
            ]
        };
        let powered_hair_uv = |normal: Vec3| {
            let light = normal.dot(diffuse_direction).clamp(0.0, 1.0);
            let column = SATIN_COLUMN as f32 + 0.5 + (back_hair::SATIN_WIDTH - 1) as f32 * light;
            [
                column / width as f32,
                (SHORT_HAIR_COLOR_ROW as f32 + 0.5) / height as f32,
            ]
        };
        let shade_uv = |index: usize| {
            if let Some(slot) = self.material_slots[index] {
                if slot == 0 {
                    if hair_power > 0.0 {
                        let normal =
                            Vec3::from_array(self.short_hair.normal_at(index, pose.normals));
                        return powered_hair_uv(normal);
                    }
                    if textured_hair && let Some(texel) = self.short_hair.texture_texel_at(index) {
                        return hair_uv(texel);
                    }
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
                let normal = Vec3::from_array(pose.normals[index]);
                let top_row = index
                    .checked_sub(self.body_start)
                    .and_then(|body_index| self.top_rows.get(body_index))
                    .filter(|&&row| paints_outfit || row as usize == SHOE_VERTEX_ROW);
                let (column, row) = if let Some(&row) = top_row {
                    (
                        TOP_COLUMN as f32 + top_light(index, normal),
                        LIGHT_ROW as f32 + row,
                    )
                } else {
                    let ambient = if skin.is_some() {
                        skin_study::AMBIENT
                    } else {
                        light::AMBIENT
                    };
                    let base = skin_palette.base;
                    let key = || {
                        let energy = if let Some((materials, lighting)) = &skin {
                            skin_study::light_rgb(lighting.energy(normal, materials[index]))
                        } else {
                            Vec3::splat(light::diffuse_energy(normal, diffuse_direction))
                        };
                        let color = sky.key_light(base, base * energy, ambient);
                        if index >= self.body_start
                            && let Some(shadow) = shadow
                        {
                            let position = Vec3::from_array(pose.positions[index]);
                            let visibility = shadow.visibility(position, normal);
                            color.lerp(base * ambient, 0.30 * (1.0 - visibility))
                        } else {
                            color
                        }
                    };
                    let lit = match fire.zip(emitter.as_ref()) {
                        Some((fire, emitter)) => {
                            let position = Vec3::from_array(position_at(index));
                            let light = base * ambient
                                + emitter.at(position).direct(normal, base) * fire.gain;
                            if fire.mix < 1.0 {
                                key().lerp(light, fire.mix)
                            } else {
                                light
                            }
                        }
                        None => key(),
                    };
                    let color = sky.environment(normal, base, lit);
                    let [u, v] = skin_palette.coordinates(color);
                    (SKY_COLUMN as f32 + u, EYE_ROW as f32 + v)
                };
                [column / width as f32, row / height as f32]
            }
        };
        let dimensions = Vec2::new(width as f32, height as f32);
        for &index in &self.source_vertices[..self.satin_start] {
            let uv = shade_uv(index);
            let uv = if self.material_slots[index].is_none() {
                face_lighting
                    .as_deref()
                    .and_then(|face| face.coordinates(index))
                    .map_or(uv, |[u, v]| {
                        [
                            (FACE_LIGHT_COLUMN as f32 + u) / width as f32,
                            v / height as f32,
                        ]
                    })
            } else {
                uv
            };
            self.skin_uvs[index] = uv;
            append(Vec3::from_array(position_at(index)), uv);
        }
        for &index in &self.source_vertices[self.satin_start..] {
            let normal = Vec3::from_array(pose.normals[index]);
            let column = SATIN_COLUMN as f32 + back_hair::satin_column(&lighting, normal);
            append(
                Vec3::from_array(pose.positions[index]),
                [
                    column / width as f32,
                    (HAIR_PALETTE_ROW as f32 + 0.5) / height as f32,
                ],
            );
        }
        self.body_tint.write_tiles(
            &mut self.texture,
            [width as usize, height as usize],
            paints_outfit.then_some(LIGHT_ROW),
            |index| self.skin_uvs[index],
        );
        self.eye_rim_tint.write(
            &mut self.texture,
            [width as usize, height as usize],
            [EYE_RIM_COLUMN, LIGHT_ROW],
            |index| self.skin_uvs[index],
        );
        phases.skin_ns = clock::monotonic_nanos() - skin_started;
        for (index, uv) in self.body_tint.vertices() {
            append(
                Vec3::from_array(pose.positions[index]),
                (uv / dimensions).to_array(),
            );
        }
        let rim_origin = Vec2::new(EYE_RIM_COLUMN as f32, LIGHT_ROW as f32);
        for (index, uv) in self.eye_rim_tint.vertices() {
            append(
                Vec3::from_array(position_at(index)),
                ((uv + rim_origin) / dimensions).to_array(),
            );
        }
        if hair_power > 0.0 {
            let hair_positions = self
                .hair_cutout
                .interpolate(|index| Vec3::from_array(hair_position(index)));
            let hair_uvs = self
                .hair_cutout
                .interpolate(|index| Vec2::from_array(shade_uv(hair_start + index)));
            for (position, uv) in hair_positions.zip(hair_uvs) {
                append(position, uv.to_array());
            }
        } else {
            for (position, uv) in self.hair_cutout.vertices_at(hair_position) {
                let uv = if textured_hair {
                    short_hair_texture::texel(uv).map_or(swatches[0], hair_uv)
                } else {
                    swatches[0]
                };
                append(Vec3::from_array(position), uv);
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
        for (position, [u, v]) in self
            .hairband
            .vertices_at(|index| self.short_hair.position_at(index, pose.positions))
        {
            let uv = [
                u * hairband::WIDTH as f32 / width as f32,
                (HAIRBAND_ROW as f32 + v * hairband::HEIGHT as f32) / height as f32,
            ];
            append(Vec3::from_array(position), uv);
        }
        let metal_half = (diffuse_direction + back).normalize_or_zero();
        for (position, normal) in self.hair_stars.vertices(|index| {
            Vec3::from_array(self.short_hair.position_at(index, pose.positions))
        })? {
            let column = metal_wire::column(normal, diffuse_direction, metal_half, back);
            append(
                position,
                [
                    (DRESS_COLUMN as f32 + column) / width as f32,
                    (STAR_METAL_ROW as f32 + 0.5) / height as f32,
                ],
            );
        }
        for (position, _, [u, v]) in self.hair_crosses.vertices(
            |index| Vec3::from_array(self.short_hair.position_at(index, pose.positions)),
            diffuse_direction,
            metal_half,
            back,
        )? {
            append(
                position,
                [
                    (CROSS_COLUMN as f32 + u) / width as f32,
                    (HAIRBAND_ROW as f32 + v) / height as f32,
                ],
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
        // set_top remaps the body triangles to this fixed base. Emit the
        // ribbon vertices before any geometry whose length varies by frame.
        ensure!(
            output.len() == self.geometry_vertices as usize * VERTEX_BYTES,
            "garment ribbon vertex base does not match the body indices"
        );
        for (index, uv) in self.top_finish.vertices() {
            let uv = (uv + Vec2::Y * CONTACT_ROW as f32) / dimensions;
            let position =
                view_projection.transform_point3(Vec3::from_array(pose.positions[index]));
            append_clip_vertex(output, position, uv.to_array());
        }
        self.indices.truncate(self.geometry_index_bytes);
        let mut next_vertex = (output.len() / VERTEX_BYTES) as u32;
        debug_assert_eq!(
            next_vertex,
            self.geometry_vertices + self.top_finish.vertex_count() as u32
        );
        let project_nail =
            |source| view_projection.transform_point3(Vec3::from_array(pose.positions[source]));
        let half_extent = Vec2::new(viewport.0 as f32, viewport.1 as f32) * 0.5;
        let nail_uv = palette.swatch(floor_material::WHITE_NAIL_SLOT);
        for (index, [center, rim @ ..]) in self.nail_outlines.iter().enumerate() {
            // Socks and flats use the body surface for coverage, so they
            // cannot depth-occlude the raised authored toenail outlines.
            if index >= FINGERNAIL_COUNT
                && self
                    .top_rows
                    .get(*center - self.body_start)
                    .is_some_and(|&row| {
                        let row = row as usize;
                        row == SHOE_VERTEX_ROW
                            || paints_outfit
                                && self.top_appearance.opacity > 0.0
                                && self.top_appearance.style.surface_at_row(row) != Surface::Skin
                    })
            {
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
            append_clip_vertex(output, project_nail(*center), nail_uv);
            for &source in rim.iter().step_by(step) {
                append_clip_vertex(output, project_nail(source), nail_uv);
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
            let skin_visible = |index: u32| {
                !(index as usize)
                    .checked_sub(self.body_start)
                    .and_then(|index| self.top_rows.get(index))
                    .is_some_and(|&row| {
                        let row = row as usize;
                        row == SHOE_VERTEX_ROW
                            || paints_outfit
                                && self.top_appearance.opacity >= 1.0
                                && self.top_appearance.style.surface_at_row(row) != Surface::Skin
                    })
            };
            for contour in &self.skin_contours {
                contour.append(
                    back,
                    view_projection,
                    viewport,
                    |index| Vec3::from_array(position_at(index as usize)),
                    skin_visible,
                    contour_uv,
                    output,
                    &mut self.indices,
                );
            }
        }
        next_vertex = (output.len() / VERTEX_BYTES) as u32;
        let mut append = |position: Vec3, uv: [f32; 2]| {
            append_clip_vertex(output, view_projection.transform_point3(position), uv);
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
                let column = metal_wire::column(normal, diffuse_direction, metal_half, back);
                append(
                    place(position),
                    [
                        (DRESS_COLUMN as f32 + column) / width as f32,
                        (HEART_METAL_ROW as f32 + 0.5) / height as f32,
                    ],
                );
            }
            self.indices.extend(
                heart
                    .indices()
                    .iter()
                    .flat_map(|&index| (next_vertex + index).to_le_bytes()),
            );
            next_vertex += heart.vertex_count() as u32;
        }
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
            let mut center = view_projection.transform_point3(tip);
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
        if let Some(center) = aura_center {
            let projection = Mat4::from_cols_array(&camera.projection);
            let scale = Vec2::new(projection.x_axis.x, projection.y_axis.y);
            let [u0, v0] = palette.texel_uv(AURA_COLUMN, 0);
            let [u1, v1] = palette.texel_uv(
                AURA_COLUMN + saiyajin_aura::WIDTH - 1,
                saiyajin_aura::HEIGHT - 1,
            );
            append_billboard(
                output,
                &mut self.indices,
                next_vertex,
                saiyajin_aura::clip_corners(center, scale),
                [u0, v0],
                [u1, v1],
            );
            next_vertex += 4;
        }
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
        }
        Ok(([width, height], camera_pose, camera))
    }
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
