//! Built-in animal & style prompt presets with pre-baked Qwen3-4B embeddings
//! (`HFP1` format, F16). Lets `hflux` run with only 2 seedfiles:
//! `flux-2-klein-4b-Q8_0.gguf` + `flux2-vae.safetensors`.

pub struct Preset {
    pub tag: &'static str,
    pub prompt: &'static str,
    pub animal: Option<&'static str>,
}

pub const GENERIC_PRESET_INDEX: usize = 0;

pub const PRESETS: &[Preset] = &[
    Preset {
        tag: "lowPolyAnimalCartridge",
        prompt: "Single low-poly animal figurine, faceted geometric planes, clean pale matte surface, natural proportions, soft studio lighting, simple neutral backdrop, 35mm product photography",
        animal: None,
    },
    Preset {
        tag: "lowPolyBearCartridge",
        prompt: "Single low-poly brown bear figurine, faceted geometric planes, warm brown matte surface, stocky natural proportions, soft studio lighting, simple neutral backdrop, 35mm product photography",
        animal: Some("bear"),
    },
    Preset {
        tag: "lowPolyHorseCartridge",
        prompt: "Single low-poly horse figurine, faceted geometric planes, chestnut matte surface, long neck and flowing polygonal mane, soft studio lighting, simple neutral backdrop, 35mm product photography",
        animal: Some("horse"),
    },
    Preset {
        tag: "iceCrystalDragonCartridge",
        prompt: "Single ice crystal dragon figurine, faceted translucent blue crystal scales, sharp geometric wings and horns, cool rim lighting, simple dark neutral backdrop, 35mm product photography",
        animal: Some("dragon"),
    },
];

pub fn match_animal_preset_index(filename: &str) -> usize {
    let lower = filename.to_ascii_lowercase();
    for (idx, preset) in PRESETS.iter().enumerate() {
        if let Some(animal) = preset.animal
            && lower.contains(animal)
        {
            return idx;
        }
    }
    GENERIC_PRESET_INDEX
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animal_cartridges_choose_specific_matches_with_generic_fallback() {
        assert_eq!(
            match_animal_preset_index("shot-0001-bear-fluxclay.png"),
            1
        );
        assert_eq!(
            match_animal_preset_index("shot-0002-horse-n64tris.png"),
            2
        );
        assert_eq!(match_animal_preset_index("ice-dragon.png"), 3);
        assert_eq!(match_animal_preset_index("shot-0003-cat-fluxclay.png"), 0);
        assert_eq!(match_animal_preset_index("custom-image.png"), 0);
    }

    #[test]
    fn all_preset_names_use_the_cartridge_suffix() {
        assert_eq!(PRESETS[GENERIC_PRESET_INDEX].tag, "lowPolyAnimalCartridge");
        assert!(PRESETS.iter().all(|preset| preset.tag.ends_with("Cartridge")));
    }
}
