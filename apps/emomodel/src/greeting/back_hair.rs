use glam::{Mat4, Vec2, Vec3};
use procedural_hair::{BackHair, HairStroke, HairVertex, PHYSICS_HZ, ROOT_SRGB};

use crate::hair_body::BodyBack;

use super::{
    skin_study::Lighting,
    sky_light::{encode_rgb, linear_rgb},
};

pub(super) const PALETTE_WIDTH: usize = procedural_hair::PALETTE_WIDTH as usize;
pub(super) const PALETTE_HEIGHT: usize = procedural_hair::PALETTE_HEIGHT as usize;
pub(super) const SATIN_WIDTH: usize = 32;
pub(super) const QUAD_INDICES: [u32; 6] = [0, 1, 2, 2, 1, 3];
const BODY_CLEARANCE: f32 = 0.009;
const SATIN_ROOT_COLUMN: usize = 28;
const SATIN_ROUGHNESS: f32 = 0.60;

pub(super) fn satin_ramp() -> [[u8; 4]; SATIN_WIDTH] {
    let root = linear_rgb(ROOT_SRGB);
    std::array::from_fn(|column| {
        let [r, g, b] = if column == SATIN_ROOT_COLUMN {
            ROOT_SRGB
        } else {
            let projection = column as f32 / SATIN_ROOT_COLUMN as f32;
            let diffuse = root * (0.84 + 0.16 * projection.min(1.0));
            let sheen = 0.05 * (projection - 1.0).max(0.0);
            encode_rgb(diffuse + Vec3::splat(sheen))
        };
        [r, g, b, 255]
    })
}

pub(super) fn satin_column(lighting: &Lighting, posed_normal: Vec3) -> f32 {
    // Unity projection lands at the exact root color. Reserve the last few
    // texels for the highlight above it.
    let projection = lighting.dielectric_projection(posed_normal, SATIN_ROUGHNESS);
    (projection * SATIN_ROOT_COLUMN as f32).clamp(0.0, (SATIN_WIDTH - 1) as f32) + 0.5
}

pub(super) fn step(hair: &mut BackHair, head: Mat4, wind: Vec3, body: &BodyBack) {
    hair.step_with_elapsed(head, wind, 1.0 / f32::from(PHYSICS_HZ), |point| {
        body_contact(body, point)
    });
}

pub(super) fn settle(hair: &mut BackHair, head: Mat4, body: &BodyBack) {
    for _ in 0..2 * PHYSICS_HZ {
        step(hair, head, Vec3::ZERO, body);
    }
}

pub(super) fn step_frame<'a>(
    hair: &mut BackHair,
    head: Mat4,
    wind: Vec3,
    prepare_body: impl FnOnce() -> &'a BodyBack,
) {
    hair.step_frame(head, wind, || {
        let body = prepare_body();
        move |point| body_contact(body, point)
    });
}

fn body_contact(body: &BodyBack, mut point: Vec3) -> Vec3 {
    point.z = point
        .z
        .max(body.depth_at(point.x, point.y) + BODY_CLEARANCE);
    point
}

pub(super) struct Palette(Vec<u8>);

impl Palette {
    pub(super) fn new() -> Self {
        Self(procedural_hair::palette_rgba())
    }

    pub(super) fn write(&self, texture: &mut [u8], width: usize, x: usize, y: usize) {
        for (row, pixels) in self.0.chunks_exact(4 * PALETTE_WIDTH).enumerate() {
            let offset = ((y + row) * width + x) * 4;
            texture[offset..offset + pixels.len()].copy_from_slice(pixels);
        }
    }
}

pub(super) fn palette_uv(uv: Vec2, width: usize, height: usize, x: usize, y: usize) -> [f32; 2] {
    let tile = Vec2::new(PALETTE_WIDTH as f32, PALETTE_HEIGHT as f32);
    let half = Vec2::splat(0.5);
    let texel = (uv * tile).clamp(half, tile - half) + Vec2::new(x as f32, y as f32);
    (texel / Vec2::new(width as f32, height as f32)).to_array()
}

pub(super) fn clip_stroke(
    stroke: &HairStroke,
    view: Mat4,
    viewport: (u32, u32),
) -> [HairVertex; 4] {
    // Expand into pixel-width quads for the textured MSAA pass so tips share
    // the avatar's color and depth attachments.
    let [a, b] = stroke.vertices.map(|mut vertex| {
        vertex.position = view.transform_point3(vertex.position);
        vertex
    });
    let half_viewport = 0.5 * Vec2::new(viewport.0.max(1) as f32, viewport.1.max(1) as f32);
    let direction = ((b.position - a.position).truncate() * half_viewport).normalize_or(Vec2::X);
    let width = f32::from(stroke.width_px);
    let offset = (-0.5 * width * direction.perp() / half_viewport).extend(0.0);
    stroke_quad(a, b, offset)
}

pub(super) fn world_stroke(
    stroke: &HairStroke,
    view_back: Vec3,
    units_per_pixel: f32,
) -> [HairVertex; 4] {
    let [a, b] = stroke.vertices;
    let width = f32::from(stroke.width_px) * units_per_pixel * 0.5;
    let offset = (b.position - a.position)
        .cross(view_back)
        .normalize_or_zero()
        * width;
    stroke_quad(a, b, offset)
}

fn stroke_quad(a: HairVertex, b: HairVertex, offset: Vec3) -> [HairVertex; 4] {
    [
        HairVertex {
            position: a.position - offset,
            ..a
        },
        HairVertex {
            position: a.position + offset,
            ..a
        },
        HairVertex {
            position: b.position - offset,
            ..b
        },
        HairVertex {
            position: b.position + offset,
            ..b
        },
    ]
}
