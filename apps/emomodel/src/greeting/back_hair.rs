use glam::{Mat4, Quat, Vec2, Vec3};
use procedural_hair::{
    ACCENT_HAIR_SRGB, BackHair, HairLine, PHYSICS_HZ, ROOT_LINE_WIDTH_PX, ROOT_SRGB,
};

use crate::hair_body::BodyBack;

use super::{
    skin_study::Lighting,
    sky_light::{encode_rgb, linear_rgb},
};

pub(super) const LINE_COLORS: [[u8; 3]; 2] = [ROOT_SRGB, ACCENT_HAIR_SRGB];
pub(super) const PALETTE_WIDTH: usize = LINE_COLORS.len();
pub(super) const PALETTE_HEIGHT: usize = 1;
pub(super) const SATIN_WIDTH: usize = 32;
// The width clamps can split one segment apiece on each of the three strands.
const PIECES_PER_GUIDE: usize = procedural_hair::MAX_LINE_PIECES_PER_GUIDE + 6;
pub(super) const VERTICES_PER_GUIDE: usize = 4 * PIECES_PER_GUIDE;
pub(super) const INDICES_PER_GUIDE: usize = 6 * PIECES_PER_GUIDE;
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

pub(super) fn step(hair: &mut BackHair, head: Mat4, body_yaw: Quat, wind: Vec3, body: &BodyBack) {
    hair.step_with_body(head, body_yaw, wind, 1.0 / f32::from(PHYSICS_HZ), |point| {
        body.project(point, BODY_CLEARANCE)
    });
}

pub(super) fn settle(hair: &mut BackHair, head: Mat4, body_yaw: Quat, body: &BodyBack) {
    for _ in 0..2 * PHYSICS_HZ {
        step(hair, head, body_yaw, Vec3::ZERO, body);
    }
}

pub(super) fn step_frame<'a>(
    hair: &mut BackHair,
    head: Mat4,
    body_yaw: Quat,
    wind: Vec3,
    prepare_body: impl FnOnce() -> &'a BodyBack,
) {
    hair.step_frame_with_body(head, body_yaw, wind, || {
        let body = prepare_body();
        move |point| body.project(point, BODY_CLEARANCE)
    });
}

pub(super) fn palette_uv(
    color: [u8; 3],
    width: usize,
    height: usize,
    x: usize,
    y: usize,
) -> [f32; 2] {
    let column = x + usize::from(color == ACCENT_HAIR_SRGB);
    [
        (column as f32 + 0.5) / width as f32,
        (y as f32 + 0.5) / height as f32,
    ]
}

pub(super) fn clip_strokes(
    strokes: &[HairLine],
    view: Mat4,
    viewport: (u32, u32),
    first_vertex: u32,
    vertex: impl FnMut(Vec3, [u8; 3]),
    indices: impl FnMut([u32; 6]),
) -> u32 {
    let half_viewport = 0.5 * Vec2::new(viewport.0.max(1) as f32, viewport.1.max(1) as f32);
    expand_strokes(
        strokes,
        |point| view.transform_point3(point),
        |delta| {
            (-(delta.truncate() * half_viewport)
                .normalize_or(Vec2::X)
                .perp())
            .extend(0.0)
        },
        (0.5 / half_viewport).extend(0.0),
        first_vertex,
        vertex,
        indices,
    )
}

pub(super) fn world_strokes(
    strokes: &[HairLine],
    view_back: Vec3,
    units_per_pixel: f32,
    first_vertex: u32,
    vertex: impl FnMut(Vec3, [u8; 3]),
    indices: impl FnMut([u32; 6]),
) {
    expand_strokes(
        strokes,
        |point| point,
        |delta| delta.cross(view_back).normalize_or_zero(),
        Vec3::splat(units_per_pixel * 0.5),
        first_vertex,
        vertex,
        indices,
    );
}

fn expand_strokes(
    strokes: &[HairLine],
    project: impl Fn(Vec3) -> Vec3,
    side: impl Fn(Vec3) -> Vec3,
    half_pixel: Vec3,
    mut next_vertex: u32,
    mut vertex: impl FnMut(Vec3, [u8; 3]),
    mut indices: impl FnMut([u32; 6]),
) -> u32 {
    let mut pair = |point: Vec3, width: f32, normal: Vec3, stroke: &HairLine| {
        // The native opaque depth pass uses fractional stroke coverage for
        // the five-link fade. Live MSAA resolves the subpixel edges.
        let offset = normal * half_pixel * width.clamp(1.0, ROOT_LINE_WIDTH_PX) * stroke.opacity;
        vertex(point - offset, stroke.color);
        vertex(point + offset, stroke.color);
        let index = next_vertex;
        next_vertex += 2;
        index
    };
    let mut previous: Option<(&HairLine, Vec3, u32)> = None;
    for (index, stroke) in strokes.iter().enumerate() {
        let start = project(stroke.start);
        let end = project(stroke.end);
        let midpoint = stroke.midpoint.map(&project);
        let start_side = side(midpoint.unwrap_or(end) - start);
        let end_side = midpoint.map_or(start_side, |point| side(end - point));
        let joined = previous.filter(|(line, _, _)| line.end == stroke.start);
        let start_join = joined.map_or(start_side, |(_, before, _)| join(before, start_side));
        let end_join = strokes
            .get(index + 1)
            .filter(|next| next.start == stroke.end)
            .map_or(end_side, |next| {
                join(
                    end_side,
                    side(project(next.midpoint.unwrap_or(next.end)) - end),
                )
            });
        let mut first = if let Some((line, _, last)) = joined
            && line.color == stroke.color
            && line.opacity == stroke.opacity
            && line.end_width_px == stroke.start_width_px
        {
            last
        } else {
            pair(start, stroke.start_width_px, start_join, stroke)
        };

        let mut from = start;
        let mut from_width = stroke.start_width_px;
        let middle = midpoint.map(|point| {
            (
                point,
                stroke.midpoint_width_px,
                join(start_side, end_side),
                start_side,
            )
        });
        let last = (end, stroke.end_width_px, end_join, end_side);
        for (to, to_width, normal, span_side) in middle.into_iter().chain([last]) {
            for limit in [ROOT_LINE_WIDTH_PX, 1.0] {
                if from_width > limit && limit > to_width {
                    let progress = (from_width - limit) / (from_width - to_width);
                    let split = pair(from.lerp(to, progress), limit, span_side, stroke);
                    indices(quad_indices(first, split));
                    first = split;
                }
            }
            let second = pair(to, to_width, normal, stroke);
            indices(quad_indices(first, second));
            (from, from_width, first) = (to, to_width, second);
        }
        previous = Some((stroke, end_side, first));
    }
    next_vertex
}

fn join(before: Vec3, after: Vec3) -> Vec3 {
    let bisector = (before + after).normalize_or(after);
    bisector / bisector.dot(after).max(0.6)
}

fn quad_indices(start: u32, end: u32) -> [u32; 6] {
    [start, start + 1, end, end, start + 1, end + 1]
}
