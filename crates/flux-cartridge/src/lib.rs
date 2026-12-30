use serde::{Deserialize, Serialize};
use std::env;
#[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
use std::fs::{self, OpenOptions};
#[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAGIC: [u8; 8] = *b"TRFLXC01";
pub const HEADER_BYTES: usize = 12;
pub const MAX_PAYLOAD_BYTES: usize = 256 * 1024;
pub const EXTENSION: &str = "flxc";
pub const CARTRIDGE_DIR_NAME: &str = "cartridges";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FluxCartridge {
    /// Application that saved the cartridge. It is metadata only; both FLUX apps
    /// accept cartridges from the other one.
    #[serde(default)]
    pub origin: String,
    pub name: String,
    pub prompt: String,
    pub width: u32,
    pub height: u32,
    pub steps: u32,
    pub seed: u64,
    /// HFlux guided denoise strength. Flux cartridges leave this unset.
    #[serde(default)]
    pub denoise: Option<f32>,
    pub igpu_attn: bool,
    pub extra_ap_workers: u32,
}

impl FluxCartridge {
    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("cartridge name is empty".to_owned());
        }
        if self.prompt.trim().is_empty() {
            return Err("cartridge prompt is empty".to_owned());
        }
        if self.width == 0 || self.height == 0 {
            return Err("cartridge resolution has a zero axis".to_owned());
        }
        if self.steps == 0 || self.steps > 64 {
            return Err(format!("cartridge steps {} are out of range", self.steps));
        }
        if self.extra_ap_workers > 64 {
            return Err(format!(
                "cartridge AP workers {} are out of range",
                self.extra_ap_workers
            ));
        }
        if let Some(denoise) = self.denoise
            && (!denoise.is_finite() || !(0.0..=1.0).contains(&denoise))
        {
            return Err(format!("cartridge denoise {denoise} is out of range"));
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, String> {
        self.validate()?;
        let payload =
            serde_json::to_vec(self).map_err(|e| format!("serialize FLUX cartridge: {e}"))?;
        if payload.is_empty() || payload.len() > MAX_PAYLOAD_BYTES {
            return Err(format!(
                "FLUX cartridge payload is {} bytes (limit {MAX_PAYLOAD_BYTES})",
                payload.len()
            ));
        }
        let mut bytes = Vec::with_capacity(HEADER_BYTES + payload.len());
        bytes.extend_from_slice(&MAGIC);
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&payload);
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let payload = container_payload(bytes)?;
        let cartridge: Self =
            serde_json::from_slice(payload).map_err(|e| format!("parse FLUX cartridge: {e}"))?;
        cartridge.validate()?;
        Ok(cartridge)
    }
}

/// Cheap prefix test used by TRUEOSFS content inference and directory scans.
pub fn has_container_header(bytes: &[u8]) -> bool {
    if bytes.len() < HEADER_BYTES || bytes[..8] != MAGIC {
        return false;
    }
    let payload_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    payload_len > 0 && payload_len <= MAX_PAYLOAD_BYTES
}

fn container_payload(bytes: &[u8]) -> Result<&[u8], String> {
    if !has_container_header(bytes) {
        return Err("not a TRFLXC01 cartridge container".to_owned());
    }
    let payload_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let expected_len = HEADER_BYTES
        .checked_add(payload_len)
        .ok_or_else(|| "FLUX cartridge length overflow".to_owned())?;
    if bytes.len() != expected_len {
        return Err(format!(
            "FLUX cartridge length mismatch: expected {expected_len}, got {}",
            bytes.len()
        ));
    }
    Ok(&bytes[HEADER_BYTES..])
}

pub fn display_name(prompt: &str) -> String {
    let mut name = String::new();
    for word in prompt.split_whitespace() {
        if !name.is_empty() {
            name.push(' ');
        }
        name.push_str(word);
        if name.chars().count() >= 64 {
            break;
        }
    }
    if name.chars().count() > 64 {
        name = name.chars().take(61).collect();
        name.push_str("...");
    }
    if name.is_empty() {
        "FLUX cartridge".to_owned()
    } else {
        name
    }
}

pub fn slug(text: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(ch.to_ascii_lowercase());
            if out.len() >= 40 {
                break;
            }
        } else {
            dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

#[derive(Clone, Debug)]
pub struct CartridgeEntry {
    pub path: PathBuf,
    pub cartridge: FluxCartridge,
}

#[derive(Clone, Debug, Default)]
pub struct CartridgeScan {
    pub entries: Vec<CartridgeEntry>,
    pub skipped: usize,
}

pub fn cartridge_dir() -> PathBuf {
    if let Ok(dir) = env::var("TRUEOS_FLUX_CARTRIDGE_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Ok(dir) = env::var("TRUEOS_FLUX_OUT_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir).join(CARTRIDGE_DIR_NAME);
    }
    if cfg!(any(target_os = "trueos", target_os = "zkvm")) {
        PathBuf::from("/common/flux").join(CARTRIDGE_DIR_NAME)
    } else {
        PathBuf::from("common/flux").join(CARTRIDGE_DIR_NAME)
    }
}

pub fn scan() -> Result<CartridgeScan, String> {
    scan_dir(&cartridge_dir())
}

pub fn load(path: &Path) -> Result<FluxCartridge, String> {
    let bytes = read_bytes(path)?;
    FluxCartridge::decode(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn scan_dir(dir: &Path) -> Result<CartridgeScan, String> {
    let mut candidates = list_candidates(dir)?;
    candidates.sort();
    let mut scan = CartridgeScan::default();
    for path in candidates {
        match load(&path) {
            Ok(cartridge) => scan.entries.push(CartridgeEntry { path, cartridge }),
            Err(_) => scan.skipped += 1,
        }
    }
    Ok(scan)
}

pub fn save(cartridge: &FluxCartridge) -> Result<PathBuf, String> {
    save_in(&cartridge_dir(), cartridge)
}

pub fn save_in(dir: &Path, cartridge: &FluxCartridge) -> Result<PathBuf, String> {
    let bytes = cartridge.encode()?;
    let slug = slug(&cartridge.name);
    let stem = if slug.is_empty() { "cartridge" } else { &slug };
    let base = format!("{stem}-s{}.{EXTENSION}", cartridge.seed);
    create_dir(dir)?;

    #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
    {
        for suffix in 0u64..1000 {
            let name = if suffix == 0 {
                base.clone()
            } else {
                format!("{stem}-s{}-{suffix}.{EXTENSION}", cartridge.seed)
            };
            let path = dir.join(name);
            let raw = path.display().to_string();
            match trueos::async_fs::block_on(trueos::async_fs::write_file_typed_checked(
                raw.as_bytes(),
                &bytes,
                trueos::async_fs::ContentTypeId::FLUX_CARTRIDGE,
                true,
                None,
            )) {
                Ok(()) => return Ok(path),
                Err(trueos::async_fs::ERR_ALREADY_EXISTS) => continue,
                Err(rc) => return Err(format!("write {raw}: rc={rc}")),
            }
        }
        return Err(format!(
            "save {}: too many existing cartridge names",
            dir.display()
        ));
    }

    #[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
    {
        for suffix in 0u64..1000 {
            let name = if suffix == 0 {
                base.clone()
            } else {
                format!("{stem}-s{}-{suffix}.{EXTENSION}", cartridge.seed)
            };
            let path = dir.join(name);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    file.write_all(&bytes)
                        .map_err(|e| format!("write {}: {e}", path.display()))?;
                    file.flush()
                        .map_err(|e| format!("flush {}: {e}", path.display()))?;
                    return Ok(path);
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(format!("create {}: {err}", path.display())),
            }
        }
        return Err(format!(
            "save {}: too many existing cartridge names",
            dir.display()
        ));
    }
}

fn create_dir(dir: &Path) -> Result<(), String> {
    #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
    {
        let raw = dir.display().to_string();
        trueos::async_fs::block_on(trueos::async_fs::create_dir_all(raw.as_bytes()))
            .map_err(|rc| format!("create dir {raw}: rc={rc}"))
    }
    #[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
    {
        fs::create_dir_all(dir).map_err(|e| format!("create dir {}: {e}", dir.display()))
    }
}

fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
    {
        let raw = path.display().to_string();
        trueos::async_fs::block_on(trueos::async_fs::read_file(raw.as_bytes()))
            .map_err(|rc| format!("read {raw}: rc={rc}"))
    }
    #[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
    {
        fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))
    }
}

fn list_candidates(dir: &Path) -> Result<Vec<PathBuf>, String> {
    #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
    {
        let raw = dir.display().to_string();
        let listing =
            match trueos::async_fs::block_on(trueos::async_fs::list_dir_typed(raw.as_bytes())) {
                Ok(listing) => listing,
                Err(_) => return Ok(Vec::new()),
            };
        Ok(listing
            .entries
            .into_iter()
            .filter(|entry| {
                entry.kind == trueos::async_fs::NodeKind::File
                    && entry.content_type == trueos::async_fs::ContentTypeId::FLUX_CARTRIDGE
                    && entry.name.to_ascii_lowercase().ends_with(".flxc")
            })
            .map(|entry| dir.join(entry.name))
            .collect())
    }
    #[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
    {
        let read_dir = match fs::read_dir(dir) {
            Ok(read_dir) => read_dir,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(format!("list {}: {err}", dir.display())),
        };
        Ok(read_dir
            .flatten()
            .filter(|entry| entry.path().is_file())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.to_ascii_lowercase().ends_with(".flxc"))
            })
            .map(|entry| entry.path())
            .collect())
    }
}

#[cfg(test)]
fn unique_temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    env::temp_dir().join(format!(
        "flux-cartridge-{}-{stamp}-{label}",
        std::process::id()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> FluxCartridge {
        FluxCartridge {
            origin: "flux".to_owned(),
            name: "Rusty robot on a beach".to_owned(),
            prompt: "A rusty robot walking on a sunlit beach".to_owned(),
            width: 512,
            height: 512,
            steps: 4,
            seed: 42,
            denoise: None,
            igpu_attn: true,
            extra_ap_workers: 9,
        }
    }

    #[test]
    fn round_trips_a_versioned_cartridge() {
        let cartridge = sample();
        let bytes = cartridge.encode().unwrap();
        assert!(has_container_header(&bytes));
        assert_eq!(FluxCartridge::decode(&bytes).unwrap(), cartridge);
        assert!(FluxCartridge::decode(&bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn rejects_wrong_magic_and_invalid_fields() {
        let mut bytes = sample().encode().unwrap();
        bytes[0] ^= 0xff;
        assert!(FluxCartridge::decode(&bytes).is_err());
        let mut bad = sample();
        bad.prompt.clear();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn saves_without_overwrite_and_scans_only_valid_cartridges() {
        let dir = unique_temp_dir("roundtrip");
        let cartridge = sample();
        let first = save_in(&dir, &cartridge).unwrap();
        let second = save_in(&dir, &cartridge).unwrap();
        assert_ne!(first, second);
        fs::write(dir.join("broken.flxc"), b"not a cartridge").unwrap();
        let scan = scan_dir(&dir).unwrap();
        assert_eq!(scan.entries.len(), 2);
        assert_eq!(scan.skipped, 1);
        assert!(
            scan.entries
                .iter()
                .all(|entry| entry.cartridge == cartridge)
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
