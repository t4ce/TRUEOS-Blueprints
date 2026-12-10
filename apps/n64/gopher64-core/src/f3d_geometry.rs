//! High-level Fast3D vertex stage: turns the matrices, vertices, lights and
//! triangle commands of a display list into screen-space triangles, the way
//! the RSP microcode would hand them to the RDP. It follows the F3D command
//! layouts only; F3DEX differs. Textures, fog and blending are not modeled.

pub const GEOMETRY_ZBUFFER: u32 = 0x0000_0001;
pub const GEOMETRY_SHADE: u32 = 0x0000_0004;
pub const GEOMETRY_SHADING_SMOOTH: u32 = 0x0000_0200;
pub const GEOMETRY_CULL_FRONT: u32 = 0x0000_1000;
pub const GEOMETRY_CULL_BACK: u32 = 0x0000_2000;
pub const GEOMETRY_LIGHTING: u32 = 0x0002_0000;

const OTHER_MODE_Z_COMPARE: u32 = 0x10;
const OTHER_MODE_CVG_X_ALPHA: u32 = 0x1000;
const OTHER_MODE_ALPHA_COMPARE: u32 = 0x3;
const MATRIX_STACK_LIMIT: usize = 32;
const VERTEX_CACHE: usize = 32;
const MAX_LIGHTS: usize = 8;
const NEAR_W: f32 = 1.0e-4;
const GRAY: [u8; 4] = [128, 128, 128, 255];

/// Marks a triangle that samples no texture.
pub const NO_TEXTURE: u16 = u16::MAX;

/// The tile `G_TEXTURE` selected, as far as texture coordinates need it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextureBinding {
    pub id: u16,
    pub width: f32,
    pub height: f32,
    /// `G_TEXTURE` scales, 1.0 being 0xffff.
    pub scale: [f32; 2],
    /// Tile origin in texels.
    pub origin: [f32; 2],
}

pub type Matrix = [[f32; 4]; 4];

const IDENTITY: Matrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vertex {
    /// Texel position divided by the tile size, unwrapped: wrapping, mirroring
    /// and clamping are left to the sampler. Zero when untextured.
    pub uv: [f32; 2],
    /// Screen pixels with y down, and depth in 0..1 (0 nearest).
    pub position: [f32; 3],
    pub rgba: [u8; 4],
    /// One over the clip-space w: interpolates linearly across the screen, and
    /// divides the texture coordinates for perspective-correct sampling. One
    /// for geometry without perspective.
    pub inv_w: f32,
}

pub type Triangle = [Vertex; 3];

#[derive(Clone, Copy, Debug, Default)]
struct Light {
    color: [f32; 3],
    direction: [f32; 3],
}

#[derive(Clone, Copy, Debug, Default)]
struct Cached {
    clip: [f32; 4],
    color: [f32; 4],
    /// Raw S10.5 texture coordinates from the vertex.
    st: [f32; 2],
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    Shade,
    Primitive,
    Environment,
    Texture,
}

#[derive(Clone, Copy, Debug)]
struct Rect {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

/// A clip-space or screen-space point with attributes interpolated linearly.
#[derive(Clone, Copy, Debug)]
struct Point {
    position: [f32; 4],
    color: [f32; 4],
    uv: [f32; 2],
}

impl Point {
    fn lerp(self, other: Self, t: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Self {
            position: std::array::from_fn(|i| mix(self.position[i], other.position[i])),
            color: std::array::from_fn(|i| mix(self.color[i], other.color[i])),
            uv: std::array::from_fn(|i| mix(self.uv[i], other.uv[i])),
        }
    }
}

pub struct Geometry {
    modelview: Vec<Matrix>,
    projection: Matrix,
    viewport_scale: [f32; 3],
    viewport_translate: [f32; 3],
    mode: u32,
    lights: [Light; MAX_LIGHTS + 1],
    light_count: usize,
    cache: [Cached; VERTEX_CACHE],
    /// Cache slots written since the display list started.
    loaded: u32,
    primitive: [u8; 4],
    environment: [u8; 4],
    combine: [u32; 2],
    scissor: Rect,
    /// RDP other-modes low word: bit 4 is depth compare, bit 5 depth update.
    other_mode_low: u32,
    /// Set while the bound tile decoded; vertices then carry coordinates.
    pub texture: Option<TextureBinding>,
    /// Sign of the screen-space winding that counts as the front face; `None`
    /// disables culling.
    pub front_positive: Option<bool>,
    /// Clip triangles to the RDP scissor rectangle, as the display needs.
    pub clip_to_scissor: bool,
    /// Guard band in units of w; triangles are clipped to |x|, |y| <= ratio * w.
    pub clip_ratio: f32,
    pub culled: u32,
    pub rejected: u32,
    /// Rejections by cause: bad vertex index, outside the frustum, behind the
    /// near plane, degenerate, outside the scissor, texture-dependent alpha.
    pub reasons: [u32; 6],
}

impl Default for Geometry {
    fn default() -> Self {
        Self {
            modelview: vec![IDENTITY],
            projection: IDENTITY,
            viewport_scale: [160.0, 120.0, 0.5],
            viewport_translate: [160.0, 120.0, 0.5],
            mode: 0,
            lights: [Light::default(); MAX_LIGHTS + 1],
            light_count: 0,
            cache: [Cached::default(); VERTEX_CACHE],
            loaded: 0,
            primitive: GRAY,
            environment: GRAY,
            combine: [0; 2],
            other_mode_low: 0,
            texture: None,
            scissor: Rect {
                left: 0.0,
                top: 0.0,
                right: 320.0,
                bottom: 240.0,
            },
            front_positive: Some(false),
            clip_to_scissor: true,
            clip_ratio: 1.0,
            culled: 0,
            rejected: 0,
            reasons: [0; 6],
        }
    }
}

fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..4).map(|k| a[i][k] * b[k][j]).sum()))
}

fn signed_half(word: u32, high: bool) -> i32 {
    i32::from(if high {
        (word >> 16) as i16
    } else {
        word as i16
    })
}

/// Decodes the 16 words of an RDRAM `Mtx`: eight words of integer halves,
/// then eight of fractions, two columns per word.
pub fn decode_matrix(words: &[u32; 16]) -> Matrix {
    std::array::from_fn(|row| {
        std::array::from_fn(|column| {
            let word = row * 2 + column / 2;
            let high = column % 2 == 0;
            let integer = signed_half(words[word], high);
            let fraction = if high {
                words[8 + word] >> 16
            } else {
                words[8 + word] & 0xffff
            };
            integer as f32 + fraction as f32 / 65536.0
        })
    })
}

impl Geometry {
    pub fn load_matrix(&mut self, params: u32, matrix: Matrix) {
        const PROJECTION: u32 = 0x01;
        const LOAD: u32 = 0x02;
        const PUSH: u32 = 0x04;
        if params & PROJECTION != 0 {
            self.projection = if params & LOAD != 0 {
                matrix
            } else {
                multiply(&matrix, &self.projection)
            };
            return;
        }
        if params & PUSH != 0 && self.modelview.len() < MATRIX_STACK_LIMIT {
            let top = *self.modelview.last().expect("stack is never empty");
            self.modelview.push(top);
        }
        let top = self.modelview.last_mut().expect("stack is never empty");
        *top = if params & LOAD != 0 {
            matrix
        } else {
            multiply(&matrix, top)
        };
    }

    pub fn pop_matrices(&mut self, count: usize) {
        let keep = self.modelview.len().saturating_sub(count).max(1);
        self.modelview.truncate(keep);
    }

    /// Words of a `Vp`: scale and translate as four s16 each, 2 fractional bits.
    pub fn set_viewport(&mut self, words: &[u32; 4]) {
        let value = |word: u32, high: bool| signed_half(word, high) as f32 / 4.0;
        self.viewport_scale = [
            value(words[0], true),
            value(words[0], false),
            value(words[1], true),
        ];
        self.viewport_translate = [
            value(words[2], true),
            value(words[2], false),
            value(words[3], true),
        ];
    }

    pub fn set_geometry_mode(&mut self, set: u32, clear: u32) {
        self.mode = (self.mode | set) & !clear;
    }

    pub fn set_light_count(&mut self, count: usize) {
        self.light_count = count.min(MAX_LIGHTS);
    }

    /// `slot` 0.. are directional lights; the ambient light follows them.
    pub fn set_light(&mut self, slot: usize, words: &[u32; 4]) {
        let Some(light) = self.lights.get_mut(slot) else {
            return;
        };
        let byte = |word: u32, shift: u32| (word >> shift) as u8;
        light.color = [
            f32::from(byte(words[0], 24)) / 255.0,
            f32::from(byte(words[0], 16)) / 255.0,
            f32::from(byte(words[0], 8)) / 255.0,
        ];
        light.direction = [
            f32::from(byte(words[2], 24) as i8) / 127.0,
            f32::from(byte(words[2], 16) as i8) / 127.0,
            f32::from(byte(words[2], 8) as i8) / 127.0,
        ];
    }

    /// RDP other-modes low word as set so far.
    pub fn other_mode_low(&self) -> u32 {
        self.other_mode_low
    }

    /// `G_SETOTHERMODE_L`: replaces `len` bits at `shift` with the data word.
    pub fn set_other_mode_low(&mut self, command: u32, data: u32) {
        let shift = (command >> 8) & 0xff;
        let length = command & 0xff;
        if shift >= 32 || length == 0 || length > 32 {
            return;
        }
        let mask = if length == 32 {
            u32::MAX
        } else {
            ((1u32 << length) - 1) << shift
        };
        self.other_mode_low = (self.other_mode_low & !mask) | (data & mask);
    }

    /// The combiner as currently set, with the constants it reads.
    pub fn combiner(&self, two_cycle: bool) -> crate::f3d_combiner::Combiner {
        crate::f3d_combiner::Combiner {
            words: self.combine,
            primitive: self.primitive,
            environment: self.environment,
            two_cycle,
        }
    }

    pub fn set_primitive_color(&mut self, rgba: u32) {
        self.primitive = rgba.to_be_bytes();
    }

    pub fn set_environment_color(&mut self, rgba: u32) {
        self.environment = rgba.to_be_bytes();
    }

    pub fn set_combine(&mut self, words: [u32; 2]) {
        self.combine = words;
    }

    pub fn set_scissor(&mut self, words: [u32; 2]) {
        let field = |word: u32, shift: u32| ((word >> shift) & 0xfff) as f32 / 4.0;
        self.scissor = Rect {
            left: field(words[0], 12),
            top: field(words[0], 0),
            right: field(words[1], 12),
            bottom: field(words[1], 0),
        };
    }

    fn color_source(&self) -> (Source, bool) {
        let [w0, w1] = self.combine;
        // Color inputs of both cycles: A, B, C and D codes.
        let fields = [
            (w0 >> 20) & 0xf,
            (w1 >> 28) & 0xf,
            (w0 >> 15) & 0x1f,
            (w1 >> 15) & 0x7,
            (w0 >> 5) & 0xf,
            (w1 >> 24) & 0xf,
            w0 & 0x1f,
            (w1 >> 6) & 0x7,
        ];
        let uses = |code: u32| fields.contains(&code);
        let texel = uses(1) || uses(2);
        // 4 is SHADE in every field; PRIMITIVE is 3 and ENVIRONMENT is 5.
        let source = if uses(4) {
            Source::Shade
        } else if uses(3) && !texel {
            Source::Primitive
        } else if uses(5) && !texel {
            Source::Environment
        } else {
            Source::Texture
        };
        (source, texel)
    }

    /// Transforms `count` 16-byte vertices (four big-endian words each) into
    /// cache slots starting at `first`.
    pub fn load_vertices(&mut self, first: usize, vertices: &[[u32; 4]]) {
        let top = *self.modelview.last().expect("stack is never empty");
        let mp = multiply(&top, &self.projection);
        let lighting = self.mode & GEOMETRY_LIGHTING != 0;
        for (offset, words) in vertices.iter().enumerate() {
            let index = (first + offset) % VERTEX_CACHE;
            self.loaded |= 1 << index;
            let Some(slot) = self.cache.get_mut(index) else {
                continue;
            };
            let position = [
                signed_half(words[0], true) as f32,
                signed_half(words[0], false) as f32,
                signed_half(words[1], true) as f32,
            ];
            slot.clip = std::array::from_fn(|column| {
                position[0] * mp[0][column]
                    + position[1] * mp[1][column]
                    + position[2] * mp[2][column]
                    + mp[3][column]
            });
            let byte = |shift: u32| (words[3] >> shift) as u8;
            slot.st = [
                signed_half(words[2], true) as f32,
                signed_half(words[2], false) as f32,
            ];
            let alpha = f32::from(byte(0));
            slot.color = if lighting {
                let normal = [
                    f32::from(byte(24) as i8),
                    f32::from(byte(16) as i8),
                    f32::from(byte(8) as i8),
                ];
                let rotated: [f32; 3] = std::array::from_fn(|column| {
                    normal[0] * top[0][column]
                        + normal[1] * top[1][column]
                        + normal[2] * top[2][column]
                });
                let length = rotated
                    .iter()
                    .map(|v| v * v)
                    .sum::<f32>()
                    .sqrt()
                    .max(1.0e-6);
                let mut color = self.lights[self.light_count].color;
                for light in &self.lights[..self.light_count] {
                    let dot = rotated
                        .iter()
                        .zip(light.direction)
                        .map(|(n, d)| n * d)
                        .sum::<f32>()
                        / length;
                    if dot > 0.0 {
                        for (channel, value) in color.iter_mut().zip(light.color) {
                            *channel += value * dot;
                        }
                    }
                }
                [
                    color[0].min(1.0) * 255.0,
                    color[1].min(1.0) * 255.0,
                    color[2].min(1.0) * 255.0,
                    alpha,
                ]
            } else {
                [
                    f32::from(byte(24)),
                    f32::from(byte(16)),
                    f32::from(byte(8)),
                    alpha,
                ]
            };
        }
    }

    /// Appends the visible part of one triangle to `out`.
    pub fn triangle(
        &mut self,
        indices: [usize; 3],
        out: &mut Vec<Triangle>,
        tested: &mut Vec<bool>,
        textures: &mut Vec<u16>,
    ) {
        // A slot nothing has loaded holds no vertex; real hardware would read
        // stale data, so such triangles are dropped.
        let [a, b, c] = indices.map(|index| {
            (index < VERTEX_CACHE && self.loaded & (1 << index) != 0).then(|| self.cache[index])
        });
        let (Some(a), Some(b), Some(c)) = (a, b, c) else {
            self.rejected += 1;
            self.reasons[0] += 1;
            return;
        };
        let (source, texel) = self.color_source();
        // Without the texture its alpha is unknown: cutouts and translucent
        // layers would draw as opaque plates, so they are left out instead.
        let alpha_from_texture =
            self.other_mode_low & (OTHER_MODE_CVG_X_ALPHA | OTHER_MODE_ALPHA_COMPARE) != 0;
        let translucent = (self.other_mode_low >> 10) & 3 == 2;
        // A bound texture supplies the alpha these modes depend on.
        if self.texture.is_none() && (translucent || (texel && alpha_from_texture)) {
            self.rejected += 1;
            self.reasons[5] += 1;
            return;
        }
        let flat = self.mode & GEOMETRY_SHADING_SMOOTH == 0;
        let shade = |vertex: &Cached, first: &Cached| -> [f32; 4] {
            // A textured triangle keeps the raw vertex shade: the combiner
            // decides per pixel what to do with it.
            if self.texture.is_some() {
                return if flat { first.color } else { vertex.color };
            }
            match source {
                Source::Shade if flat => first.color,
                Source::Shade => vertex.color,
                Source::Primitive => self.primitive.map(f32::from),
                Source::Environment => self.environment.map(f32::from),
                Source::Texture => GRAY.map(f32::from),
            }
        };
        let binding = self.texture;
        let points = [a, b, c].map(|v| Point {
            position: v.clip,
            color: shade(&v, &a),
            uv: binding.map_or([0.0; 2], |t| {
                [
                    (v.st[0] * t.scale[0] / 32.0 - t.origin[0]) / t.width,
                    (v.st[1] * t.scale[1] / 32.0 - t.origin[1]) / t.height,
                ]
            }),
        });
        if (0..3).any(|axis| {
            points.iter().all(|p| p.position[axis] < -p.position[3])
                || points.iter().all(|p| p.position[axis] > p.position[3])
        }) {
            self.rejected += 1;
            self.reasons[1] += 1;
            return;
        }
        // Clip against the near plane and w > 0 before dividing.
        let mut polygon: Vec<Point> = points.to_vec();
        polygon = clip(&polygon, |p| p.position[2] + p.position[3]);
        polygon = clip(&polygon, |p| p.position[3] - NEAR_W);
        if self.clip_ratio.is_finite() {
            let ratio = self.clip_ratio;
            polygon = clip(&polygon, |p| p.position[0] + ratio * p.position[3]);
            polygon = clip(&polygon, |p| ratio * p.position[3] - p.position[0]);
            polygon = clip(&polygon, |p| p.position[1] + ratio * p.position[3]);
            polygon = clip(&polygon, |p| ratio * p.position[3] - p.position[1]);
        }
        if polygon.len() < 3 {
            self.rejected += 1;
            self.reasons[2] += 1;
            return;
        }
        let screen: Vec<Point> = polygon
            .iter()
            .map(|p| {
                let w = p.position[3];
                let x = p.position[0] / w;
                let y = p.position[1] / w;
                let z = p.position[2] / w;
                Point {
                    position: [
                        self.viewport_translate[0] + x * self.viewport_scale[0],
                        self.viewport_translate[1] - y * self.viewport_scale[1],
                        ((z * self.viewport_scale[2] + self.viewport_translate[2])
                            / (self.viewport_scale[2] + self.viewport_translate[2]).max(1.0e-6))
                        .clamp(0.0, 1.0),
                        1.0 / w,
                    ],
                    color: p.color,
                    uv: p.uv,
                }
            })
            .collect();
        let area: f32 = (0..screen.len())
            .map(|i| {
                let p = screen[i].position;
                let q = screen[(i + 1) % screen.len()].position;
                p[0] * q[1] - q[0] * p[1]
            })
            .sum();
        if area.abs() < 1.0e-6 {
            self.rejected += 1;
            self.reasons[3] += 1;
            return;
        }
        let front = self.front_positive.map(|positive| (area > 0.0) == positive);
        if front.is_some_and(|front| {
            (front && self.mode & GEOMETRY_CULL_FRONT != 0)
                || (!front && self.mode & GEOMETRY_CULL_BACK != 0)
        }) {
            self.culled += 1;
            return;
        }
        let Rect {
            left,
            top,
            right,
            bottom,
        } = self.scissor;
        let mut polygon = screen;
        if self.clip_to_scissor {
            polygon = clip(&polygon, |p| p.position[0] - left);
            polygon = clip(&polygon, |p| right - p.position[0]);
            polygon = clip(&polygon, |p| p.position[1] - top);
            polygon = clip(&polygon, |p| bottom - p.position[1]);
        }
        if polygon.len() < 3 {
            self.rejected += 1;
            self.reasons[4] += 1;
            return;
        }
        let vertex = |p: &Point| Vertex {
            inv_w: p.position[3],
            uv: p.uv,
            position: [p.position[0], p.position[1], p.position[2]],
            rgba: p
                .color
                .map(|channel| channel.clamp(0.0, 255.0).round() as u8),
        };
        let depth_tested = self.other_mode_low & OTHER_MODE_Z_COMPARE != 0;
        for pair in polygon[1..].windows(2) {
            out.push([vertex(&polygon[0]), vertex(&pair[0]), vertex(&pair[1])]);
            tested.push(depth_tested);
            textures.push(binding.map_or(NO_TEXTURE, |t| t.id));
        }
    }
}

/// Gives triangles drawn without a depth compare a depth that reproduces their
/// painter order next to the depth-tested ones. The GPU draw has one depth
/// test for everything, so backdrops (drawn before any tested triangle) are
/// pushed to the far plane in draw order and overlays (drawn after) to the near
/// plane in draw order, later meaning nearer.
pub fn painter_depth(triangles: &mut [Triangle], tested: &[bool]) {
    const STEP: f32 = 5.0e-7;
    let first_tested = tested.iter().position(|&t| t).unwrap_or(tested.len());
    let overlays = tested[first_tested..].iter().filter(|&&t| !t).count();
    let (mut backdrop, mut overlay) = (0usize, 0usize);
    for (index, triangle) in triangles.iter_mut().enumerate() {
        if tested[index] {
            continue;
        }
        let z = if index < first_tested {
            backdrop += 1;
            1.0 - backdrop as f32 * STEP
        } else {
            overlay += 1;
            (overlays - overlay + 1) as f32 * STEP
        };
        for vertex in triangle.iter_mut() {
            vertex.position[2] = z.clamp(0.0, 1.0);
        }
    }
}

/// Keeps the part of a convex polygon where `distance` is non-negative.
fn clip(polygon: &[Point], distance: impl Fn(&Point) -> f32) -> Vec<Point> {
    let mut out = Vec::with_capacity(polygon.len() + 1);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn vertex(x: i16, y: i16, z: i16, color: [u8; 4]) -> [u32; 4] {
        [
            (u32::from(x as u16) << 16) | u32::from(y as u16),
            u32::from(z as u16) << 16,
            0,
            u32::from_be_bytes(color),
        ]
    }

    fn shaded() -> Geometry {
        let mut geometry = Geometry::default();
        // SHADE only: A, B and C are zero and D is SHADE in both cycles.
        geometry.set_combine([
            (15 << 20) | (31 << 15) | (15 << 5) | 31,
            (15 << 28) | (15 << 24) | (4 << 15) | (4 << 6),
        ]);
        geometry.set_geometry_mode(GEOMETRY_SHADING_SMOOTH, 0);
        geometry
    }

    #[test]
    fn matrix_words_decode_integer_and_fraction_halves() {
        let mut words = [0u32; 16];
        words[0] = 0x0001_0000; // m[0][0] = 1
        words[1] = 0x0003_fffe; // integer parts: m[0][2] = 3, m[0][3] = -2
        words[8 + 1] = 0x8000_0000; // fraction of m[0][2] = 0.5
        let matrix = decode_matrix(&words);
        assert_eq!(matrix[0][0], 1.0);
        assert_eq!(matrix[0][2], 3.5);
        assert_eq!(matrix[0][3], -2.0);
    }

    #[test]
    fn identity_transform_maps_through_the_viewport_with_depth_and_color() {
        let mut geometry = shaded();
        let red = [255, 0, 0, 255];
        geometry.load_vertices(
            0,
            &[
                vertex(0, 0, 0, red),
                vertex(1, 0, 0, [0, 255, 0, 255]),
                vertex(0, 1, 0, [0, 0, 255, 255]),
            ],
        );
        let mut out = Vec::new();
        geometry.triangle([0, 1, 2], &mut out, &mut Vec::new(), &mut Vec::new());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0][0].position, [160.0, 120.0, 0.5]);
        assert_eq!(out[0][1].position, [320.0, 120.0, 0.5]);
        assert_eq!(out[0][2].position, [160.0, 0.0, 0.5]);
        assert_eq!(out[0][0].rgba, red);
        assert_eq!(out[0][2].rgba, [0, 0, 255, 255]);
    }

    #[test]
    fn culling_follows_the_geometry_mode_and_winding() {
        let mut geometry = shaded();
        geometry.load_vertices(
            0,
            &[
                vertex(0, 0, 0, [9; 4]),
                vertex(1, 0, 0, [9; 4]),
                vertex(0, 1, 0, [9; 4]),
            ],
        );
        let mut out = Vec::new();
        geometry.triangle([0, 1, 2], &mut out, &mut Vec::new(), &mut Vec::new());
        let p = &out[0];
        let area = (p[1].position[0] - p[0].position[0]) * (p[2].position[1] - p[0].position[1])
            - (p[2].position[0] - p[0].position[0]) * (p[1].position[1] - p[0].position[1]);
        out.clear();
        geometry.set_geometry_mode(GEOMETRY_CULL_BACK, 0);
        geometry.front_positive = Some(area > 0.0);
        geometry.triangle([0, 1, 2], &mut out, &mut Vec::new(), &mut Vec::new());
        assert_eq!((out.len(), geometry.culled), (1, 0));
        geometry.front_positive = Some(area <= 0.0);
        geometry.triangle([0, 1, 2], &mut out, &mut Vec::new(), &mut Vec::new());
        assert_eq!((out.len(), geometry.culled), (1, 1));
    }

    #[test]
    fn near_plane_and_scissor_clip_without_losing_the_visible_part() {
        let mut geometry = shaded();
        // A projection that copies z into w: perspective with w = z.
        let mut projection = IDENTITY;
        projection[2][3] = 1.0;
        projection[3][3] = 0.0;
        geometry.load_matrix(0x03, projection);
        geometry.load_vertices(
            0,
            &[
                vertex(0, 0, 2, [200; 4]),
                vertex(100, 0, 2, [200; 4]),
                vertex(0, 100, -2, [200; 4]),
            ],
        );
        let mut out = Vec::new();
        geometry.triangle([0, 1, 2], &mut out, &mut Vec::new(), &mut Vec::new());
        assert!(!out.is_empty());
        assert!(out.iter().flatten().all(|v| v.position[0] >= 0.0
            && v.position[0] <= 320.0
            && v.position[1] >= 0.0
            && v.position[1] <= 240.0));
    }

    #[test]
    fn untested_triangles_keep_painter_order_around_the_tested_ones() {
        let flat = |z: f32| {
            [Vertex {
                uv: [0.0; 2],
                position: [0.0, 0.0, z],
                rgba: [0; 4],
                inv_w: 1.0,
            }; 3]
        };
        // backdrop, backdrop, tested, overlay, overlay
        let mut triangles = vec![flat(0.2), flat(0.2), flat(0.5), flat(0.2), flat(0.2)];
        painter_depth(&mut triangles, &[false, false, true, false, false]);
        let z: Vec<f32> = triangles.iter().map(|t| t[0].position[2]).collect();
        assert!(z[0] > z[1] && z[1] < 1.0 && z[1] > 0.5);
        assert_eq!(z[2], 0.5);
        assert!(z[3] > z[4] && z[3] < 0.5 && z[4] > 0.0);
    }

    #[test]
    fn other_mode_low_replaces_only_the_addressed_bits() {
        let mut geometry = Geometry::default();
        // Render mode field: shift 3, length 29, with depth compare and update.
        geometry.set_other_mode_low((3 << 8) | 29, 0x30);
        assert_eq!(geometry.other_mode_low & 0x30, 0x30);
        geometry.set_other_mode_low((4 << 8) | 1, 0);
        assert_eq!(geometry.other_mode_low & 0x30, 0x20);
    }

    #[test]
    fn lights_add_ambient_and_clamped_diffuse() {
        let mut geometry = Geometry::default();
        geometry.set_geometry_mode(GEOMETRY_LIGHTING | GEOMETRY_SHADING_SMOOTH, 0);
        geometry.set_light_count(1);
        geometry.set_light(0, &[0xff80_0000, 0, 0x007f_0000, 0]); // dir +y
        geometry.set_light(1, &[0x2020_2000, 0, 0, 0]); // ambient
        // Normal +y: the second byte of the last word.
        geometry.load_vertices(0, &[[0, 0, 0, 0x007f_00ff]]);
        let color = geometry.cache[0].color;
        assert!((color[0] - 255.0).abs() < 1.0);
        assert!(color[1] > 100.0 && color[1] < 200.0);
        assert!(color[2] > 31.5 && color[2] < 40.0);
    }
}
