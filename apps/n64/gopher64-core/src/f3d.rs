//! Read-only observer for Fast3D (F3D) display lists.
//!
//! Walks a graphics task's display list in RDRAM when the RSP starts and
//! records what the microcode is about to be fed: matrices, vertex blocks and
//! triangle counts. Nothing here changes emulation. Vertex, matrix and display
//! list addresses are resolved through the segment table the list itself sets.

use crate::f3d_geometry::{
    Geometry, NO_TEXTURE, TextureBinding, Triangle, Vertex, decode_matrix, painter_depth,
};
use crate::f3d_texture::{Texture, TextureState};

pub const TASK_OFFSET: usize = 0xFC0;
const TASK_TYPE_GRAPHICS: u32 = 1;
const TASK_FLAG_YIELDED: u32 = 1;

const MAX_COMMANDS_PER_TASK: u32 = 1 << 20;
const MAX_CALL_DEPTH: usize = 18;
const MAX_RECORDS: usize = 1 << 16;
const MAX_MESH_TRIANGLES: usize = 1 << 17;
const MAX_FRAME_TEXTURES: usize = 256;
const RDRAM_ADDRESS_MASK: u32 = 0x00ff_ffff;

const G_MTX: u8 = 0x01;
const G_MOVEMEM: u8 = 0x03;
const G_VTX: u8 = 0x04;
const G_DL: u8 = 0x06;
const G_QUAD: u8 = 0xb5;
const G_CLEARGEOMETRYMODE: u8 = 0xb6;
const G_SETGEOMETRYMODE: u8 = 0xb7;
const G_ENDDL: u8 = 0xb8;
const G_MOVEWORD: u8 = 0xbc;
const G_POPMTX: u8 = 0xbd;
const G_TRI1: u8 = 0xbf;
const G_RDP_FIRST: u8 = 0xc0;

const G_MW_SEGMENT: u32 = 0x06;
const G_MV_VIEWPORT: u32 = 0x80;
const G_MV_LIGHT0: u32 = 0x86;
const G_MV_LIGHT_LAST: u32 = 0x94;
const G_MW_NUMLIGHT: u32 = 0x02;
const G_SETSCISSOR: u8 = 0xed;
const G_SETPRIMCOLOR: u8 = 0xfa;
const G_SETENVCOLOR: u8 = 0xfb;
const G_SETCOMBINE: u8 = 0xfc;
const G_SETFILLCOLOR: u8 = 0xf7;
const G_FILLRECT: u8 = 0xf6;
const G_SETCIMG: u8 = 0xff;
const G_SETZIMG: u8 = 0xfe;

const MTX_PROJECTION: u32 = 0x01;
const MTX_LOAD: u32 = 0x02;
const MTX_PUSH: u32 = 0x04;

pub const VERTEX_BYTES: u32 = 16;
pub const MATRIX_BYTES: u32 = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MatrixLoad {
    pub address: u32,
    pub hash: u64,
    pub projection: bool,
    pub load: bool,
    pub push: bool,
    pub params: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VertexBlock {
    pub address: u32,
    pub count: u32,
    pub hash: u64,
}

/// Settings kept across `take`s of the frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    /// Which screen-space winding is front facing; `None` disables culling.
    pub front_positive: Option<bool>,
    /// Clip triangles to the RDP scissor rectangle.
    pub clip_to_scissor: bool,
    /// Guard band in units of w; `f32::INFINITY` disables x/y clipping.
    pub clip_ratio: f32,
    /// Decode the tiles triangles sample into `Frame::textures`. Off by
    /// default: nothing consumes them yet, and decoding costs about 0.3 ms a frame.
    pub textures: bool,
    /// Draw `G_FILLRECT` fills of the color image as flat rectangles: screen
    /// clears and flat backgrounds. Fills of the depth image are never drawn.
    pub fills: bool,
    /// Count commands per opcode into `Frame::opcode_counts`, for probes.
    pub count_opcodes: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            front_positive: Some(false),
            clip_to_scissor: true,
            clip_ratio: 1.0,
            textures: false,
            fills: false,
            count_opcodes: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub tasks: u32,
    pub ucode: Vec<u64>,
    pub commands: u32,
    pub rdp_commands: u32,
    pub display_lists: u32,
    pub triangles: u32,
    pub quads: u32,
    pub pops: u32,
    pub viewports: Vec<u64>,
    pub matrices: Vec<MatrixLoad>,
    pub vertices: Vec<VertexBlock>,
    pub unresolved: u32,
    pub unknown_opcodes: u32,
    pub truncated: bool,
    /// Screen-space triangles the RSP would have sent to the RDP, in order.
    pub mesh: Vec<Triangle>,
    /// Index into `textures` for each mesh triangle, `NO_TEXTURE` for none.
    pub mesh_texture: Vec<u16>,
    /// The RDP other-modes low word in force for each mesh triangle (render
    /// mode: depth, alpha compare, blending).
    pub mesh_mode: Vec<u32>,
    /// Combiner of each mesh triangle, an index into `combiners`.
    pub mesh_combiner: Vec<u16>,
    pub combiners: Vec<crate::f3d_combiner::Combiner>,
    /// Textures the mesh samples, deduplicated by content within the frame.
    pub textures: Vec<Texture>,
    pub culled: u32,
    pub rejected: u32,
    pub reasons: [u32; 6],
    /// Commands seen per opcode (256 entries) when `Config::count_opcodes` is on.
    pub opcode_counts: Vec<u32>,
    pub config: Config,
}

pub fn read_word(rdram: &[u8], address: u32) -> Option<u32> {
    let start = (address & RDRAM_ADDRESS_MASK) as usize & !3;
    let bytes = rdram.get(start..start + 4)?;
    Some(u32::from_ne_bytes(bytes.try_into().ok()?))
}

fn hash_words(rdram: &[u8], address: u32, bytes: u32) -> Option<u64> {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for offset in (0..bytes).step_by(4) {
        for byte in read_word(rdram, address.wrapping_add(offset))?.to_be_bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    Some(hash)
}

struct Walker<'a> {
    rdram: &'a [u8],
    segments: [u32; 16],
    budget: u32,
    geometry: Geometry,
    tested: Vec<bool>,
    texture_state: TextureState,
    /// Texture binding must be recomputed before the next triangle.
    texture_dirty: bool,
    decode_textures: bool,
    count_opcodes: bool,
    draw_fills: bool,
    fill_color: u32,
    color_image: u32,
    /// Bits per pixel of the color image: 16 or 32.
    color_bits: u32,
    depth_image: u32,
}

impl Walker<'_> {
    /// `G_FILLRECT` in fill cycle onto the color image: two flat triangles.
    fn fill_rectangle(&mut self, [w0, w1]: [u32; 2], frame: &mut Frame) {
        if !self.draw_fills
            || self.texture_state.cycle_type() != 3
            || self.color_image == self.depth_image
            || frame.mesh.len() + 2 > MAX_MESH_TRIANGLES
        {
            return;
        }
        let rgba = if self.color_bits == 32 {
            self.fill_color.to_be_bytes()
        } else {
            // 5551, two pixels per word: the even one.
            let pixel = self.fill_color >> 16;
            let expand = |value: u32| ((value << 3) | (value >> 2)) as u8;
            [
                expand((pixel >> 11) & 31),
                expand((pixel >> 6) & 31),
                expand((pixel >> 1) & 31),
                255,
            ]
        };
        // Fill cycle includes the last pixel.
        let (x1, y1) = (
            ((w0 >> 12) & 0xfff) as f32 / 4.0 + 1.0,
            (w0 & 0xfff) as f32 / 4.0 + 1.0,
        );
        let (x0, y0) = (((w1 >> 12) & 0xfff) as f32 / 4.0, (w1 & 0xfff) as f32 / 4.0);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let corner = |x: f32, y: f32| Vertex {
            uv: [0.0; 2],
            position: [x, y, 0.0],
            rgba: [rgba[0], rgba[1], rgba[2], 255],
            inv_w: 1.0,
        };
        let (a, b, c, d) = (
            corner(x0, y0),
            corner(x1, y0),
            corner(x1, y1),
            corner(x0, y1),
        );
        let combiner = self.intern_combiner(frame, crate::f3d_combiner::Combiner::shade());
        for triangle in [[a, b, c], [a, c, d]] {
            frame.mesh.push(triangle);
            self.tested.push(false);
            frame.mesh_texture.push(NO_TEXTURE);
            frame.mesh_mode.push(0);
            frame.mesh_combiner.push(combiner);
        }
    }

    fn intern_combiner(&self, frame: &mut Frame, combiner: crate::f3d_combiner::Combiner) -> u16 {
        match frame.combiners.iter().position(|known| *known == combiner) {
            Some(index) => index as u16,
            None => {
                frame.combiners.push(combiner);
                (frame.combiners.len() - 1) as u16
            }
        }
    }

    /// `G_TEXRECT`: two triangles over the rectangle, sampling the tile in
    /// `w1` with the start coordinates and per-pixel steps of the two words that
    /// follow the command.
    fn texture_rectangle(
        &mut self,
        [w0, w1]: [u32; 2],
        start: u32,
        steps: u32,
        flip: bool,
        frame: &mut Frame,
    ) {
        if frame.mesh.len() + 2 > MAX_MESH_TRIANGLES {
            frame.truncated = true;
            return;
        }
        let tile_index = ((w1 >> 24) & 7) as usize;
        let Some(texture) = self.texture_state.decode_tile(self.rdram, tile_index) else {
            return;
        };
        let tile = self.texture_state.tiles[tile_index];
        let id = match frame
            .textures
            .iter()
            .position(|known| known.hash == texture.hash)
        {
            Some(index) => index,
            None if frame.textures.len() < MAX_FRAME_TEXTURES => {
                frame.textures.push(texture.clone());
                frame.textures.len() - 1
            }
            None => return,
        };
        // Copy and fill mode include the last pixel, and copy mode steps four
        // pixels per texel step.
        let cycle = self.texture_state.cycle_type();
        let extra = if cycle >= 2 { 1.0 } else { 0.0 };
        let divisor = if cycle == 2 { 4.0 } else { 1.0 };
        let (x1, y1) = (
            ((w0 >> 12) & 0xfff) as f32 / 4.0 + extra,
            (w0 & 0xfff) as f32 / 4.0 + extra,
        );
        let (x0, y0) = (((w1 >> 12) & 0xfff) as f32 / 4.0, (w1 & 0xfff) as f32 / 4.0);
        let (s0, t0) = (
            f32::from((start >> 16) as i16) / 32.0,
            f32::from(start as i16) / 32.0,
        );
        let (dsdx, dtdy) = (
            f32::from((steps >> 16) as i16) / 1024.0 / divisor,
            f32::from(steps as i16) / 1024.0,
        );
        let (width, height) = (texture.width as f32, texture.height as f32);
        // A rectangle has no shade; white makes shade-modulated combinations
        // plain decals.
        let color = [255; 4];
        let corner = |x: f32, y: f32| {
            let (dx, dy) = (x - x0, y - y0);
            let (s, t) = if flip {
                (s0 + dsdx * dy, t0 + dtdy * dx)
            } else {
                (s0 + dsdx * dx, t0 + dtdy * dy)
            };
            Vertex {
                uv: [
                    (s - tile.sl as f32 / 4.0) / width,
                    (t - tile.tl as f32 / 4.0) / height,
                ],
                position: [x, y, 0.0],
                rgba: color,
                inv_w: 1.0,
            }
        };
        let (a, b, c, d) = (
            corner(x0, y0),
            corner(x1, y0),
            corner(x1, y1),
            corner(x0, y1),
        );
        let combiner = self.combiner_index(frame);
        for triangle in [[a, b, c], [a, c, d]] {
            frame.mesh.push(triangle);
            self.tested.push(false);
            frame.mesh_texture.push(id as u16);
            frame.mesh_mode.push(self.geometry.other_mode_low());
            frame.mesh_combiner.push(combiner);
        }
    }

    /// Index of the current combiner in `frame.combiners`, added if new.
    fn combiner_index(&self, frame: &mut Frame) -> u16 {
        let cycle = self.texture_state.cycle_type();
        // Copy cycle bypasses the combiner: the texel goes out as it is.
        let combiner = if cycle == 2 {
            crate::f3d_combiner::Combiner::decal()
        } else {
            self.geometry.combiner(cycle == 1)
        };
        match frame.combiners.iter().position(|known| *known == combiner) {
            Some(index) => index as u16,
            None => {
                frame.combiners.push(combiner);
                (frame.combiners.len() - 1) as u16
            }
        }
    }

    /// Rebinds the tile `G_TEXTURE` selected, decoding it if it is new.
    fn bind_texture(&mut self, frame: &mut Frame) {
        self.texture_dirty = false;
        self.geometry.texture = None;
        let state = &self.texture_state;
        if !state.enabled || !self.decode_textures {
            return;
        }
        let Some(texture) = state.decode(self.rdram) else {
            return;
        };
        let tile = state.tiles[state.tile];
        let id = match frame
            .textures
            .iter()
            .position(|known| known.hash == texture.hash)
        {
            Some(index) => index,
            None if frame.textures.len() < MAX_FRAME_TEXTURES => {
                frame.textures.push(texture.clone());
                frame.textures.len() - 1
            }
            None => return,
        };
        self.geometry.texture = Some(TextureBinding {
            id: id as u16,
            width: texture.width as f32,
            height: texture.height as f32,
            scale: state.scale.map(|value| value as f32 / 65536.0),
            origin: [tile.sl as f32 / 4.0, tile.tl as f32 / 4.0],
        });
    }

    fn words<const N: usize>(&self, address: u32) -> Option<[u32; N]> {
        let mut out = [0u32; N];
        for (index, word) in out.iter_mut().enumerate() {
            *word = read_word(self.rdram, address.wrapping_add(index as u32 * 4))?;
        }
        Some(out)
    }

    fn resolve(&self, address: u32) -> u32 {
        let base = self.segments[((address >> 24) & 0xf) as usize];
        base.wrapping_add(address & RDRAM_ADDRESS_MASK) & RDRAM_ADDRESS_MASK
    }

    fn walk(&mut self, frame: &mut Frame, start: u32, depth: usize) {
        if depth > MAX_CALL_DEPTH {
            frame.truncated = true;
            return;
        }
        frame.display_lists += 1;
        let mut address = start;
        loop {
            if self.budget == 0 {
                frame.truncated = true;
                return;
            }
            self.budget -= 1;
            let (Some(w0), Some(w1)) = (
                read_word(self.rdram, address),
                read_word(self.rdram, address.wrapping_add(4)),
            ) else {
                frame.unresolved += 1;
                return;
            };
            address = address.wrapping_add(8);
            frame.commands += 1;
            let opcode = (w0 >> 24) as u8;
            if self.count_opcodes {
                if frame.opcode_counts.is_empty() {
                    frame.opcode_counts = vec![0; 256];
                }
                frame.opcode_counts[usize::from(opcode)] += 1;
            }
            match opcode {
                G_ENDDL => return,
                G_DL => {
                    let target = self.resolve(w1);
                    self.walk(frame, target, depth + 1);
                    if (w0 >> 16) & 0xff != 0 {
                        return;
                    }
                }
                G_MOVEWORD if w0 & 0xff == G_MW_SEGMENT => {
                    let segment = (((w0 >> 8) & 0xffff) / 4) as usize;
                    if let Some(slot) = self.segments.get_mut(segment) {
                        *slot = w1 & RDRAM_ADDRESS_MASK;
                    }
                }
                G_MOVEWORD if w0 & 0xff == G_MW_NUMLIGHT => {
                    self.geometry
                        .set_light_count((w1.wrapping_sub(0x8000_0000) / 32) as usize);
                }
                G_MTX => {
                    let params = (w0 >> 16) & 0xff;
                    let target = self.resolve(w1);
                    match hash_words(self.rdram, target, MATRIX_BYTES) {
                        Some(hash) if frame.matrices.len() < MAX_RECORDS => {
                            frame.matrices.push(MatrixLoad {
                                address: target,
                                hash,
                                projection: params & MTX_PROJECTION != 0,
                                load: params & MTX_LOAD != 0,
                                push: params & MTX_PUSH != 0,
                                params: params as u8,
                            })
                        }
                        Some(_) => frame.truncated = true,
                        None => frame.unresolved += 1,
                    }
                    if let Some(words) = self.words::<16>(target) {
                        self.geometry.load_matrix(params, decode_matrix(&words));
                    }
                }
                G_MOVEMEM if (w0 >> 16) & 0xff == G_MV_VIEWPORT => {
                    let target = self.resolve(w1);
                    match hash_words(self.rdram, target, 16) {
                        Some(hash) if frame.viewports.len() < MAX_RECORDS => {
                            frame.viewports.push(hash)
                        }
                        Some(_) => frame.truncated = true,
                        None => frame.unresolved += 1,
                    }
                    if let Some(words) = self.words::<4>(target) {
                        self.geometry.set_viewport(&words);
                    }
                }
                G_MOVEMEM if ((G_MV_LIGHT0..=G_MV_LIGHT_LAST).contains(&((w0 >> 16) & 0xff))) => {
                    let slot = (((w0 >> 16) & 0xff) - G_MV_LIGHT0) as usize / 2;
                    if let Some(words) = self.words::<4>(self.resolve(w1)) {
                        self.geometry.set_light(slot, &words);
                    }
                }
                G_VTX => {
                    let count = ((w0 >> 20) & 0xf) + 1;
                    let target = self.resolve(w1);
                    match hash_words(self.rdram, target, count * VERTEX_BYTES) {
                        Some(hash) if frame.vertices.len() < MAX_RECORDS => {
                            frame.vertices.push(VertexBlock {
                                address: target,
                                count,
                                hash,
                            })
                        }
                        Some(_) => frame.truncated = true,
                        None => frame.unresolved += 1,
                    }
                    // Bits 16..19 are the first cache slot; SM64 loads at slot 0.
                    let first = ((w0 >> 16) & 0xf) as usize;
                    let mut vertices = [[0u32; 4]; 16];
                    let mut complete = true;
                    for (index, vertex) in vertices.iter_mut().take(count as usize).enumerate() {
                        match self.words::<4>(target.wrapping_add(index as u32 * VERTEX_BYTES)) {
                            Some(words) => *vertex = words,
                            None => complete = false,
                        }
                    }
                    if complete {
                        self.geometry
                            .load_vertices(first, &vertices[..count as usize]);
                    }
                }
                0xe4 | 0xe5 => {
                    frame.rdp_commands += 1;
                    let flip = opcode == 0xe5;
                    let (Some(half_a), Some(half_b)) = (
                        read_word(self.rdram, address.wrapping_add(4)),
                        read_word(self.rdram, address.wrapping_add(12)),
                    ) else {
                        frame.unresolved += 1;
                        return;
                    };
                    address = address.wrapping_add(16);
                    frame.commands += 2;
                    if self.decode_textures {
                        self.texture_rectangle([w0, w1], half_a, half_b, flip, frame);
                    }
                }
                G_TRI1 => {
                    frame.triangles += 1;
                    let index = |shift: u32| ((w1 >> shift) & 0xff) as usize / 10;
                    if frame.mesh.len() < MAX_MESH_TRIANGLES {
                        if self.texture_dirty {
                            self.bind_texture(frame);
                        }
                        let before = frame.mesh.len();
                        self.geometry.triangle(
                            [index(16), index(8), index(0)],
                            &mut frame.mesh,
                            &mut self.tested,
                            &mut frame.mesh_texture,
                        );
                        let mode = self.geometry.other_mode_low();
                        frame
                            .mesh_mode
                            .extend(std::iter::repeat_n(mode, frame.mesh.len() - before));
                        let combiner = self.combiner_index(frame);
                        frame
                            .mesh_combiner
                            .extend(std::iter::repeat_n(combiner, frame.mesh.len() - before));
                    } else {
                        frame.truncated = true;
                    }
                }
                G_QUAD => frame.quads += 1,
                G_POPMTX => {
                    frame.pops += 1;
                    self.geometry
                        .pop_matrices((w1 / MATRIX_BYTES).max(1) as usize);
                }
                G_SETGEOMETRYMODE => self.geometry.set_geometry_mode(w1, 0),
                G_CLEARGEOMETRYMODE => self.geometry.set_geometry_mode(0, w1),
                G_MOVEWORD | G_MOVEMEM => {}
                0xb9 => self.geometry.set_other_mode_low(w0, w1),
                0xba => {
                    self.texture_state.set_other_mode_high(w0, w1);
                    self.texture_dirty = true;
                }
                0xbb => {
                    self.texture_state.set_texture(w0, w1);
                    self.texture_dirty = true;
                }
                0xfd => {
                    frame.rdp_commands += 1;
                    let address = self.resolve(w1);
                    self.texture_state.set_image(w0, w1, address);
                }
                0xf5 => {
                    frame.rdp_commands += 1;
                    self.texture_state.set_tile(w0, w1);
                    self.texture_dirty = true;
                }
                0xf2 => {
                    frame.rdp_commands += 1;
                    self.texture_state.set_tile_size(w0, w1);
                    self.texture_dirty = true;
                }
                0xf3 | 0xf4 => {
                    frame.rdp_commands += 1;
                    self.texture_state.load(w1);
                    self.texture_dirty = true;
                }
                0xf0 => {
                    frame.rdp_commands += 1;
                    self.texture_state.load_tlut(self.rdram, w1);
                    self.texture_dirty = true;
                }
                0xb0..=0xb4 | 0xbe | 0xaf | 0x00 => {}
                G_SETSCISSOR => {
                    frame.rdp_commands += 1;
                    self.geometry.set_scissor([w0, w1]);
                }
                G_SETPRIMCOLOR => {
                    frame.rdp_commands += 1;
                    self.geometry.set_primitive_color(w1);
                }
                G_SETENVCOLOR => {
                    frame.rdp_commands += 1;
                    self.geometry.set_environment_color(w1);
                }
                G_SETCOMBINE => {
                    frame.rdp_commands += 1;
                    self.geometry.set_combine([w0, w1]);
                }
                G_SETFILLCOLOR => {
                    frame.rdp_commands += 1;
                    self.fill_color = w1;
                }
                G_SETCIMG => {
                    frame.rdp_commands += 1;
                    self.color_image = w1 & RDRAM_ADDRESS_MASK;
                    self.color_bits = if (w0 >> 19) & 3 == 3 { 32 } else { 16 };
                }
                G_SETZIMG => {
                    frame.rdp_commands += 1;
                    self.depth_image = w1 & RDRAM_ADDRESS_MASK;
                }
                G_FILLRECT => {
                    frame.rdp_commands += 1;
                    self.fill_rectangle([w0, w1], frame);
                }
                opcode if opcode >= G_RDP_FIRST => frame.rdp_commands += 1,
                _ => frame.unknown_opcodes += 1,
            }
        }
    }
}

impl Frame {
    /// Drops everything observed, keeping the configuration.
    pub fn clear_observations(&mut self) {
        *self = Frame {
            config: self.config,
            ..Frame::default()
        };
    }

    /// Observes the graphics task whose `OSTask` is at DMEM 0xFC0. DMEM and
    /// RDRAM are as the emulator stores them: DMEM big-endian bytes, RDRAM in
    /// host-word order.
    pub fn observe_task(&mut self, dmem: &[u8], rdram: &[u8]) {
        let word = |index: usize| {
            let start = TASK_OFFSET + index * 4;
            dmem.get(start..start + 4)
                .map(|bytes| u32::from_be_bytes(bytes.try_into().unwrap()))
        };
        let (Some(kind), Some(flags), Some(ucode), Some(ucode_size), Some(data)) =
            (word(0), word(1), word(4), word(5), word(12))
        else {
            return;
        };
        if kind != TASK_TYPE_GRAPHICS || flags & TASK_FLAG_YIELDED != 0 {
            return;
        }
        self.tasks += 1;
        if let Some(hash) = hash_words(rdram, ucode, ucode_size.min(4096) & !3) {
            if !self.ucode.contains(&hash) {
                self.ucode.push(hash);
            }
        }
        let mut walker = Walker {
            rdram,
            segments: [0; 16],
            budget: MAX_COMMANDS_PER_TASK,
            geometry: Geometry::default(),
            tested: Vec::new(),
            texture_state: TextureState::default(),
            texture_dirty: true,
            decode_textures: self.config.textures,
            count_opcodes: self.config.count_opcodes,
            draw_fills: self.config.fills,
            fill_color: 0,
            color_image: 0,
            color_bits: 16,
            depth_image: u32::MAX,
        };
        let first_triangle = self.mesh.len();
        walker.geometry.front_positive = self.config.front_positive;
        walker.geometry.clip_to_scissor = self.config.clip_to_scissor;
        walker.geometry.clip_ratio = self.config.clip_ratio;
        walker.walk(self, data & RDRAM_ADDRESS_MASK, 0);
        painter_depth(&mut self.mesh[first_triangle..], &walker.tested);
        self.culled += walker.geometry.culled;
        self.rejected += walker.geometry.rejected;
        for (total, count) in self.reasons.iter_mut().zip(walker.geometry.reasons) {
            *total += count;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rdram(words: &[(u32, u32)]) -> Vec<u8> {
        let mut mem = vec![0u8; 0x10000];
        for &(address, value) in words {
            mem[address as usize..address as usize + 4].copy_from_slice(&value.to_ne_bytes());
        }
        mem
    }

    fn task(data: u32) -> Vec<u8> {
        let mut dmem = vec![0u8; 0x1000];
        dmem[TASK_OFFSET..TASK_OFFSET + 4].copy_from_slice(&1u32.to_be_bytes());
        dmem[TASK_OFFSET + 48..TASK_OFFSET + 52].copy_from_slice(&data.to_be_bytes());
        dmem
    }

    #[test]
    fn follows_segments_calls_and_branches() {
        let mem = rdram(&[
            // segment 6 -> 0x4000, then call 06:0008, then branch to the same list
            (0x1000, 0xbc00_1806),
            (0x1004, 0x0000_4000),
            (0x1008, 0x0600_0000),
            (0x100c, 0x0600_0008),
            (0x1010, 0x0601_0000),
            (0x1014, 0x0600_0008),
            (0x1018, 0xb800_0000),
            // callee: one vertex block of 3 at 06:0100, a matrix, two triangles, end
            (0x4008, 0x0423_0030),
            (0x400c, 0x0600_0100),
            (0x4010, 0x0103_0040),
            (0x4014, 0x0600_0200),
            (0x4018, 0xbf00_0000),
            (0x401c, 0x0000_0a14),
            (0x4020, 0xbf00_0000),
            (0x4024, 0x000a_1e00),
            (0x4028, 0xb800_0000),
            (0x4100, 0x1111_1111),
            (0x4200, 0x2222_2222),
        ]);
        let mut frame = Frame::default();
        frame.observe_task(&task(0x1000), &mem);
        assert_eq!((frame.tasks, frame.display_lists), (1, 3));
        assert_eq!(frame.triangles, 4);
        assert_eq!(frame.vertices.len(), 2);
        assert_eq!(
            (frame.vertices[0].address, frame.vertices[0].count),
            (0x4100, 3)
        );
        assert_eq!(frame.vertices[0], frame.vertices[1]);
        assert_eq!(frame.matrices[0].address, 0x4200);
        assert!(frame.matrices[0].projection && frame.matrices[0].load);
        assert!(!frame.matrices[0].push);
        assert_eq!(frame.unresolved, 0);
    }

    #[test]
    fn unresolved_addresses_and_runaway_lists_are_bounded() {
        let mem = rdram(&[
            (0x1000, 0x0400_0030),
            (0x1004, 0x00ff_fff8),
            (0x1008, 0x0600_0000),
            (0x100c, 0x0000_1000),
        ]);
        let mut frame = Frame::default();
        frame.observe_task(&task(0x1000), &mem);
        assert!(frame.unresolved > 0 && frame.truncated);
        assert_eq!(frame.vertices.len(), 0);
    }

    #[test]
    fn vertex_loads_start_at_the_slot_in_bits_16_to_19() {
        let mem = rdram(&[
            // Three vertices (x, y in the first word, z in the second).
            (0x2000, 0x0000_0000),
            (0x2010, 0x0001_0000),
            (0x2020, 0x0000_0001),
            // Load 3 at slot 0, then one triangle over slots 0..2 (indices x10).
            (0x1000, 0x0420_0030),
            (0x1004, 0x0000_2000),
            (0x1008, 0xbf00_0000),
            (0x100c, 0x0000_0a14),
            (0x1010, 0xb800_0000),
        ]);
        let mut frame = Frame::default();
        frame.observe_task(&task(0x1000), &mem);
        assert_eq!(
            (frame.triangles, frame.mesh.len(), frame.reasons[0]),
            (1, 1, 0)
        );
    }

    #[test]
    fn fills_of_the_color_image_are_drawn_and_fills_of_the_depth_image_are_not() {
        let fill = |address: u32| {
            [
                // Fill cycle, then a red 5551 fill color for both pixels.
                (0x1000, 0xba00_1402),
                (0x1004, 3 << 20),
                (0x1008, 0xf700_0000),
                (0x100c, 0xf801_f801),
                // SETCIMG: RGBA, 16 bit, to the address, then the fill.
                (0x1010, 0xff10_0000),
                (0x1014, address),
                (0x1018, 0xf600_0000 | (319 * 4) << 12 | 239 * 4),
                (0x101c, 0),
                (0x1020, 0xb800_0000),
            ]
        };
        let run = |address: u32, fills: bool| {
            let mut words = Vec::new();
            words.extend(fill(address));
            // The depth image is the one filled second.
            words.insert(0, (0x0ff8, 0xfe10_0000));
            words.insert(1, (0x0ffc, 0x20_0000));
            let mem = rdram(&words);
            let mut frame = Frame::default();
            frame.config.fills = fills;
            frame.observe_task(&task(0x0ff8), &mem);
            frame
        };
        let drawn = run(0x30_0000, true);
        assert_eq!(drawn.mesh.len(), 2);
        let corner = drawn.mesh[0][0];
        assert_eq!(corner.rgba, [255, 0, 0, 255]);
        let (low, high) = drawn
            .mesh
            .iter()
            .flatten()
            .fold((f32::MAX, f32::MIN), |(l, h), v| {
                (l.min(v.position[0]), h.max(v.position[0]))
            });
        assert_eq!((low, high), (0.0, 320.0));
        assert!(run(0x20_0000, true).mesh.is_empty());
        assert!(run(0x30_0000, false).mesh.is_empty());
    }

    #[test]
    fn texture_rectangles_become_two_textured_triangles() {
        let mem = rdram(&[
            // A 2x2 RGBA16 texture.
            (0x3000, 0xf801_07c1),
            (0x3004, 0x003f_ffff),
            // SETTIMG, SETTILE (tile 1), SETTILESIZE, LOADBLOCK.
            (0x1000, 0xfd10_8001),
            (0x1004, 0x0000_3000),
            (0x1008, 0xf510_0200),
            (0x100c, 0x0100_0000),
            (0x1010, 0xf200_0000),
            (0x1014, 0x0100_4004),
            (0x1018, 0xf300_0000),
            (0x101c, 0x0100_0000),
            // TEXRECT (10,20)-(14,22), then the start and step words.
            (0x1020, 0xe400_0000 | (14 * 4) << 12 | 22 * 4),
            (0x1024, 0x0100_0000 | (10 * 4) << 12 | 20 * 4),
            (0x1028, 0xb300_0000),
            (0x102c, 0x0000_0000),
            (0x1030, 0xb400_0000),
            (0x1034, 512 << 16 | 512),
            (0x1038, 0xb800_0000),
        ]);
        let mut frame = Frame::default();
        frame.config.textures = true;
        frame.observe_task(&task(0x1000), &mem);
        assert_eq!((frame.mesh.len(), frame.textures.len()), (2, 1));
        assert_eq!(frame.mesh_texture, [0, 0]);
        let [a, b, c] = frame.mesh[0];
        assert_eq!(
            [a.position, b.position, c.position].map(|p| [p[0], p[1]]),
            [[10.0, 20.0], [14.0, 20.0], [14.0, 22.0]]
        );
        assert_eq!([a.uv, b.uv, c.uv], [[0.0, 0.0], [1.0, 0.0], [1.0, 0.5]]);
        assert_eq!(frame.unresolved, 0);
        // Without decoding enabled the rectangle is skipped, not misdrawn.
        let mut skipped = Frame::default();
        skipped.observe_task(&task(0x1000), &mem);
        assert!(skipped.mesh.is_empty());
    }

    #[test]
    fn ignores_audio_and_resumed_graphics_tasks() {
        let mem = rdram(&[(0x1000, 0xb800_0000)]);
        let mut audio = task(0x1000);
        audio[TASK_OFFSET..TASK_OFFSET + 4].copy_from_slice(&2u32.to_be_bytes());
        let mut resumed = task(0x1000);
        resumed[TASK_OFFSET + 7] = 1;
        let mut frame = Frame::default();
        frame.observe_task(&audio, &mem);
        frame.observe_task(&resumed, &mem);
        assert_eq!(frame.tasks, 0);
    }
}
