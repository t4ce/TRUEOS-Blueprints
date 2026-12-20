//! pdfox patch: dependency-free PNG writer (filter 0, stored deflate blocks).
//! Replaces `image::codecs::png::PngEncoder`, because the TRUEOS patch set
//! provides no std-compatible png encoder. Output is larger but lossless.
use image::ExtendedColorType;
use std::io::{Cursor, Write};

pub struct PngEncoder<'a>(&'a mut Cursor<Vec<u8>>);

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let mut c = kind.to_vec();
    c.extend_from_slice(body);
    out.extend_from_slice(&c);
    out.extend_from_slice(&crc32(&c).to_be_bytes());
}

impl<'a> PngEncoder<'a> {
    pub fn new(w: &'a mut Cursor<Vec<u8>>) -> Self {
        Self(w)
    }
    pub fn write_image(&mut self, px: &[u8], w: u32, h: u32, ct: ExtendedColorType) -> Result<(), String> {
        let (code, bpp) = match ct {
            ExtendedColorType::L8 => (0u8, 1usize),
            ExtendedColorType::Rgb8 => (2, 3),
            _ => return Err("unsupported color type".into()),
        };
        let row = w as usize * bpp;
        if px.len() != row * h as usize {
            return Err("pixel buffer size mismatch".into());
        }
        let mut raw = Vec::with_capacity((row + 1) * h as usize);
        for r in px.chunks(row.max(1)).take(h as usize) {
            raw.push(0);
            raw.extend_from_slice(r);
        }
        let mut z = vec![0x78, 0x01];
        let mut chunks = raw.chunks(65535).peekable();
        if raw.is_empty() {
            z.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
        }
        while let Some(c) = chunks.next() {
            z.push(chunks.peek().is_none() as u8);
            z.extend_from_slice(&(c.len() as u16).to_le_bytes());
            z.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
            z.extend_from_slice(c);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &x in &raw {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        z.extend_from_slice(&((b << 16) | a).to_be_bytes());
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, code, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &z);
        chunk(&mut out, b"IEND", &[]);
        self.0.write_all(&out).map_err(|e| e.to_string())
    }
}
