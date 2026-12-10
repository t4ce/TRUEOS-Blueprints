//! Texture state of the RDP as a Fast3D display list drives it, and the decode
//! of a bound tile into RGBA8. Only the commands that decide what a tile holds
//! are followed: `G_SETTIMG`, `G_SETTILE`, `G_SETTILESIZE`, the three loads and
//! the texture-LUT mode. TMEM itself is not modeled: a load only remembers where
//! its texels came from in RDRAM, and the decode reads them from there.

pub const FORMAT_RGBA: u32 = 0;
pub const FORMAT_YUV: u32 = 1;
pub const FORMAT_CI: u32 = 2;
pub const FORMAT_IA: u32 = 3;
pub const FORMAT_I: u32 = 4;

const TILES: usize = 8;
const TLUT_ENTRIES: usize = 256;
const TLUT_TMEM_BASE: u32 = 256;
const MAX_TEXTURE_TEXELS: usize = 256 * 256;

#[derive(Clone, Copy, Debug, Default)]
pub struct Tile {
    pub format: u32,
    pub size: u32,
    pub line: u32,
    pub tmem: u32,
    pub palette: u32,
    pub cms: u32,
    pub cmt: u32,
    /// Tile bounds in 10.2 fixed point, from `G_SETTILESIZE`.
    pub sl: u32,
    pub tl: u32,
    pub sh: u32,
    pub th: u32,
    pub sized: bool,
    pub mask_s: u32,
    pub mask_t: u32,
}

#[derive(Clone, Copy, Debug)]
struct Source {
    address: u32,
    width: u32,
}

#[derive(Clone, Copy, Debug)]
struct Image {
    format: u32,
    size: u32,
    width: u32,
    address: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Texture {
    pub width: u32,
    pub height: u32,
    /// RGBA8, row-major, top row first.
    pub rgba: Vec<u8>,
    /// FNV-1a over the pixels. Equal hashes mean an equal upload.
    pub hash: u64,
    /// Addressing per axis: 0 wrap, 1 mirror, 2 clamp, 3 mirror and clamp.
    pub cms: u32,
    pub cmt: u32,
}

pub struct TextureState {
    pub tiles: [Tile; TILES],
    image: Option<Image>,
    /// Where the texels behind a TMEM address came from, set by the loads.
    sources: Vec<(u32, Source)>,
    tlut: [u16; TLUT_ENTRIES],
    other_mode_high: u32,
    /// `G_TEXTURE`: scales in 0.16 fixed point, tile index and enable.
    pub scale: [u32; 2],
    pub tile: usize,
    pub enabled: bool,
}

impl Default for TextureState {
    fn default() -> Self {
        Self {
            tiles: [Tile::default(); TILES],
            image: None,
            sources: Vec::new(),
            tlut: [0; TLUT_ENTRIES],
            other_mode_high: 0,
            scale: [0xffff; 2],
            tile: 0,
            enabled: false,
        }
    }
}

impl TextureState {
    pub fn set_image(&mut self, w0: u32, w1: u32, address: u32) {
        let _ = w1;
        self.image = Some(Image {
            format: (w0 >> 21) & 7,
            size: (w0 >> 19) & 3,
            width: (w0 & 0xfff) + 1,
            address,
        });
    }

    pub fn set_tile(&mut self, w0: u32, w1: u32) {
        let index = ((w1 >> 24) & 7) as usize;
        let sized = self.tiles[index].sized;
        let (sl, tl, sh, th) = {
            let t = &self.tiles[index];
            (t.sl, t.tl, t.sh, t.th)
        };
        self.tiles[index] = Tile {
            format: (w0 >> 21) & 7,
            size: (w0 >> 19) & 3,
            line: (w0 >> 9) & 0x1ff,
            tmem: w0 & 0x1ff,
            palette: (w1 >> 20) & 0xf,
            cmt: (w1 >> 18) & 3,
            mask_t: (w1 >> 14) & 0xf,
            cms: (w1 >> 8) & 3,
            mask_s: (w1 >> 4) & 0xf,
            sl,
            tl,
            sh,
            th,
            sized,
        };
    }

    pub fn set_tile_size(&mut self, w0: u32, w1: u32) {
        let tile = &mut self.tiles[((w1 >> 24) & 7) as usize];
        tile.sl = (w0 >> 12) & 0xfff;
        tile.tl = w0 & 0xfff;
        tile.sh = (w1 >> 12) & 0xfff;
        tile.th = w1 & 0xfff;
        tile.sized = true;
    }

    pub fn set_other_mode_high(&mut self, command: u32, data: u32) {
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
        self.other_mode_high = (self.other_mode_high & !mask) | (data & mask);
    }

    /// `G_LOADBLOCK` and `G_LOADTILE`: remember the RDRAM source of the load
    /// tile's TMEM address.
    pub fn load(&mut self, w1: u32) {
        let Some(image) = self.image else {
            return;
        };
        let tmem = self.tiles[((w1 >> 24) & 7) as usize].tmem;
        self.sources.retain(|(at, _)| *at != tmem);
        if self.sources.len() >= 64 {
            self.sources.remove(0);
        }
        self.sources.push((
            tmem,
            Source {
                address: image.address,
                width: image.width,
            },
        ));
    }

    /// `G_LOADTLUT`: read palette entries from RDRAM now, since the source may
    /// be overwritten before the texture is drawn.
    pub fn load_tlut(&mut self, rdram: &[u8], w1: u32) {
        let Some(image) = self.image else {
            return;
        };
        let tile = self.tiles[((w1 >> 24) & 7) as usize];
        let count = (((w1 >> 12) & 0xfff) >> 2) + 1;
        for index in 0..count {
            let slot = tile.tmem.wrapping_sub(TLUT_TMEM_BASE) + index;
            let Some(entry) = self.tlut.get_mut(slot as usize) else {
                break;
            };
            let Some(value) = read_u16(rdram, image.address.wrapping_add(index * 2)) else {
                break;
            };
            *entry = value;
        }
    }

    pub fn set_texture(&mut self, w0: u32, w1: u32) {
        self.enabled = w0 & 0xff != 0;
        self.tile = ((w0 >> 8) & 7) as usize;
        self.scale = [(w1 >> 16) & 0xffff, w1 & 0xffff];
    }

    fn tlut_type(&self) -> u32 {
        (self.other_mode_high >> 14) & 3
    }

    /// Decodes the tile bound by `G_TEXTURE` from the texels its load read.
    pub fn decode(&self, rdram: &[u8]) -> Option<Texture> {
        self.decode_tile(rdram, self.tile)
    }

    /// RDP cycle type: 0 one-cycle, 1 two-cycle, 2 copy, 3 fill.
    pub fn cycle_type(&self) -> u32 {
        (self.other_mode_high >> 20) & 3
    }

    pub fn decode_tile(&self, rdram: &[u8], index: usize) -> Option<Texture> {
        let tile = self.tiles[index & 7];
        let (width, height) = if tile.sized {
            (
                ((tile.sh.wrapping_sub(tile.sl)) >> 2) + 1,
                ((tile.th.wrapping_sub(tile.tl)) >> 2) + 1,
            )
        } else if tile.mask_s != 0 && tile.mask_t != 0 {
            (1 << tile.mask_s, 1 << tile.mask_t)
        } else {
            return None;
        };
        if width == 0 || height == 0 || (width * height) as usize > MAX_TEXTURE_TEXELS {
            return None;
        }
        let source = self.sources.iter().find(|(at, _)| *at == tile.tmem)?.1;
        let bits = [4u32, 8, 16, 32][tile.size as usize];
        let stride = (source.width.max(width) * bits).div_ceil(8);
        let _ = stride;
        let row_bytes = (width * bits).div_ceil(8);
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let pixel = self.texel(rdram, tile, source.address, row_bytes, x, y)?;
                rgba.extend_from_slice(&pixel);
            }
        }
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in &rgba {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= u64::from(width) << 32 | u64::from(height);
        Some(Texture {
            width,
            height,
            rgba,
            hash,
            cms: tile.cms,
            cmt: tile.cmt,
        })
    }

    fn texel(
        &self,
        rdram: &[u8],
        tile: Tile,
        address: u32,
        row_bytes: u32,
        x: u32,
        y: u32,
    ) -> Option<[u8; 4]> {
        let expand5 = |v: u32| ((v << 3) | (v >> 2)) as u8;
        let expand4 = |v: u32| (v * 17) as u8;
        let expand3 = |v: u32| ((v << 5) | (v << 2) | (v >> 1)) as u8;
        let base = address.wrapping_add(y * row_bytes);
        let byte_at = |offset: u32| read_u8(rdram, base.wrapping_add(offset));
        let nibble_at =
            |x: u32| byte_at(x / 2).map(|b| u32::from(if x % 2 == 0 { b >> 4 } else { b & 15 }));
        let rgba16 = |value: u16| {
            let v = u32::from(value);
            [
                expand5((v >> 11) & 31),
                expand5((v >> 6) & 31),
                expand5((v >> 1) & 31),
                if v & 1 != 0 { 255 } else { 0 },
            ]
        };
        match (tile.format, tile.size) {
            (FORMAT_RGBA, 2) => {
                let value = u16::from_be_bytes([byte_at(x * 2)?, byte_at(x * 2 + 1)?]);
                Some(rgba16(value))
            }
            (FORMAT_RGBA, 3) => Some([
                byte_at(x * 4)?,
                byte_at(x * 4 + 1)?,
                byte_at(x * 4 + 2)?,
                byte_at(x * 4 + 3)?,
            ]),
            (FORMAT_CI, 0) | (FORMAT_CI, 1) => {
                let index = if tile.size == 0 {
                    tile.palette * 16 + nibble_at(x)?
                } else {
                    u32::from(byte_at(x)?)
                };
                let entry = *self.tlut.get(index as usize)?;
                if self.tlut_type() == 3 {
                    let [i, a] = entry.to_be_bytes();
                    Some([i, i, i, a])
                } else {
                    Some(rgba16(entry))
                }
            }
            (FORMAT_IA, 0) => {
                let v = nibble_at(x)?;
                let i = expand3(v >> 1);
                Some([i, i, i, if v & 1 != 0 { 255 } else { 0 }])
            }
            (FORMAT_IA, 1) => {
                let v = u32::from(byte_at(x)?);
                let i = expand4(v >> 4);
                Some([i, i, i, expand4(v & 15)])
            }
            (FORMAT_IA, 2) => {
                let (i, a) = (byte_at(x * 2)?, byte_at(x * 2 + 1)?);
                Some([i, i, i, a])
            }
            (FORMAT_I, 0) => {
                let i = expand4(nibble_at(x)?);
                Some([i, i, i, i])
            }
            (FORMAT_I, 1) => {
                let i = byte_at(x)?;
                Some([i, i, i, i])
            }
            _ => None,
        }
    }
}

fn read_u8(rdram: &[u8], address: u32) -> Option<u8> {
    let word = crate::f3d::read_word(rdram, address)?;
    Some((word >> (24 - 8 * (address & 3))) as u8)
}

fn read_u16(rdram: &[u8], address: u32) -> Option<u16> {
    Some(u16::from_be_bytes([
        read_u8(rdram, address)?,
        read_u8(rdram, address.wrapping_add(1))?,
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RDRAM holding big-endian words, the way the emulator stores them.
    fn ram(bytes: &[(u32, &[u8])]) -> Vec<u8> {
        let mut mem = vec![0u8; 0x4000];
        for (address, data) in bytes {
            for (offset, byte) in data.iter().enumerate() {
                let at = address + offset as u32;
                let word = at & !3;
                let shift = 24 - 8 * (at & 3);
                let mut value =
                    u32::from_ne_bytes(mem[word as usize..word as usize + 4].try_into().unwrap());
                value = (value & !(0xff << shift)) | (u32::from(*byte) << shift);
                mem[word as usize..word as usize + 4].copy_from_slice(&value.to_ne_bytes());
            }
        }
        mem
    }

    fn bound(
        format: u32,
        size: u32,
        width: u32,
        height: u32,
        tmem: u32,
        address: u32,
    ) -> TextureState {
        let mut state = TextureState::default();
        state.set_image((format << 21) | (size << 19) | (width - 1), 0, address);
        state.set_tile((format << 21) | (size << 19) | tmem, 0x0100_0000);
        state.set_tile_size(
            0,
            (1 << 24) | (((width - 1) << 2) << 12) | ((height - 1) << 2),
        );
        state.load(0x0100_0000);
        state.set_texture(0x0000_0001, 0xffff_ffff);
        state.tile = 1;
        state
    }

    #[test]
    fn rgba16_decodes_channels_and_the_alpha_bit() {
        // red opaque, then green transparent
        let mem = ram(&[(0x100, &[0xf8, 0x01, 0x07, 0xc0])]);
        let mut state = TextureState::default();
        state.set_image((2 << 19) | 1, 0, 0x100);
        state.set_tile((2 << 19) | 0, 0x0700_0000);
        state.set_tile((2 << 19) | 0, 0x0100_0000);
        state.set_tile_size(0, (1 << 24) | (4 << 12));
        state.load(0x0700_0000);
        state.set_texture(1, 0xffff_ffff);
        state.tile = 1;
        let texture = state.decode(&mem).unwrap();
        assert_eq!((texture.width, texture.height), (2, 1));
        assert_eq!(&texture.rgba[..4], &[255, 0, 0, 255]);
        assert_eq!(&texture.rgba[4..], &[0, 255, 0, 0]);
    }

    #[test]
    fn ci4_goes_through_the_loaded_palette() {
        // palette 0: entry 1 = blue; texels: index 1 then 0
        let mem = ram(&[(0x200, &[0x00, 0x00, 0x00, 0x3f]), (0x300, &[0x10])]);
        let mut state = bound(FORMAT_CI, 0, 2, 1, 0, 0x300);
        // Load a 16-entry palette at TMEM 256 from 0x200.
        state.set_image(2 << 19, 0, 0x200);
        state.set_tile(256, 0x0500_0000);
        state.load_tlut(&mem, (5 << 24) | (15 << 14));
        state.set_other_mode_high((14 << 8) | 2, 2 << 14);
        let texture = state.decode(&mem).unwrap();
        assert_eq!(&texture.rgba[..4], &[0, 0, 255, 255]);
        assert_eq!(&texture.rgba[4..], &[0, 0, 0, 0]);
    }

    #[test]
    fn intensity_alpha_and_equal_textures_hash_equal() {
        let mem = ram(&[(0x400, &[0x80, 0xff, 0x00, 0x40])]);
        let a = bound(FORMAT_IA, 2, 2, 1, 0, 0x400).decode(&mem).unwrap();
        let b = bound(FORMAT_IA, 2, 2, 1, 0, 0x400).decode(&mem).unwrap();
        assert_eq!(&a.rgba[..4], &[128, 128, 128, 255]);
        assert_eq!(&a.rgba[4..], &[0, 0, 0, 64]);
        assert_eq!(a.hash, b.hash);
    }

    #[test]
    fn unloaded_or_oversized_tiles_decode_to_nothing() {
        let mem = ram(&[]);
        let mut state = TextureState::default();
        state.set_tile_size(0, (1 << 24) | (31 << 14));
        state.tile = 1;
        assert!(state.decode(&mem).is_none());
        let state = bound(FORMAT_RGBA, 2, 512, 512, 0, 0x100);
        assert!(state.decode(&mem).is_none());
    }
}
