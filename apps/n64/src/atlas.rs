//! One resident RGBA8 atlas for the kernel's textured colored-vertex package,
//! and the packing of textured triangles against it.
//!
//! The package samples the atlas with nearest-clamp filtering, takes no vertex
//! color and discards nothing, so this module has to do the rest on the CPU:
//!
//! * wrap and mirror addressing are expanded by cutting each triangle along the
//!   integer texture-coordinate grid, so every piece samples inside one copy;
//! * a triangle without a texture samples a flat-color texel, picked from a
//!   static 5-bit-per-channel color table in the bottom rows of the atlas;
//! * triangles whose texture has any non-opaque texel are dropped, because the
//!   display would treat the alpha as window transparency.

use std::collections::HashMap;
use std::io;
use std::ops::Range;

use n64_headless_core::f3d::Frame;
use n64_headless_core::f3d_geometry::{NO_TEXTURE, Triangle, Vertex};
use n64_headless_core::f3d_texture::Texture;

use crate::compositor::{COLORED_CAMERA_BYTES, COLORED_INDEX_STRIDE, COLORED_VERTEX_STRIDE};

pub const ATLAS_SIZE: u32 = 1024;
const COLOR_ROWS: u32 = 32;
const TEXTURE_ROWS: u32 = ATLAS_SIZE - COLOR_ROWS;
const ROW_BYTES: usize = ATLAS_SIZE as usize * 4;
const MAX_CELLS_PER_AXIS: i64 = 16;
/// Emitted triangles per frame; the kernel's triangle stream is sized for this.
pub const MAX_EMITTED_TRIANGLES: usize = 32_768;
const MAX_TINTS_PER_TEXTURE: usize = 16;
const MAX_DIRTY_RANGES: usize = 64;
/// Most cells per side a triangle is cut into for perspective correction.
const MAX_SPLIT: usize = 8;
const TINT_SALT: u64 = 0x9e37_79b9_7f4a_7c15;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub opaque: bool,
    /// Mean color of the texels with alpha of at least one half, 0..1.
    pub average: [f32; 3],
}

struct Shelf {
    y: u32,
    height: u32,
    used: u32,
}

pub struct Atlas {
    pub pixels: Vec<u8>,
    shelves: Vec<Shelf>,
    placed: HashMap<u64, Placed>,
    /// Tinted variants per source texture hash, by quantized tint.
    tints: HashMap<u64, Vec<([u8; 3], Placed)>>,
    color_written: Vec<bool>,
    /// Disjoint, sorted byte ranges changed since the last upload.
    dirty: Vec<Range<usize>>,
    /// The whole atlas must be written before the next draw.
    pub needs_full_upload: bool,
    pub resets: u32,
}

impl Default for Atlas {
    fn default() -> Self {
        let mut atlas = Self {
            pixels: vec![0; ROW_BYTES * ATLAS_SIZE as usize],
            shelves: Vec::new(),
            placed: HashMap::new(),
            tints: HashMap::new(),
            color_written: vec![false; 1 << 15],
            dirty: Vec::new(),
            needs_full_upload: true,
            resets: 0,
        };
        atlas.clear();
        atlas
    }
}

impl Atlas {
    fn clear(&mut self) {
        self.shelves.clear();
        self.placed.clear();
        self.tints.clear();
        self.color_written
            .iter_mut()
            .for_each(|written| *written = false);
        self.dirty.clear();
        self.needs_full_upload = true;
    }

    fn mark_dirty(&mut self, rows: Range<u32>) {
        let mut range = rows.start as usize * ROW_BYTES..rows.end as usize * ROW_BYTES;
        // Absorb every range this one overlaps or touches, so the list stays
        // disjoint; flat colors (bottom rows) and new textures (top rows) must
        // not merge into one write that spans the atlas.
        self.dirty.retain(|prior| {
            let apart = prior.end < range.start || range.end < prior.start;
            if !apart {
                range = prior.start.min(range.start)..prior.end.max(range.end);
            }
            apart
        });
        let at = self
            .dirty
            .partition_point(|prior| prior.start < range.start);
        self.dirty.insert(at, range);
        if self.dirty.len() > MAX_DIRTY_RANGES {
            let all = self.dirty[0].start..self.dirty[self.dirty.len() - 1].end;
            self.dirty = vec![all];
        }
    }

    /// Byte ranges to write before the next draw, or the whole atlas.
    pub fn take_upload(&mut self) -> Vec<Range<usize>> {
        if self.needs_full_upload {
            self.needs_full_upload = false;
            self.dirty.clear();
            return vec![0..self.pixels.len()];
        }
        std::mem::take(&mut self.dirty)
    }

    fn place_one(&mut self, texture: &Texture) -> Option<Placed> {
        if let Some(known) = self.placed.get(&texture.hash) {
            return Some(*known);
        }
        let (width, height) = (texture.width, texture.height);
        if width == 0 || height == 0 || width > ATLAS_SIZE || height > TEXTURE_ROWS {
            return None;
        }
        let shelf = self.shelves.iter_mut().find(|shelf| {
            shelf.height >= height && shelf.height <= height * 2 && ATLAS_SIZE - shelf.used >= width
        });
        let (x, y) = match shelf {
            Some(shelf) => {
                let at = (shelf.used, shelf.y);
                shelf.used += width;
                at
            }
            None => {
                let y = self.shelves.last().map_or(0, |last| last.y + last.height);
                if y + height > TEXTURE_ROWS {
                    return None;
                }
                self.shelves.push(Shelf {
                    y,
                    height,
                    used: width,
                });
                (0, y)
            }
        };
        for row in 0..height {
            let from = (row * width * 4) as usize;
            let to = ((y + row) as usize * ATLAS_SIZE as usize + x as usize) * 4;
            self.pixels[to..to + width as usize * 4]
                .copy_from_slice(&texture.rgba[from..from + width as usize * 4]);
        }
        self.mark_dirty(y..y + height);
        let placed = Placed {
            x,
            y,
            width,
            height,
            opaque: texture.rgba.chunks_exact(4).all(|texel| texel[3] == 255),
            average: mean_color(&texture.rgba),
        };
        self.placed.insert(texture.hash, placed);
        Some(placed)
    }

    /// Places every texture of a frame. When they do not fit, the atlas is
    /// emptied and the frame's textures are placed again, so a returned
    /// placement is always valid for this frame.
    pub fn place_all(&mut self, textures: &[Texture]) -> Vec<Option<Placed>> {
        for attempt in 0..2 {
            let placements: Vec<_> = textures
                .iter()
                .map(|texture| self.place_one(texture))
                .collect();
            let overflow = textures.iter().zip(&placements).any(|(texture, placed)| {
                placed.is_none() && texture.width <= ATLAS_SIZE && texture.height <= TEXTURE_ROWS
            });
            if !overflow || attempt == 1 {
                return placements;
            }
            self.clear();
            self.resets += 1;
        }
        unreachable!()
    }

    /// The placement of `source` multiplied by `tint`, for surfaces the game
    /// shades per vertex (the package cannot modulate). Tints are quantized to
    /// 4 bits per channel; each texture gets a few variants, and once they are
    /// used up (or the atlas is getting full) the nearest existing one is used.
    fn tinted(&mut self, source: &Texture, base: Placed, tint: [f32; 3]) -> Placed {
        let quantized = tint.map(|value| (value.clamp(0.0, 1.0) * 15.0).round() as u8);
        if quantized.iter().all(|&value| value >= 14) {
            return base;
        }
        let known = self.tints.get(&source.hash).map_or(&[][..], Vec::as_slice);
        if let Some((_, placed)) = known.iter().find(|(tint, _)| *tint == quantized) {
            return *placed;
        }
        let shelf_bottom = self.shelves.last().map_or(0, |last| last.y + last.height);
        if known.len() < MAX_TINTS_PER_TEXTURE && shelf_bottom <= TEXTURE_ROWS * 3 / 4 {
            let factor = quantized.map(|value| f32::from(value) / 15.0);
            let mut rgba = source.rgba.clone();
            for texel in rgba.chunks_exact_mut(4) {
                for (channel, factor) in texel.iter_mut().zip(factor) {
                    *channel = (f32::from(*channel) * factor).round() as u8;
                }
            }
            let key = quantized
                .iter()
                .fold(source.hash ^ TINT_SALT, |key, &value| {
                    (key ^ u64::from(value) + 1).wrapping_mul(0x100_0000_01b3)
                });
            let variant = Texture {
                rgba,
                hash: key,
                width: source.width,
                height: source.height,
                cms: source.cms,
                cmt: source.cmt,
            };
            if let Some(placed) = self.place_one(&variant) {
                self.tints
                    .entry(source.hash)
                    .or_default()
                    .push((quantized, placed));
                return placed;
            }
        }
        let distance = |tint: &[u8; 3]| {
            tint.iter()
                .zip(&quantized)
                .map(|(a, b)| (i32::from(*a) - i32::from(*b)).pow(2))
                .sum::<i32>()
        };
        self.tints
            .get(&source.hash)
            .into_iter()
            .flatten()
            .map(|(tint, placed)| (distance(tint), *placed))
            .chain([(distance(&[15; 3]), base)])
            .min_by_key(|(distance, _)| *distance)
            .map_or(base, |(_, placed)| placed)
    }

    /// Atlas coordinates (in texels) of the flat-color texel for `rgb`.
    fn color_texel(&mut self, rgb: [u8; 3]) -> [f32; 2] {
        let quantized = rgb.map(|value| u32::from(value >> 3));
        let slot = (quantized[0] << 10) | (quantized[1] << 5) | quantized[2];
        let (x, y) = (slot % ATLAS_SIZE, TEXTURE_ROWS + slot / ATLAS_SIZE);
        if !self.color_written[slot as usize] {
            self.color_written[slot as usize] = true;
            let expand = |value: u32| ((value << 3) | (value >> 2)) as u8;
            let at = (y as usize * ATLAS_SIZE as usize + x as usize) * 4;
            self.pixels[at..at + 4].copy_from_slice(&[
                expand(quantized[0]),
                expand(quantized[1]),
                expand(quantized[2]),
                255,
            ]);
            self.mark_dirty(y..y + 1);
        }
        [x as f32 + 0.5, y as f32 + 0.5]
    }
}

fn mean_color(rgba: &[u8]) -> [f32; 3] {
    let (mut sum, mut count) = ([0.0f32; 3], 0.0f32);
    for texel in rgba.chunks_exact(4).filter(|texel| texel[3] >= 128) {
        for (total, channel) in sum.iter_mut().zip(texel) {
            *total += f32::from(*channel) / 255.0;
        }
        count += 1.0;
    }
    sum.map(|total| total / count.max(1.0))
}

#[derive(Clone, Copy)]
struct Corner {
    position: [f32; 3],
    uv: [f32; 2],
}

impl Corner {
    fn lerp(self, other: Self, t: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Self {
            position: std::array::from_fn(|i| mix(self.position[i], other.position[i])),
            uv: std::array::from_fn(|i| mix(self.uv[i], other.uv[i])),
        }
    }
}

/// A convex polygon of at most `Poly::CAPACITY` corners, kept on the stack:
/// clipping runs for every texel run of every cutout, and a heap allocation per
/// clip dominated the packing time on the rig.
#[derive(Clone, Copy)]
struct Poly {
    len: usize,
    corners: [Corner; Poly::CAPACITY],
}

impl Poly {
    const CAPACITY: usize = 14;

    fn from_slice(corners: &[Corner]) -> Self {
        let mut poly = Self::empty();
        for &corner in corners {
            poly.push(corner);
        }
        poly
    }

    fn empty() -> Self {
        Self {
            len: 0,
            corners: [Corner {
                position: [0.0; 3],
                uv: [0.0; 2],
            }; Poly::CAPACITY],
        }
    }

    fn push(&mut self, corner: Corner) {
        if self.len < Self::CAPACITY {
            self.corners[self.len] = corner;
            self.len += 1;
        }
    }
}

impl std::ops::Deref for Poly {
    type Target = [Corner];

    fn deref(&self) -> &[Corner] {
        &self.corners[..self.len]
    }
}

fn clip(polygon: &[Corner], distance: impl Fn(&Corner) -> f32) -> Poly {
    let mut out = Poly::empty();
    for (index, &current) in polygon.iter().enumerate() {
        let next = polygon[(index + 1) % polygon.len()];
        let (d0, d1) = (distance(&current), distance(&next));
        if d0 >= 0.0 {
            out.push(current);
        }
        if (d0 >= 0.0) != (d1 >= 0.0) {
            out.push(current.lerp(next, d0 / (d0 - d1)));
        }
    }
    out
}

/// Cells along one axis a polygon spans, or `None` for clamp addressing and for
/// spans too long to expand.
fn axis_cells(values: impl Iterator<Item = f32> + Clone, mode: u32) -> Option<Range<i64>> {
    if mode & 2 != 0 {
        return None;
    }
    let low = values.clone().fold(f32::MAX, f32::min);
    let high = values.fold(f32::MIN, f32::max);
    if !low.is_finite() || !high.is_finite() {
        return None;
    }
    let first = low.floor() as i64;
    let last = ((high - 1.0e-4).floor() as i64).max(first);
    (last - first < MAX_CELLS_PER_AXIS).then_some(first..last + 1)
}

/// Splits a textured triangle into pieces whose coordinates lie in one copy of
/// the texture: `(piece corners, local u, v in 0..=1)`.
fn cut_into_cells(triangle: &Triangle, cms: u32, cmt: u32) -> Vec<Vec<([f32; 3], [f32; 2])>> {
    let corners: Vec<Corner> = triangle
        .iter()
        .map(|vertex| Corner {
            position: vertex.position,
            uv: vertex.uv,
        })
        .collect();
    let us = || corners.iter().map(|corner| corner.uv[0]);
    let vs = || corners.iter().map(|corner| corner.uv[1]);
    let cells_u = axis_cells(us(), cms);
    let cells_v = axis_cells(vs(), cmt);
    let mut pieces = Vec::new();
    let mut emit = |polygon: Poly, iu: Option<i64>, iv: Option<i64>| {
        if polygon.len() < 3 {
            return;
        }
        let local = |value: f32, cell: Option<i64>, mode: u32| match cell {
            None => value.clamp(0.0, 1.0),
            Some(cell) => {
                let inside = (value - cell as f32).clamp(0.0, 1.0);
                if mode & 1 != 0 && cell.rem_euclid(2) == 1 {
                    1.0 - inside
                } else {
                    inside
                }
            }
        };
        pieces.push(
            polygon
                .iter()
                .map(|corner| {
                    (
                        corner.position,
                        [local(corner.uv[0], iu, cms), local(corner.uv[1], iv, cmt)],
                    )
                })
                .collect(),
        );
    };
    let u_range = cells_u
        .clone()
        .map_or(vec![None], |r| r.map(Some).collect());
    let v_range = cells_v
        .clone()
        .map_or(vec![None], |r| r.map(Some).collect());
    for &iu in &u_range {
        for &iv in &v_range {
            let mut polygon = Poly::from_slice(&corners);
            if let Some(cell) = iu {
                polygon = clip(&polygon, |c| c.uv[0] - cell as f32);
                polygon = clip(&polygon, |c| (cell + 1) as f32 - c.uv[0]);
            }
            if let Some(cell) = iv {
                polygon = clip(&polygon, |c| c.uv[1] - cell as f32);
                polygon = clip(&polygon, |c| (cell + 1) as f32 - c.uv[1]);
            }
            emit(polygon, iu, iv);
        }
    }
    pieces
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackStats {
    pub triangles: u32,
    pub flat: u32,
    pub textured: u32,
    /// Cutout triangles drawn as texel runs.
    pub cutouts: u32,
    /// Cutout triangles left out because the frame's triangle budget ran out.
    pub cutouts_dropped: u32,
    pub truncated: bool,
}

struct Layout {
    scale: f32,
    offset: [f32; 2],
    output: [f32; 2],
    /// 0.25..=1: how much geometry detail cutouts and perspective cuts may spend.
    detail: f32,
}

fn push_vertex(
    layout: &Layout,
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
    count: &mut u32,
    position: [f32; 3],
    texel: [f32; 2],
) {
    let size = ATLAS_SIZE as f32;
    for value in [
        (layout.offset[0] + position[0] * layout.scale) / layout.output[0] * 2.0 - 1.0,
        1.0 - (layout.offset[1] + position[1] * layout.scale) / layout.output[1] * 2.0,
        position[2],
        0.0,
        texel[0] / size,
        texel[1] / size,
        0.0,
        0.0,
    ] {
        vertices.extend_from_slice(&value.to_le_bytes());
    }
    indices.extend_from_slice(&count.to_le_bytes());
    *count += 1;
}

/// Texels with alpha of at least one half draw; the rest are left out.
const CUTOUT_ALPHA: u8 = 128;
/// Smallest block of a cutout, in source (320x240) pixels, so that a large
/// texture on a small screen area does not turn into one rectangle per texel.
const MIN_BLOCK_PIXELS: f32 = 1.0;
const MAX_BLOCK_TEXELS: usize = 8;

/// Mean color of the opaque texels of a block, or `None` when under an eighth
/// of them are opaque enough to draw. Thin strokes must survive coarse blocks.
fn block_color(texture: &Texture, column: usize, row: usize, block: usize) -> Option<[u8; 3]> {
    let (width, height) = (texture.width as usize, texture.height as usize);
    let (mut sum, mut opaque, mut total) = ([0u32; 3], 0u32, 0u32);
    for y in row * block..((row + 1) * block).min(height) {
        for x in column * block..((column + 1) * block).min(width) {
            let texel = &texture.rgba[(y * width + x) * 4..(y * width + x) * 4 + 4];
            total += 1;
            if texel[3] >= CUTOUT_ALPHA {
                opaque += 1;
                for (channel, value) in sum.iter_mut().zip(texel) {
                    *channel += u32::from(*value);
                }
            }
        }
    }
    (opaque * 8 >= total && opaque > 0).then(|| sum.map(|channel| (channel / opaque) as u8))
}

/// Draws the opaque parts of one copy of a cutout texture as flat runs: per row
/// of blocks, neighbors of nearly the same color become one rectangle, clipped
/// out of the piece's polygon. `color` maps a texel color to the final color.
#[allow(clippy::too_many_arguments)]
fn emit_runs(
    piece: &[([f32; 3], [f32; 2])],
    texture: &Texture,
    color: &dyn Fn([f32; 3]) -> [f32; 3],
    atlas: &mut Atlas,
    layout: &Layout,
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
    count: &mut u32,
    stats: &mut PackStats,
) {
    let corners: Vec<Corner> = piece
        .iter()
        .map(|&(position, uv)| Corner { position, uv })
        .collect();
    let (width, height) = (texture.width as usize, texture.height as usize);
    let span = |select: &dyn Fn(&Corner) -> f32| {
        let low = corners.iter().map(select).fold(f32::MAX, f32::min);
        let high = corners.iter().map(select).fold(f32::MIN, f32::max);
        (low, high)
    };
    let (u_low, u_high) = span(&|c| c.uv[0]);
    let (v_low, v_high) = span(&|c| c.uv[1]);
    let (x_low, x_high) = span(&|c| c.position[0]);
    let (y_low, y_high) = span(&|c| c.position[1]);
    // Pixels per texel along each axis, then the block that makes them whole.
    let density = |pixels: f32, texels: f32| {
        if texels > 0.0 {
            pixels / texels
        } else {
            f32::MAX
        }
    };
    // The ratio of areas is indifferent to a texture drawn rotated or flipped.
    let area = |point: &dyn Fn(&Corner) -> [f32; 2]| {
        let points: Vec<[f32; 2]> = corners.iter().map(point).collect();
        let twice: f32 = (0..points.len())
            .map(|i| {
                let (a, b) = (points[i], points[(i + 1) % points.len()]);
                a[0] * b[1] - b[0] * a[1]
            })
            .sum();
        twice.abs() / 2.0
    };
    let pixels = area(&|c| [c.position[0], c.position[1]]);
    let texels = area(&|c| [c.uv[0] * width as f32, c.uv[1] * height as f32]);
    let per_texel = if pixels > 0.0 && texels > 0.0 {
        (pixels / texels).sqrt()
    } else {
        density(x_high - x_low, (u_high - u_low) * width as f32)
            .min(density(y_high - y_low, (v_high - v_low) * height as f32))
    }
    .max(1.0e-3);
    let block = ((MIN_BLOCK_PIXELS / layout.detail / per_texel - 0.1).ceil() as usize)
        .clamp(1, MAX_BLOCK_TEXELS);
    let (columns, block_rows) = (width.div_ceil(block), height.div_ceil(block));
    let step_u = block as f32 / width as f32;
    let step_v = block as f32 / height as f32;
    let first_row = ((v_low / step_v).floor().max(0.0) as usize).min(block_rows);
    let last_row = ((v_high / step_v).ceil().max(0.0) as usize).min(block_rows);
    for row in first_row..last_row {
        let (top, bottom) = (row as f32 * step_v, (row + 1) as f32 * step_v);
        let band = clip(&clip(&corners, |c| c.uv[1] - top), |c| bottom - c.uv[1]);
        if band.len() < 3 {
            continue;
        }
        let band_low = band.iter().map(|c| c.uv[0]).fold(f32::MAX, f32::min);
        let band_high = band.iter().map(|c| c.uv[0]).fold(f32::MIN, f32::max);
        let first = ((band_low / step_u).floor().max(0.0) as usize).min(columns);
        let last = ((band_high / step_u).ceil().max(0.0) as usize).min(columns);
        let key = |rgb: [u8; 3]| rgb.map(|value| value >> 4);
        let mut column = first;
        while column < last {
            let Some(rgb) = block_color(texture, column, row, block) else {
                column += 1;
                continue;
            };
            let mut end = column + 1;
            while end < last
                && block_color(texture, end, row, block).is_some_and(|next| key(next) == key(rgb))
            {
                end += 1;
            }
            let (left, right) = (column as f32 * step_u, end as f32 * step_u);
            let polygon = clip(&clip(&band, |c| c.uv[0] - left), |c| right - c.uv[0]);
            column = end;
            if polygon.len() < 3 {
                continue;
            }
            let rgb = color(rgb.map(|value| f32::from(value) / 255.0));
            let slot =
                atlas.color_texel(rgb.map(|value| (value * 255.0).round().clamp(0.0, 255.0) as u8));
            for pair in polygon[1..].windows(2) {
                if stats.triangles as usize >= MAX_EMITTED_TRIANGLES {
                    stats.truncated = true;
                    return;
                }
                for corner in [polygon[0], pair[0], pair[1]] {
                    push_vertex(layout, vertices, indices, count, corner.position, slot);
                }
                stats.triangles += 1;
            }
        }
    }
}

/// The package interpolates texture coordinates linearly across the screen, so
/// a triangle that recedes in depth swims as the view moves. Such triangles are
/// cut into a grid whose corners carry the perspective-correct coordinates; each
/// cell is nearly flat in depth, so linear interpolation inside it is close.
fn split_for_perspective(triangle: &Triangle, limit: usize) -> Vec<Triangle> {
    // Largest depth ratio inside a cell that is still drawn without a cut.
    const CELL_RATIO: f32 = 1.12;
    const CELL_PIXELS: f32 = 6.0;
    let inv = triangle.map(|vertex| vertex.inv_w);
    let (low, high) = (
        inv.iter().cloned().fold(f32::MAX, f32::min),
        inv.iter().cloned().fold(f32::MIN, f32::max),
    );
    if limit <= 1 || !(low > 0.0) || !high.is_finite() || high / low <= CELL_RATIO {
        return vec![*triangle];
    }
    let edge = |a: usize, b: usize| {
        let (p, q) = (triangle[a].position, triangle[b].position);
        ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)).sqrt()
    };
    let longest = edge(0, 1).max(edge(1, 2)).max(edge(2, 0));
    let by_depth = ((high / low).ln() / CELL_RATIO.ln()).ceil() as usize;
    let by_size = (longest / CELL_PIXELS).ceil() as usize;
    let n = by_depth.min(by_size).min(limit);
    if n <= 1 {
        return vec![*triangle];
    }
    let point = |i: usize, j: usize| {
        let (b1, b2) = (i as f32 / n as f32, j as f32 / n as f32);
        let weights = [1.0 - b1 - b2, b1, b2];
        let inv_w: f32 = weights.iter().zip(&inv).map(|(w, i)| w * i).sum();
        let mix = |value: &dyn Fn(&Vertex) -> f32| -> f32 {
            weights
                .iter()
                .zip(triangle)
                .map(|(w, v)| w * value(v))
                .sum()
        };
        let uv = [0, 1].map(|axis| mix(&|v| v.uv[axis] * v.inv_w) / inv_w);
        Vertex {
            uv,
            position: [0, 1, 2].map(|axis| mix(&|v| v.position[axis])),
            rgba: triangle[0].rgba,
            inv_w,
        }
    };
    let mut parts = Vec::with_capacity(n * n);
    for i in 0..n {
        for j in 0..n - i {
            parts.push([point(i, j), point(i + 1, j), point(i, j + 1)]);
            if i + j + 1 < n {
                parts.push([point(i + 1, j), point(i + 1, j + 1), point(i, j + 1)]);
            }
        }
    }
    parts
}

/// Depth nearer than the surface a decal lies on; far larger than the
/// rounding between two triangles of one plane, far smaller than a layer step.
const DECAL_DEPTH_BIAS: f32 = 3.0e-4;
/// How much nearer texel runs are drawn than the shade fill beneath them.
const RUN_DEPTH_BIAS: f32 = 5.0e-5;

/// `Some` when the render mode blends the pixel with what is already drawn by
/// its own alpha (force blend, memory color, one minus alpha).
fn blend_alpha(mode: u32) -> Option<()> {
    (mode & 0x4000 != 0 && (mode >> 22) & 3 == 1 && (mode >> 18) & 3 == 0).then_some(())
}

/// A flat triangle as horizontal one-pixel stripes covering `alpha` of its
/// area, in a 4-row pattern. Returns the triangles written.
fn emit_stripes(
    triangle: &Triangle,
    alpha: f32,
    texel: [f32; 2],
    layout: &Layout,
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
    count: &mut u32,
) -> u32 {
    const PATTERNS: [[bool; 4]; 4] = [
        [true, false, false, false],
        [true, false, true, false],
        [true, true, true, false],
        [true; 4],
    ];
    if alpha < 0.1 {
        return 0;
    }
    let pattern = PATTERNS[((alpha * 4.0).round() as usize).clamp(1, 4) - 1];
    let corners: Vec<Corner> = triangle
        .iter()
        .map(|vertex| Corner {
            position: vertex.position,
            uv: [0.0; 2],
        })
        .collect();
    let (top, bottom) = corners
        .iter()
        .fold((f32::MAX, f32::MIN), |(low, high), corner| {
            (low.min(corner.position[1]), high.max(corner.position[1]))
        });
    let mut written = 0;
    for row in top.floor() as i64..bottom.ceil() as i64 {
        if !pattern[row.rem_euclid(4) as usize] {
            continue;
        }
        let band = clip(&clip(&corners, |c| c.position[1] - row as f32), |c| {
            (row + 1) as f32 - c.position[1]
        });
        for pair in band.get(1..).unwrap_or_default().windows(2) {
            for corner in [band[0], pair[0], pair[1]] {
                push_vertex(layout, vertices, indices, count, corner.position, texel);
            }
            written += 1;
        }
    }
    written
}

/// Packs a frame's triangles as 32-byte vertices (clip position, then atlas
/// coordinates in the first two floats of the second vector) behind the camera
/// prefix the colored-vertex package requires.
pub fn build_textured(
    frame: &Frame,
    atlas: &mut Atlas,
    source_extent: Option<[f32; 2]>,
    output_extent: [u32; 2],
    detail: f32,
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
) -> io::Result<PackStats> {
    vertices.clear();
    indices.clear();
    let mut stats = PackStats::default();
    let Some((scale, offset_x, offset_y)) =
        crate::compositor::fit_transform(&[], source_extent, output_extent)?
    else {
        return Ok(stats);
    };
    let layout = Layout {
        scale,
        offset: [offset_x, offset_y],
        output: output_extent.map(|extent| extent as f32),
        detail: detail.clamp(0.25, 1.0),
    };
    let placements = atlas.place_all(&frame.textures);
    let mut camera = [0.0f32; 20];
    camera[16..20].copy_from_slice(&[1.0, 1.0, 1.0, 2.0]);
    for value in camera {
        vertices.extend_from_slice(&value.to_le_bytes());
    }
    let mut count = 0u32;
    let to_byte =
        |color: [f32; 3]| color.map(|value| (value * 255.0).round().clamp(0.0, 255.0) as u8);
    for (index, original) in frame.mesh.iter().enumerate() {
        if stats.triangles as usize >= MAX_EMITTED_TRIANGLES {
            stats.truncated = true;
            break;
        }
        if original
            .iter()
            .any(|vertex| !vertex.position.iter().all(|value| value.is_finite()))
        {
            continue;
        }
        let mode = frame.mesh_mode.get(index).copied().unwrap_or(0);
        // Decal-mode surfaces lie exactly on the surface below them; the RDP
        // draws them over it, a depth test would flicker between the two.
        let mut biased = *original;
        if (mode >> 10) & 3 == 3 {
            for vertex in &mut biased {
                vertex.position[2] = (vertex.position[2] - DECAL_DEPTH_BIAS).max(0.0);
            }
        }
        let triangle = &biased;
        let texture = frame.mesh_texture.get(index).copied().unwrap_or(NO_TEXTURE);
        let shade_sum = triangle.iter().fold([0u32; 3], |mut sum, vertex| {
            for (total, channel) in sum.iter_mut().zip(vertex.rgba) {
                *total += u32::from(channel);
            }
            sum
        });
        let shade_byte = shade_sum.map(|total| (total / 3) as u8);
        let shade = shade_byte.map(|value| f32::from(value) / 255.0);
        let combiner = frame
            .mesh_combiner
            .get(index)
            .and_then(|&at| frame.combiners.get(at as usize));
        // A blended flat surface (a dialog box, a screen dim) cannot blend on
        // the GPU; it is drawn as scanline stripes with matching coverage.
        let coverage = blend_alpha(mode)
            .and_then(|()| combiner.map(|c| c.alpha(1.0, f32::from(triangle[0].rgba[3]) / 255.0)));
        let flat = |atlas: &mut Atlas,
                    vertices: &mut Vec<u8>,
                    indices: &mut Vec<u8>,
                    count: &mut u32,
                    rgb: [u8; 3]|
         -> u32 {
            let texel = atlas.color_texel(rgb);
            match coverage {
                Some(alpha) => {
                    emit_stripes(triangle, alpha, texel, &layout, vertices, indices, count)
                }
                None => {
                    for vertex in triangle {
                        push_vertex(&layout, vertices, indices, count, vertex.position, texel);
                    }
                    1
                }
            }
        };
        if texture == NO_TEXTURE {
            let rgb = combiner.map_or(shade_byte, |c| to_byte(c.eval([0.0; 3], shade)));
            stats.triangles += flat(atlas, vertices, indices, &mut count, rgb);
            stats.flat += 1;
            continue;
        }
        let (Some(Some(placed)), Some(source)) = (
            placements.get(texture as usize),
            frame.textures.get(texture as usize),
        ) else {
            continue;
        };
        let combine = |texel: [f32; 3]| combiner.map_or(texel, |c| c.eval(texel, shade));
        if !placed.opaque {
            // A blend of texel and shade by the texel's alpha leaves the
            // shade where the texture is clear: the shade fills the triangle,
            // and the opaque texels are drawn over it, a hair nearer.
            let blends = combiner.filter(|c| c.uses_texel_alpha());
            if let Some(c) = blends {
                let rgb = to_byte(c.eval_with_alpha([0.0; 3], 0.0, shade));
                stats.triangles += flat(atlas, vertices, indices, &mut count, rgb);
                stats.flat += 1;
            }
            let before = stats.triangles;
            for mut piece in cut_into_cells(triangle, source.cms, source.cmt) {
                if blends.is_some() {
                    for (position, _) in &mut piece {
                        position[2] = (position[2] - RUN_DEPTH_BIAS).max(0.0);
                    }
                }
                emit_runs(
                    &piece, source, &combine, atlas, &layout, vertices, indices, &mut count,
                    &mut stats,
                );
            }
            if stats.triangles > before {
                stats.cutouts += 1;
            } else {
                stats.cutouts_dropped += 1;
            }
            continue;
        }
        use n64_headless_core::f3d_combiner::Kind;
        match combiner.map(|c| c.kind()) {
            Some(Kind::NoTexture) => {
                stats.triangles += flat(
                    atlas,
                    vertices,
                    indices,
                    &mut count,
                    to_byte(combine([0.0; 3])),
                );
                stats.flat += 1;
                continue;
            }
            Some(Kind::Other) => {
                stats.triangles += flat(
                    atlas,
                    vertices,
                    indices,
                    &mut count,
                    to_byte(combine(placed.average)),
                );
                stats.flat += 1;
                continue;
            }
            _ => {}
        }
        let placed = &if combiner.map(|c| c.kind()) == Some(Kind::Modulate) {
            atlas.tinted(source, *placed, combine([1.0; 3]))
        } else {
            *placed
        };
        let to_atlas = |uv: [f32; 2]| {
            [
                placed.x as f32
                    + (uv[0] * placed.width as f32).clamp(0.01, placed.width as f32 - 0.01),
                placed.y as f32
                    + (uv[1] * placed.height as f32).clamp(0.01, placed.height as f32 - 0.01),
            ]
        };
        let limit = match stats.triangles as usize {
            0..16_384 => ((MAX_SPLIT as f32 * layout.detail).round() as usize).max(1),
            16_384..24_576 => 2,
            _ => 1,
        };
        for part in split_for_perspective(triangle, limit) {
            for piece in cut_into_cells(&part, source.cms, source.cmt) {
                for pair in piece[1..].windows(2) {
                    if stats.triangles as usize >= MAX_EMITTED_TRIANGLES {
                        stats.truncated = true;
                        break;
                    }
                    for (position, uv) in [piece[0], pair[0], pair[1]] {
                        push_vertex(
                            &layout,
                            vertices,
                            indices,
                            &mut count,
                            position,
                            to_atlas(uv),
                        );
                    }
                    stats.triangles += 1;
                }
            }
        }
        stats.textured += 1;
    }
    debug_assert_eq!(
        vertices.len(),
        COLORED_CAMERA_BYTES + count as usize * COLORED_VERTEX_STRIDE
    );
    debug_assert_eq!(indices.len(), count as usize * COLORED_INDEX_STRIDE);
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use n64_headless_core::f3d_geometry::Vertex;

    fn texture(hash: u64, width: u32, height: u32, alpha: u8, cms: u32, cmt: u32) -> Texture {
        let mut rgba = Vec::new();
        for texel in 0..width * height {
            rgba.extend_from_slice(&[texel as u8, 7, 9, alpha]);
        }
        Texture {
            width,
            height,
            rgba,
            hash,
            cms,
            cmt,
        }
    }

    fn vertex(x: f32, y: f32, u: f32, v: f32) -> Vertex {
        Vertex {
            uv: [u, v],
            position: [x, y, 0.5],
            rgba: [200, 100, 50, 255],
            inv_w: 1.0,
        }
    }

    fn floats(bytes: &[u8]) -> Vec<f32> {
        bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect()
    }

    #[test]
    fn textures_are_placed_once_by_content_and_uploaded_in_dirty_ranges() {
        let mut atlas = Atlas::default();
        let a = texture(1, 32, 32, 255, 0, 0);
        let first = atlas.place_all(&[a.clone(), texture(2, 16, 16, 255, 0, 0)]);
        assert_eq!(atlas.take_upload(), vec![0..atlas.pixels.len()]);
        let again = atlas.place_all(&[a, texture(3, 8, 8, 255, 0, 0)]);
        assert_eq!(first[0], again[0]);
        let uploads = atlas.take_upload();
        assert_eq!(uploads.len(), 1);
        let upload = &uploads[0];
        assert!(upload.len() < atlas.pixels.len() / 8);
        assert_eq!(upload.start % ROW_BYTES, 0);
        // The first texel of texture 1 landed at its placement.
        let placed = first[0].unwrap();
        let at = (placed.y as usize * ATLAS_SIZE as usize + placed.x as usize) * 4;
        assert_eq!(atlas.pixels[at..at + 3], [0, 7, 9]);
    }

    #[test]
    fn receding_triangles_are_cut_with_perspective_correct_coordinates() {
        let corner = |x: f32, y: f32, u: f32, inv_w: f32| Vertex {
            uv: [u, 0.0],
            position: [x, y, 0.5],
            rgba: [255; 4],
            inv_w,
        };
        let far = [
            corner(0.0, 0.0, 0.0, 1.0),
            corner(64.0, 0.0, 1.0, 0.25),
            corner(0.0, 64.0, 0.0, 1.0),
        ];
        let parts = split_for_perspective(&far, MAX_SPLIT);
        assert!(parts.len() > 4);
        // The screen midpoint of the first edge is a quarter of the way along
        // the texture (0.5 * 0.25 over a mean 1/w of 0.625 is 0.2).
        let mid = parts
            .iter()
            .flatten()
            .find(|v| (v.position[0] - 32.0).abs() < 1.0e-3 && v.position[1].abs() < 1.0e-3)
            .unwrap();
        assert!((mid.uv[0] - 0.2).abs() < 1.0e-4, "{}", mid.uv[0]);
        let flat = [
            corner(0.0, 0.0, 0.0, 1.0),
            corner(64.0, 0.0, 1.0, 1.0),
            corner(0.0, 64.0, 0.0, 1.0),
        ];
        assert_eq!(split_for_perspective(&flat, MAX_SPLIT).len(), 1);
    }

    #[test]
    fn blended_flat_surfaces_become_stripes_and_decals_move_nearer() {
        let layout = Layout {
            scale: 1.0,
            offset: [0.0, 0.0],
            output: [320.0, 240.0],
            detail: 1.0,
        };
        let square = [
            vertex(0.0, 0.0, 0.0, 0.0),
            vertex(40.0, 0.0, 0.0, 0.0),
            vertex(0.0, 40.0, 0.0, 0.0),
        ];
        let (mut vertices, mut indices, mut count) = (Vec::new(), Vec::new(), 0);
        // Half the rows of a 40-row triangle, two triangles per stripe.
        let written = emit_stripes(
            &square,
            0.5,
            [1.5, 1.5],
            &layout,
            &mut vertices,
            &mut indices,
            &mut count,
        );
        assert!((36..=44).contains(&written), "{written}");
        assert_eq!(count, written * 3);
        let nothing = emit_stripes(
            &square,
            0.02,
            [1.5, 1.5],
            &layout,
            &mut vertices,
            &mut indices,
            &mut count,
        );
        assert_eq!(nothing, 0);
        // Force blend, memory color, one minus alpha: the translucent mode.
        assert!(blend_alpha(0x0050_4240).is_some());
        assert!(blend_alpha(0x0055_2078).is_none());

        let mut frame = Frame::default();
        frame.mesh = vec![square];
        frame.mesh_texture = vec![NO_TEXTURE];
        frame.mesh_mode = vec![3 << 10];
        let mut atlas = Atlas::default();
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        build_textured(
            &frame,
            &mut atlas,
            Some([320.0, 240.0]),
            [320, 240],
            1.0,
            &mut vertices,
            &mut indices,
        )
        .unwrap();
        let z = floats(&vertices[COLORED_CAMERA_BYTES..])[2];
        assert!((z - (0.5 - DECAL_DEPTH_BIAS)).abs() < 1.0e-6, "{z}");
    }

    #[test]
    fn lower_detail_spends_fewer_triangles_on_a_cutout() {
        let mut glyph = texture(40, 32, 32, 0, 2, 2);
        for texel in 0..32 * 32 {
            glyph.rgba[texel * 4 + 3] = if (texel / 32 + texel % 32) % 2 == 0 {
                255
            } else {
                0
            };
        }
        let mut frame = Frame::default();
        frame.textures = vec![glyph];
        frame.mesh = vec![
            [
                vertex(0.0, 0.0, 0.0, 0.0),
                vertex(32.0, 0.0, 1.0, 0.0),
                vertex(0.0, 32.0, 0.0, 1.0),
            ],
            [
                vertex(32.0, 0.0, 1.0, 0.0),
                vertex(32.0, 32.0, 1.0, 1.0),
                vertex(0.0, 32.0, 0.0, 1.0),
            ],
        ];
        frame.mesh_texture = vec![0, 0];
        let count = |detail: f32| {
            let (mut vertices, mut indices) = (Vec::new(), Vec::new());
            build_textured(
                &frame,
                &mut Atlas::default(),
                Some([320.0, 240.0]),
                [320, 240],
                detail,
                &mut vertices,
                &mut indices,
            )
            .unwrap()
            .triangles
        };
        assert!(count(0.25) < count(1.0), "{} {}", count(0.25), count(1.0));
    }

    #[test]
    fn distant_changes_are_uploaded_as_separate_ranges() {
        let mut atlas = Atlas::default();
        atlas.take_upload();
        atlas.place_all(&[texture(1, 16, 16, 255, 0, 0)]);
        atlas.color_texel([200, 10, 10]);
        let uploads = atlas.take_upload();
        assert_eq!(uploads.len(), 2);
        assert!(uploads[0].end < uploads[1].start);
        assert!(uploads.iter().map(|r| r.len()).sum::<usize>() < atlas.pixels.len() / 8);
        assert!(atlas.take_upload().is_empty());
    }

    #[test]
    fn a_full_atlas_is_emptied_and_the_frame_placed_again() {
        let mut atlas = Atlas::default();
        let big: Vec<_> = (0..40).map(|i| texture(i, 256, 256, 255, 0, 0)).collect();
        // Three shelves of four 256x256 textures fit; a thirteenth does not.
        atlas.place_all(&big[..12]);
        assert_eq!(atlas.resets, 0);
        let placements = atlas.place_all(&big[12..16]);
        assert_eq!(atlas.resets, 1);
        assert!(placements.iter().all(Option::is_some));
        assert!(atlas.needs_full_upload);
    }

    #[test]
    fn repeated_textures_are_cut_on_the_integer_grid_and_stay_inside_one_copy() {
        let triangle = [
            vertex(0.0, 0.0, 0.0, 0.0),
            vertex(30.0, 0.0, 3.0, 0.0),
            vertex(0.0, 10.0, 0.0, 1.0),
        ];
        let pieces = cut_into_cells(&triangle, 0, 0);
        assert!(pieces.len() >= 3);
        for piece in &pieces {
            for (_, uv) in piece {
                assert!(uv.iter().all(|c| (0.0..=1.0).contains(c)), "{uv:?}");
            }
        }
        let clamped = cut_into_cells(&triangle, 2, 2);
        assert_eq!(clamped.len(), 1);
        assert_eq!(
            clamped[0].iter().map(|(_, uv)| uv[0]).fold(0.0, f32::max),
            1.0
        );
    }

    #[test]
    fn mirrored_cells_flip_every_other_copy() {
        let triangle = [
            vertex(0.0, 0.0, 0.0, 0.0),
            vertex(20.0, 0.0, 2.0, 0.0),
            vertex(0.0, 10.0, 0.0, 0.5),
        ];
        let pieces = cut_into_cells(&triangle, 1, 2);
        assert_eq!(pieces.len(), 2);
        // The second copy starts at u=1 (local 1 after the flip) and ends at 0.
        let us: Vec<f32> = pieces[1].iter().map(|(_, uv)| uv[0]).collect();
        assert!(us.iter().any(|&u| u == 1.0) && us.iter().any(|&u| u == 0.0));
    }

    #[test]
    fn frames_pack_flat_textured_and_cutout_triangles_into_one_stream() {
        let mut frame = Frame::default();
        frame.textures = vec![texture(10, 8, 8, 255, 2, 2), texture(11, 8, 8, 128, 2, 2)];
        let tri = [
            vertex(0.0, 0.0, 0.0, 0.0),
            vertex(100.0, 0.0, 1.0, 0.0),
            vertex(0.0, 100.0, 0.0, 1.0),
        ];
        frame.mesh = vec![tri, tri, tri];
        frame.mesh_texture = vec![0, 1, NO_TEXTURE];
        let mut atlas = Atlas::default();
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        let stats = build_textured(
            &frame,
            &mut atlas,
            Some([320.0, 240.0]),
            [640, 480],
            1.0,
            &mut vertices,
            &mut indices,
        )
        .unwrap();
        // One sampled triangle, one flat, and the half-alpha texture drawn as
        // runs: one rectangle per texel row of the corner it covers.
        assert_eq!((stats.flat, stats.textured, stats.cutouts), (1, 1, 1));
        assert_eq!((stats.cutouts_dropped, stats.truncated), (0, false));
        assert!(stats.triangles > 3);
        let emitted = stats.triangles as usize * 3;
        assert_eq!(
            vertices.len(),
            COLORED_CAMERA_BYTES + emitted * COLORED_VERTEX_STRIDE
        );
        assert_eq!(indices.len(), emitted * COLORED_INDEX_STRIDE);
        let data = floats(&vertices[COLORED_CAMERA_BYTES..]);
        // Vertex layout: x, y, z, 0, u, v, 0, 0, with atlas-normalized u and v.
        assert_eq!(&data[3..4], &[0.0]);
        assert!(
            data.chunks_exact(8)
                .all(|v| v[4] >= 0.0 && v[4] <= 1.0 && v[5] >= 0.0 && v[5] <= 1.0)
        );
        // The flat-color texel lives in the bottom rows.
        // The flat triangle follows the sampled one and the runs.
        assert!(
            data.chunks_exact(8)
                .any(|v| v[5] * ATLAS_SIZE as f32 >= TEXTURE_ROWS as f32)
        );
    }

    #[test]
    fn a_thin_glyph_drawn_rotated_still_draws() {
        // A 16x8 glyph of one-texel strokes on an 8x16 pixel quad whose u runs
        // down the screen, as the game's dialog text is drawn.
        let mut glyph = texture(30, 16, 8, 0, 2, 2);
        for row in 0..8 {
            glyph.rgba[(row * 16 + 3) * 4 + 3] = 255;
        }
        let corner = |x: f32, y: f32, u: f32, v: f32| {
            let mut vertex = vertex(x, y, u, v);
            vertex.rgba = [255; 4];
            vertex
        };
        let mut frame = Frame::default();
        frame.textures = vec![glyph];
        frame.mesh = vec![[
            corner(0.0, 16.0, 0.0, 1.0),
            corner(8.0, 16.0, 0.0, 0.0),
            corner(8.0, 0.0, 1.0, 0.0),
        ]];
        frame.mesh_texture = vec![0];
        let mut atlas = Atlas::default();
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        let stats = build_textured(
            &frame,
            &mut atlas,
            Some([320.0, 240.0]),
            [640, 480],
            1.0,
            &mut vertices,
            &mut indices,
        )
        .unwrap();
        assert_eq!((stats.cutouts, stats.cutouts_dropped), (1, 0));
    }

    #[test]
    fn shaded_textures_get_a_few_tinted_variants_then_the_nearest() {
        let mut atlas = Atlas::default();
        let source = texture(20, 8, 8, 255, 2, 2);
        let base = atlas.place_one(&source).unwrap();
        assert_eq!(atlas.tinted(&source, base, [1.0; 3]), base);
        let red = atlas.tinted(&source, base, [1.0, 0.2, 0.2]);
        assert_ne!(red, base);
        assert_eq!(atlas.tinted(&source, base, [1.0, 0.2, 0.2]), red);
        let texel = (red.y as usize * ATLAS_SIZE as usize + red.x as usize) * 4;
        let original = &source.rgba[..4];
        assert_eq!(
            atlas.pixels[texel + 1],
            (f32::from(original[1]) * 3.0 / 15.0).round() as u8
        );
        for step in 1..=MAX_TINTS_PER_TEXTURE as u32 + 4 {
            atlas.tinted(&source, base, [0.1 * step as f32, 0.5, 0.5]);
        }
        assert!(atlas.tints[&20].len() <= MAX_TINTS_PER_TEXTURE);
    }
}
