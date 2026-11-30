use glam::{Mat4, Quat, Vec2, Vec3};
use procedural_hair::{
    ACCENT_HAIR_SRGB, BackHair, HairLine, PHYSICS_HZ, ROOT_LINE_WIDTH_PX, ROOT_SRGB,
};

use crate::hair_body::BodyBack;

use super::{
    SECOND_NS,
    floor_material::HAIR_SRGB,
    saiyajin_wind::WindGusts,
    skin_study::Lighting,
    sky_light::{HAIR_BAND_SRGB, SATIN_ROUGHNESS, encode_rgb, linear_rgb},
};

pub(super) const LINE_COLORS: [[u8; 3]; 2] = [ROOT_SRGB, ACCENT_HAIR_SRGB];
pub(super) const PALETTE_WIDTH: usize = LINE_COLORS.len();
pub(super) const PALETTE_HEIGHT: usize = 1;
pub(super) const SATIN_WIDTH: usize = 32;
// The width clamps can split one segment apiece on each of the three strands.
const PIECES_PER_GUIDE: usize = procedural_hair::MAX_LINE_PIECES_PER_GUIDE + 6;
pub(super) const VERTICES_PER_GUIDE: usize = 4 * PIECES_PER_GUIDE;
pub(super) const INDICES_PER_GUIDE: usize = 6 * PIECES_PER_GUIDE;
// Each strand can add two shoulder pieces and six color transitions.
const LIVE_PIECES_PER_GUIDE: usize = PIECES_PER_GUIDE + 3 * (2 + 6);
pub(super) const LIVE_VERTICES_PER_GUIDE: usize = 4 * LIVE_PIECES_PER_GUIDE;
pub(super) const LIVE_INDICES_PER_GUIDE: usize = 6 * LIVE_PIECES_PER_GUIDE;
const COLOR_RAMP_STEPS: usize = 64;
pub(super) const LIVE_PALETTE_WIDTH: usize = 2 * COLOR_RAMP_STEPS + 1;
pub(super) const LIVE_PALETTE_HEIGHT: usize = LINE_COLORS.len();
const ROOT_FADE: f32 = 0.05;
const BAND_HALF_WIDTH: f32 = 0.10;
const BAND_FADE: f32 = 0.05;
const BAND_PLATEAU: f32 = BAND_HALF_WIDTH - BAND_FADE;
const CLOSE_UP_ROOT_WIDTH_PX: f32 = 8.0;
pub(super) const BODY_CLEARANCE: f32 = 0.009;
const SATIN_ROOT_COLUMN: usize = 28;
const SAIYAJIN_COLORS: [[u8; 3]; 2] = [[221, 169, 34], [255, 227, 71]];
const SAIYAJIN_HIGHLIGHT: [u8; 3] = [255, 245, 146];
const SAIYAJIN_REGULAR_UPDRAFT_PEAK: f32 = 62.5;
const SAIYAJIN_HEADING_NS: u64 = SECOND_NS / 2;

pub(super) struct SaiyajinWind {
    pub(super) started_ns: u64,
    gusts: WindGusts,
    direction: Vec3,
    heading_interval: u64,
}

impl SaiyajinWind {
    pub(super) fn new(started_ns: u64) -> Self {
        Self {
            started_ns,
            gusts: WindGusts::new(trueos::rng::u64()),
            direction: roll_wind_direction(),
            heading_interval: 0,
        }
    }

    pub(super) fn sample(&mut self, now_ns: u64) -> Vec3 {
        let elapsed = now_ns.saturating_sub(self.started_ns);
        let interval = elapsed / SAIYAJIN_HEADING_NS;
        if interval != self.heading_interval {
            self.direction = roll_wind_direction();
            self.heading_interval = interval;
        }
        self.direction * (SAIYAJIN_REGULAR_UPDRAFT_PEAK * self.gusts.sample(elapsed))
    }
}

fn roll_wind_direction() -> Vec3 {
    let roll = f32::from(trueos::rng::u16()) / f32::from(u16::MAX);
    let (sideways, up) = (30.0 * roll - 15.0).to_radians().sin_cos();
    Vec3::new(-sideways, up, 0.0)
}

pub(super) fn saiyajin_colors(power: f32) -> [[u8; 3]; 2] {
    std::array::from_fn(|tone| blend_rgb(LINE_COLORS[tone], SAIYAJIN_COLORS[tone], power))
}

pub(super) fn saiyajin_highlight(power: f32) -> [u8; 3] {
    blend_rgb(HAIR_BAND_SRGB, SAIYAJIN_HIGHLIGHT, power)
}

pub(super) fn saiyajin_short_ramp(power: f32) -> [[u8; 4]; SATIN_WIDTH] {
    let [dark, bright] = SAIYAJIN_COLORS.map(|color| blend_rgb(HAIR_SRGB, color, power));
    std::array::from_fn(|column| {
        let light = column as f32 / (SATIN_WIDTH - 1) as f32;
        let [r, g, b] = blend_rgb(dark, bright, light);
        [r, g, b, 255]
    })
}

fn blend_rgb(from: [u8; 3], to: [u8; 3], mix: f32) -> [u8; 3] {
    let from = Vec3::from_array(from.map(f32::from));
    let to = Vec3::from_array(to.map(f32::from));
    from.lerp(to, mix)
        .to_array()
        .map(|value| value.round() as u8)
}

pub(super) fn satin_ramp() -> [[u8; 4]; SATIN_WIDTH] {
    satin_ramp_for(ROOT_SRGB)
}

pub(super) fn satin_ramp_for(root_srgb: [u8; 3]) -> [[u8; 4]; SATIN_WIDTH] {
    let root = linear_rgb(root_srgb);
    std::array::from_fn(|column| {
        let [r, g, b] = if column == SATIN_ROOT_COLUMN {
            root_srgb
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

pub(super) fn live_palette(
    colors: [[u8; 3]; LIVE_PALETTE_HEIGHT],
    highlights: [[u8; 3]; LIVE_PALETTE_HEIGHT],
) -> [[[u8; 3]; LIVE_PALETTE_WIDTH]; LIVE_PALETTE_HEIGHT] {
    let channels = |rgb: [u8; 3]| Vec3::from_array(rgb.map(f32::from));
    let dark = channels(colors[0]);
    std::array::from_fn(|tone| {
        let base = channels(colors[tone]);
        let highlight = channels(highlights[tone]);
        std::array::from_fn(|column| {
            let color = if column <= COLOR_RAMP_STEPS {
                dark.lerp(base, column as f32 / COLOR_RAMP_STEPS as f32)
            } else {
                base.lerp(
                    highlight,
                    (column - COLOR_RAMP_STEPS) as f32 / COLOR_RAMP_STEPS as f32,
                )
            };
            color.to_array().map(|channel| channel.round() as u8)
        })
    })
}

pub(super) fn live_palette_uv(
    color: [u8; 3],
    shade: f32,
    width: usize,
    height: usize,
    x: usize,
    y: usize,
) -> [f32; 2] {
    let row = y + usize::from(color == ACCENT_HAIR_SRGB);
    [
        (x as f32 + 0.5 + COLOR_RAMP_STEPS as f32 * shade) / width as f32,
        (row as f32 + 0.5) / height as f32,
    ]
}

pub(super) fn inspection_span(strokes: &[HairLine], head: Mat4, pan: f32) -> [Vec3; 2] {
    if strokes.is_empty() {
        // Keep the inspection controls usable with procedural hair turned off.
        let top = head.transform_point3(Vec3::new(0.0, 1.48, 0.10));
        return [top, top - 0.74 * Vec3::Y];
    }
    let points = || {
        strokes.iter().flat_map(|stroke| {
            [stroke.start, stroke.end]
                .into_iter()
                .chain(stroke.midpoint)
        })
    };
    let mut low = Vec3::splat(f32::INFINITY);
    let mut high = Vec3::splat(f32::NEG_INFINITY);
    for point in points() {
        low = low.min(point);
        high = high.max(point);
    }
    let y = high.y + (low.y - high.y) * pan;
    // Center the visible slice even if the free lengths swing sideways.
    let (sum, weight) = points().fold((Vec3::ZERO, 0.0), |(sum, weight), point| {
        let contribution = (1.0 - (point.y - y).abs() / 0.10).max(0.0);
        (sum + contribution * point, weight + contribution)
    });
    let center = if weight > 0.0 {
        sum / weight
    } else {
        low.lerp(high, 0.5)
    };
    [
        Vec3::new(center.x, high.y, center.z),
        Vec3::new(center.x, low.y, center.z),
    ]
}

pub(super) fn clip_strokes(
    strokes: &[HairLine],
    view: Mat4,
    viewport: (u32, u32),
    close_up: f32,
    first_vertex: u32,
    vertex: impl FnMut(Vec3, [u8; 3], f32),
    indices: impl FnMut([u32; 6]),
) -> u32 {
    let half_viewport = 0.5 * Vec2::new(viewport.0.max(1) as f32, viewport.1.max(1) as f32);
    // Scale only the width above the one-pixel tip floor.
    let width_boost = (CLOSE_UP_ROOT_WIDTH_PX - ROOT_LINE_WIDTH_PX) / (ROOT_LINE_WIDTH_PX - 1.0);
    expand_strokes::<true>(
        strokes,
        |point| view.transform_point3(point),
        |delta| {
            (-(delta.truncate() * half_viewport)
                .normalize_or(Vec2::X)
                .perp())
            .extend(0.0)
        },
        (0.5 / half_viewport).extend(0.0),
        width_boost * close_up,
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
    mut vertex: impl FnMut(Vec3, [u8; 3]),
    indices: impl FnMut([u32; 6]),
) {
    expand_strokes::<false>(
        strokes,
        |point| point,
        |delta| delta.cross(view_back).normalize_or_zero(),
        Vec3::splat(units_per_pixel * 0.5),
        0.0,
        first_vertex,
        |position, color, _| vertex(position, color),
        indices,
    );
}

fn expand_strokes<const LIVE: bool>(
    strokes: &[HairLine],
    project: impl Fn(Vec3) -> Vec3,
    side: impl Fn(Vec3) -> Vec3,
    half_pixel: Vec3,
    width_boost: f32,
    mut next_vertex: u32,
    mut vertex: impl FnMut(Vec3, [u8; 3], f32),
    mut indices: impl FnMut([u32; 6]),
) -> u32 {
    let mut pair = |point: Vec3, width: f32, normal: Vec3, stroke: &HairLine, progress: f32| {
        // The native opaque depth pass uses fractional stroke coverage for
        // the five-link fade. Live MSAA resolves the subpixel edges.
        let width = width.clamp(1.0, ROOT_LINE_WIDTH_PX);
        let width = width + (width - 1.0) * width_boost;
        let offset = normal * half_pixel * width * stroke.opacity;
        let shade = if LIVE {
            color_coordinate(progress, stroke.root_fade_start)
        } else {
            0.0
        };
        vertex(point - offset, stroke.color, shade);
        vertex(point + offset, stroke.color, shade);
        let index = next_vertex;
        next_vertex += 2;
        index
    };
    let mut previous: Option<(&HairLine, Vec3, u32)> = None;
    for (index, stroke) in strokes.iter().enumerate() {
        let start = project(stroke.start);
        let end = project(stroke.end);
        let midpoint = stroke.midpoint.map(&project);
        let [start_offset, midpoint_offset, end_offset] = stroke.highlight_offset;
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
            && (!LIVE
                || (line.highlight_offset[2] == start_offset
                    && line.root_fade_start == stroke.root_fade_start))
        {
            last
        } else {
            pair(
                start,
                stroke.start_width_px,
                start_join,
                stroke,
                start_offset,
            )
        };

        let mut from = start;
        let mut from_width = stroke.start_width_px;
        let mut from_offset = start_offset;
        let middle = midpoint.map(|point| {
            (
                point,
                stroke.midpoint_width_px,
                join(start_side, end_side),
                start_side,
                midpoint_offset,
            )
        });
        let last = (end, stroke.end_width_px, end_join, end_side, end_offset);
        for (to, to_width, normal, span_side, to_offset) in middle.into_iter().chain([last]) {
            let mut splits = [0.0; 8];
            let count = chord_splits::<LIVE>(
                [from_width, to_width],
                [from_offset, to_offset],
                stroke.root_fade_start,
                &mut splits,
            );
            let mut previous_split = 0.0;
            for progress in splits[..count].iter().copied() {
                if progress == previous_split {
                    continue;
                }
                let split = pair(
                    from.lerp(to, progress),
                    from_width + (to_width - from_width) * progress,
                    span_side,
                    stroke,
                    from_offset + (to_offset - from_offset) * progress,
                );
                indices(quad_indices(first, split));
                first = split;
                previous_split = progress;
            }
            let second = pair(to, to_width, normal, stroke, to_offset);
            indices(quad_indices(first, second));
            (from, from_width, from_offset, first) = (to, to_width, to_offset, second);
        }
        previous = Some((stroke, end_side, first));
    }
    next_vertex
}

fn color_coordinate(offset: f32, root_start: f32) -> f32 {
    // The dark root completes before the authored band begins, so both
    // profiles fit in one ramp with the assigned tone between them.
    let root = ((offset - root_start) / ROOT_FADE).clamp(0.0, 1.0);
    let band = ((BAND_HALF_WIDTH - offset.abs()) / BAND_FADE).clamp(0.0, 1.0);
    root + band
}

fn chord_splits<const LIVE: bool>(
    [start_width, end_width]: [f32; 2],
    [start_offset, end_offset]: [f32; 2],
    root_start: f32,
    splits: &mut [f32; 8],
) -> usize {
    let mut count = 0;
    for limit in [ROOT_LINE_WIDTH_PX, 1.0] {
        if start_width > limit && limit > end_width {
            splits[count] = (start_width - limit) / (start_width - end_width);
            count += 1;
        }
    }
    if LIVE {
        for limit in [
            root_start,
            root_start + ROOT_FADE,
            -BAND_HALF_WIDTH,
            -BAND_PLATEAU,
            BAND_PLATEAU,
            BAND_HALF_WIDTH,
        ] {
            if start_offset < limit && limit < end_offset {
                splits[count] = (limit - start_offset) / (end_offset - start_offset);
                count += 1;
            }
        }
        splits[..count].sort_unstable_by(f32::total_cmp);
    }
    count
}

fn join(before: Vec3, after: Vec3) -> Vec3 {
    let bisector = (before + after).normalize_or(after);
    bisector / bisector.dot(after).max(0.6)
}

fn quad_indices(start: u32, end: u32) -> [u32; 6] {
    [start, start + 1, end, end, start + 1, end + 1]
}
