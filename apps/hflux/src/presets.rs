//! Built-in animal & style prompt presets with pre-baked Qwen3-4B embeddings
//! (`HFP1` format, F16). Lets `hflux` run with only 2 seedfiles:
//! `flux-2-klein-4b-Q8_0.gguf` + `flux2-vae.safetensors`.

pub struct Preset {
    pub tag: &'static str,
    pub prompt: &'static str,
}

pub const PRESETS: &[Preset] = &[
    Preset {
        tag: "bear",
        prompt: "Photorealistic brown grizzly bear standing in soft forest daylight, dense textured fur, sharp eyes, 35mm wildlife photography, clean natural background",
    },
    Preset {
        tag: "cat",
        prompt: "Photorealistic ginger tabby cat, soft layered fur texture, warm natural studio lighting, sharp whiskers, 35mm photography, clean backdrop",
    },
    Preset {
        tag: "cow",
        prompt: "Photorealistic dairy cow standing calmly in soft daylight, detailed short coat and muzzle texture, 35mm wildlife photography, clean pastel backdrop",
    },
    Preset {
        tag: "goat",
        prompt: "Photorealistic mountain goat with curved horns, woolly textured coat, soft overcast natural light, 35mm photography, clean muted backdrop",
    },
    Preset {
        tag: "horse",
        prompt: "Photorealistic chestnut horse with flowing mane, glossy short coat, warm golden hour rim light, 35mm photography, clean studio backdrop",
    },
    Preset {
        tag: "kangaroo",
        prompt: "Photorealistic Australian red kangaroo, soft ochre short fur, warm outback sunlight, crisp 35mm wildlife photography, clean muted backdrop",
    },
    Preset {
        tag: "pig",
        prompt: "Photorealistic pink farm pig, fine skin bristle texture, soft diffused daylight, clean 35mm photography, simple muted backdrop",
    },
    Preset {
        tag: "rat",
        prompt: "Photorealistic small grey-brown rat, fine sleek fur and whiskers, soft studio key light, macro 35mm photography, clean muted backdrop",
    },
    Preset {
        tag: "wildcard-photo",
        prompt: "Photorealistic wildlife animal, rich natural fur and skin detail, soft studio lighting, crisp 35mm photography",
    },
    Preset {
        tag: "wildcard-clay",
        prompt: "Hand-painted stylized 3D figurine, warm clay and subtle brushstroke texture, soft rim light, miniature photography",
    },
];

pub fn match_animal_preset_index(filename: &str) -> Option<usize> {
    let lower = filename.to_ascii_lowercase();
    for (idx, preset) in PRESETS.iter().enumerate().take(8) {
        let needle = format!("-{}-", preset.tag);
        if lower.contains(&needle) || lower.contains(preset.tag) {
            return Some(idx);
        }
    }
    None
}

#[cfg(feature = "candle-cpu")]
const EMBED_BYTES: &[u8] = include_bytes!("../assets/preset_embeds.bin");

#[cfg(feature = "candle-cpu")]
fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = ((bits >> 10) & 0x1f) as i32;
    let mant = (bits & 0x03ff) as u32;
    if exp == 0 {
        if mant == 0 {
            f32::from_bits(sign)
        } else {
            let mut m = mant;
            let mut e = -14i32;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            let f_exp = ((e + 127) as u32) << 23;
            f32::from_bits(sign | f_exp | (m << 13))
        }
    } else if exp == 31 {
        f32::from_bits(sign | 0x7f80_0000 | (mant << 13))
    } else {
        let f_exp = ((exp - 15 + 127) as u32) << 23;
        f32::from_bits(sign | f_exp | (mant << 13))
    }
}

#[cfg(feature = "candle-cpu")]
pub fn lookup_preset_embed(prompt: &str, device: &candle_core::Device) -> Option<candle_core::Tensor> {
    if EMBED_BYTES.len() < 8 || &EMBED_BYTES[0..4] != b"HFP1" {
        return None;
    }
    let count = u32::from_le_bytes(EMBED_BYTES[4..8].try_into().ok()?) as usize;
    let mut cur = 8usize;
    for _ in 0..count {
        let plen = u16::from_le_bytes(EMBED_BYTES.get(cur..cur + 2)?.try_into().ok()?) as usize;
        cur += 2;
        let pbytes = EMBED_BYTES.get(cur..cur + plen)?;
        cur += plen;
        let pstr = core::str::from_utf8(pbytes).ok()?;
        let seq_len = u32::from_le_bytes(EMBED_BYTES.get(cur..cur + 4)?.try_into().ok()?) as usize;
        cur += 4;
        let dim = u32::from_le_bytes(EMBED_BYTES.get(cur..cur + 4)?.try_into().ok()?) as usize;
        cur += 4;
        let elem_count = seq_len.checked_mul(dim)?;
        let data_bytes = elem_count.checked_mul(2)?;
        let raw = EMBED_BYTES.get(cur..cur + data_bytes)?;
        cur += data_bytes;
        if pstr == prompt {
            let mut vals = Vec::with_capacity(elem_count);
            for chunk in raw.chunks_exact(2) {
                vals.push(f16_bits_to_f32(u16::from_le_bytes([chunk[0], chunk[1]])));
            }
            return candle_core::Tensor::from_vec(vals, (1, seq_len, dim), device).ok();
        }
    }
    None
}

#[cfg(feature = "candle-cpu")]
#[allow(dead_code)]
pub fn has_baked_embeds() -> bool {
    EMBED_BYTES.len() >= 8 && &EMBED_BYTES[0..4] == b"HFP1"
}
