use anyhow::{Context, Result, ensure};
use bfly::backdrop::Backdrop;
use glam::{Mat4, Quat, Vec2, Vec3};
use procedural_hair::{BackHair, BackHairLines, FOLLOWER_DRIFT_HZ, HairCurve};
use std::collections::VecDeque;
use std::ops::Range;
use std::path::Path;
use trueos::{
    clock, input, logl,
    ui4_scene::{Damage, Error, Frame, POINTER_BUTTON_PRIMARY},
    vgpu::{
        self, Buffer, Capabilities, Device, Queue, QueueClass, RetainedCamera, RetainedDrawRange,
        RetainedFrameSubmit, RetainedMesh, RetainedMeshDescriptor, RetainedTexturedFrameV1,
        RetainedTransformSeed, Ui4Surface,
    },
    vmedia::{self, ImageFormat, RetainedTexture},
    vsys,
};

use crate::{
    EyeStyle,
    animation::{ARM_RECOVERY_SECONDS, Animation, SAMPLE_HZ as HZ},
    autobs::{
        Autobs, BASE_YAW, Bounds, CameraLens, CameraPreset, Framing, ObserverPose,
        SAIYAJIN_BACKDROP_CUE_NS, SAIYAJIN_ORBIT_NS,
    },
    cutout::Cutout,
    greeting_motion::{MotionPhase, MotionSample, Timeline},
    hair_body::{BodyBack, upper_body_pose},
    idle_wind::{IDLE_FRAMES, WIND_FRAMES, breeze},
    mesh::{self, Mesh},
    preview::{UI4_IMPORT_BUSY, gpu_error, ui_error, window_placement, write_geometry},
};
use eye_highlight_curves::Stroke;
use face_expressions::ExpressionPose;
use floor_material::CLEAR_RGBA;
use foot_contact::FootProbe;
use hand_contact::HandProbe;
use outline_level::{OutlineLevels, Scene as OutlineScene};
use reel_preview::FireflyPhase;
use short_hair_cutout::ShortHairCutout;
use sky_controls::{LightingExperiments, SkyControls};
use sky_light::{Key, Levels, SkyLight};
use sky_palette::NormalPalette;

mod back_hair;
mod base_color;
mod belly_detail;
mod body_tint;
mod butterfly;
mod camera_projection;
mod clothes;
mod dance;
mod dress;
mod ear_buttons;
mod ear_detail;
mod eye_cast;
mod eye_highlight_curves;
mod eye_lash_triangles;
mod eye_motion;
mod eye_rim;
mod eye_rim_tint;
mod eye_sprite;
mod eye_surface;
mod face_expressions;
mod face_lighting;
mod face_stars;
mod face_texture;
mod fire_light;
mod floor;
mod floor_material;
mod foot_contact;
mod glass;
mod hair_crosses;
mod hair_stars;
mod hairband;
mod hand_contact;
mod heart_arm;
mod hybrid_skin;
mod idle;
mod lico_graph;
mod light_sword;
mod light_sword_pose;
mod lighting_shadow;
mod live_butterfly;
mod locomotion;
mod metal_wire;
mod mouth_motion;
mod normal_detail;
mod opening_hips;
mod outline_level;
mod pelvis_detail;
mod poke_ball;
mod pupil;
mod pupil_warp;
mod reel;
mod reel_draw;
mod reel_hair;
mod reel_preview;
mod saiyajin_aura;
mod saiyajin_cloud;
mod saiyajin_pose;
mod saiyajin_ride;
mod saiyajin_wind;
mod short_hair_cutout;
mod singularity;
mod skin_contour;
mod skin_study;
mod skirt_heart;
mod sky_controls;
pub(super) mod sky_light;
mod sky_palette;
mod vector_sphere;
mod window_light;

const SECOND_NS: u64 = 1_000_000_000;
const FRAME_BUDGET_NS: u64 = SECOND_NS / HZ as u64;
const STAGE_SOFTCAP_FACTOR: u64 = 5;
const STAGE_BASELINE_WEIGHT: u64 = 16;
const REPORT_NS: u64 = 5 * SECOND_NS;
const POSES_PER_MESH: usize = 24;
const VERTEX_BYTES: usize = 32;
const WAIT_NS: u64 = 2 * SECOND_NS;
const DRAW_GROUPS: usize = 3;
const LIT_MATERIALS: usize = 2;
const MATERIALS: [&str; 4] = [
    mesh::FACE_MATERIAL,
    mesh::BODY_MATERIAL,
    mesh::HAIR_MATERIAL,
    mesh::MOUTH_MATERIAL,
];
const NORMAL_MAP_SIZE: u32 = 1024;
const SKIN_NORMAL_MAPS: [&[u8]; LIT_MATERIALS] = [
    include_bytes!("../assets/AvatarSample_B-face-normal-1024.png"),
    include_bytes!("../assets/AvatarSample_B-body-normal-1024.png"),
];
const QUAD_VERTEX_COUNT: u32 = 4;
const RETAINED_PUPIL_STEPS: usize = 24;
const RETAINED_EYE_PAIRS_PER_ROW: usize = 2;
const HAIRBAND_COLUMN: usize = eye_sprite::SIZE + 1;
const CROSS_COLUMN: usize = HAIRBAND_COLUMN + hairband::WIDTH + 1;
const STAR_METAL_COLUMN: usize = floor_material::SWATCH_COUNT * 4;
const STAR_METAL_ROW: usize = 1;
const SMALL_BROW_COLUMN: usize = STAR_METAL_COLUMN + metal_wire::RAMP_WIDTH;
const FACE_STAR_COLUMN: usize = SMALL_BROW_COLUMN + 1;
const _: () = assert!(RETAINED_EYE_PAIRS_PER_ROW * 2 * eye_sprite::SIZE <= 512);
const _: () = assert!(CROSS_COLUMN + metal_wire::RAMP_WIDTH <= 512);
const _: () = assert!(hair_crosses::PALETTE_ROWS <= hairband::HEIGHT);
const _: () = assert!(FACE_STAR_COLUMN + face_stars::COLORS.len() <= 512);
const _: () = assert!(eye_sprite::SIZE + back_hair::PALETTE_HEIGHT <= hairband::HEIGHT);
// Surface import and render completion can forward UI4's missing-window status.
const UI4_SURFACE_GONE: i32 = -3;
// USB HID keyboard-page usages.
const TOP_ROW_1: u16 = 0x1e;
const TOP_ROW_2: u16 = 0x1f;
const TOP_ROW_3: u16 = 0x20;
const TOP_ROW_4: u16 = 0x21;
const TOP_ROW_5: u16 = 0x22;
const TOP_ROW_6: u16 = 0x23;
const TOP_ROW_7: u16 = 0x24;
const HID_SHIFT: u8 = (1 << 1) | (1 << 5);
const TAB: u16 = 0x2b;
const SPACE: u16 = 0x2c;
const SAIYAJIN_BLUE: [u8; 3] = [53, 140, 213];

const SHADER_BYTES: &[u8] = include_bytes!("../shaders/retained-unlit.bundle");
#[used]
#[unsafe(link_section = ".trueos.shaders")]
static RETAINED_SHADERS: [u8; SHADER_BYTES.len()] =
    *include_bytes!("../shaders/retained-unlit.bundle");

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Appearance<'a> {
    Lighting,
    BaseColor(&'a Path),
    SkinStudy,
    Butterfly,
}

pub(super) enum MotionSource<'a> {
    Reel(&'a Path),
    Opening(&'a Path),
}

impl MotionSource<'_> {
    fn load(self, glb: &[u8], body_start: usize) -> Result<Option<reel::Reel>> {
        let path = match self {
            Self::Reel(path) => {
                match reel::Reel::load(path, glb, &MATERIALS, body_start) {
                    Ok(reel) => return Ok(reel),
                    Err(error) if motion_not_found(&error) => {
                        report(format_args!("avatar reel incomplete: {error}"));
                    }
                    Err(error) => return Err(error),
                }
                path
            }
            Self::Opening(path) => path,
        };
        match reel::Reel::load_opening(path, glb, &MATERIALS, body_start) {
            Ok(reel) => Ok(Some(reel)),
            Err(error) if motion_not_found(&error) => {
                report(format_args!("avatar opening clip unavailable: {error}"));
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

fn motion_not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

pub(super) async fn show(
    glb: &[u8],
    greeting_glb: Option<&[u8]>,
    motions: Option<MotionSource<'_>>,
    appearance: Appearance<'_>,
    msaa_samples: u8,
    eyes: EyeStyle,
) -> Result<()> {
    let mut controls = if matches!(appearance, Appearance::BaseColor(_)) {
        None
    } else {
        match SkyControls::open() {
            Ok(controls) => Some(controls),
            Err(error) => {
                report(format_args!(
                    "avatar lighting terminal unavailable: {error}"
                ));
                None
            }
        }
    };
    let levels = Levels::emomodel_defaults(0);
    let (x, y, width, height) = window_placement()?;
    let hair_cutout = ShortHairCutout::load(glb)?;
    let mesh = mesh::prepare_materials(glb, width, height, &MATERIALS, true, &hair_cutout.omitted)?;
    let device = Device::open(Capabilities::DEFAULT.union(Capabilities::PRESENT))
        .map_err(gpu_error)
        .inspect_err(|error| report(format_args!("open avatar device: {error:#}")))?;
    let shown = async {
        let drawing_butterfly = appearance == Appearance::Butterfly;
        let studying_skin = matches!(appearance, Appearance::SkinStudy | Appearance::Butterfly);
        let motion = if drawing_butterfly {
            Some(reel_preview::Motion::butterflies(
                glb,
                mesh.material_vertices[1].end,
            )?)
        } else if let Some(source) = motions {
            Some(match source.load(glb, mesh.material_vertices[1].start)? {
                Some(reel) => reel_preview::Motion::Reel(reel),
                None => reel_preview::Motion::Still(Animation::procedural(glb, &MATERIALS)?),
            })
        } else {
            None
        };
        let (mut playback, framing) = if let Some(motion) = motion {
            let mut preview = reel_preview::Preview::new(
                device,
                &mesh,
                motion,
                glb,
                studying_skin,
                eyes,
                hair_cutout.geometry,
            )
            .await?;
            preview
                .set_lighting_experiments(LightingExperiments::default())
                .await;
            let framing = preview.framing();
            (Playback::Reel(preview), framing)
        } else {
            let color_atlases = match appearance {
                Appearance::BaseColor(root) => Some(base_color::retain(device, root).await?),
                _ => None,
            };
            let color = color_atlases.is_some();
            let mut greeting = greeting_glb
                .map(|clip| Animation::prepare(clip, glb, &MATERIALS))
                .transpose()?;
            if let Some(clip) = &greeting {
                ensure!(clip.duration() <= 8.0, "unexpected Greeting duration");
            }
            let nod = Animation::nod(glb, &MATERIALS, greeting.as_mut())?;
            let mut sequence = AnimationSequence { greeting, nod };
            if !color {
                apply_normal_maps(glb, true, |section, normals| {
                    sequence.nod.apply_bind_normals(section, normals)?;
                    if let Some(greeting) = &mut sequence.greeting {
                        greeting.apply_bind_normals(section, normals)?;
                    }
                    Ok(())
                })
                .await?;
            }
            let renderer = AvatarRenderer::prepare(
                device,
                &mesh,
                &mut sequence,
                glb,
                color,
                eyes,
                hair_cutout.geometry,
            )
            .await?;
            let skin = if let Some(atlases) = color_atlases {
                Skin::BaseColor(atlases)
            } else {
                let view = crate::autobs::view_back(BASE_YAW);
                let light = SkyLight::new(view, levels);
                Skin::Lighting(NormalPalette::new(device, view, &light, levels.skin_tone).await?)
            };
            let framing = renderer.framing;
            (Playback::Retained(renderer, skin), framing)
        };
        let live_reel = matches!(playback, Playback::Reel(_));
        let preset = if live_reel && !drawing_butterfly {
            CameraPreset::Face
        } else {
            CameraPreset::FullPose
        };
        let mut observer = Autobs::new((width, height), framing, mesh.pixels_per_unit, preset);
        if live_reel {
            observer.select_lens(CameraLens::VRoid);
            if let Some(terminal) = &mut controls
                && let Err(error) = terminal
                    .enable_dress()
                    .and_then(|()| terminal.enable_camera_lenses(observer.lens()))
                    .and_then(|()| terminal.enable_lighting_experiments())
            {
                report(format_args!("avatar reel controls unavailable: {error}"));
                controls = None;
            }
        }
        let mut frame = Frame::open_streaming(x, y, width, height).map_err(ui_error)?;
        if let Playback::Reel(preview) = &mut playback {
            frame.set_primary_activation(true).map_err(ui_error)?;
            preview.enable_live_skin(frame.window_id());
        }
        let title = match appearance {
            Appearance::SkinStudy => "EmoModel · Skin",
            Appearance::Butterfly => "EmoModel · Butterfly",
            Appearance::BaseColor(_) => "EmoModel · 4K Base Color",
            Appearance::Lighting => "EmoModel",
        };
        frame.set_title(title).map_err(ui_error)?;
        play(
            &mut frame,
            device,
            &mut playback,
            &mut observer,
            msaa_samples,
            title,
            &mut controls,
        )
        .await
    }
    .await;
    let released = device.close().map_err(gpu_error);
    if let Err(error) = &shown {
        report(format_args!("avatar preview failed: {error:#}"));
    }
    shown?;
    released
}

async fn apply_normal_maps(
    glb: &[u8],
    full_maps: bool,
    mut apply: impl FnMut(usize, &[[f32; 3]]) -> Result<()>,
) -> Result<()> {
    let ear = ear_detail::EarDetail::load().await?;
    let local_body = if full_maps {
        None
    } else {
        Some((
            belly_detail::BellyDetail::load().await?,
            pelvis_detail::PelvisDetail::load().await?,
        ))
    };
    for (section, (material, png)) in MATERIALS.iter().zip(SKIN_NORMAL_MAPS).enumerate() {
        let image = if full_maps {
            let image = vmedia::decode(ImageFormat::Png, png)
                .await
                .map_err(gpu_error)
                .with_context(|| format!("decode the normal map for {material}"))?;
            ensure!(
                image.info.width == NORMAL_MAP_SIZE
                    && image.info.height == NORMAL_MAP_SIZE
                    && image.info.stride_bytes == NORMAL_MAP_SIZE * 4,
                "unexpected normal map extent for {material}"
            );
            Some(image)
        } else {
            None
        };
        let map = image
            .as_ref()
            .map(|image| (image.rgba.as_slice(), NORMAL_MAP_SIZE as usize));
        let mut normals = normal_detail::bake(glb, material, map, |uv| {
            if section == 0 {
                ear.tangent_offset(uv)
            } else {
                local_body.as_ref().map_or(Vec2::ZERO, |(belly, pelvis)| {
                    belly.tangent_offset(uv) + pelvis.tangent_offset(uv)
                }) + belly_detail::fold_offset(uv)
            }
        })?;
        if section == 1 && !full_maps {
            pelvis_detail::smooth_front_seam(&mut normals);
        }
        apply(section, &normals)?;
    }
    if full_maps {
        report(format_args!(
            "skin normal detail atlases={} extent={NORMAL_MAP_SIZE}x{NORMAL_MAP_SIZE} sampling=bind-vertex",
            SKIN_NORMAL_MAPS.len()
        ));
    } else {
        report(format_args!(
            "belly and pelvis normal crops sampling=bind-vertex"
        ));
    }
    report(format_args!(
        "shared mirrored ear relief sampling=bind-vertex"
    ));
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Motion(MotionPhase),
    Reel(&'static str),
    IdleWind,
    IdleSettle,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Motion(MotionPhase::Greeting) => "Greeting",
            Self::Motion(MotionPhase::ToNod) => "Greeting-to-Nod",
            Self::Motion(MotionPhase::Nod) => "Nod",
            Self::Motion(MotionPhase::FromNod) => "Nod-to-reverse-Greeting",
            Self::Motion(MotionPhase::ReverseGreeting) => "Reverse-Greeting",
            Self::Reel(name) => name,
            Self::IdleWind => "Idle-wind",
            Self::IdleSettle => "Idle-settle",
        }
    }
}

struct AnimationSequence {
    greeting: Option<Animation>,
    nod: Animation,
}

impl AnimationSequence {
    fn apply(&mut self, sample: MotionSample) -> &mut Animation {
        let clip = match sample.phase {
            MotionPhase::Greeting | MotionPhase::ReverseGreeting => self
                .greeting
                .as_mut()
                .expect("timeline has a Greeting clip"),
            _ => &mut self.nod,
        };
        clip.apply(sample.seconds);
        clip
    }
}

struct AvatarRenderer {
    device: Device,
    queue: Queue,
    atlas: Vec<RetainedMesh>,
    material_palette: RetainedTexture,
    draw_group_count: usize,
    poses: Vec<PoseDraw>,
    idle: Option<idle::Idle>,
    framing: Framing,
}

#[derive(Clone, Copy)]
struct PoseDraw {
    phase: Phase,
    mesh: usize,
    ranges: [RetainedDrawRange; DRAW_GROUPS],
    hair_index_count: u32,
}

#[derive(Clone, Copy)]
struct Staging {
    vertices: Buffer,
    indices: Buffer,
    vertex_capacity: usize,
    index_capacity: usize,
}

// The live preview draws all families. Bound the twenty-second retained idle
// loop while solving the full set of guides.
const RETAINED_HAIR_STRIDE: usize = 8;

struct RetainedHair {
    lines: BackHairLines,
    view_back: Vec3,
    units_per_pixel: f32,
    palette_extent: [usize; 2],
    palette_row: usize,
}

impl RetainedHair {
    fn capacity(guide_count: usize) -> [usize; 2] {
        let guides = guide_count.div_ceil(RETAINED_HAIR_STRIDE);
        [
            guides * back_hair::VERTICES_PER_GUIDE,
            guides * back_hair::INDICES_PER_GUIDE,
        ]
    }

    fn append(
        &mut self,
        pose: &[HairCurve],
        seconds: f32,
        vertices: &mut Vec<u8>,
        indices: &mut Vec<u32>,
        mut visit: impl FnMut(Vec3),
    ) -> Result<()> {
        let phase =
            (seconds * FOLLOWER_DRIFT_HZ * std::f32::consts::TAU).rem_euclid(std::f32::consts::TAU);
        self.lines.rebuild(pose, phase, RETAINED_HAIR_STRIDE);
        let base = u32::try_from(vertices.len() / VERTEX_BYTES)?;
        back_hair::world_strokes(
            &self.lines.strokes,
            self.view_back,
            self.units_per_pixel,
            base,
            |position, color| {
                visit(position);
                let [width, height] = self.palette_extent;
                let uv = back_hair::palette_uv(color, width, height, 0, self.palette_row);
                for value in position
                    .to_array()
                    .into_iter()
                    .chain(self.view_back.to_array())
                    .chain(uv)
                {
                    vertices.extend_from_slice(&value.to_le_bytes());
                }
            },
            |quad| indices.extend(quad),
        );
        Ok(())
    }
}

fn append_range(
    indices: &mut Vec<u8>,
    draw: impl Iterator<Item = u32>,
) -> Result<RetainedDrawRange> {
    let first_index = u32::try_from(indices.len() / size_of::<u32>())?;
    indices.extend(draw.flat_map(u32::to_le_bytes));
    Ok(RetainedDrawRange {
        first_index,
        index_count: u32::try_from(indices.len() / size_of::<u32>())? - first_index,
    })
}

fn append_floor_quad(vertices: &mut Vec<u8>, positions: [[f32; 3]; 4], uv: [[f32; 2]; 4]) {
    for (position, uv) in positions.into_iter().zip(uv) {
        for value in position.into_iter().chain(Vec3::Y.to_array()).chain(uv) {
            vertices.extend_from_slice(&value.to_le_bytes());
        }
    }
}

fn quad_indices(base: u32, count: u32) -> impl Iterator<Item = u32> {
    (0..count).flat_map(move |quad| {
        [0, 1, 2, 2, 1, 3].map(|corner| base + quad * QUAD_VERTEX_COUNT + corner)
    })
}

fn face_star_uvs(
    palette: &mut floor_material::Palette,
    column: usize,
    row: usize,
) -> [[f32; 2]; face_stars::COLORS.len()] {
    std::array::from_fn(|slot| {
        let column = column + slot;
        palette.set(column, row, face_stars::COLORS[slot]);
        palette.texel_uv(column, row)
    })
}

fn section_indices<'a>(
    mesh: &'a Mesh,
    indices: &'a [u32],
    positions: &'a [[f32; 3]],
    sections: &'a [Range<usize>],
) -> impl Iterator<Item = u32> + 'a {
    sections
        .iter()
        .flat_map(|section| mesh.retained_triangles(indices, positions, section.clone()))
        .flatten()
}

fn advance_hair<'a>(
    animation: &'a mut Animation,
    hair: &mut BackHair,
    body: &mut BodyBack,
    body_indices: &[u32],
    wind: Vec3,
) -> Result<(&'a [[f32; 3]], Quat, Option<Mat4>)> {
    let head = animation
        .head_from_bind()
        .context("missing hair root joint")?;
    let body_yaw = animation.body_yaw().context("missing hair body joint")?;
    let upper_body = upper_body_pose(
        animation.upper_body_bind(),
        animation.joint_transforms(),
        Vec3::ZERO,
    );
    let positions = animation.skin().positions;
    back_hair::step_frame(hair, head, body_yaw, wind, || {
        body.update(positions, body_indices, body_yaw, upper_body);
        body
    });
    Ok((positions, body_yaw, upper_body))
}

impl AvatarRenderer {
    async fn prepare(
        device: Device,
        mesh: &Mesh,
        sequence: &mut AnimationSequence,
        glb: &[u8],
        color: bool,
        eyes: EyeStyle,
        hair_cutout: Cutout,
    ) -> Result<Self> {
        let started = clock::monotonic_nanos();
        let queue = device.create_queue(QueueClass::Render).map_err(gpu_error)?;
        let eye_curves = eye_highlight_curves::EyeHighlightCurves::new()?;
        let lash_triangles =
            eye_lash_triangles::EyeLashTriangles::new(sequence.nod.bind_positions(0))?;
        let face_stars = face_stars::FaceStars::new(sequence.nod.bind_positions(0))?;
        let mut iris = eye_sprite::EyeSprite::load(eyes, sequence.nod.bind_positions(0)).await?;
        let hairband = hairband::Hairband::load(glb, mesh).await?;
        let hair_stars = hair_stars::HairStars::new(
            sequence.nod.bind_positions(2),
            mesh.material_vertices[2].start,
        )?;
        let ear_buttons = ear_buttons::EarButtons::new()?;
        let hair_crosses = hair_crosses::HairCrosses::new(
            sequence.nod.bind_positions(2),
            mesh.material_vertices[2].start,
        )?;
        let greeting_duration = sequence.greeting.as_ref().map(Animation::duration);
        let nod_duration = sequence.nod.duration();
        let timeline = Timeline::new(greeting_duration, nod_duration);
        let pose_count = timeline.forward_frame_count();
        let frame_count = timeline.frame_count();
        let (source_vertices, compact_indices, [_, nail_start]) = mesh.compact_vertices(false);
        let back = crate::autobs::view_back(BASE_YAW);
        sequence.nod.apply(sequence.nod.duration());
        let settled = sequence.nod.skin();
        let skin_indices = &mesh.indices[..mesh.skin_triangle_count * 3];
        let body_start = u32::try_from(mesh.material_vertices[1].start)?;
        let body_indices =
            &skin_indices[skin_indices.partition_point(|&index| index < body_start)..];
        let foot_probe = FootProbe::new(glb, mesh.material_vertices[1].start)?;
        let hand_probe = HandProbe::new(glb, mesh.material_vertices[1].start)?;
        let ground_y = skin_indices
            .iter()
            .map(|&index| settled.positions[index as usize][1])
            .fold(f32::INFINITY, f32::min)
            - 0.004;
        let recovery = if greeting_duration.is_some() {
            ARM_RECOVERY_SECONDS
        } else {
            0.0
        };
        let nod_seconds = sequence.nod.duration() - recovery;
        let wind_at = |sample: MotionSample| match sample.phase {
            MotionPhase::Greeting | MotionPhase::ReverseGreeting => {
                breeze(sample.seconds / greeting_duration.unwrap_or_default())
            }
            MotionPhase::Nod => breeze((sample.seconds - recovery) / nod_seconds),
            MotionPhase::ToNod | MotionPhase::FromNod => Vec3::ZERO,
        };
        let initial = sequence.apply(timeline.sample(0));
        let head = initial
            .head_from_bind()
            .context("missing hair root joint")?;
        let body_yaw = initial.body_yaw().context("missing hair body joint")?;
        let upper_body = upper_body_pose(
            initial.upper_body_bind(),
            initial.joint_transforms(),
            Vec3::ZERO,
        );
        let mut hair = BackHair::new_with_body(head, body_yaw)?;
        let strand_count = hair.guide_count();
        ensure!(strand_count > 0, "missing long back hair guides");
        let mut body = BodyBack::default();
        body.update(initial.skin().positions, body_indices, body_yaw, upper_body);
        // Settle before the held opening pose, then warm the complete motion loop.
        back_hair::settle(&mut hair, head, body_yaw, &body);
        let preroll = if greeting_duration.is_some() { 1 } else { 2 };
        let mut hair_frames = Vec::with_capacity(frame_count * strand_count);
        let mut loop_pose = Vec::with_capacity(strand_count);
        let mut contacts = floor::Atlas::new(pose_count);
        for cycle in 0..=preroll {
            for frame in 0..frame_count {
                let sample = timeline.sample(frame);
                let (positions, body_yaw, upper_body) = advance_hair(
                    sequence.apply(sample),
                    &mut hair,
                    &mut body,
                    body_indices,
                    wind_at(sample),
                )?;
                if cycle == preroll {
                    if frame + 1 == frame_count {
                        // The idle bake uses the final animated body's contact surface.
                        body.update(positions, body_indices, body_yaw, upper_body);
                    }
                    if frame < pose_count {
                        let [[left_heel, left_toe], [right_heel, right_toe]] =
                            foot_probe.sample(positions).map(|foot| foot.points());
                        contacts.push(
                            ground_y,
                            [left_heel, left_toe, right_heel, right_toe],
                            hand_probe.sample(positions),
                        );
                    }
                    if let Some((reference, weight)) = sample.hair_reference() {
                        let start = reference * strand_count;
                        loop_pose.clear();
                        hair.append_loop_frame_pose(
                            &hair_frames[start..start + strand_count],
                            weight,
                            &mut loop_pose,
                        );
                        hair_frames.extend_from_slice(&loop_pose);
                    } else {
                        hair.append_frame_pose(&mut hair_frames);
                    }
                }
            }
        }
        // Bake one tile pair per used 1/24 pupil step so retained poses share an immutable atlas.
        let mut pupil_steps = Vec::new();
        let mut pairs_by_step = [None; RETAINED_PUPIL_STEPS + 1];
        let pose_eye_pairs: Vec<_> = (0..pose_count)
            .map(|pose| {
                let area = pupil::retained_area(
                    timeline.sample(pose),
                    nod_duration,
                    greeting_duration.is_some(),
                );
                let expansion = pupil::expansion(area).clamp(0.0, 1.0);
                let step = (expansion * RETAINED_PUPIL_STEPS as f32).round() as usize;
                *pairs_by_step[step].get_or_insert_with(|| {
                    let pair = pupil_steps.len();
                    pupil_steps.push(step);
                    pair
                })
            })
            .collect();
        let accessory_row = floor_material::SWATCH_ROWS + 1;
        let hair_row = accessory_row + eye_sprite::SIZE;
        let iris_row = accessory_row + hairband::HEIGHT;
        let texture_rows =
            iris_row + pupil_steps.len().div_ceil(RETAINED_EYE_PAIRS_PER_ROW) * eye_sprite::SIZE;
        let iris_tile = |pair, eye| {
            [
                (pair % RETAINED_EYE_PAIRS_PER_ROW * 2 + eye) * eye_sprite::SIZE,
                iris_row + pair / RETAINED_EYE_PAIRS_PER_ROW * eye_sprite::SIZE,
            ]
        };
        let mut palette = contacts.bake_rows(&[512, 1024, 2048], 4096, texture_rows)?;
        for (column, color) in back_hair::LINE_COLORS.into_iter().enumerate() {
            palette.set(column, hair_row, color);
        }
        let sky = SkyLight::new(back, Levels::default());
        let metal_key = sky.key_direction();
        let metal_half = (metal_key + back).normalize_or_zero();
        for (column, [r, g, b, _]) in metal_wire::ramp(hair_stars::SILVER).into_iter().enumerate() {
            palette.set(STAR_METAL_COLUMN + column, STAR_METAL_ROW, [r, g, b]);
        }
        let outline = OutlineLevels::default().level(OutlineScene::Normal);
        palette.set(
            SMALL_BROW_COLUMN,
            STAR_METAL_ROW,
            procedural_hair::contour::skin_color(outline),
        );
        let small_brow_uv = palette.texel_uv(SMALL_BROW_COLUMN, STAR_METAL_ROW);
        let pink_eye_uv = palette.swatch(floor_material::PINK_EYE_SLOT);
        let face_star_uvs = face_star_uvs(&mut palette, FACE_STAR_COLUMN, STAR_METAL_ROW);
        for (row, ramp) in hair_crosses.palette().iter().enumerate() {
            for (column, &[r, g, b, _]) in ramp.iter().enumerate() {
                palette.set(CROSS_COLUMN + column, accessory_row + row, [r, g, b]);
            }
        }
        let white_nail_uv = palette.swatch(floor_material::WHITE_NAIL_SLOT);
        let mut accessories = hairband.rgba().to_vec();
        if !color {
            let normals = sequence.apply(timeline.sample(0)).skin().normals;
            hairband.shade(
                &mut accessories,
                hairband::WIDTH * 4,
                [0, 0],
                |index| normals[index],
                back,
                &sky,
            );
        }
        for (i, pixel) in accessories.chunks_exact(4).enumerate() {
            palette.set(
                HAIRBAND_COLUMN + i % hairband::WIDTH,
                accessory_row + i / hairband::WIDTH,
                [pixel[0], pixel[1], pixel[2]],
            );
        }
        for (pair, step) in pupil_steps.into_iter().enumerate() {
            let expansion = step as f32 / RETAINED_PUPIL_STEPS as f32;
            for (eye, pixels) in iris.retained_tiles(expansion).into_iter().enumerate() {
                let [column, row] = iris_tile(pair, eye);
                for (i, &pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                    palette.set_rgba(
                        column + i % eye_sprite::SIZE,
                        row + i / eye_sprite::SIZE,
                        pixel,
                    );
                }
            }
        }
        let palette_extent = palette.extent().map(|size| size as usize);
        let [palette_width, palette_height] = palette_extent.map(|size| size as f32);
        let hairband_uv = |[u, v]: [f32; 2]| {
            [
                (HAIRBAND_COLUMN as f32 + u * hairband::WIDTH as f32) / palette_width,
                (accessory_row as f32 + v * hairband::HEIGHT as f32) / palette_height,
            ]
        };
        let eye_black = palette.eye_black();
        let hair_cutout_base = u32::try_from(source_vertices.len())?;
        let eye_base = hair_cutout_base + u32::try_from(hair_cutout.len())?;
        let lash_base = eye_base + eye_sprite::VERTEX_COUNT;
        let face_star_base = lash_base + eye_lash_triangles::VERTEX_COUNT;
        let hairband_base = face_star_base + face_stars::VERTEX_COUNT;
        let star_base = hairband_base + u32::try_from(hairband.len())?;
        let ear_button_base = star_base + u32::try_from(hair_stars.vertex_count())?;
        let cross_base = ear_button_base + u32::try_from(ear_buttons.vertex_count())?;
        let eye_curves_base = cross_base + u32::try_from(hair_crosses.vertex_count())?;
        let first_strand_vertex = eye_curves_base + eye_highlight_curves::VERTEX_COUNT;
        // Keep the iris and authored details visible on both sides of
        // the retained camera arc. Depth still resolves the face and lids.
        let hairband_triangles = hairband
            .indices()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|triangle| triangle.map(|index| hairband_base + index));
        let hair_cutout_triangles = hair_cutout
            .indices()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|triangle| triangle.map(|index| hair_cutout_base + index));
        let cross_triangles = hair_crosses
            .indices()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|triangle| triangle.map(|index| cross_base + index));
        let detail_indices: Vec<_> = iris
            .indices(eye_base)
            .chain(hairband_triangles)
            .chain(hair_cutout_triangles)
            .chain(cross_triangles)
            .chain(eye_highlight_curves::EyeHighlightCurves::triangles(
                eye_curves_base,
            ))
            .flat_map(|[a, b, c]| [a, b, c, a, c, b])
            .chain(eye_lash_triangles::EyeLashTriangles::triangles(lash_base).flatten())
            .chain(face_stars::FaceStars::triangles(face_star_base).flatten())
            .chain(hair_stars.indices().iter().map(|index| star_base + index))
            .chain(
                ear_buttons
                    .indices()
                    .iter()
                    .map(|index| ear_button_base + index),
            )
            .collect();
        let [hair_vertex_count, hair_index_count] = RetainedHair::capacity(strand_count);
        let mut retained_hair = RetainedHair {
            lines: BackHairLines::with_scalp_followers()?,
            view_back: back,
            units_per_pixel: mesh.pixels_per_unit.recip(),
            palette_extent,
            palette_row: hair_row,
        };
        let variants = if greeting_duration.is_some() { 2 } else { 1 };
        let vertex_bytes = (first_strand_vertex as usize
            + hair_vertex_count * variants
            + QUAD_VERTEX_COUNT as usize * floor::CONTACTS)
            * VERTEX_BYTES;
        let batch_poses = pose_count.min(POSES_PER_MESH);
        let vertex_capacity = vertex_bytes * batch_poses;
        let sections: [Vec<Range<usize>>; DRAW_GROUPS] = if color {
            let [face, body, hair, mouth] = mesh.material_triangles.as_slice() else {
                anyhow::bail!("unexpected avatar material sections");
            };
            let nail = mesh.white_nail_triangles();
            let (body, flat) = if nail.is_empty() {
                (body.clone(), vec![hair.clone()])
            } else {
                (body.start..nail.start, vec![nail, hair.clone()])
            };
            [vec![face.clone(), mouth.clone()], vec![body], flat]
        } else {
            let mut sections: [Vec<Range<usize>>; DRAW_GROUPS] = Default::default();
            let nails = mesh.white_nail_triangles();
            for triangle in 0..mesh.skin_triangle_count {
                let ranges = &mut sections[usize::from(nails.contains(&triangle))];
                if let Some(range) = ranges.last_mut().filter(|range| range.end == triangle) {
                    range.end += 1;
                } else {
                    ranges.push(triangle..triangle + 1);
                }
            }
            sections[1].push(mesh.skin_triangle_count..mesh.triangle_count);
            sections
        };
        let draw_group_count = if color { 3 } else { 2 };
        let flat_group = draw_group_count - 1;
        let flat_index_count = 3 * sections[flat_group].iter().map(Range::len).sum::<usize>();
        let index_capacity = (compact_indices.len() * 2
            + flat_index_count * 2 * (variants - 1)
            + (detail_indices.len() + hair_index_count + floor::CONTACTS * 6) * variants)
            * size_of::<u32>()
            * batch_poses;
        let vertex_buffer = device
            .create_buffer(
                vertex_capacity,
                vgpu::BUFFER_USAGE_VERTEX | vgpu::BUFFER_USAGE_MAP_WRITE,
            )
            .map_err(gpu_error)
            .context("allocate avatar vertex staging buffer")?;
        let index_buffer = device
            .create_buffer(
                index_capacity,
                vgpu::BUFFER_USAGE_INDEX | vgpu::BUFFER_USAGE_MAP_WRITE,
            )
            .map_err(gpu_error)
            .context("allocate avatar index staging buffer")?;
        let staging = Staging {
            vertices: vertex_buffer,
            indices: index_buffer,
            vertex_capacity,
            index_capacity,
        };
        let mut vertices = Vec::with_capacity(vertex_capacity);
        let mut indices = Vec::with_capacity(index_capacity);
        let mut compact_positions = Vec::with_capacity(source_vertices.len());
        let mut atlas = Vec::with_capacity(pose_count.div_ceil(POSES_PER_MESH));
        let mut poses = vec![None; frame_count];
        let mut idle_base = None;
        let mut geometry_bytes = 0;
        let mut strand_indices: [Vec<u32>; 2] =
            std::array::from_fn(|_| Vec::with_capacity(hair_index_count));
        let mut max_hair_triangles = 0;
        let mut bounds = Bounds::new(false);
        let mut material_coordinates = vec![None; mesh.vertex_count()];
        for (slot, vertices) in mesh.material_vertices[LIT_MATERIALS..].iter().enumerate() {
            material_coordinates[vertices.clone()].fill(Some(palette.swatch(slot)));
        }
        if color {
            base_color::apply_coordinates(glb, mesh, &mut material_coordinates)?;
        } else {
            let teeth_uv = palette.swatch(floor_material::TEETH_SLOT);
            for &vertex in &mesh.mouth_teeth {
                material_coordinates[vertex] = Some(teeth_uv);
            }
            let tongue_uv = palette.swatch(floor_material::TONGUE_SLOT);
            for &vertex in &mesh.mouth_tongue {
                material_coordinates[vertex] = Some(tongue_uv);
            }
        }
        for start in (0..pose_count).step_by(POSES_PER_MESH) {
            let end = (start + POSES_PER_MESH).min(pose_count);
            let mesh_index = atlas.len();
            vertices.clear();
            indices.clear();
            for pose in start..end {
                let motion = timeline.sample(pose);
                let reverse = timeline.reverse_frame(pose);
                let animation = sequence.apply(motion);
                let head = animation
                    .head_from_bind()
                    .context("missing eye head joint")?;
                let sample = animation.skin();
                ensure!(
                    sample.positions.len() == mesh.vertex_count(),
                    "avatar mesh vertex count changed"
                );
                compact_positions.clear();
                let body_vertex_offset = vertices.len();
                let mut append_vertex = |position: [f32; 3], normal, material_uv| {
                    bounds.include(Vec3::from_array(position));
                    for value in position.into_iter().chain(normal).chain(material_uv) {
                        vertices.extend_from_slice(&value.to_le_bytes());
                    }
                };
                for (index, &source) in source_vertices.iter().enumerate() {
                    let position = sample.positions[source];
                    let normal = sample.normals[source];
                    ensure!(
                        position.iter().all(|p| p.is_finite()),
                        "nonfinite avatar pose"
                    );
                    let normal_vec = Vec3::from_array(normal);
                    let material_uv = if index >= nail_start {
                        white_nail_uv
                    } else {
                        material_coordinates[source]
                            .unwrap_or_else(|| NormalPalette::coordinates(normal_vec))
                    };
                    append_vertex(position, normal, material_uv);
                    compact_positions.push(position);
                }
                let hair_start = mesh.material_vertices[2].start;
                let hair_uv = palette.swatch(0);
                for position in hair_cutout
                    .interpolate(|index| Vec3::from_array(sample.positions[hair_start + index]))
                {
                    append_vertex(position.to_array(), Vec3::NEG_Z.to_array(), hair_uv);
                }
                let eye_pose = eye_motion::EyePose::NEUTRAL;
                let eyes = iris.posed(head, eye_pose);
                for (position, eye, [u, v]) in eyes.vertices() {
                    let [column, row] = iris_tile(pose_eye_pairs[pose], eye);
                    let uv = [
                        (column as f32 + u) / palette_width,
                        (row as f32 + v) / palette_height,
                    ];
                    append_vertex(position.to_array(), Vec3::NEG_Z.to_array(), uv);
                }
                for position in lash_triangles.vertices(head, |index| sample.positions[index]) {
                    append_vertex(position.to_array(), Vec3::NEG_Z.to_array(), eye_black);
                }
                for (position, slot) in face_stars.vertices(head, |index| sample.positions[index]) {
                    append_vertex(
                        position.to_array(),
                        Vec3::NEG_Z.to_array(),
                        face_star_uvs[slot],
                    );
                }
                for (position, uv) in hairband.vertices(sample.positions) {
                    append_vertex(position, Vec3::NEG_Z.to_array(), hairband_uv(uv));
                }
                let star_vertices =
                    hair_stars.vertices(|index| Vec3::from_array(sample.positions[index]))?;
                for (position, normal) in star_vertices.chain(ear_buttons.vertices(head)) {
                    let column = metal_wire::column(normal, metal_key, metal_half, back);
                    append_vertex(
                        position.to_array(),
                        normal.to_array(),
                        [
                            (STAR_METAL_COLUMN as f32 + column) / palette_width,
                            (STAR_METAL_ROW as f32 + 0.5) / palette_height,
                        ],
                    );
                }
                for (position, normal, [u, v]) in hair_crosses.vertices(
                    |index| Vec3::from_array(sample.positions[index]),
                    metal_key,
                    metal_half,
                    back,
                )? {
                    append_vertex(
                        position.to_array(),
                        normal.to_array(),
                        [
                            (CROSS_COLUMN as f32 + u) / palette_width,
                            (accessory_row as f32 + v) / palette_height,
                        ],
                    );
                }
                let curve_normal = head.transform_vector3(Vec3::NEG_Z).normalize();
                for (position, stroke) in
                    eye_curves.vertices(head, eye_pose.blink, ExpressionPose::NEUTRAL)
                {
                    let uv = match stroke {
                        Stroke::Hair => hair_uv,
                        Stroke::Outline => small_brow_uv,
                        Stroke::Pink => pink_eye_uv,
                        Stroke::Black => eye_black,
                    };
                    append_vertex(position.to_array(), curve_normal.to_array(), uv);
                }
                // Reverse playback shares the body pose. The hair was simulated in
                // playback order, so the same head pose can have different strands.
                for (hair_indices, frame) in strand_indices.iter_mut().zip([Some(pose), reverse]) {
                    hair_indices.clear();
                    if let Some(frame) = frame {
                        let start = frame * strand_count;
                        retained_hair.append(
                            &hair_frames[start..start + strand_count],
                            frame as f32 / HZ as f32,
                            &mut vertices,
                            hair_indices,
                            |position| bounds.include(position),
                        )?;
                        max_hair_triangles = max_hair_triangles.max(hair_indices.len() / 3);
                    }
                }
                let contact_offset = vertices.len();
                let contact_base = u32::try_from(contact_offset / VERTEX_BYTES)?;
                for (points, uv) in contacts.quads(pose, ground_y, &palette) {
                    append_floor_quad(&mut vertices, points, uv);
                }
                let vertex_end = u32::try_from(vertices.len() / VERTEX_BYTES)?;
                let contact_count = (vertex_end - contact_base) / QUAD_VERTEX_COUNT;
                let contact_indices = || quad_indices(contact_base, contact_count);
                let base_vertex = u32::try_from(body_vertex_offset / VERTEX_BYTES)?;
                let mut ranges = [RetainedDrawRange::default(); DRAW_GROUPS];
                for (group, (range, sections)) in ranges
                    .iter_mut()
                    .zip(&sections)
                    .take(draw_group_count)
                    .enumerate()
                {
                    let body_indices =
                        section_indices(mesh, &compact_indices, &compact_positions, sections);
                    let detail = (group == flat_group)
                        .then_some(detail_indices.iter().copied())
                        .into_iter()
                        .flatten();
                    let hair = (group == flat_group)
                        .then_some(strand_indices[0].iter().copied())
                        .into_iter()
                        .flatten();
                    let draw = body_indices
                        .chain(detail)
                        .map(|index| base_vertex + index)
                        .chain(
                            (group == flat_group)
                                .then(contact_indices)
                                .into_iter()
                                .flatten(),
                        )
                        .chain(hair);
                    *range = append_range(&mut indices, draw)?;
                }
                poses[pose] = Some(PoseDraw {
                    phase: Phase::Motion(motion.phase),
                    mesh: mesh_index,
                    ranges,
                    hair_index_count: u32::try_from(strand_indices[0].len())?,
                });
                if let Some(frame) = reverse {
                    let mut reverse_ranges = ranges;
                    let body_indices = section_indices(
                        mesh,
                        &compact_indices,
                        &compact_positions,
                        &sections[flat_group],
                    );
                    let draw = body_indices
                        .chain(detail_indices.iter().copied())
                        .map(|index| base_vertex + index)
                        .chain(contact_indices())
                        .chain(strand_indices[1].iter().copied());
                    reverse_ranges[flat_group] = append_range(&mut indices, draw)?;
                    poses[frame] = Some(PoseDraw {
                        phase: Phase::Motion(timeline.sample(frame).phase),
                        mesh: mesh_index,
                        ranges: reverse_ranges,
                        hair_index_count: u32::try_from(strand_indices[1].len())?,
                    });
                }
                if greeting_duration.is_none() && pose + 1 == pose_count {
                    // Idle frames share the terminal body pose and its contacts.
                    let body_end = body_vertex_offset + first_strand_vertex as usize * VERTEX_BYTES;
                    let mut shared_vertices = vertices[body_vertex_offset..body_end].to_vec();
                    shared_vertices.extend_from_slice(&vertices[contact_offset..]);
                    let mut shared_indices = Vec::new();
                    let mut shared_ranges = [RetainedDrawRange::default(); DRAW_GROUPS];
                    for (group, (range, sections)) in shared_ranges
                        .iter_mut()
                        .zip(&sections)
                        .take(draw_group_count)
                        .enumerate()
                    {
                        let body_indices =
                            section_indices(mesh, &compact_indices, &compact_positions, sections);
                        let details = (group == flat_group)
                            .then_some(detail_indices.iter().copied())
                            .into_iter()
                            .flatten();
                        let contact_quads = (group == flat_group)
                            .then(|| quad_indices(first_strand_vertex, contact_count))
                            .into_iter()
                            .flatten();
                        *range = append_range(
                            &mut shared_indices,
                            body_indices.chain(details).chain(contact_quads),
                        )?;
                    }
                    idle_base = Some(idle::IdleBase {
                        vertices: shared_vertices,
                        indices: shared_indices,
                        ranges: shared_ranges,
                    });
                }
            }
            write_geometry(device, vertex_buffer, &vertices)
                .context("upload avatar vertex staging buffer")?;
            write_geometry(device, index_buffer, &indices)
                .context("upload avatar index staging buffer")?;
            geometry_bytes += vertices.len() + indices.len();
            atlas.push(
                device
                    .create_retained_mesh(
                        vertex_buffer,
                        index_buffer,
                        RetainedMeshDescriptor {
                            vertex_count: u32::try_from(vertices.len() / VERTEX_BYTES)?,
                            index_count: u32::try_from(indices.len() / size_of::<u32>())?,
                            vertex_layout: vgpu::RETAINED_VERTEX_LAYOUT_POS_NORMAL_UV,
                            topology: vgpu::PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
                            ..Default::default()
                        },
                    )
                    .map_err(gpu_error)
                    .with_context(|| format!("retain avatar poses {start} through {}", end - 1))?,
            );
        }
        let poses = poses
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .context("incomplete motion loop geometry")?;
        drop((vertices, indices, hair_frames));
        let idle = if let Some(base) = idle_base {
            let idle = idle::Idle::bake(
                device,
                staging,
                base,
                idle::IdleHair {
                    hair: &mut hair,
                    retained: &mut retained_hair,
                    head: sequence
                        .nod
                        .head_from_bind()
                        .context("missing idle hair root joint")?,
                    body_yaw: sequence.nod.body_yaw().context("missing idle hips joint")?,
                    body: &body,
                },
                |position| bounds.include(position),
            )?;
            geometry_bytes += idle.geometry_bytes();
            Some(idle)
        } else {
            None
        };
        let palette_png = palette.png().context("encode the contact material atlas")?;
        let material_palette = vmedia::decode_retained(device, ImageFormat::Png, &palette_png)
            .await
            .map_err(gpu_error)
            .context("retain the flat materials and ground contact masks")?;
        let elapsed_ms = (clock::monotonic_nanos() - started) / 1_000_000;
        let max_indices = poses
            .iter()
            .map(|pose| {
                pose.ranges
                    .iter()
                    .map(|range| range.index_count)
                    .sum::<u32>()
            })
            .max()
            .unwrap_or(0);
        report(format_args!(
            "avatar ready target_hz={HZ} clips={} baked_s={:.3} poses={frame_count} body_poses={pose_count} idle_wind_frames={} idle_settle_frames={} resident_meshes={} geometry_bytes={geometry_bytes} triangles={} hair_triangles={} hair_guides={strand_count} hair_strands={} max_indices={max_indices} cull=back bake_upload_ms={elapsed_ms}",
            if greeting_duration.is_some() {
                "Greeting,Nod,Reverse-Greeting"
            } else {
                "Nod"
            },
            frame_count as f32 / HZ as f32,
            if idle.is_some() { WIND_FRAMES } else { 0 },
            if idle.is_some() {
                IDLE_FRAMES - WIND_FRAMES
            } else {
                0
            },
            atlas.len() + idle.as_ref().map_or(0, idle::Idle::mesh_count),
            mesh.triangle_count + hair_cutout.indices().len() / 3 + max_hair_triangles,
            mesh.hair_triangle_count + hair_cutout.indices().len() / 3 + max_hair_triangles,
            strand_count.div_ceil(RETAINED_HAIR_STRIDE),
        ));
        Ok(Self {
            device,
            queue,
            atlas,
            material_palette,
            draw_group_count,
            poses,
            idle,
            framing: bounds.framing(0.0),
        })
    }

    fn pose(&self, elapsed_ns: u64) -> (usize, Phase) {
        let tick = elapsed_ns * u64::from(HZ) / SECOND_NS;
        let period = self.poses.len() + if self.idle.is_some() { IDLE_FRAMES } else { 0 };
        let pose = (tick % period as u64) as usize;
        let phase = if let Some(motion) = self.poses.get(pose) {
            motion.phase
        } else if pose - self.poses.len() < WIND_FRAMES {
            Phase::IdleWind
        } else {
            Phase::IdleSettle
        };
        (pose, phase)
    }

    fn submit(
        &self,
        surface: Ui4Surface,
        camera: RetainedCamera,
        pose: usize,
        skin: &Skin,
        hair_enabled: bool,
    ) -> Result<(), i32> {
        let mut submit = RetainedTexturedFrameV1 {
            frame: RetainedFrameSubmit {
                clear_rgba8_srgb: CLEAR_RGBA,
                camera,
                ..Default::default()
            },
            ..Default::default()
        };
        let base_groups = self.draw_group_count;
        let (mesh, groups) = if let Some(motion) = self.poses.get(pose) {
            submit.ranges[..base_groups].copy_from_slice(&motion.ranges[..base_groups]);
            // Hair is the tail of the flat range, after accessories and contacts.
            if !hair_enabled {
                submit.ranges[base_groups - 1].index_count -= motion.hair_index_count;
            }
            (self.atlas[motion.mesh], base_groups)
        } else {
            let (mesh, shared, hair) = self
                .idle
                .as_ref()
                .expect("idle playback has a mesh")
                .draw(pose - self.poses.len());
            submit.ranges[..base_groups].copy_from_slice(&shared[..base_groups]);
            if hair_enabled {
                submit.ranges[base_groups] = hair;
            }
            (mesh, base_groups + usize::from(hair_enabled))
        };
        submit.frame.seed_count = groups as u32;
        submit.frame.seeds[..groups].fill(RetainedTransformSeed {
            scale: [1.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            ..Default::default()
        });
        submit.textures[..groups].fill(self.material_palette.id().raw());
        match skin {
            Skin::Lighting(light) => submit.textures[0] = light.texture().id().raw(),
            Skin::BaseColor([face, body]) => {
                submit.textures[0] = face.id().raw();
                submit.textures[1] = body.id().raw();
            }
        }
        self.device
            .submit_retained_textured_frame_v1(self.queue, surface, mesh, submit)
            .map(|_| ())
    }
}

enum Playback<'a> {
    Retained(AvatarRenderer, Skin),
    Reel(reel_preview::Preview<'a>),
}

impl Playback<'_> {
    fn outline_scene(&self, firefly_enabled: bool) -> OutlineScene {
        match self {
            Self::Reel(preview) => OutlineScene::active(
                preview.saiyajin_active(),
                firefly_enabled
                    && (preview.butterfly_active()
                        || preview.firefly_phase() != FireflyPhase::Idle),
            ),
            Self::Retained(..) => OutlineScene::Normal,
        }
    }
}

fn import_surface(device: Device, window: u32, deadline: u64) -> Result<Ui4Surface, i32> {
    loop {
        match device.acquire_ui4_surface(window) {
            Ok(surface) => return Ok(surface),
            Err(vgpu::ERR_BUSY | UI4_IMPORT_BUSY) if clock::monotonic_nanos() < deadline => {
                vsys::sleep_ms(1);
            }
            Err(code) => return Err(code),
        }
    }
}

enum Skin {
    Lighting(NormalPalette),
    BaseColor([RetainedTexture; 2]),
}

fn camera_view_back(camera: RetainedCamera) -> Vec3 {
    let [x, y, z, _] = camera.forward_far;
    -Vec3::new(x, y, z)
}

struct ResizeTrace {
    start: u64,
    duration: u64,
    next_sample: u8,
}

struct ObserverSample {
    resize: u64,
    elapsed: u64,
    extent: (u32, u32),
    pose: ObserverPose,
}

impl ResizeTrace {
    fn sample(
        &mut self,
        time: u64,
        extent: (u32, u32),
        pose: ObserverPose,
    ) -> Option<ObserverSample> {
        let elapsed = time.saturating_sub(self.start);
        let step = (elapsed.saturating_mul(3) / self.duration.max(1)).min(3) as u8;
        if step < self.next_sample {
            return None;
        }
        self.next_sample = step + 1;
        Some(ObserverSample {
            resize: self.start,
            elapsed,
            extent,
            pose,
        })
    }
}

impl ObserverSample {
    fn report(&self, serial: u64) {
        report(format_args!(
            "autobs presented resize={} extent={}x{} serial={serial} elapsed_ms={} zoom={:.3} distance={:.3} yaw_deg={:.2}",
            self.resize,
            self.extent.0,
            self.extent.1,
            self.elapsed / 1_000_000,
            self.pose.rendered_zoom(),
            self.pose.rendered_distance(),
            self.pose.yaw_offset.to_degrees(),
        ));
    }
}

enum DisplayBackdrop {
    Butterfly(Backdrop),
    Saiyajin {
        from: [u8; 3],
        start_ns: u64,
        end_ns: u64,
    },
}

impl DisplayBackdrop {
    fn sample(&self, now_ns: u64) -> ([u8; 3], bool) {
        match self {
            Self::Butterfly(backdrop) => backdrop.sample_entry_at(now_ns),
            Self::Saiyajin {
                from,
                start_ns,
                end_ns,
            } => {
                if now_ns >= *end_ns {
                    return (SAIYAJIN_BLUE, true);
                }
                let t = now_ns.saturating_sub(*start_ns) as f32 / (*end_ns - *start_ns) as f32;
                let eased = t * t * (3.0 - 2.0 * t);
                let rgb = std::array::from_fn(|channel| {
                    let start = f32::from(from[channel]);
                    (start + (f32::from(SAIYAJIN_BLUE[channel]) - start) * eased).round() as u8
                });
                (rgb, false)
            }
        }
    }
}

async fn play(
    frame: &mut Frame,
    device: Device,
    playback: &mut Playback<'_>,
    observer: &mut Autobs,
    msaa_samples: u8,
    title: &str,
    controls: &mut Option<SkyControls>,
) -> Result<()> {
    let mut pending_resize = None;
    let mut resizing = false;
    let mut epoch = None;
    let mut next_frame = 0;
    let mut stats = Timing::default();
    let mut stage_softcap = StageSoftcap::default();
    let mut fps = PresentedFps::default();
    let mut clear_fps = false;
    let mut receipts = VecDeque::new();
    let mut last_camera_pose = None;
    let mut resize_trace = None;
    let mut previous_phase = None;
    let mut display_backdrop = None::<(DisplayBackdrop, [u8; 3])>;
    let mut saiyajin_blue_cue = None;
    let started = clock::monotonic_nanos();
    let mut levels = controls.as_mut().map_or_else(
        || Levels::emomodel_defaults(started),
        |terminal| terminal.start_lighting(started),
    );
    let mut lighting_experiments = LightingExperiments::default();
    let outline_available = matches!(playback, Playback::Reel(_));
    let mut outline_levels = OutlineLevels::default();
    let mut outline_scene = playback.outline_scene(levels.firefly);
    let mut hair_enabled = true;
    let mut presented_levels = None;
    let lighting_active = !matches!(playback, Playback::Retained(_, Skin::BaseColor(_)));
    let (msaa2_available, msaa4_available) = if matches!(playback, Playback::Reel(_)) {
        device.info().map_or((false, false), |info| {
            (info.supports_indexed_msaa2(), info.supports_indexed_msaa4())
        })
    } else {
        (false, false)
    };
    let mut requested_samples = match msaa_samples {
        2 if msaa2_available => 2,
        4 if msaa4_available => 4,
        _ => 1,
    };
    if (msaa2_available || msaa4_available)
        && let Some(terminal) = controls.as_mut()
        && let Err(error) =
            terminal.enable_msaa(msaa2_available, msaa4_available, requested_samples)
    {
        report(format_args!(
            "avatar MSAA terminal controls unavailable: {error}"
        ));
        *controls = None;
    }
    let mut sync_msaa_choice = false;
    let mut previous_samples = 1;
    let mut camera_requested = None;
    let mut pointer_sample = None;
    let mut butterfly_requested = false;
    let mut saiyajin_requested = false;
    let mut locomotion_requested = false;
    let mut plask_requested = false;
    let mut light_sword_requested = false;
    let mut singularity_requested = None;
    let mut camera_before_locomotion = None;
    let mut camera_before_plask = None;
    let mut camera_before_light_sword = None;
    let mut camera_before_singularity = None;
    if msaa2_available {
        report(format_args!("avatar 2x MSAA available, press M to toggle"));
    } else if msaa4_available {
        report(format_args!(
            "avatar MSAA available, press M to switch between 1x and 4x"
        ));
    }
    loop {
        if let Some(terminal) = controls.as_mut() {
            let updated = async {
                if std::mem::take(&mut sync_msaa_choice) {
                    terminal.set_msaa_samples(requested_samples)?;
                }
                terminal.set_msaa_extent_supported(vgpu::indexed_msaa_extent_supported(
                    frame.width(),
                    frame.height(),
                ))?;
                terminal.set_outline_level(
                    outline_available.then(|| outline_levels.level(outline_scene)),
                )?;
                let mut lighting_changed = false;
                if let Playback::Reel(preview) = playback {
                    terminal.set_skinning_status(
                        preview.skinning_status(),
                        preview.skinning_fallback_active(),
                    )?;
                    let active = preview.lighting_experiments();
                    lighting_changed = active != lighting_experiments;
                    if lighting_changed {
                        lighting_experiments = active;
                        terminal.set_lighting_experiments(active)?;
                    }
                } else {
                    terminal.set_skinning_status("CPU (prebaked)", false)?;
                }
                if let Some(selected) = terminal.poll()? {
                    levels = selected;
                }
                let lens_changed = observer.select_lens(terminal.camera_lens());
                if lens_changed {
                    report(format_args!("autobs lens={}", observer.lens().label()));
                }
                if let Some(selected) = terminal.take_outline_choice() {
                    outline_levels.select(outline_scene, selected);
                }
                if let Some(samples) = terminal.msaa_samples() {
                    requested_samples = samples;
                }
                let hair_changed = terminal.hair() != hair_enabled;
                if hair_changed {
                    hair_enabled = terminal.hair();
                    if let Playback::Reel(preview) = playback {
                        preview.set_hair_enabled(hair_enabled);
                    }
                    report(format_args!("avatar back hair enabled={hair_enabled}"));
                }
                let selected_lighting = terminal.lighting_experiments();
                let lighting_selected = selected_lighting != lighting_experiments;
                if let Playback::Reel(preview) = playback {
                    preview.set_dress(terminal.dress());
                    if lighting_selected {
                        lighting_experiments =
                            preview.set_lighting_experiments(selected_lighting).await;
                        terminal.set_lighting_experiments(lighting_experiments)?;
                        report(format_args!(
                            "avatar face_light={} hair_shadow={} shadow_drift={} window_light={} face_texture={}",
                            lighting_experiments.face_light,
                            lighting_experiments.hair_shadow,
                            lighting_experiments.moved_hair_shadow,
                            lighting_experiments.window_light,
                            lighting_experiments.face_texture,
                        ));
                    }
                }
                if hair_changed || lighting_changed || lighting_selected || lens_changed {
                    stats = Timing::default();
                    receipts.clear();
                    fps = PresentedFps::default();
                    clear_fps = true;
                }
                if std::mem::take(&mut clear_fps) {
                    terminal.set_presented_fps(None, fps.samples)?;
                    terminal.set_frame_budget(None)?;
                }
                if let Some((rate, budget)) = fps.sample(clock::monotonic_nanos()) {
                    terminal.set_presented_fps(Some(rate), fps.samples)?;
                    terminal.set_frame_budget(budget)?;
                }
                Ok::<_, std::io::Error>(())
            }
            .await;
            if let Err(error) = updated {
                report(format_args!("avatar controls terminal closed: {error}"));
                *controls = None;
            }
        }
        if matches!(playback, Playback::Reel(_)) {
            // Let the shared graph observer and its asynchronous file requests run.
            tokio::task::yield_now().await;
        }
        if matches!(playback, Playback::Reel(_)) {
            loop {
                match frame.take_pointer_event() {
                    Ok(Some(event)) => {
                        pointer_sample = Some((event.local_x, event.local_y));
                        if event.buttons_pressed & POINTER_BUTTON_PRIMARY != 0
                            && let Playback::Reel(preview) = &mut *playback
                        {
                            preview.request_expression();
                        }
                    }
                    Ok(None) | Err(Error::Busy) => break,
                    Err(Error::NotFound) => return Ok(()),
                    Err(error) => return Err(ui_error(error)),
                }
            }
            loop {
                match frame.take_physical_keyboard_event() {
                    Ok(Some(event))
                        if event.kind == input::KEYBOARD_OUTPUT_KIND_PHYSICAL
                            && (event.modifiers == 0
                                || (event.key_code == TOP_ROW_5
                                    && event.modifiers & !HID_SHIFT == 0))
                            && event.flags & input::KEYBOARD_OUTPUT_FLAG_PRESS != 0 =>
                    {
                        match event.key_code {
                            TOP_ROW_1 => butterfly_requested = true,
                            TOP_ROW_2 => saiyajin_requested = !saiyajin_requested,
                            TOP_ROW_3 => locomotion_requested = !locomotion_requested,
                            TOP_ROW_4 => light_sword_requested = !light_sword_requested,
                            TOP_ROW_5 => {
                                let prop = if event.modifiers == 0 {
                                    singularity::Prop::Glass
                                } else {
                                    singularity::Prop::PokeBall
                                };
                                singularity_requested =
                                    (singularity_requested != Some(prop)).then_some(prop);
                            }
                            TOP_ROW_6 => plask_requested = !plask_requested,
                            TOP_ROW_7 => {
                                if let Playback::Reel(preview) = &mut *playback {
                                    let enabled = preview.toggle_hair_texture();
                                    stats = Timing::default();
                                    receipts.clear();
                                    fps = PresentedFps::default();
                                    clear_fps = true;
                                    report(format_args!("avatar short hair and hairband textures enabled={enabled}"));
                                }
                            }
                            TAB => {
                                if !matches!(&*playback, Playback::Reel(preview) if preview.light_sword_active() || preview.locomotion_active())
                                {
                                    let current = camera_requested
                                        .unwrap_or_else(|| observer.selected_preset());
                                    camera_requested = Some(current.next());
                                }
                            }
                            SPACE => {
                                if let Playback::Reel(preview) = &mut *playback {
                                    preview.roll_clothes();
                                }
                            }
                            _ => (),
                        }
                    }
                    Ok(Some(_)) => (),
                    Ok(None) | Err(Error::Busy) => break,
                    Err(Error::NotFound) => return Ok(()),
                    Err(error) => return Err(ui_error(error)),
                }
            }
            loop {
                match frame.take_keyboard_event() {
                    Ok(Some(event)) if event.kind == input::KEYBOARD_OUTPUT_KIND_TEXT => {
                        let Some(key) = char::from_u32(event.codepoint) else {
                            continue;
                        };
                        let selected = match key {
                            'M' if msaa4_available => 4,
                            'm' | 'M' if msaa2_available => 2,
                            'm' if msaa4_available => 4,
                            _ => continue,
                        };
                        requested_samples = if requested_samples == selected {
                            1
                        } else {
                            selected
                        };
                        sync_msaa_choice = true;
                    }
                    Ok(Some(_)) => (),
                    Ok(None) => break,
                    Err(Error::NotFound) => return Ok(()),
                    Err(error) => return Err(ui_error(error)),
                }
            }
        }
        loop {
            match frame.take_resize_event() {
                Ok(Some(event)) => pending_resize = Some((event.width, event.height)),
                Ok(None) => break,
                Err(Error::NotFound) => return Ok(()),
                Err(error) => return Err(ui_error(error)),
            }
        }
        if let Some(extent) = pending_resize {
            match frame.resize(extent.0, extent.1) {
                Ok(()) => {
                    pending_resize = None;
                    pointer_sample = None;
                    stats = Timing::default();
                    receipts.clear();
                    fps = PresentedFps::default();
                    clear_fps = true;
                    resize_trace = None;
                    resizing = true;
                }
                Err(Error::Busy) => (),
                Err(Error::NotFound) => return Ok(()),
                Err(error) => return Err(ui_error(error)),
            }
        }
        let wait_start = clock::monotonic_nanos();
        if !resizing && wait_start < next_frame {
            vsys::sleep_ms((next_frame - wait_start).div_ceil(1_000_000));
            continue;
        }
        let extent = (frame.width(), frame.height());
        let samples = if vgpu::indexed_msaa_extent_supported(extent.0, extent.1) {
            requested_samples
        } else {
            1
        };
        if let Playback::Reel(preview) = &mut *playback {
            let now = clock::monotonic_nanos();
            let ride_finished = preview.saiyajin_finished(now);
            if let Some(epoch) = epoch {
                let elapsed = now - epoch;
                let plask_toggle = std::mem::take(&mut plask_requested);
                let light_sword_toggle = std::mem::take(&mut light_sword_requested);
                let other_gesture_requested = butterfly_requested || saiyajin_requested;
                let other_mode_requested =
                    other_gesture_requested || plask_toggle || light_sword_toggle;
                let locomotion_toggle = std::mem::take(&mut locomotion_requested);
                let singularity_toggle = singularity_requested.take();
                let other_scene_requested = other_mode_requested || locomotion_toggle;
                if singularity_toggle.is_some() || other_scene_requested {
                    let current = preview.singularity_prop();
                    let next = if other_scene_requested {
                        None
                    } else {
                        match current {
                            None => singularity_toggle,
                            Some(singularity::Prop::Glass) => Some(singularity::Prop::PokeBall),
                            Some(singularity::Prop::PokeBall) => None,
                        }
                    };
                    if next != current {
                        preview.set_singularity(next, now);
                        if current.is_none() {
                            camera_before_singularity = Some(observer.selected_preset());
                            camera_requested = None;
                            observer.select_preset(CameraPreset::FullPose, now);
                        } else if next.is_none()
                            && let Some(preset) = camera_before_singularity.take()
                        {
                            observer.select_preset(preset, now);
                        }
                    }
                }
                let locomotion_active = preview.locomotion_active();
                if locomotion_active && (locomotion_toggle || other_mode_requested) {
                    preview.stop_locomotion(elapsed);
                    if let Some(preset) = camera_before_locomotion.take() {
                        observer.select_preset(preset, now);
                    }
                }
                if !other_mode_requested
                    && locomotion_toggle
                    && !locomotion_active
                    && preview.start_locomotion(elapsed)
                {
                    camera_before_locomotion = Some(observer.selected_preset());
                    camera_requested = None;
                    observer.select_preset(CameraPreset::FullPose, now);
                }
                let start_light_sword = light_sword_toggle
                    && !preview.light_sword_active()
                    && !other_gesture_requested
                    && !plask_toggle
                    && !preview.butterfly_active()
                    && !preview.saiyajin_active();
                if preview.light_sword_active()
                    && (light_sword_toggle || other_gesture_requested || plask_toggle)
                {
                    preview.stop_light_sword(elapsed);
                    if let Some(preset) = camera_before_light_sword.take() {
                        observer.select_preset(preset, now);
                    }
                }
                let toggle_plask = if other_gesture_requested || start_light_sword {
                    preview.plask_active()
                } else {
                    plask_toggle
                };
                if toggle_plask && let Some(active) = preview.toggle_plask(elapsed) {
                    if active {
                        camera_before_plask = Some(observer.selected_preset());
                        observer.select_preset(CameraPreset::FullPose, now);
                    } else if let Some(preset) = camera_before_plask.take() {
                        observer.select_preset(preset, now);
                    }
                }
                if start_light_sword && preview.start_light_sword(elapsed) {
                    camera_before_light_sword = Some(observer.selected_preset());
                    camera_requested = None;
                    observer.select_preset(CameraPreset::FullPose, now);
                }
                if saiyajin_requested || ride_finished {
                    if preview.saiyajin_active() {
                        preview.stop_saiyajin(now, elapsed, ride_finished);
                        observer.stop_saiyajin(now);
                        saiyajin_blue_cue = None;
                        saiyajin_requested = false;
                    } else if preview.start_saiyajin(now, elapsed) {
                        observer.start_saiyajin(now);
                        saiyajin_blue_cue = Some(now + SAIYAJIN_BACKDROP_CUE_NS);
                        saiyajin_requested = false;
                    }
                }
            }
            preview.advance_saiyajin(now);
            if samples != previous_samples {
                let title = match samples {
                    2 | 4 => format!("{title} · {samples}× MSAA"),
                    _ => title.to_owned(),
                };
                match frame.set_title(&title) {
                    Ok(()) => (),
                    Err(Error::NotFound) => return Ok(()),
                    Err(error) => return Err(ui_error(error)),
                }
            }
        }
        if let Some(cue) = saiyajin_blue_cue
            && wait_start >= cue
        {
            match frame.display_bottom_color() {
                Ok(from) => {
                    display_backdrop = Some((
                        DisplayBackdrop::Saiyajin {
                            from,
                            start_ns: wait_start,
                            end_ns: cue + (SAIYAJIN_ORBIT_NS - SAIYAJIN_BACKDROP_CUE_NS),
                        },
                        from,
                    ));
                    saiyajin_blue_cue = None;
                }
                Err(Error::Busy) => (),
                Err(Error::NotFound) => return Ok(()),
                Err(error) => {
                    report(format_args!(
                        "avatar read display bottom color failed: {error:?}"
                    ));
                    saiyajin_blue_cue = None;
                }
            }
        }
        if let Some((backdrop, applied)) = &mut display_backdrop {
            let (rgb, settled) = backdrop.sample(wait_start);
            let result = if rgb == *applied {
                Ok(())
            } else {
                frame.set_display_bottom_color(rgb)
            };
            match result {
                Ok(()) => {
                    *applied = rgb;
                    if settled {
                        display_backdrop = None;
                    }
                }
                Err(Error::Busy) => (),
                Err(Error::NotFound) => return Ok(()),
                Err(error) => {
                    report(format_args!(
                        "avatar display bottom color failed: {error:?}"
                    ));
                    display_backdrop = None;
                }
            }
        }
        if samples != previous_samples {
            stats = Timing::default();
            receipts.clear();
            fps = PresentedFps::default();
            clear_fps = true;
            report(format_args!(
                "avatar sampling requested={requested_samples} effective={samples} extent={}x{}",
                extent.0, extent.1,
            ));
            previous_samples = samples;
        }
        let deadline = wait_start + WAIT_NS;
        loop {
            match frame.begin_gpu_frame() {
                Ok(()) => break,
                Err(Error::Busy) if clock::monotonic_nanos() < deadline => vsys::sleep_ms(1),
                Err(Error::NotFound) => return Ok(()),
                Err(error) => return Err(ui_error(error)),
            }
        }
        let admitted = clock::monotonic_nanos();
        let epoch = *epoch.get_or_insert(admitted);
        let elapsed = admitted - epoch;
        // Anchor deadlines to elapsed time so millisecond wake-ups cannot accumulate drift.
        let tick = elapsed * u64::from(HZ) / SECOND_NS;
        next_frame = epoch + ((tick + 1) * SECOND_NS).div_ceil(u64::from(HZ));
        let (pose, phase, framing_changed) = match playback {
            Playback::Retained(renderer, _) => {
                let (pose, phase) = renderer.pose(elapsed);
                (pose, phase, false)
            }
            Playback::Reel(preview) => {
                let mut framing =
                    preview.sync_motion(elapsed, std::mem::take(&mut butterfly_requested));
                if camera_before_singularity.is_some() {
                    framing.half_span[0] = framing.half_span[0].max(singularity::FRAME_HALF_WIDTH);
                }
                let framing_changed = observer.set_framing(framing, admitted);
                observer.track_portrait(preview.portrait_target(), admitted);
                if let Some(preset) = camera_requested.take()
                    && observer.select_preset(preset, admitted)
                {
                    report(format_args!("autobs view={}", preset.label()));
                }
                let (pose, phase) = preview.pose(elapsed, admitted);
                (pose, Phase::Reel(phase), framing_changed)
            }
        };
        outline_scene = playback.outline_scene(levels.firefly);
        // Keep the last published camera through the atomic backing swap.
        let held_camera_pose = if resizing && !framing_changed {
            last_camera_pose
        } else {
            None
        };
        let sample_camera = |observer: &Autobs| {
            let pose = held_camera_pose.unwrap_or_else(|| observer.pose(admitted));
            (pose, observer.camera(pose, extent))
        };
        let import = || match import_surface(device, frame.window_id(), admitted + WAIT_NS) {
            Ok(surface) => Ok(Some(surface)),
            Err(UI4_SURFACE_GONE) => Ok(None),
            Err(code) => Err(gpu_error(code)),
        };
        let submit_started;
        let rendered = match playback {
            Playback::Retained(renderer, skin) => {
                let (camera_pose, camera) = sample_camera(observer);
                if let Skin::Lighting(light) = skin {
                    let view_back = camera_view_back(camera);
                    let sky = SkyLight::at_time(view_back, levels, admitted);
                    light.update(device, view_back, &sky, levels.skin_tone).await?;
                }
                let Some(surface) = import()? else {
                    return Ok(());
                };
                submit_started = clock::monotonic_nanos();
                renderer
                    .submit(surface, camera, pose, skin, hair_enabled)
                    .map(|_| {
                        let work = RenderWork {
                            stage_ns: 0,
                            gpu_call_ns: clock::monotonic_nanos() - submit_started,
                            phases: StageWork::default(),
                        };
                        (work, camera_pose, camera)
                    })
            }
            Playback::Reel(preview) => {
                let Some(surface) = import()? else {
                    return Ok(());
                };
                // Hold the most recent local position, including while the
                // pointer is stationary between UI4 reports.
                let pointer = pointer_sample.and_then(|(x, y)| {
                    let x = u32::try_from(x).ok()?;
                    let y = u32::try_from(y).ok()?;
                    (x < extent.0 && y < extent.1).then_some((x, y))
                });
                let hair_pan = observer.tracks_hair(admitted).then(|| {
                    pointer.filter(|_| extent.1 > 1).map_or_else(
                        || observer.hair_pan(),
                        |(_, y)| y as f32 / (extent.1 - 1) as f32,
                    )
                });
                submit_started = clock::monotonic_nanos();
                preview.submit(
                    surface,
                    observer.lens(),
                    |head_from_bind, hair| {
                        observer.track_face(head_from_bind, admitted);
                        if let Some(hair) = hair {
                            let [top, bottom] = hair.span;
                            observer.track_hair(top, bottom, hair.rear, hair_pan, admitted);
                        }
                        let (pose, camera) = sample_camera(observer);
                        (pose, camera, observer.focus_half_width(pose, extent))
                    },
                    hair_pan,
                    pose,
                    elapsed,
                    admitted,
                    samples,
                    levels,
                    outline_levels.level(outline_scene),
                    |stage_ns, phases, vertices| {
                        stage_softcap.observe(extent, phase, stage_ns, phases, vertices);
                    },
                )
            }
        };
        let (work, camera_pose, camera) = match rendered {
            Ok(rendered) => rendered,
            Err(vgpu::ERR_BUSY) => {
                // The consumed import cancels the write lease on a busy submit.
                stats.busy += 1;
                continue;
            }
            Err(vgpu::ERR_UNSUPPORTED) if samples > 1 => {
                requested_samples = 1;
                sync_msaa_choice = true;
                report(format_args!(
                    "avatar MSAA admission declined ({samples}x), resuming at 1x"
                ));
                continue;
            }
            Err(UI4_SURFACE_GONE) => return Ok(()),
            Err(code) => return Err(gpu_error(code)).context("draw the avatar pose"),
        };
        let submitted = clock::monotonic_nanos();
        let firefly = match playback {
            Playback::Reel(preview) => preview.firefly_phase(),
            Playback::Retained(..) => FireflyPhase::Idle,
        };
        let damage = Damage::full(extent.0, extent.1);
        let receipt = loop {
            match frame.publish_tracked(damage) {
                Ok(serial) => break Some(serial),
                Err(Error::Busy) if clock::monotonic_nanos() < submitted + WAIT_NS => {
                    vsys::sleep_ms(1)
                }
                Err(Error::NotFound) => return Ok(()),
                Err(Error::InvalidState) if resizing => break None,
                Err(error) => return Err(ui_error(error)),
            }
        };
        let finished = clock::monotonic_nanos();
        if let Some(serial) = receipt {
            if resizing {
                observer.retarget(extent, camera_pose, finished);
                resize_trace = Some(ResizeTrace {
                    start: finished,
                    duration: observer.duration_ns(),
                    next_sample: 0,
                });
            }
            last_camera_pose = Some(camera_pose);
            if let Playback::Reel(preview) = &mut *playback
                && let Some(first) = preview.on_published(pose, finished, camera, extent)
            {
                observer.butterfly_departure(
                    camera_pose,
                    finished,
                    live_butterfly::GROUP_TAKEOFF_END_NS,
                );
                if first {
                    match frame.display_bottom_color() {
                        Ok(rgb) => {
                            let backdrop = DisplayBackdrop::Butterfly(Backdrop::new(rgb, finished));
                            display_backdrop = Some((backdrop, rgb));
                        }
                        Err(Error::NotFound) => return Ok(()),
                        Err(error) => report(format_args!(
                            "avatar read display bottom color failed: {error:?}"
                        )),
                    }
                }
            }
            stats.add(
                wait_start,
                admitted,
                finished,
                submitted - submit_started,
                work,
            );
            let camera_sample = resize_trace
                .as_mut()
                .and_then(|trace| trace.sample(admitted, extent, camera_pose));
            let budget = work.budget_ns(submitted - submit_started);
            receipts.push_back((
                serial,
                camera_sample,
                phase,
                pose,
                levels,
                firefly,
                samples,
                budget,
            ));
        }
        resizing = false;
        // UI4 retains eight recent display receipts. Leave delayed ones in the queue
        // without stalling the producer when the compositor is busy or obscured.
        let mut remaining = receipts.len();
        while remaining > 0 {
            let receipt = receipts.pop_front().expect("pending presentation receipt");
            let (serial, camera_sample, phase, pose, levels, firefly, samples, budget) = receipt;
            match frame.was_presented(serial) {
                Ok(true) => {
                    stats.displayed += 1;
                    fps.record(budget);
                    if fps.samples != Some(samples) {
                        fps.samples = Some(samples);
                        report(format_args!(
                            "avatar sampling presented samples={samples} present_serial={serial} extent={}x{} hair={hair_enabled}",
                            extent.0, extent.1,
                        ));
                    }
                    if previous_phase != Some(phase) {
                        previous_phase = Some(phase);
                        report(format_args!(
                            "avatar playback phase={} pose={pose} present_serial={serial}",
                            phase.name()
                        ));
                    }
                    if lighting_active && presented_levels != Some((levels, firefly)) {
                        presented_levels = Some((levels, firefly));
                        let key = match levels.key {
                            Key::Neutral => "white".into(),
                            Key::Sunrise => "sunrise".into(),
                            Key::Kelvin(temperature) => format!("{temperature}K"),
                        };
                        report(format_args!(
                            "avatar light levels sky={} sheen={} live={} skin={:?} key={key} firefly={} effect={} present_serial={serial} phase={}",
                            levels.sky,
                            levels.sheen,
                            if levels.live_started_ns.is_some() { "on" } else { "off" },
                            levels.skin_tone,
                            if levels.firefly { "on" } else { "off" },
                            firefly.name(),
                            phase.name(),
                        ));
                    }
                    if let Some(sample) = camera_sample {
                        sample.report(serial);
                    }
                }
                Ok(false) => {
                    receipts.push_back((
                        serial,
                        camera_sample,
                        phase,
                        pose,
                        levels,
                        firefly,
                        samples,
                        budget,
                    ));
                }
                Err(Error::NotFound) => return Ok(()),
                Err(error) => return Err(ui_error(error)),
            }
            remaining -= 1;
        }
        while receipts.len() > 8 {
            receipts.pop_front();
        }
        stats.report_if_ready(finished, extent, samples);
    }
}

#[derive(Default)]
struct PresentedFps {
    started: Option<u64>,
    displayed: u32,
    samples: Option<u8>,
    budget_ns: [u64; 8],
}

impl PresentedFps {
    fn record(&mut self, budget: [u64; 8]) {
        self.displayed += 1;
        for (total, ns) in self.budget_ns.iter_mut().zip(budget) {
            *total += ns;
        }
    }

    fn sample(&mut self, now: u64) -> Option<(f64, Option<FrameBudget>)> {
        let started = *self.started.get_or_insert(now);
        let elapsed = now - started;
        if elapsed < SECOND_NS {
            return None;
        }
        self.started = Some(now);
        let displayed = std::mem::take(&mut self.displayed);
        let total = std::mem::take(&mut self.budget_ns);
        let budget = (displayed != 0).then(|| {
            let ms = total.map(|ns| ns as f64 / (f64::from(displayed) * 1_000_000.0));
            let [
                stage_ms,
                upload_ms,
                gpu_call_ms,
                pose_ms,
                shade_uv_ms,
                accessory_ms,
                hair_ms,
                shadow_ms,
            ] = ms;
            FrameBudget {
                stage_ms,
                upload_ms,
                gpu_call_ms,
                pose_ms,
                shade_uv_ms,
                accessory_ms,
                hair_ms,
                shadow_ms,
            }
        });
        Some((
            f64::from(displayed) * SECOND_NS as f64 / elapsed as f64,
            budget,
        ))
    }
}

#[derive(Clone, Copy, Debug)]
struct FrameBudget {
    stage_ms: f64,
    upload_ms: f64,
    gpu_call_ms: f64,
    pose_ms: f64,
    shade_uv_ms: f64,
    accessory_ms: f64,
    hair_ms: f64,
    shadow_ms: f64,
}

#[derive(Default)]
struct Timing {
    started: Option<u64>,
    last_finish: Option<u64>,
    active_ns: Vec<u64>,
    submit_ns: Vec<u64>,
    stage_ns: Vec<u64>,
    gpu_call_ns: Vec<u64>,
    acquire_ns: Vec<u64>,
    gap_ns: Vec<u64>,
    displayed: u32,
    busy: u32,
}

#[derive(Clone, Copy, Default)]
struct StageWork {
    pose_ns: u64,
    skin_ns: u64,
    accessory_ns: u64,
    hair_ns: u64,
    shadow_ns: u64,
}

#[derive(Default)]
struct StageSoftcap {
    baseline_ns: u64,
    extent: (u32, u32),
    vertices: Option<usize>,
    last_warning: Option<u64>,
    suppressed: u32,
}

impl StageSoftcap {
    fn observe(
        &mut self,
        extent: (u32, u32),
        phase: Phase,
        stage_ns: u64,
        work: StageWork,
        vertices: Option<usize>,
    ) {
        // Per-frame clipping changes the row count slightly. Re-seed for a
        // coarse workload change and let healthy samples track smaller swings.
        let geometry_changed = vertices.is_some_and(|count| {
            self.vertices
                .is_none_or(|previous| previous.abs_diff(count) > previous / 4)
        });
        if self.baseline_ns == 0 || extent != self.extent || geometry_changed {
            self.baseline_ns = FRAME_BUDGET_NS;
            self.extent = extent;
            self.vertices = vertices;
        }
        let threshold_ns = self.baseline_ns.saturating_mul(STAGE_SOFTCAP_FACTOR);
        if stage_ns <= threshold_ns {
            if vertices.is_some() {
                let history_ns = self.baseline_ns.saturating_mul(STAGE_BASELINE_WEIGHT - 1);
                self.baseline_ns = (history_ns.saturating_add(stage_ns) / STAGE_BASELINE_WEIGHT).max(1);
            }
            return;
        }
        let now = clock::monotonic_nanos();
        if self.last_warning.is_some_and(|last| now.saturating_sub(last) < REPORT_NS) {
            self.suppressed = self.suppressed.saturating_add(1);
            return;
        }
        self.last_warning = Some(now);
        let suppressed = std::mem::take(&mut self.suppressed);
        let ms = |ns: u64| ns as f64 / 1_000_000.0;
        let other_ns = stage_ns.saturating_sub(
            work.pose_ns + work.skin_ns + work.hair_ns + work.shadow_ns + work.accessory_ns,
        );
        let (width, height) = extent;
        let _ = logl::log_record(
            logl::level::WARN,
            "emomodel",
            format_args!(
                "avatar stage softcap reached phase={} extent={width}x{height} vertices={vertices:?} stage_ms={:.3} baseline_ms={:.3} threshold_ms={:.3} pose_ms={:.3} shade_uv_ms={:.3} hair_ms={:.3} shadow_map_ms={:.3} accessory_ms={:.3} other_ms={:.3} suppressed={suppressed}",
                phase.name(),
                ms(stage_ns),
                ms(self.baseline_ns),
                ms(threshold_ns),
                ms(work.pose_ns),
                ms(work.skin_ns),
                ms(work.hair_ns),
                ms(work.shadow_ns),
                ms(work.accessory_ns),
                ms(other_ns),
            ),
        );
    }
}

#[derive(Clone, Copy)]
struct RenderWork {
    stage_ns: u64,
    gpu_call_ns: u64,
    phases: StageWork,
}

impl RenderWork {
    fn budget_ns(self, submit_ns: u64) -> [u64; 8] {
        [
            self.stage_ns,
            submit_ns.saturating_sub(self.stage_ns + self.gpu_call_ns),
            self.gpu_call_ns,
            self.phases.pose_ns,
            self.phases.skin_ns,
            self.phases.accessory_ns,
            self.phases.hair_ns,
            self.phases.shadow_ns,
        ]
    }
}

impl Timing {
    fn add(
        &mut self,
        acquire_start: u64,
        admitted: u64,
        finished: u64,
        submitted_ns: u64,
        work: RenderWork,
    ) {
        self.started.get_or_insert(admitted);
        if let Some(previous) = self.last_finish.replace(finished) {
            self.gap_ns.push(finished - previous);
        }
        self.active_ns.push(finished - admitted);
        self.submit_ns.push(submitted_ns);
        self.stage_ns.push(work.stage_ns);
        self.gpu_call_ns.push(work.gpu_call_ns);
        self.acquire_ns.push(admitted - acquire_start);
    }

    fn report_if_ready(&mut self, now: u64, (width, height): (u32, u32), samples: u8) {
        let Some(started) = self.started else { return };
        let elapsed = now - started;
        if elapsed < REPORT_NS {
            return;
        }
        let count = self.active_ns.len();
        let over = self
            .active_ns
            .iter()
            .filter(|&&ns| ns > FRAME_BUDGET_NS)
            .count();
        let seconds = elapsed as f64 / SECOND_NS as f64;
        let (active_avg, active_p95, active_max) = distribution_ms(&mut self.active_ns);
        let (submit_avg, submit_p95, submit_max) = distribution_ms(&mut self.submit_ns);
        let (stage_avg, stage_p95, _) = distribution_ms(&mut self.stage_ns);
        let (gpu_call_avg, gpu_call_p95, _) = distribution_ms(&mut self.gpu_call_ns);
        let (_, acquire_p95, acquire_max) = distribution_ms(&mut self.acquire_ns);
        let (_, gap_p95, gap_max) = distribution_ms(&mut self.gap_ns);
        report(format_args!(
            "avatar timing extent={width}x{height} target_hz={HZ} published={count} presented={} window_s={seconds:.3} publish_hz={:.2} present_hz={:.2} active_ms_avg={active_avg:.3} active_ms_p95={active_p95:.3} active_ms_max={active_max:.3} submit_ms_avg={submit_avg:.3} submit_ms_p95={submit_p95:.3} submit_ms_max={submit_max:.3} stage_ms_avg={stage_avg:.3} stage_ms_p95={stage_p95:.3} gpu_call_ms_avg={gpu_call_avg:.3} gpu_call_ms_p95={gpu_call_p95:.3} back_buffer_ms_p95={acquire_p95:.3} back_buffer_ms_max={acquire_max:.3} frame_gap_ms_p95={gap_p95:.3} frame_gap_ms_max={gap_max:.3} over_budget={over} submit_busy={} samples={samples}",
            self.displayed,
            count as f64 / seconds,
            f64::from(self.displayed) / seconds,
            self.busy,
        ));
        self.started = Some(now);
        self.active_ns.clear();
        self.submit_ns.clear();
        self.stage_ns.clear();
        self.gpu_call_ns.clear();
        self.acquire_ns.clear();
        self.gap_ns.clear();
        self.displayed = 0;
        self.busy = 0;
    }
}

fn distribution_ms(samples: &mut [u64]) -> (f64, f64, f64) {
    if samples.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    samples.sort_unstable();
    let sum: u64 = samples.iter().sum();
    let percentile = (samples.len() * 95).div_ceil(100) - 1;
    (
        sum as f64 / samples.len() as f64 / 1_000_000.0,
        samples[percentile] as f64 / 1_000_000.0,
        samples[samples.len() - 1] as f64 / 1_000_000.0,
    )
}

pub(super) fn report(message: std::fmt::Arguments<'_>) {
    let _ = logl::log_record(logl::level::IMPORTANT, "emomodel", message);
}
