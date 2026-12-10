//! Read-only observer for Fast3D (F3D) display lists.
//!
//! Walks a graphics task's display list in RDRAM when the RSP starts and
//! records what the microcode is about to be fed: matrices, vertex blocks and
//! triangle counts. Nothing here changes emulation. Vertex, matrix and display
//! list addresses are resolved through the segment table the list itself sets.

use crate::f3d_geometry::{Geometry, Triangle, decode_matrix};

pub const TASK_OFFSET: usize = 0xFC0;
const TASK_TYPE_GRAPHICS: u32 = 1;
const TASK_FLAG_YIELDED: u32 = 1;

const MAX_COMMANDS_PER_TASK: u32 = 1 << 20;
const MAX_CALL_DEPTH: usize = 18;
const MAX_RECORDS: usize = 1 << 16;
const MAX_MESH_TRIANGLES: usize = 1 << 17;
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
}

impl Default for Config {
    fn default() -> Self {
        Self {
            front_positive: Some(false),
            clip_to_scissor: true,
            clip_ratio: 1.0,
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
    pub culled: u32,
    pub rejected: u32,
    pub reasons: [u32; 5],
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
}

impl Walker<'_> {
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
                    // The cache slot field holds first + count modulo 16.
                    let first = (((w0 >> 16) & 0xf) + 16 - count % 16) as usize % 16;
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
                G_TRI1 => {
                    frame.triangles += 1;
                    let index = |shift: u32| ((w1 >> shift) & 0xff) as usize / 10;
                    if frame.mesh.len() < MAX_MESH_TRIANGLES {
                        self.geometry
                            .triangle([index(16), index(8), index(0)], &mut frame.mesh);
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
                0xb0..=0xb4 | 0xb9..=0xbb | 0xbe | 0xaf | 0x00 => {}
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
        };
        walker.geometry.front_positive = self.config.front_positive;
        walker.geometry.clip_to_scissor = self.config.clip_to_scissor;
        walker.geometry.clip_ratio = self.config.clip_ratio;
        walker.walk(self, data & RDRAM_ADDRESS_MASK, 0);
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
