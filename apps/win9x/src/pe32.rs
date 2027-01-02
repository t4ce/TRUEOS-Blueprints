//! PE32 image loader, import table parser, RT_BITMAP resource lookup, and BMP->RGBA8 decoder.

use std::collections::HashMap;

#[derive(Clone, Debug)]
pub struct PeSection {
    pub name: String,
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub raw_offset: u32,
    pub raw_size: u32,
    pub characteristics: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum ImportSymbol {
    Name(String),
    Ordinal(u16),
}

impl ImportSymbol {
    pub fn display(&self) -> String {
        match self {
            Self::Name(s) => s.clone(),
            Self::Ordinal(o) => format!("ord#{o}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ImportEntry {
    pub dll: String,
    pub symbol: ImportSymbol,
    pub iat_va: u32,
}

#[derive(Clone, Debug)]
pub struct PeResource {
    pub rva: u32,
    pub size: u32,
}

pub struct Pe32Image {
    pub image_base: u32,
    pub entry_rva: u32,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub sections: Vec<PeSection>,
    pub imports: Vec<ImportEntry>,
    pub image: Vec<u8>,
    /// Uppercase resource name (or "#ID") -> resource span for RT_BITMAP (#2).
    pub bitmaps: HashMap<String, PeResource>,
}

fn u16_le(b: &[u8], off: usize) -> Result<u16, String> {
    let s = b.get(off..off + 2).ok_or_else(|| format!("PE u16 OOB at {off:#x}"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_le(b: &[u8], off: usize) -> Result<u32, String> {
    let s = b.get(off..off + 4).ok_or_else(|| format!("PE u32 OOB at {off:#x}"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn c_str(b: &[u8], off: usize) -> Result<String, String> {
    let tail = b.get(off..).ok_or_else(|| format!("PE cstr OOB at {off:#x}"))?;
    let end = tail.iter().position(|&c| c == 0).ok_or("PE unterminated string")?;
    Ok(String::from_utf8_lossy(&tail[..end]).into_owned())
}

impl Pe32Image {
    pub fn parse(raw: &[u8]) -> Result<Self, String> {
        if raw.len() < 0x40 || &raw[0..2] != b"MZ" {
            return Err("Not an MZ executable".into());
        }
        let pe_off = u32_le(raw, 0x3c)? as usize;
        if raw.get(pe_off..pe_off + 4) != Some(b"PE\0\0") {
            return Err("Missing PE signature".into());
        }
        let machine = u16_le(raw, pe_off + 4)?;
        if machine != 0x014c {
            return Err(format!("Unsupported PE machine {machine:#x} (expected i386 0x14c)"));
        }
        let num_sections = u16_le(raw, pe_off + 6)? as usize;
        let opt_size = u16_le(raw, pe_off + 20)? as usize;
        let opt_off = pe_off + 24;
        let magic = u16_le(raw, opt_off)?;
        if magic != 0x010b {
            return Err(format!("Unsupported PE optional magic {magic:#x} (expected PE32 0x10b)"));
        }

        let entry_rva = u32_le(raw, opt_off + 16)?;
        let image_base = u32_le(raw, opt_off + 28)?;
        let size_of_image = u32_le(raw, opt_off + 56)?;
        let size_of_headers = u32_le(raw, opt_off + 60)?;

        let import_rva = u32_le(raw, opt_off + 96 + 8)?;
        let rsrc_rva = u32_le(raw, opt_off + 96 + 16)?;

        let sec_table_off = opt_off + opt_size;
        let mut sections = Vec::with_capacity(num_sections);
        for i in 0..num_sections {
            let s = sec_table_off + i * 40;
            let name_bytes = raw.get(s..s + 8).ok_or("PE section truncated")?;
            let name = String::from_utf8_lossy(name_bytes)
                .trim_end_matches('\0')
                .to_owned();
            let virtual_size = u32_le(raw, s + 8)?;
            let virtual_address = u32_le(raw, s + 12)?;
            let raw_size = u32_le(raw, s + 16)?;
            let raw_offset = u32_le(raw, s + 20)?;
            let characteristics = u32_le(raw, s + 36)?;
            sections.push(PeSection {
                name,
                virtual_address,
                virtual_size,
                raw_offset,
                raw_size,
                characteristics,
            });
        }

        // Materialize flat virtual image
        let img_len = (size_of_image as usize + 0xfff) & !0xfff;
        let mut image = vec![0u8; img_len];
        let hdr_copy = (size_of_headers as usize).min(raw.len()).min(image.len());
        image[..hdr_copy].copy_from_slice(&raw[..hdr_copy]);

        for sec in &sections {
            let src_start = sec.raw_offset as usize;
            let src_len = (sec.raw_size as usize).min(raw.len().saturating_sub(src_start));
            let dst_start = sec.virtual_address as usize;
            let dst_len = src_len.min(image.len().saturating_sub(dst_start));
            if dst_len > 0 {
                image[dst_start..dst_start + dst_len]
                    .copy_from_slice(&raw[src_start..src_start + dst_len]);
            }
        }

        // Parse import directory from materialized image
        let mut imports = Vec::new();
        if import_rva != 0 {
            let mut desc_off = import_rva as usize;
            loop {
                let ilt_rva = u32_le(&image, desc_off)?;
                let name_rva = u32_le(&image, desc_off + 12)?;
                let iat_rva = u32_le(&image, desc_off + 16)?;
                if name_rva == 0 {
                    break;
                }
                let dll = c_str(&image, name_rva as usize)?;
                let lookup_rva = if ilt_rva != 0 { ilt_rva } else { iat_rva };
                let mut idx = 0usize;
                loop {
                    let entry = u32_le(&image, lookup_rva as usize + idx * 4)?;
                    if entry == 0 {
                        break;
                    }
                    let symbol = if (entry & 0x8000_0000) != 0 {
                        ImportSymbol::Ordinal((entry & 0xffff) as u16)
                    } else {
                        ImportSymbol::Name(c_str(&image, entry as usize + 2)?)
                    };
                    let iat_va = image_base.wrapping_add(iat_rva).wrapping_add((idx * 4) as u32);
                    imports.push(ImportEntry {
                        dll: dll.clone(),
                        symbol,
                        iat_va,
                    });
                    idx += 1;
                }
                desc_off += 20;
            }
        }

        // Parse RT_BITMAP (#2) resources from .rsrc
        let mut bitmaps = HashMap::new();
        if rsrc_rva != 0 {
            parse_rsrc_bitmaps(&image, rsrc_rva as usize, &mut bitmaps);
        }

        Ok(Self {
            image_base,
            entry_rva,
            size_of_image,
            size_of_headers,
            sections,
            imports,
            image,
            bitmaps,
        })
    }

    pub fn entry_va(&self) -> u32 {
        self.image_base.wrapping_add(self.entry_rva)
    }

    pub fn bitmap_resource_bytes(&self, name: &str) -> Option<&[u8]> {
        let key = name.to_ascii_uppercase();
        let res = self.bitmaps.get(&key)?;
        let start = res.rva as usize;
        let end = start.checked_add(res.size as usize)?;
        self.image.get(start..end)
    }
}

fn read_rsrc_utf16_name(image: &[u8], rsrc_base: usize, name_off: u32) -> Option<String> {
    let p = rsrc_base + (name_off & 0x7fff_ffff) as usize;
    let len = u16_le(image, p).ok()? as usize;
    let mut chars = Vec::with_capacity(len);
    for i in 0..len {
        let ch = u16_le(image, p + 2 + i * 2).ok()?;
        chars.push(ch);
    }
    Some(String::from_utf16_lossy(&chars))
}

fn parse_rsrc_bitmaps(image: &[u8], rsrc_base: usize, out: &mut HashMap<String, PeResource>) {
    let Ok(n_named) = u16_le(image, rsrc_base + 12) else { return };
    let Ok(n_id) = u16_le(image, rsrc_base + 14) else { return };
    let total = (n_named as usize) + (n_id as usize);
    for i in 0..total {
        let Ok(type_id) = u32_le(image, rsrc_base + 16 + i * 8) else { continue };
        let Ok(sub) = u32_le(image, rsrc_base + 20 + i * 8) else { continue };
        if type_id != 2 || (sub & 0x8000_0000) == 0 {
            continue; // only RT_BITMAP (#2)
        }
        let dir2 = rsrc_base + (sub & 0x7fff_ffff) as usize;
        let Ok(n2_named) = u16_le(image, dir2 + 12) else { continue };
        let Ok(n2_id) = u16_le(image, dir2 + 14) else { continue };
        for j in 0..((n2_named as usize) + (n2_id as usize)) {
            let Ok(name_or_id) = u32_le(image, dir2 + 16 + j * 8) else { continue };
            let Ok(sub2) = u32_le(image, dir2 + 20 + j * 8) else { continue };
            let key = if (name_or_id & 0x8000_0000) != 0 {
                match read_rsrc_utf16_name(image, rsrc_base, name_or_id) {
                    Some(s) => s.to_ascii_uppercase(),
                    None => continue,
                }
            } else {
                format!("#{}", name_or_id)
            };
            if (sub2 & 0x8000_0000) == 0 {
                continue;
            }
            let dir3 = rsrc_base + (sub2 & 0x7fff_ffff) as usize;
            let Ok(n3_named) = u16_le(image, dir3 + 12) else { continue };
            let Ok(n3_id) = u16_le(image, dir3 + 14) else { continue };
            if (n3_named as usize) + (n3_id as usize) == 0 {
                continue;
            }
            let Ok(data_entry) = u32_le(image, dir3 + 20) else { continue };
            let dp = rsrc_base + (data_entry & 0x7fff_ffff) as usize;
            if let (Ok(rva), Ok(size)) = (u32_le(image, dp), u32_le(image, dp + 4)) {
                out.insert(key, PeResource { rva, size });
            }
        }
    }
}

/// Decoded RGBA8 bitmap (top-down, 4 bytes/pixel: R, G, B, A).
#[derive(Clone)]
pub struct DecodedBitmap {
    pub width: u32,
    pub height: u32,
    pub bpp: u16,
    pub rgba: Vec<u8>,
}

/// Decode a Windows `.bmp` file (with 14-byte BITMAPFILEHEADER) into top-down RGBA8.
pub fn decode_bmp_file(bytes: &[u8]) -> Result<DecodedBitmap, String> {
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        return Err("Invalid BMP file header".into());
    }
    let pixel_offset = u32_le(bytes, 10)? as usize;
    decode_dib(&bytes[14..], Some(pixel_offset.saturating_sub(14)))
}

/// Decode a Windows DIB (BITMAPINFOHEADER + optional palette + pixel bits) as stored in RT_BITMAP.
pub fn decode_dib(dib: &[u8], explicit_bits_offset: Option<usize>) -> Result<DecodedBitmap, String> {
    if dib.len() < 40 {
        return Err("DIB header too small".into());
    }
    let header_size = u32_le(dib, 0)? as usize;
    let width = i32::from_le_bytes(dib[4..8].try_into().unwrap());
    let raw_height = i32::from_le_bytes(dib[8..12].try_into().unwrap());
    let bpp = u16_le(dib, 14)?;
    let compression = u32_le(dib, 16)?;
    let colors_used = u32_le(dib, 32)? as usize;

    if width <= 0 || raw_height == 0 {
        return Err(format!("Invalid DIB dimensions {width}x{raw_height}"));
    }
    let top_down = raw_height < 0;
    let height = raw_height.unsigned_abs();
    let width_u = width as u32;

    let palette_entries = match bpp {
        1 | 4 | 8 => {
            if colors_used != 0 {
                colors_used
            } else {
                1usize << bpp
            }
        }
        _ => colors_used,
    };
    let palette_off = header_size;
    let bits_off = explicit_bits_offset.unwrap_or(palette_off + palette_entries * 4);

    if compression != 0 && compression != 3 {
        return Err(format!("Unsupported BMP compression {compression}"));
    }

    let row_stride = (((width_u as usize) * (bpp as usize) + 31) / 32) * 4;
    let mut rgba = vec![0u8; (width_u as usize) * (height as usize) * 4];

    for y in 0..height as usize {
        let src_y = if top_down { y } else { (height as usize) - 1 - y };
        let row_start = bits_off + src_y * row_stride;
        let dst_row = y * (width_u as usize) * 4;
        for x in 0..width_u as usize {
            let (r, g, b) = match bpp {
                24 => {
                    let p = row_start + x * 3;
                    if p + 2 >= dib.len() {
                        (0, 0, 0)
                    } else {
                        (dib[p + 2], dib[p + 1], dib[p])
                    }
                }
                32 => {
                    let p = row_start + x * 4;
                    if p + 3 >= dib.len() {
                        (0, 0, 0)
                    } else {
                        (dib[p + 2], dib[p + 1], dib[p])
                    }
                }
                16 => {
                    let p = row_start + x * 2;
                    if p + 1 >= dib.len() {
                        (0, 0, 0)
                    } else {
                        let px = u16::from_le_bytes([dib[p], dib[p + 1]]);
                        // 5-5-5 default for BI_RGB 16bpp
                        let r5 = ((px >> 10) & 0x1f) as u8;
                        let g5 = ((px >> 5) & 0x1f) as u8;
                        let b5 = (px & 0x1f) as u8;
                        ((r5 << 3) | (r5 >> 2), (g5 << 3) | (g5 >> 2), (b5 << 3) | (b5 >> 2))
                    }
                }
                8 => {
                    let p = row_start + x;
                    let idx = *dib.get(p).unwrap_or(&0) as usize;
                    let pe = palette_off + idx * 4;
                    if pe + 2 < dib.len() {
                        (dib[pe + 2], dib[pe + 1], dib[pe])
                    } else {
                        (0, 0, 0)
                    }
                }
                4 => {
                    let p = row_start + x / 2;
                    let byte = *dib.get(p).unwrap_or(&0);
                    let idx = if x % 2 == 0 { byte >> 4 } else { byte & 0xf } as usize;
                    let pe = palette_off + idx * 4;
                    if pe + 2 < dib.len() {
                        (dib[pe + 2], dib[pe + 1], dib[pe])
                    } else {
                        (0, 0, 0)
                    }
                }
                1 => {
                    let p = row_start + x / 8;
                    let byte = *dib.get(p).unwrap_or(&0);
                    let idx = ((byte >> (7 - (x % 8))) & 1) as usize;
                    let pe = palette_off + idx * 4;
                    if pe + 2 < dib.len() {
                        (dib[pe + 2], dib[pe + 1], dib[pe])
                    } else {
                        (0, 0, 0)
                    }
                }
                _ => return Err(format!("Unsupported BMP bpp {bpp}")),
            };
            let d = dst_row + x * 4;
            rgba[d] = r;
            rgba[d + 1] = g;
            rgba[d + 2] = b;
            rgba[d + 3] = 255;
        }
    }

    Ok(DecodedBitmap {
        width: width_u,
        height,
        bpp,
        rgba,
    })
}
