use std::io;

use n64_headless_core::{RdpCommand, Scanout};

use n64_headless_core::f3d_geometry::Triangle;

use crate::edge_geometry::{LINE_INDICES, edge_points};

const MAX_BUFFERS: usize = 32;
const MAX_LINES: usize = 524_288;
pub const COLORED_CAMERA_BYTES: usize = 80;
pub(crate) const COLORED_VERTEX_STRIDE: usize = 32;
pub(crate) const COLORED_INDEX_STRIDE: usize = 4;
pub const COLORED_VERTEX_BUDGET: usize =
    COLORED_CAMERA_BYTES + MAX_LINES * 2 * COLORED_VERTEX_STRIDE;
pub const COLORED_INDEX_BUDGET: usize = MAX_LINES * 2 * COLORED_INDEX_STRIDE;

/// Vertices the kernel's triangle stream is created with. The stream is keyed
/// by topology and, unlike the line stream, is sized to its first draw and
/// reallocated when a later draw needs more. Every reallocation seen so far
/// faults the GPU, so the stream is created at this size once and frames are
/// truncated to it.
pub const TRIANGLE_STREAM_CAPACITY: usize = 98_304;
pub const MAX_TRIANGLES: usize = TRIANGLE_STREAM_CAPACITY / 3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub start: [f32; 2],
    pub end: [f32; 2],
    pub color: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorRange {
    pub first_index: u32,
    pub index_count: u32,
    pub base_vertex: i32,
    pub color: u32,
}

pub fn batch_end(start: usize, total: usize) -> usize {
    start
        .saturating_add(340 - usize::from(start == 0))
        .min(total)
}

/// Scale and offset that fit the source extent into the output, centered.
pub(crate) fn fit_transform(
    lines: &[Line],
    source_extent: Option<[f32; 2]>,
    output_extent: [u32; 2],
) -> io::Result<Option<(f32, f32, f32)>> {
    if lines.len() > MAX_LINES {
        return Err(io::Error::other(
            "RDP outline composition exceeds line limit",
        ));
    }
    let [output_width, output_height] = output_extent;
    if output_width == 0 || output_height == 0 {
        return Err(io::Error::other("invalid UI4 frame extent"));
    }
    match source_extent {
        Some([width, height])
            if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 =>
        {
            let output_width = output_width as f32;
            let output_height = output_height as f32;
            let scale = (output_width / width).min(output_height / height);
            Ok(Some((
                scale,
                (output_width - width * scale) / 2.0,
                (output_height - height * scale) / 2.0,
            )))
        }
        None if lines.is_empty() => Ok(None),
        _ => return Err(io::Error::other("invalid N64 scanout extent")),
    }
}

pub fn build(
    lines: &[Line],
    source_extent: Option<[f32; 2]>,
    output_extent: [u32; 2],
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
    ranges: &mut Vec<ColorRange>,
) -> io::Result<()> {
    let transform = fit_transform(lines, source_extent, output_extent)?;
    let [output_width, output_height] = output_extent;
    vertices.clear();
    indices.clear();
    ranges.clear();
    vertices
        .try_reserve((3 + lines.len() * 2) * 12)
        .map_err(|error| io::Error::other(format!("line vertex allocation: {error}")))?;
    indices
        .try_reserve((3 + lines.len() * 2) * 4)
        .map_err(|error| io::Error::other(format!("line index allocation: {error}")))?;
    ranges
        .try_reserve(lines.len())
        .map_err(|error| io::Error::other(format!("line color allocation: {error}")))?;
    for point in [[-1.0f32, -1.0, 0.99], [3.0, -1.0, 0.99], [-1.0, 3.0, 0.99]] {
        for component in point {
            vertices.extend_from_slice(&component.to_le_bytes());
        }
    }
    for index in 0u32..3 {
        indices.extend_from_slice(&index.to_le_bytes());
    }
    for (index, line) in lines.iter().enumerate() {
        let (scale, offset_x, offset_y) = transform.expect("nonempty scanout has a transform");
        for [x, y] in [line.start, line.end] {
            for component in [
                (offset_x + x * scale) / output_width as f32 * 2.0 - 1.0,
                1.0 - (offset_y + y * scale) / output_height as f32 * 2.0,
                0.5,
            ] {
                vertices.extend_from_slice(&component.to_le_bytes());
            }
        }
        if ranges.last().is_none_or(|last| last.color != line.color) {
            let first = 3 + index as u32 * 2;
            ranges.push(ColorRange {
                first_index: first,
                index_count: 0,
                base_vertex: first as i32,
                color: line.color,
            });
        }
        let range = ranges.last_mut().expect("line color range initialized");
        let local = range.index_count;
        indices.extend_from_slice(&local.to_le_bytes());
        indices.extend_from_slice(&(local + 1).to_le_bytes());
        range.index_count += 2;
    }
    Ok(())
}

/// Pack a whole painter-ordered line list for the authenticated position/color
/// shader. Its camera prefix is required even for clip-space vertices (w=0).
pub fn build_colored(
    lines: &[Line],
    source_extent: Option<[f32; 2]>,
    output_extent: [u32; 2],
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
) -> io::Result<()> {
    let transform = fit_transform(lines, source_extent, output_extent)?;
    let [output_width, output_height] = output_extent;
    vertices.clear();
    indices.clear();
    vertices
        .try_reserve(COLORED_CAMERA_BYTES + lines.len() * 2 * COLORED_VERTEX_STRIDE)
        .map_err(|error| io::Error::other(format!("line vertex allocation: {error}")))?;
    indices
        .try_reserve(lines.len() * 2 * COLORED_INDEX_STRIDE)
        .map_err(|error| io::Error::other(format!("line index allocation: {error}")))?;
    let mut camera = [0.0f32; 20];
    camera[16..20].copy_from_slice(&[1.0, 1.0, 1.0, 2.0]);
    for value in camera {
        vertices.extend_from_slice(&value.to_le_bytes());
    }
    for (index, line) in lines.iter().enumerate() {
        let (scale, offset_x, offset_y) = transform.expect("nonempty scanout has a transform");
        let rgba = line
            .color
            .to_le_bytes()
            .map(|value| f32::from(value) / 255.0);
        for [x, y] in [line.start, line.end] {
            for value in [
                (offset_x + x * scale) / output_width as f32 * 2.0 - 1.0,
                1.0 - (offset_y + y * scale) / output_height as f32 * 2.0,
                0.5,
                0.0,
                rgba[0],
                rgba[1],
                rgba[2],
                rgba[3],
            ] {
                vertices.extend_from_slice(&value.to_le_bytes());
            }
        }
        for vertex in [index as u32 * 2, index as u32 * 2 + 1] {
            indices.extend_from_slice(&vertex.to_le_bytes());
        }
    }
    Ok(())
}

/// Pack screen-space triangles for the same authenticated position/color
/// shader as the colored lines. The vertices are already clip-space after the
/// aspect fit, so the camera prefix is the same inert one; depth is in 0..1.
pub fn build_triangles(
    triangles: &[Triangle],
    source_extent: Option<[f32; 2]>,
    output_extent: [u32; 2],
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
) -> io::Result<()> {
    let triangles = &triangles[..triangles.len().min(MAX_TRIANGLES)];
    let transform = fit_transform(&[], source_extent, output_extent)?;
    vertices.clear();
    indices.clear();
    let Some((scale, offset_x, offset_y)) = transform else {
        return Ok(());
    };
    let [output_width, output_height] = output_extent;
    vertices
        .try_reserve(COLORED_CAMERA_BYTES + triangles.len() * 3 * COLORED_VERTEX_STRIDE)
        .map_err(|error| io::Error::other(format!("triangle vertex allocation: {error}")))?;
    indices
        .try_reserve(triangles.len() * 3 * COLORED_INDEX_STRIDE)
        .map_err(|error| io::Error::other(format!("triangle index allocation: {error}")))?;
    let mut camera = [0.0f32; 20];
    camera[16..20].copy_from_slice(&[1.0, 1.0, 1.0, 2.0]);
    for value in camera {
        vertices.extend_from_slice(&value.to_le_bytes());
    }
    // The kernel rejects a draw holding any non-finite float, which would end
    // the app, so a triangle with one is dropped here instead.
    let finite = |triangle: &&Triangle| {
        triangle
            .iter()
            .all(|vertex| vertex.position.iter().all(|value| value.is_finite()))
    };
    for (index, triangle) in triangles.iter().filter(finite).enumerate() {
        for (corner, vertex) in triangle.iter().enumerate() {
            // Blending is not modeled, and the display treats alpha as window
            // transparency, so a vertex alpha of zero would punch a hole in the
            // frame. Every triangle is opaque.
            let rgba = [
                f32::from(vertex.rgba[0]) / 255.0,
                f32::from(vertex.rgba[1]) / 255.0,
                f32::from(vertex.rgba[2]) / 255.0,
                1.0,
            ];
            for value in [
                (offset_x + vertex.position[0] * scale) / output_width as f32 * 2.0 - 1.0,
                1.0 - (offset_y + vertex.position[1] * scale) / output_height as f32 * 2.0,
                vertex.position[2],
                0.0,
                rgba[0],
                rgba[1],
                rgba[2],
                rgba[3],
            ] {
                vertices.extend_from_slice(&value.to_le_bytes());
            }
            indices.extend_from_slice(&((index * 3 + corner) as u32).to_le_bytes());
        }
    }
    Ok(())
}

/// One all-degenerate draw of `TRIANGLE_STREAM_CAPACITY` vertices. Submitting
/// it first makes the kernel create the triangle stream at full size, so no
/// later frame has to grow it.
pub fn prime_triangle_stream(vertices: &mut Vec<u8>, indices: &mut Vec<u8>) {
    vertices.clear();
    indices.clear();
    let mut camera = [0.0f32; 20];
    camera[16..20].copy_from_slice(&[1.0, 1.0, 1.0, 2.0]);
    for value in camera {
        vertices.extend_from_slice(&value.to_le_bytes());
    }
    vertices.resize(COLORED_CAMERA_BYTES + COLORED_VERTEX_STRIDE, 0);
    indices.resize(TRIANGLE_STREAM_CAPACITY * COLORED_INDEX_STRIDE, 0);
}

#[derive(Clone, Copy, Debug)]
struct Rect {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Rect {
    fn intersect(self, other: Self) -> Option<Self> {
        let rect = Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        (rect.left < rect.right && rect.top < rect.bottom).then_some(rect)
    }

    fn interval(self, line: Line) -> Option<(f32, f32)> {
        let mut start = 0.0f32;
        let mut end = 1.0f32;
        for (origin, delta, low, high) in [
            (
                line.start[0],
                line.end[0] - line.start[0],
                self.left,
                self.right,
            ),
            (
                line.start[1],
                line.end[1] - line.start[1],
                self.top,
                self.bottom,
            ),
        ] {
            if delta == 0.0 {
                if origin < low || origin >= high {
                    return None;
                }
            } else {
                let a = (low - origin) / delta;
                let b = (high - origin) / delta;
                start = start.max(a.min(b));
                end = end.min(a.max(b));
                if start >= end {
                    return None;
                }
            }
        }
        Some((start, end))
    }
}

fn portion(line: Line, start: f32, end: f32) -> Line {
    let point = |t| {
        [
            line.start[0] + (line.end[0] - line.start[0]) * t,
            line.start[1] + (line.end[1] - line.start[1]) * t,
        ]
    };
    Line {
        start: point(start),
        end: point(end),
        color: line.color,
    }
}

struct Buffer {
    address: u32,
    width: u32,
    size: u32,
    lines: Vec<Line>,
    presented: bool,
}

#[derive(Default)]
pub struct Compositor {
    buffers: Vec<Buffer>,
    current: Option<usize>,
    scissor: Option<Rect>,
    cycle_type: u32,
    total_lines: usize,
    depth_address: Option<u32>,
    depth_clear: Option<Rect>,
    reuse_clear: Option<(usize, Rect)>,
}

impl Compositor {
    fn erase(&mut self, index: usize, rect: Rect) -> io::Result<()> {
        let buffer = &mut self.buffers[index];
        let mut retained = Vec::new();
        retained
            .try_reserve(buffer.lines.len())
            .map_err(io::Error::other)?;
        for line in buffer.lines.iter().copied() {
            retained.try_reserve(2).map_err(io::Error::other)?;
            if let Some((start, end)) = rect.interval(line) {
                if start > 0.0 {
                    retained.push(portion(line, 0.0, start));
                }
                if end < 1.0 {
                    retained.push(portion(line, end, 1.0));
                }
            } else {
                retained.push(line);
            }
            if self.total_lines - buffer.lines.len() + retained.len() > MAX_LINES {
                return Err(io::Error::other(
                    "RDP outline composition exceeds line limit",
                ));
            }
        }
        self.total_lines = self.total_lines - buffer.lines.len() + retained.len();
        buffer.lines = retained;
        Ok(())
    }

    pub fn apply(&mut self, commands: &[RdpCommand]) -> io::Result<()> {
        for command in commands {
            match *command {
                RdpCommand::ColorImage {
                    address,
                    width,
                    size,
                } => {
                    let index = if let Some(index) =
                        self.buffers.iter().position(|b| b.address == address)
                    {
                        let buffer = &mut self.buffers[index];
                        if buffer.width != width || buffer.size != size {
                            self.total_lines -= buffer.lines.len();
                            buffer.lines.clear();
                            buffer.width = width;
                            buffer.size = size;
                            buffer.presented = false;
                        }

                        index
                    } else {
                        if self.buffers.len() == MAX_BUFFERS {
                            return Err(io::Error::other("too many RDP color buffers"));
                        }
                        self.buffers.try_reserve(1).map_err(io::Error::other)?;
                        self.buffers.push(Buffer {
                            address,
                            width,
                            size,
                            lines: Vec::new(),
                            presented: false,
                        });
                        self.buffers.len() - 1
                    };
                    if self.depth_address != Some(address) {
                        if let Some(rect) = self.depth_clear.take() {
                            self.reuse_clear =
                                self.buffers[index].presented.then_some((index, rect));
                        } else if self
                            .reuse_clear
                            .is_some_and(|(candidate, _)| candidate != index)
                        {
                            self.reuse_clear = None;
                        }
                    }
                    self.current = Some(index);
                }
                RdpCommand::DepthImage { address } => self.depth_address = Some(address),
                RdpCommand::Scissor { words: [w1, w2] } => {
                    self.scissor = Some(Rect {
                        left: ((w1 >> 12) & 0xfff) as f32 / 4.0,
                        top: (w1 & 0xfff) as f32 / 4.0,
                        right: ((w2 >> 12) & 0xfff) as f32 / 4.0,
                        bottom: (w2 & 0xfff) as f32 / 4.0,
                    });
                }
                RdpCommand::OtherModes { word } => self.cycle_type = (word >> 20) & 3,
                RdpCommand::FillRectangle { words: [w1, w2] } if self.cycle_type == 3 => {
                    if let (Some(index), Some(scissor)) = (self.current, self.scissor) {
                        let fill = Rect {
                            left: ((w2 >> 12) & 0xfff) as f32 / 4.0,
                            top: (w2 & 0xfff) as f32 / 4.0,
                            right: (((w1 >> 12) & 0xfff) >> 2) as f32 + 1.0,
                            bottom: ((w1 & 0xfff) >> 2) as f32 + 1.0,
                        };
                        if let Some(rect) = fill.intersect(scissor) {
                            if self.depth_address == Some(self.buffers[index].address) {
                                self.depth_clear = Some(rect);
                            }
                            self.erase(index, rect)?;
                        }
                    }
                }
                RdpCommand::Triangle { words, color } => {
                    if let Some(index) = self.current {
                        if let Some((candidate, cleared)) = self.reuse_clear.take() {
                            if candidate == index {
                                if let Some(scissor) = self.scissor {
                                    if cleared.left <= scissor.left
                                        && cleared.top <= scissor.top
                                        && cleared.right >= scissor.right
                                        && cleared.bottom >= scissor.bottom
                                    {
                                        self.erase(index, scissor)?;
                                        self.buffers[index].presented = false;
                                    }
                                }
                            }
                        }
                        let points = edge_points(&words);
                        for pair in LINE_INDICES.chunks_exact(2) {
                            let line = Line {
                                start: points[pair[0]],
                                end: points[pair[1]],
                                color,
                            };
                            let line = match self.scissor {
                                Some(scissor) => match scissor.interval(line) {
                                    Some((start, end)) => portion(line, start, end),
                                    None => continue,
                                },
                                None => line,
                            };
                            if self.total_lines == MAX_LINES {
                                return Err(io::Error::other(
                                    "RDP outline composition exceeds line limit",
                                ));
                            }
                            self.buffers[index]
                                .lines
                                .try_reserve(1)
                                .map_err(io::Error::other)?;
                            self.buffers[index].lines.push(line);
                            self.total_lines += 1;
                        }
                    }
                }
                RdpCommand::FillRectangle { .. } => {}
            }
        }
        Ok(())
    }

    pub fn scanout(&mut self, scanout: Scanout) -> &[Line] {
        if !matches!(scanout.pixel_size, 2 | 3) || scanout.source_extent.is_none() {
            return &[];
        }
        let index = self
            .buffers
            .iter()
            .enumerate()
            .filter(|(_, buffer)| {
                let bytes_per_pixel = 1u32 << (buffer.size.saturating_sub(1));
                let length = buffer
                    .width
                    .saturating_mul(bytes_per_pixel)
                    .saturating_mul(1024);
                buffer.size == scanout.pixel_size
                    && scanout.origin >= buffer.address
                    && scanout.origin - buffer.address < length
            })
            .max_by_key(|(_, buffer)| buffer.address)
            .map(|(index, _)| index);
        match index {
            Some(index) => {
                self.buffers[index].presented = true;
                &self.buffers[index].lines
            }
            None => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(address: u32) -> RdpCommand {
        RdpCommand::ColorImage {
            address,
            width: 320,
            size: 2,
        }
    }

    fn triangle(color: u32) -> RdpCommand {
        RdpCommand::Triangle {
            words: [
                200,
                120 << 16 | 40,
                30 << 16,
                1 << 16,
                10 << 16,
                0,
                10 << 16,
                1 << 16,
            ],
            color,
        }
    }

    fn scissor(left: u32, top: u32, right: u32, bottom: u32) -> RdpCommand {
        RdpCommand::Scissor {
            words: [(left * 4) << 12 | top * 4, (right * 4) << 12 | bottom * 4],
        }
    }

    fn fill(left: u32, top: u32, right: u32, bottom: u32) -> RdpCommand {
        RdpCommand::FillRectangle {
            words: [
                ((right - 1) * 4) << 12 | (bottom - 1) * 4,
                (left * 4) << 12 | top * 4,
            ],
        }
    }

    #[test]
    fn composes_across_intervals_and_selects_the_scanned_buffer() {
        let mut compositor = Compositor::default();
        let a = Scanout {
            origin: 0x1280,
            pixel_size: 2,
            source_extent: Some([320.0, 240.0]),
        };
        let b = Scanout {
            origin: 0x40280,
            pixel_size: 2,
            source_extent: Some([320.0, 240.0]),
        };
        compositor
            .apply(&[image(0x1000), scissor(0, 0, 320, 240), triangle(1)])
            .unwrap();
        let first = compositor.scanout(a).len();
        assert!(first > 0);
        compositor.apply(&[triangle(2)]).unwrap();
        assert_eq!(compositor.scanout(a).len(), first * 2);
        compositor.apply(&[image(0x40000), triangle(3)]).unwrap();
        assert_eq!(compositor.scanout(a).len(), first * 2);
        assert_eq!(compositor.scanout(b).len(), first);
        assert!(
            compositor
                .scanout(Scanout {
                    origin: 0x40280,
                    pixel_size: 0,
                    source_extent: None,
                })
                .is_empty()
        );
        compositor
            .apply(&[
                image(0x1000),
                RdpCommand::OtherModes { word: 3 << 20 },
                fill(0, 0, 320, 240),
            ])
            .unwrap();
        assert!(compositor.scanout(a).is_empty());
        assert_eq!(compositor.scanout(b).len(), first);
    }

    #[test]
    fn partial_clear_splits_lines_and_scissor_clips_new_geometry() {
        let mut compositor = Compositor::default();
        compositor
            .apply(&[image(0x1000), scissor(0, 0, 100, 100)])
            .unwrap();
        compositor.buffers[0].lines.push(Line {
            start: [0.0, 5.0],
            end: [20.0, 5.0],
            color: 7,
        });
        compositor.total_lines = 1;
        compositor
            .apply(&[RdpCommand::OtherModes { word: 3 << 20 }, fill(5, 0, 15, 10)])
            .unwrap();
        assert_eq!(
            compositor.buffers[0].lines,
            [
                Line {
                    start: [0.0, 5.0],
                    end: [5.0, 5.0],
                    color: 7
                },
                Line {
                    start: [15.0, 5.0],
                    end: [20.0, 5.0],
                    color: 7
                },
            ]
        );
        compositor
            .apply(&[scissor(15, 10, 25, 30), triangle(3)])
            .unwrap();
        for line in &compositor.buffers[0].lines[2..] {
            for point in [line.start, line.end] {
                assert!((15.0..=25.0).contains(&point[0]));
                assert!((10.0..=30.0).contains(&point[1]));
            }
        }
        assert!(compositor.buffers[0].lines.len() > 2);
    }

    #[test]
    fn depth_clear_marks_a_presented_buffer_for_approximate_redraw() {
        let mut compositor = Compositor::default();
        let output = Scanout {
            origin: 0x1280,
            pixel_size: 2,
            source_extent: Some([320.0, 240.0]),
        };

        compositor
            .apply(&[image(0x1000), scissor(0, 0, 320, 240), triangle(1)])
            .unwrap();
        let first = compositor.scanout(output).len();
        assert!(first > 0);
        compositor
            .apply(&[
                RdpCommand::DepthImage { address: 0x80000 },
                image(0x80000),
                RdpCommand::OtherModes { word: 3 << 20 },
                fill(0, 8, 320, 232),
                image(0x1000),
                scissor(0, 8, 320, 232),
                triangle(2),
            ])
            .unwrap();
        let lines = compositor.scanout(output);
        assert!(!lines.is_empty());
        assert!(lines.iter().all(|line| line.color == 2));
        compositor.apply(&[triangle(3)]).unwrap();
        assert!(
            compositor
                .scanout(output)
                .iter()
                .any(|line| line.color == 2)
        );
        assert!(
            compositor
                .scanout(output)
                .iter()
                .any(|line| line.color == 3)
        );
    }

    #[test]
    fn partial_depth_clear_does_not_discard_previous_outline() {
        let mut compositor = Compositor::default();
        let output = Scanout {
            origin: 0x1280,
            pixel_size: 2,
            source_extent: Some([320.0, 240.0]),
        };
        compositor
            .apply(&[image(0x1000), scissor(0, 0, 320, 240), triangle(1)])
            .unwrap();
        assert!(!compositor.scanout(output).is_empty());
        compositor
            .apply(&[
                RdpCommand::DepthImage { address: 0x80000 },
                image(0x80000),
                RdpCommand::OtherModes { word: 3 << 20 },
                fill(0, 0, 20, 20),
                image(0x1000),
                triangle(2),
            ])
            .unwrap();
        assert!(
            compositor
                .scanout(output)
                .iter()
                .any(|line| line.color == 1)
        );
        assert!(
            compositor
                .scanout(output)
                .iter()
                .any(|line| line.color == 2)
        );
    }

    #[test]
    fn composed_geometry_preserves_line_order_and_colors() {
        let lines = [
            Line {
                start: [0.0, 0.0],
                end: [1.0, 1.0],
                color: 1,
            },
            Line {
                start: [2.0, 2.0],
                end: [3.0, 3.0],
                color: 2,
            },
            Line {
                start: [4.0, 4.0],
                end: [5.0, 5.0],
                color: 2,
            },
        ];
        let (mut vertices, mut indices, mut ranges) = (Vec::new(), Vec::new(), Vec::new());
        build(
            &lines,
            Some([640.0, 480.0]),
            [640, 480],
            &mut vertices,
            &mut indices,
            &mut ranges,
        )
        .unwrap();
        assert_eq!(vertices.len(), (3 + 6) * 12);
        assert_eq!(indices.len(), (3 + 6) * 4);
        assert_eq!(
            ranges,
            [
                ColorRange {
                    first_index: 3,
                    index_count: 2,
                    base_vertex: 3,
                    color: 1
                },
                ColorRange {
                    first_index: 5,
                    index_count: 4,
                    base_vertex: 5,
                    color: 2
                },
            ]
        );
        let encoded: Vec<_> = indices
            .chunks_exact(4)
            .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
            .collect();
        assert_eq!(encoded, [0, 1, 2, 0, 1, 0, 1, 2, 3]);
        for range in &ranges {
            let start = range.first_index as usize;
            for (offset, local) in encoded[start..start + range.index_count as usize]
                .iter()
                .enumerate()
            {
                assert_eq!(*local as usize + range.base_vertex as usize, start + offset);
            }
        }
    }

    #[test]
    fn colored_stream_preserves_order_colors_and_aspect_fit() {
        let lines = [
            Line {
                start: [0.0, 0.0],
                end: [320.0, 240.0],
                color: u32::from_le_bytes([255, 0, 64, 255]),
            },
            Line {
                start: [10.0, 20.0],
                end: [30.0, 40.0],
                color: u32::from_le_bytes([0, 255, 0, 255]),
            },
        ];
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        build_colored(
            &lines,
            Some([320.0, 240.0]),
            [1280, 720],
            &mut vertices,
            &mut indices,
        )
        .unwrap();
        assert_eq!(vertices.len(), 80 + 4 * 32);
        let read = |vertex: usize, component: usize| {
            let offset = 80 + vertex * 32 + component * 4;
            f32::from_le_bytes(vertices[offset..offset + 4].try_into().unwrap())
        };
        assert_eq!(
            [read(0, 0), read(0, 1), read(1, 0), read(1, 1)],
            [-0.75, 1.0, 0.75, -1.0]
        );
        assert_eq!(
            [read(0, 3), read(0, 4), read(0, 5), read(0, 6), read(0, 7)],
            [0.0, 1.0, 0.0, 64.0 / 255.0, 1.0]
        );
        assert_eq!(
            [read(2, 4), read(2, 5), read(2, 6), read(2, 7)],
            [0.0, 1.0, 0.0, 1.0]
        );
        assert_eq!(
            indices
                .chunks_exact(4)
                .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
                .collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
        build_colored(&[], None, [640, 480], &mut vertices, &mut indices).unwrap();
        assert_eq!(vertices.len(), 80);
        assert!(indices.is_empty());
        assert!(build_colored(&lines, None, [640, 480], &mut vertices, &mut indices).is_err());
    }

    #[test]
    fn colored_upload_budget_covers_the_last_admitted_line() {
        let line = Line {
            start: [0.0, 0.0],
            end: [1.0, 1.0],
            color: u32::MAX,
        };
        let mut lines = vec![line; MAX_LINES];
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        let extent = Some([1.0, 1.0]);
        build_colored(&lines, extent, [640, 480], &mut vertices, &mut indices).unwrap();
        assert_eq!(
            (vertices.len(), indices.len()),
            (COLORED_VERTEX_BUDGET, COLORED_INDEX_BUDGET)
        );
        assert_eq!(
            &indices[indices.len() - 4..],
            &((MAX_LINES * 2 - 1) as u32).to_le_bytes()
        );
        lines.push(line);
        assert!(build_colored(&lines, extent, [640, 480], &mut vertices, &mut indices).is_err());
    }

    #[test]
    fn triangles_are_packed_with_fitted_positions_depth_and_color() {
        use n64_headless_core::f3d_geometry::Vertex;
        let vertex = |x: f32, y: f32, z: f32, rgba: [u8; 4]| Vertex {
            uv: [0.0; 2],
            position: [x, y, z],
            rgba,
            inv_w: 1.0,
        };
        let triangle = [
            vertex(0.0, 0.0, 0.25, [255, 0, 0, 255]),
            vertex(320.0, 0.0, 0.5, [0, 255, 0, 255]),
            vertex(0.0, 240.0, 0.75, [0, 0, 255, 0]),
        ];
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        build_triangles(
            &[triangle],
            Some([320.0, 240.0]),
            [1280, 720],
            &mut vertices,
            &mut indices,
        )
        .unwrap();
        let float =
            |offset: usize| f32::from_le_bytes(vertices[offset..offset + 4].try_into().unwrap());
        assert_eq!(
            vertices.len(),
            COLORED_CAMERA_BYTES + 3 * COLORED_VERTEX_STRIDE
        );
        assert_eq!(indices.len(), 3 * COLORED_INDEX_STRIDE);
        // Aspect fit into 1280x720 leaves pillarboxes: x spans -0.75..0.75.
        let first = COLORED_CAMERA_BYTES;
        assert_eq!([float(first), float(first + 4)], [-0.75, 1.0]);
        assert_eq!([float(first + 8), float(first + 12)], [0.25, 0.0]);
        assert_eq!([float(first + 16), float(first + 20)], [1.0, 0.0]);
        let second = first + COLORED_VERTEX_STRIDE;
        assert_eq!([float(second), float(second + 8)], [0.75, 0.5]);
        let third = second + COLORED_VERTEX_STRIDE;
        assert_eq!([float(third + 4), float(third + 8)], [-1.0, 0.75]);
        assert_eq!(float(third + 24), 1.0);
        let order: Vec<u32> = indices
            .chunks_exact(4)
            .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
            .collect();
        assert_eq!(order, [0, 1, 2]);
        build_triangles(&[], None, [1280, 720], &mut vertices, &mut indices).unwrap();
        assert!(vertices.is_empty() && indices.is_empty());
    }

    #[test]
    fn oversized_triangle_frames_are_truncated_and_the_prime_draw_fills_the_stream() {
        use n64_headless_core::f3d_geometry::Vertex;
        let vertex = Vertex {
            uv: [0.0; 2],
            position: [1.0, 1.0, 0.5],
            rgba: [1; 4],
            inv_w: 1.0,
        };
        let triangles = vec![[vertex; 3]; MAX_TRIANGLES + 5];
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        build_triangles(
            &triangles,
            Some([320.0, 240.0]),
            [640, 480],
            &mut vertices,
            &mut indices,
        )
        .unwrap();
        assert_eq!(
            indices.len(),
            TRIANGLE_STREAM_CAPACITY * COLORED_INDEX_STRIDE
        );
        prime_triangle_stream(&mut vertices, &mut indices);
        assert_eq!(
            indices.len(),
            TRIANGLE_STREAM_CAPACITY * COLORED_INDEX_STRIDE
        );
        assert_eq!(TRIANGLE_STREAM_CAPACITY % 3, 0);
        assert!(indices.iter().all(|byte| *byte == 0));
        assert_eq!(vertices.len(), COLORED_CAMERA_BYTES + COLORED_VERTEX_STRIDE);
    }

    #[test]
    fn triangles_with_non_finite_positions_are_dropped_before_upload() {
        use n64_headless_core::f3d_geometry::Vertex;
        let good = Vertex {
            uv: [0.0; 2],
            position: [10.0, 10.0, 0.5],
            rgba: [9; 4],
            inv_w: 1.0,
        };
        let bad = Vertex {
            uv: [0.0; 2],
            position: [f32::NAN, 0.0, 0.5],
            rgba: [9; 4],
            inv_w: 1.0,
        };
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        build_triangles(
            &[[good; 3], [good, bad, good], [good; 3]],
            Some([320.0, 240.0]),
            [640, 480],
            &mut vertices,
            &mut indices,
        )
        .unwrap();
        assert_eq!(indices.len(), 6 * COLORED_INDEX_STRIDE);
        assert!(
            vertices[COLORED_CAMERA_BYTES..]
                .chunks_exact(4)
                .all(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()).is_finite())
        );
        let last = u32::from_le_bytes(indices[indices.len() - 4..].try_into().unwrap());
        assert_eq!(last, 5);
    }

    #[test]
    fn scanout_fills_and_centers_with_aspect_preserved() {
        let line = Line {
            start: [0.0, 0.0],
            end: [320.0, 240.0],
            color: 1,
        };
        let (mut vertices, mut indices, mut ranges) = (Vec::new(), Vec::new(), Vec::new());
        for (output, expected) in [
            ([640, 480], [-1.0, 1.0, 1.0, -1.0]),
            ([1280, 720], [-0.75, 1.0, 0.75, -1.0]),
            ([480, 640], [-1.0, 0.5625, 1.0, -0.5625]),
        ] {
            build(
                &[line],
                Some([320.0, 240.0]),
                output,
                &mut vertices,
                &mut indices,
                &mut ranges,
            )
            .unwrap();
            let coord = |point: usize, component: usize| {
                let offset = (3 + point) * 12 + component * 4;
                f32::from_le_bytes(vertices[offset..offset + 4].try_into().unwrap())
            };
            assert_eq!(
                [coord(0, 0), coord(0, 1), coord(1, 0), coord(1, 1)],
                expected
            );
        }
        assert!(
            build(
                &[line],
                None,
                [640, 480],
                &mut vertices,
                &mut indices,
                &mut ranges
            )
            .is_err()
        );
        assert!(
            build(
                &[line],
                Some([320.0, 240.0]),
                [0, 480],
                &mut vertices,
                &mut indices,
                &mut ranges
            )
            .is_err()
        );
        assert!(
            build(
                &[],
                None,
                [640, 480],
                &mut vertices,
                &mut indices,
                &mut ranges
            )
            .is_ok()
        );
    }

    #[test]
    fn alternating_colors_do_not_duplicate_vertex_prefixes() {
        let lines: Vec<_> = (0..1000)
            .map(|index| Line {
                start: [index as f32, 0.0],
                end: [index as f32, 1.0],
                color: index % 2,
            })
            .collect();
        let (mut vertices, mut indices, mut ranges) = (Vec::new(), Vec::new(), Vec::new());
        build(
            &lines,
            Some([640.0, 480.0]),
            [640, 480],
            &mut vertices,
            &mut indices,
            &mut ranges,
        )
        .unwrap();
        assert_eq!(ranges.len(), 1000);
        let mut copied_vertices = 0usize;
        for range in &ranges {
            let start = range.first_index as usize * 4;
            let end = start + range.index_count as usize * 4;
            let max_index = indices[start..end]
                .chunks_exact(4)
                .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
                .max()
                .unwrap();
            assert_eq!(range.base_vertex as u32, range.first_index);
            copied_vertices += max_index as usize + 1;
        }
        assert_eq!(copied_vertices, lines.len() * 2);
        assert_eq!(batch_end(0, ranges.len()), 339);
        assert_eq!(batch_end(339, ranges.len()), 679);
        build_colored(
            &lines,
            Some([640.0, 480.0]),
            [640, 480],
            &mut vertices,
            &mut indices,
        )
        .unwrap();
        assert_eq!(vertices.len(), 80 + lines.len() * 2 * 32);
        assert_eq!(indices.len(), lines.len() * 2 * 4);
    }
}
