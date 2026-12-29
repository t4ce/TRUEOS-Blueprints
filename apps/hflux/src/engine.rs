use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_GENERATION_EXTENT: (u32, u32) = (256, 256);
pub const MAX_GENERATION_EXTENT: u32 = 1024;
/// FLUX.2 packs 16x16 pixels per latent token, so asset-sized generation keeps
/// each axis on that lattice instead of rescaling the precursor.
pub const GENERATION_EXTENT_ALIGNMENT: u32 = 16;

pub fn validate_generation_extent(width: u32, height: u32) -> Result<(usize, usize), String> {
    if width == 0 || height == 0 {
        return Err("Snapshot resolution has zero dimensions".to_owned());
    }
    if width > MAX_GENERATION_EXTENT || height > MAX_GENERATION_EXTENT {
        return Err(format!(
            "Snapshot {width}x{height} exceeds the {MAX_GENERATION_EXTENT}x{MAX_GENERATION_EXTENT} generation soft cap"
        ));
    }
    if !width.is_multiple_of(GENERATION_EXTENT_ALIGNMENT)
        || !height.is_multiple_of(GENERATION_EXTENT_ALIGNMENT)
    {
        return Err(format!(
            "Snapshot {width}x{height} must have dimensions divisible by {GENERATION_EXTENT_ALIGNMENT}"
        ));
    }
    Ok((width as usize, height as usize))
}

#[derive(Clone, Debug)]
pub struct GenerationConfig {
    pub prompt: String,
    pub width: u32,
    pub height: u32,
    pub steps: usize,
    pub denoise: f32,
    pub init_image: Option<PathBuf>,
    pub low_ram: bool,
    pub warm_ram: bool,
    pub igpu_attn: bool,
    pub txt_trim: bool,
    pub extra_ap_workers: usize,
    pub seed: u64,
}

#[derive(Clone, Debug)]
pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    pub title: String,
    pub rgb: Vec<u8>,
    pub is_final: bool,
}

static CPU_FALLBACK_TIER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static GPU_FALLBACK_TIER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static CANCEL_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn reset_fallback_tiers() {
    CPU_FALLBACK_TIER.store(0, std::sync::atomic::Ordering::Relaxed);
    GPU_FALLBACK_TIER.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[allow(dead_code)]
pub(crate) fn note_cpu_fallback(tier: u32) {
    CPU_FALLBACK_TIER.fetch_max(tier, std::sync::atomic::Ordering::Relaxed);
}

#[allow(dead_code)]
pub(crate) fn note_gpu_fallback(tier: u32) {
    GPU_FALLBACK_TIER.fetch_max(tier, std::sync::atomic::Ordering::Relaxed);
}

pub fn fallback_tiers() -> (u32, u32) {
    (
        CPU_FALLBACK_TIER.load(std::sync::atomic::Ordering::Relaxed),
        GPU_FALLBACK_TIER.load(std::sync::atomic::Ordering::Relaxed),
    )
}

pub fn request_cancel() {
    CANCEL_REQUESTED.store(true, std::sync::atomic::Ordering::Release);
}

pub fn clear_cancel() {
    CANCEL_REQUESTED.store(false, std::sync::atomic::Ordering::Release);
}

pub fn is_cancelled() -> bool {
    CANCEL_REQUESTED.load(std::sync::atomic::Ordering::Acquire)
}

#[derive(Clone, Debug)]
pub struct StageProgress {
    pub stage: u8,
    pub total_stages: u8,
    pub percent: u16,
    pub label: String,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct AssetStatus {
    pub rel_path: &'static str,
    pub role: &'static str,
    pub approx_size: &'static str,
    pub required: bool,
    pub present: bool,
    pub bytes: u64,
}

#[derive(Clone, Debug)]
pub struct ModelInventory {
    pub root: PathBuf,
    pub assets: Vec<AssetStatus>,
}

impl ModelInventory {
    pub fn ready(&self) -> bool {
        self.assets.iter().filter(|a| a.required).all(|a| a.present)
    }

    pub fn missing_count(&self) -> usize {
        self.assets
            .iter()
            .filter(|a| a.required && !a.present)
            .count()
    }

}

pub fn model_root() -> PathBuf {
    if let Ok(root) = std::env::var("TRUEOS_FLUX_MODELS")
        && !root.trim().is_empty()
    {
        return PathBuf::from(root);
    }
    if cfg!(target_os = "trueos") {
        let candidates = [
            PathBuf::from("models"),
            PathBuf::from("/common/3DRF/models"),
            PathBuf::from("/common/models"),
        ];
        for c in &candidates {
            let (present, _) = inspect_asset_or_parts(&c.join("klein4b/flux-2-klein-4b-Q8_0.gguf"));
            if present {
                return c.clone();
            }
        }
        return PathBuf::from("models");
    }
    if let Ok(app_root) = std::env::var("TRUEOS_APP_FS_ROOT")
        && !app_root.trim().is_empty()
    {
        return PathBuf::from(app_root).join("models");
    }
    let host_candidates = [
        PathBuf::from("models"),
        PathBuf::from("../models"),
        PathBuf::from("/run/media/t4ce/Data 1,0 TB/TrueOSSeedFs/flux/models"),
    ];
    for c in &host_candidates {
        let (present, _) = inspect_asset_or_parts(&c.join("klein4b/flux-2-klein-4b-Q8_0.gguf"));
        if present {
            return c.clone();
        }
    }
    PathBuf::from("models")
}

pub fn common_flux_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("TRUEOS_3DRF_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Ok(dir) = std::env::var("TRUEOS_FLUX_OUT_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    if cfg!(target_os = "trueos") {
        // Shared `/common/3DRF` (`apps/common/3DRF` on TrueOSFS) bridged from `3DFluxRefine`.
        return PathBuf::from("/common/3DRF");
    }
    PathBuf::from("common/3DRF")
}

pub fn next_output_path() -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    common_flux_dir().join(format!("refined-{ts}.png"))
}

pub fn refined_output_path(init_image: Option<&Path>, denoise: f32, seed: u64) -> PathBuf {
    let stem = init_image
        .and_then(|p| p.file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or("blank");
    let dpct = (denoise.clamp(0.0, 1.0) * 100.0).round() as u32;
    common_flux_dir().join(format!("refined-{stem}-d{dpct}-s{seed}.png"))
}

/// Scans `/common/3DRF` for 3D input snapshots (`latest.png` + `shot-*.png` and any
/// other non-`refined-*` PNGs).
pub fn list_3drf_snapshots() -> Vec<PathBuf> {
    let dir = common_flux_dir();
    let mut found: Vec<String> = Vec::new();
    #[cfg(target_os = "trueos")]
    {
        let dir_str = dir.display().to_string();
        if let Ok(listing) =
            trueos::async_fs::block_on(trueos::async_fs::list_dir(dir_str.as_bytes()))
        {
            for entry in &listing.entries {
                if entry.kind == trueos::async_fs::NodeKind::File {
                    let lower = entry.name.to_ascii_lowercase();
                    if lower.ends_with(".png") && !lower.starts_with("refined-") {
                        found.push(entry.name.clone());
                    }
                }
            }
        }
    }
    #[cfg(not(target_os = "trueos"))]
    {
        if let Ok(rd) = fs::read_dir(&dir) {
            for entry in rd.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    let lower = name.to_ascii_lowercase();
                    if lower.ends_with(".png")
                        && !lower.starts_with("refined-")
                        && entry.path().is_file()
                    {
                        found.push(name.to_owned());
                    }
                }
            }
        }
    }
    found.sort_by(|a, b| match (a == "latest.png", b == "latest.png") {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => b.cmp(a), // newest shot-NNNN first
    });
    found.into_iter().map(|n| dir.join(n)).collect()
}

pub fn load_png_rgb_resized(
    path: &Path,
    target_w: usize,
    target_h: usize,
) -> Result<(u32, u32, Vec<u8>), String> {
    let (src_w, src_h, src_rgb) = load_png_rgb(path)?;
    let src_w = src_w as usize;
    let src_h = src_h as usize;

    if src_w == target_w && src_h == target_h {
        return Ok((target_w as u32, target_h as u32, src_rgb));
    }

    let mut out = vec![0u8; target_w * target_h * 3];
    for y in 0..target_h {
        let sy = (y * src_h) / target_h;
        for x in 0..target_w {
            let sx = (x * src_w) / target_w;
            let si = (sy * src_w + sx) * 3;
            let di = (y * target_w + x) * 3;
            out[di..di + 3].copy_from_slice(&src_rgb[si..si + 3]);
        }
    }
    Ok((target_w as u32, target_h as u32, out))
}

/// Decode a PNG at its stored resolution without resizing its pixels.
pub fn load_png_rgb(path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
    let bytes = read_file_bytes_any(path)?;
    let mut decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG decode {}: {e}", path.display()))?;
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("PNG frame {}: {e}", path.display()))?;
    let src_w = info.width as usize;
    let src_h = info.height as usize;
    if src_w == 0 || src_h == 0 {
        return Err(format!("PNG {} has zero dimensions", path.display()));
    }
    let data = &buf[..info.buffer_size()];
    let mut src_rgb = vec![0u8; src_w * src_h * 3];
    match info.color_type {
        png::ColorType::Rgb => {
            let need = src_rgb.len();
            if data.len() < need {
                return Err(format!("PNG {} truncated RGB data", path.display()));
            }
            src_rgb.copy_from_slice(&data[..need]);
        }
        png::ColorType::Rgba => {
            for (src, dst) in data.chunks_exact(4).zip(src_rgb.chunks_exact_mut(3)) {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
            }
        }
        png::ColorType::Grayscale => {
            for (&g, dst) in data.iter().zip(src_rgb.chunks_exact_mut(3)) {
                dst[0] = g;
                dst[1] = g;
                dst[2] = g;
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for (ga, dst) in data.chunks_exact(2).zip(src_rgb.chunks_exact_mut(3)) {
                dst[0] = ga[0];
                dst[1] = ga[0];
                dst[2] = ga[0];
            }
        }
        other => {
            return Err(format!(
                "PNG {} unsupported color type {other:?}",
                path.display()
            ));
        }
    }
    Ok((src_w as u32, src_h as u32, src_rgb))
}

const PNG_HEADER_BYTES: usize = 24;
const PNG_SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";

/// Read the width and height recorded in a PNG's IHDR header.
pub fn read_png_dimensions(path: &Path) -> Result<(u32, u32), String> {
    let header = read_file_prefix_any(path, PNG_HEADER_BYTES)?;
    png_dimensions_from_header(&header)
        .map_err(|reason| format!("PNG header {}: {reason}", path.display()))
}

fn png_dimensions_from_header(header: &[u8]) -> Result<(u32, u32), &'static str> {
    if header.len() < PNG_HEADER_BYTES || header[..8] != PNG_SIGNATURE {
        return Err("invalid signature");
    }
    if header[8..12] != 13u32.to_be_bytes() || &header[12..16] != b"IHDR" {
        return Err("missing IHDR");
    }
    let width = u32::from_be_bytes(header[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(header[20..24].try_into().unwrap());
    if width == 0 || height == 0 {
        return Err("zero dimensions");
    }
    Ok((width, height))
}

fn read_file_prefix_any(path: &Path, max_len: usize) -> Result<Vec<u8>, String> {
    if let Ok(mut file) = fs::File::open(path) {
        let mut bytes = vec![0u8; max_len];
        let mut filled = 0;
        while filled < max_len {
            match file.read(&mut bytes[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(format!("read {}: {error}", path.display())),
            }
        }
        bytes.truncate(filled);
        return Ok(bytes);
    }
    #[cfg(target_os = "trueos")]
    if let Some(raw) = path.to_str() {
        let mut bytes = trueos::async_fs::block_on(trueos::async_fs::read_file(raw.as_bytes()))
            .map_err(|rc| format!("async_fs read {raw}: rc={rc}"))?;
        bytes.truncate(max_len);
        return Ok(bytes);
    }
    Err(format!("cannot read {}", path.display()))
}

#[cfg(test)]
mod png_input_tests {
    use super::*;

    #[test]
    fn png_header_and_decode_use_the_stored_asset_extent() {
        let mut encoded = Vec::new();
        let pixels = [200, 100, 50, 10, 20, 30, 40, 50, 60, 70, 80, 90];
        {
            let mut encoder = png::Encoder::new(&mut encoded, 2, 2);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&pixels).unwrap();
        }

        let path = std::env::temp_dir().join(format!("hflux-png-input-{}.png", std::process::id()));
        fs::write(&path, encoded).unwrap();
        assert_eq!(read_png_dimensions(&path), Ok((2, 2)));
        assert_eq!(load_png_rgb(&path), Ok((2, 2, pixels.to_vec())));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn generation_extent_accepts_exact_asset_sizes_within_the_soft_cap() {
        assert_eq!(validate_generation_extent(256, 256), Ok((256, 256)));
        assert_eq!(validate_generation_extent(768, 512), Ok((768, 512)));
        assert_eq!(validate_generation_extent(1024, 1024), Ok((1024, 1024)));
        assert!(validate_generation_extent(1280, 1024).is_err());
        assert!(validate_generation_extent(300, 256).is_err());
    }
}

fn read_file_bytes_any(path: &Path) -> Result<Vec<u8>, String> {
    if let Ok(b) = fs::read(path) {
        return Ok(b);
    }
    #[cfg(target_os = "trueos")]
    if let Some(raw) = path.to_str() {
        return trueos::async_fs::block_on(trueos::async_fs::read_file(raw.as_bytes()))
            .map_err(|rc| format!("async_fs read {raw}: rc={rc}"));
    }
    Err(format!("cannot read {}", path.display()))
}

pub fn inspect_models() -> ModelInventory {
    let root = model_root();
    let required = [
        (
            "klein4b/flux-2-klein-4b-Q8_0.gguf",
            "FLUX.2 [klein] 4B DiT (Q8_0)",
            "~4.0 GB",
            true,
        ),
        (
            "klein4b/flux2-vae.safetensors",
            "FLUX.2 32-ch VAE (enc+dec)",
            "~321 MB",
            true,
        ),
    ];

    let assets = required
        .into_iter()
        .map(|(rel_path, role, approx_size, req)| {
            let full = root.join(rel_path);
            let (present, bytes) = inspect_asset_or_parts(&full);
            AssetStatus {
                rel_path,
                role,
                approx_size,
                required: req,
                present,
                bytes,
            }
        })
        .collect();

    ModelInventory { root, assets }
}

fn inspect_asset_or_parts(target: &Path) -> (bool, u64) {
    if let Some(len) = file_len(target)
        && len > 0
    {
        return (true, len);
    }
    let mut total = 0u64;
    let mut idx = 0usize;
    while let Some(part) = part_path(target, idx) {
        let Some(len) = file_len(&part) else {
            break;
        };
        if len == 0 {
            break;
        }
        total = total.saturating_add(len);
        idx += 1;
    }
    (idx > 0 && total > 0, total)
}

fn file_len(path: &Path) -> Option<u64> {
    if let Ok(meta) = fs::metadata(path)
        && meta.is_file()
    {
        return Some(meta.len());
    }
    #[cfg(target_os = "trueos")]
    if let Some(raw) = path.to_str()
        && let Ok(meta) = trueos::async_fs::block_on(trueos::async_fs::metadata(raw.as_bytes()))
        && meta.kind == trueos::async_fs::NodeKind::File
    {
        return Some(meta.len);
    }
    None
}

fn part_path(target: &Path, index: usize) -> Option<PathBuf> {
    let name = target.file_name()?.to_str()?;
    Some(target.with_file_name(format!("{name}.part{index:02}")))
}

const PART_CACHE_BYTES: usize = 1024 * 1024;

#[cfg(target_os = "trueos")]
const IO_BACKEND_NAME: &str = "trueos-async-obj-1mib";
#[cfg(not(target_os = "trueos"))]
const IO_BACKEND_NAME: &str = "std-file";

static LOG_FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn log_event(message: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    #[cfg(target_os = "trueos")]
    {
        let _ = trueos::logl::log_record(
            trueos::logl::level::IMPORTANT,
            "blueprint/hflux",
            message,
        );
    }
    let _guard = LOG_FILE_LOCK.lock();
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("hflux-run.log")
    {
        use std::io::Write;
        let _ = writeln!(file, "[{ts}] {message}");
        let _ = file.flush();
    }
}

#[cfg(all(feature = "candle-cpu", target_os = "trueos"))]
mod native_io {
    use std::io;
    use std::path::Path;

    const OBJ_OPEN: u32 = 1;
    const OBJ_FLAG_READ: u32 = 1;
    const OBJ_CLOSE: u32 = 8;
    const OBJ_PREAD: u32 = 12;
    const MAX_TRANSFER_BYTES: usize = 1024 * 1024;
    // Matches `PAYLOAD_CAP` (`160 KiB - 56`) in TRUEOS `vmcall.rs`.
    const RESULT_READ_CHUNK: usize = 160 * 1024 - 56;

    unsafe extern "C" {
        fn trueos_cabi_async_fs_object_start_v1(request_ptr: *const u8, request_len: usize) -> i32;
        fn trueos_cabi_async_fs_status(id: u32) -> i32;
        fn trueos_cabi_async_fs_result_len(id: u32) -> isize;
        fn trueos_cabi_async_fs_result_read(
            id: u32,
            offset: usize,
            out_ptr: *mut u8,
            out_cap: usize,
        ) -> isize;
        fn trueos_cabi_async_fs_discard(id: u32) -> i32;
    }

    struct AsyncOpGuard(u32);

    impl Drop for AsyncOpGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                let _ = unsafe { trueos_cabi_async_fs_discard(self.0) };
                self.0 = 0;
            }
        }
    }

    fn err_from_code(code: i32) -> io::Error {
        let kind = match code {
            -1 | -4 | -6 => io::ErrorKind::InvalidInput,
            -3 => io::ErrorKind::OutOfMemory,
            -7 => io::ErrorKind::FileTooLarge,
            -8 => io::ErrorKind::NotFound,
            -14 => io::ErrorKind::TimedOut,
            -17 | -18 => io::ErrorKind::WouldBlock,
            -19 => io::ErrorKind::PermissionDenied,
            _ => io::ErrorKind::Other,
        };
        io::Error::new(kind, format!("trueos async file-object error {code}"))
    }

    fn start_object(
        op: u32,
        flags: u32,
        object: u64,
        arg: u64,
        payload: &[u8],
    ) -> io::Result<AsyncOpGuard> {
        let mut req = [0u8; 24 + 1024];
        if payload.len() > 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path exceeds 1024 bytes",
            ));
        }
        req[0..4].copy_from_slice(&op.to_le_bytes());
        req[4..8].copy_from_slice(&flags.to_le_bytes());
        req[8..16].copy_from_slice(&object.to_le_bytes());
        req[16..24].copy_from_slice(&arg.to_le_bytes());
        req[24..24 + payload.len()].copy_from_slice(payload);
        let id = unsafe {
            trueos_cabi_async_fs_object_start_v1(req.as_ptr(), 24 + payload.len())
        };
        if id <= 0 {
            Err(err_from_code(if id == 0 { -4 } else { id }))
        } else {
            Ok(AsyncOpGuard(id as u32))
        }
    }

    fn wait_ready(op_id: u32) -> io::Result<()> {
        loop {
            match unsafe { trueos_cabi_async_fs_status(op_id) } {
                0 => trueos::vsys::poll_once(),
                1 => return Ok(()),
                code => return Err(err_from_code(code)),
            }
        }
    }

    pub(super) struct PartFile {
        handle: u64,
    }

    impl PartFile {
        pub(super) fn open(path: &Path) -> Result<Self, String> {
            let raw = path
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 path {}", path.display()))?;
            let bytes = raw.as_bytes();
            if bytes.is_empty() || bytes.contains(&0) {
                return Err(format!("invalid path {}", path.display()));
            }
            let op = start_object(OBJ_OPEN, OBJ_FLAG_READ, 0, 0, bytes)
                .map_err(|e| format!("open {}: {e}", path.display()))?;
            wait_ready(op.0).map_err(|e| format!("open {}: {e}", path.display()))?;
            let len = unsafe { trueos_cabi_async_fs_result_len(op.0) };
            if len != 8 {
                return Err(format!("open {}: unexpected handle len {len}", path.display()));
            }
            let mut hbuf = [0u8; 8];
            let got = unsafe {
                trueos_cabi_async_fs_result_read(op.0, 0, hbuf.as_mut_ptr(), hbuf.len())
            };
            if got != 8 {
                return Err(format!("open {}: handle read failed ({got})", path.display()));
            }
            let handle = u64::from_le_bytes(hbuf);
            if handle == 0 {
                return Err(format!("open {}: zero file-object handle", path.display()));
            }
            Ok(Self { handle })
        }

        pub(super) fn pread_at(&mut self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
            let want = out.len().min(MAX_TRANSFER_BYTES);
            if want == 0 {
                return Ok(0);
            }
            let op = start_object(OBJ_PREAD, want as u32, self.handle, offset, &[])?;
            wait_ready(op.0)?;
            let len = unsafe { trueos_cabi_async_fs_result_len(op.0) };
            if len < 0 {
                return Err(err_from_code(len as i32));
            }
            let total = (len as usize).min(want);
            let mut off = 0usize;
            while off < total {
                let cap = (total - off).min(RESULT_READ_CHUNK);
                let got = unsafe {
                    trueos_cabi_async_fs_result_read(
                        op.0,
                        off,
                        out[off..].as_mut_ptr(),
                        cap,
                    )
                };
                if got < 0 {
                    return Err(err_from_code(got as i32));
                }
                if got == 0 {
                    break;
                }
                off = off.saturating_add(got as usize);
            }
            Ok(off)
        }
    }

    impl Drop for PartFile {
        fn drop(&mut self) {
            if self.handle != 0 {
                if let Ok(op) = start_object(OBJ_CLOSE, 0, self.handle, 0, &[]) {
                    let _ = wait_ready(op.0);
                }
                self.handle = 0;
            }
        }
    }
}

#[cfg(all(feature = "candle-cpu", not(target_os = "trueos")))]
mod native_io {
    use std::fs;
    use std::io::{self, Read, Seek};
    use std::path::Path;

    pub(super) struct PartFile {
        file: fs::File,
    }

    impl PartFile {
        pub(super) fn open(path: &Path) -> Result<Self, String> {
            let file =
                fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
            Ok(Self { file })
        }

        pub(super) fn pread_at(&mut self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
            self.file.seek(io::SeekFrom::Start(offset))?;
            self.file.read(out)
        }
    }
}

#[cfg(feature = "candle-cpu")]
struct PartReader {
    files: Vec<(native_io::PartFile, u64)>,
    total_len: u64,
    pos: u64,
    cache: Vec<u8>,
    cache_start: u64,
    cache_len: usize,
}

#[cfg(feature = "candle-cpu")]
impl PartReader {
    fn open(target: &Path) -> Result<Self, String> {
        if let Some(len) = file_len(target) {
            let f = native_io::PartFile::open(target)?;
            return Ok(Self {
                files: vec![(f, len)],
                total_len: len,
                pos: 0,
                cache: vec![0u8; PART_CACHE_BYTES],
                cache_start: 0,
                cache_len: 0,
            });
        }
        let mut files = Vec::new();
        let mut total_len = 0u64;
        let mut idx = 0usize;
        while let Some(part) = part_path(target, idx) {
            let Some(len) = file_len(&part) else {
                break;
            };
            let f = native_io::PartFile::open(&part)?;
            files.push((f, len));
            total_len = total_len.saturating_add(len);
            idx += 1;
        }
        if files.is_empty() {
            return Err(format!("missing asset {}", target.display()));
        }
        Ok(Self {
            files,
            total_len,
            pos: 0,
            cache: vec![0u8; PART_CACHE_BYTES],
            cache_start: 0,
            cache_len: 0,
        })
    }

    fn read_raw_at(&mut self, pos: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut offset = pos;
        for (file, len) in &mut self.files {
            if offset < *len {
                let avail = (*len - offset).min(buf.len() as u64) as usize;
                return file.pread_at(offset, &mut buf[..avail]);
            }
            offset -= *len;
        }
        Ok(0)
    }
}

#[cfg(feature = "candle-cpu")]
impl std::io::Read for PartReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() || self.pos >= self.total_len {
            return Ok(0);
        }
        let cache_end = self.cache_start.saturating_add(self.cache_len as u64);
        if self.pos >= self.cache_start && self.pos < cache_end {
            let in_cache = (self.pos - self.cache_start) as usize;
            let avail = (self.cache_len - in_cache).min(buf.len());
            buf[..avail].copy_from_slice(&self.cache[in_cache..in_cache + avail]);
            self.pos = self.pos.saturating_add(avail as u64);
            return Ok(avail);
        }
        if buf.len() >= PART_CACHE_BYTES {
            let n = self.read_raw_at(self.pos, buf)?;
            self.pos = self.pos.saturating_add(n as u64);
            return Ok(n);
        }
        let mut tmp = std::mem::take(&mut self.cache);
        let read_res = self.read_raw_at(self.pos, &mut tmp);
        self.cache = tmp;
        let filled = read_res?;
        self.cache_start = self.pos;
        self.cache_len = filled;
        if filled == 0 {
            return Ok(0);
        }
        let avail = filled.min(buf.len());
        buf[..avail].copy_from_slice(&self.cache[..avail]);
        self.pos = self.pos.saturating_add(avail as u64);
        Ok(avail)
    }
}

#[cfg(feature = "candle-cpu")]
impl std::io::Seek for PartReader {
    fn seek(&mut self, style: std::io::SeekFrom) -> std::io::Result<u64> {
        let next = match style {
            std::io::SeekFrom::Start(n) => i128::from(n),
            std::io::SeekFrom::End(n) => i128::from(self.total_len) + i128::from(n),
            std::io::SeekFrom::Current(n) => i128::from(self.pos) + i128::from(n),
        };
        if next < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.pos = u64::try_from(next).unwrap_or(u64::MAX);
        Ok(self.pos)
    }
}

#[cfg(feature = "candle-cpu")]
#[derive(serde::Deserialize)]
struct SafetensorEntry {
    dtype: String,
    shape: Vec<usize>,
    data_offsets: [u64; 2],
}

#[cfg(feature = "candle-cpu")]
struct PartSafetensorsBackend {
    reader: std::sync::Mutex<PartReader>,
    data_base: u64,
    tensors: std::collections::HashMap<String, SafetensorEntry>,
}

#[cfg(feature = "candle-cpu")]
impl PartSafetensorsBackend {
    fn open(target: &Path) -> Result<Self, String> {
        use std::io::Read;

        let mut reader = PartReader::open(target)?;
        let mut len_buf = [0u8; 8];
        reader
            .read_exact(&mut len_buf)
            .map_err(|e| format!("safetensors header len {}: {e}", target.display()))?;
        let header_len = u64::from_le_bytes(len_buf);
        let header_usize = usize::try_from(header_len)
            .map_err(|_| format!("safetensors header too large: {}", target.display()))?;
        let mut header_bytes = vec![0u8; header_usize];
        reader
            .read_exact(&mut header_bytes)
            .map_err(|e| format!("safetensors header {}: {e}", target.display()))?;
        let raw_map: std::collections::HashMap<String, serde_json::Value> =
            serde_json::from_slice(&header_bytes)
                .map_err(|e| format!("safetensors json {}: {e}", target.display()))?;
        let mut tensors = std::collections::HashMap::with_capacity(raw_map.len());
        for (name, val) in raw_map {
            if name == "__metadata__" {
                continue;
            }
            let entry: SafetensorEntry = serde_json::from_value(val)
                .map_err(|e| format!("safetensors entry {name}: {e}"))?;
            tensors.insert(name, entry);
        }
        Ok(Self {
            reader: std::sync::Mutex::new(reader),
            data_base: 8 + header_len,
            tensors,
        })
    }

    fn parse_dtype(raw: &str) -> candle_core::Result<candle_core::DType> {
        match raw {
            "F16" => Ok(candle_core::DType::F16),
            "BF16" => Ok(candle_core::DType::BF16),
            "F32" => Ok(candle_core::DType::F32),
            "F64" => Ok(candle_core::DType::F64),
            "U8" => Ok(candle_core::DType::U8),
            "U32" => Ok(candle_core::DType::U32),
            "I64" => Ok(candle_core::DType::I64),
            other => Err(candle_core::Error::Msg(format!(
                "unsupported safetensors dtype {other}"
            ))),
        }
    }
}

#[cfg(feature = "candle-cpu")]
impl candle_nn::var_builder::SimpleBackend for PartSafetensorsBackend {
    fn get(
        &self,
        s: candle_core::Shape,
        name: &str,
        _h: candle_nn::Init,
        dtype: candle_core::DType,
        dev: &candle_core::Device,
    ) -> candle_core::Result<candle_core::Tensor> {
        let tensor = self.get_unchecked(name, dtype, dev)?;
        if tensor.shape() != &s {
            return Err(candle_core::Error::UnexpectedShape {
                msg: format!("shape mismatch for {name}"),
                expected: s,
                got: tensor.shape().clone(),
            });
        }
        Ok(tensor)
    }

    fn get_unchecked(
        &self,
        name: &str,
        dtype: candle_core::DType,
        dev: &candle_core::Device,
    ) -> candle_core::Result<candle_core::Tensor> {
        use std::io::{Read, Seek};

        let entry = self.tensors.get(name).ok_or_else(|| {
            candle_core::Error::CannotFindTensor {
                path: name.to_owned(),
            }
        })?;
        let src_dtype = Self::parse_dtype(&entry.dtype)?;
        let [start, end] = entry.data_offsets;
        let len = usize::try_from(end.saturating_sub(start))
            .map_err(|_| candle_core::Error::Msg("tensor byte length overflow".to_owned()))?;
        let mut raw = Vec::new();
        raw.try_reserve_exact(len)
            .map_err(|e| candle_core::Error::Msg(format!("alloc {len} bytes for {name}: {e}")))?;
        raw.resize(len, 0);
        {
            let mut reader = self
                .reader
                .lock()
                .map_err(|_| candle_core::Error::Msg("safetensors reader poisoned".to_owned()))?;
            reader.seek(std::io::SeekFrom::Start(self.data_base + start))?;
            reader.read_exact(&mut raw)?;
        }
        let tensor = candle_core::Tensor::from_raw_buffer(&raw, src_dtype, &entry.shape, dev)?;
        drop(raw);
        if src_dtype != dtype {
            tensor.to_dtype(dtype)
        } else {
            Ok(tensor)
        }
    }

    fn contains_tensor(&self, name: &str) -> bool {
        self.tensors.contains_key(name)
    }
}

#[cfg(feature = "candle-cpu")]
fn var_builder_from_parts<'a>(
    target: &Path,
    dtype: candle_core::DType,
    dev: &candle_core::Device,
) -> Result<candle_nn::VarBuilder<'a>, String> {
    let backend = PartSafetensorsBackend::open(target)?;
    Ok(candle_nn::VarBuilder::from_backend(
        Box::new(backend),
        dtype,
        dev.clone(),
    ))
}

pub struct GenerationOutcome {
    pub output_path: PathBuf,
    pub status_note: String,
}

#[cfg(feature = "candle-cpu")]
mod warm_cache {
    use crate::qwen3_tok::FastQwen3Tokenizer;
    use candle_core::Tensor;
    use candle_transformers::models::flux::klein::{Flux2Klein, Qwen3Encoder};
    use crate::vae::Flux2Vae;
    use std::sync::{Arc, Mutex};
    use tokenizers::Tokenizer;

    pub(super) enum Qwen3TokBackend {
        Fast(FastQwen3Tokenizer),
        Hf(Tokenizer),
    }

    impl Qwen3TokBackend {
        pub(super) fn encode(&self, text: &str) -> Result<Vec<u32>, String> {
            match self {
                Self::Fast(tok) => Ok(tok.encode(text)),
                Self::Hf(tok) => tok
                    .encode(text, false)
                    .map(|enc| enc.get_ids().to_vec())
                    .map_err(|e| format!("Qwen3 encode: {e}")),
            }
        }
    }

    const MAX_PROMPT_CACHE: usize = 16;

    pub(super) struct WarmModelCache {
        qwen3: Option<Arc<Qwen3Encoder>>,
        tokenizer: Option<Arc<Qwen3TokBackend>>,
        prompt_embeds: Vec<(String, Tensor)>,
        dit: Option<Arc<Flux2Klein>>,
        vae: Option<Arc<Flux2Vae>>,
    }

    static WARM_CACHE: Mutex<Option<WarmModelCache>> = Mutex::new(None);
    // Kept separate from WARM_CACHE: Qwen3's tokenizer is tiny compared to the
    // 4 GiB weights, and parsing/dropping its 152k-token BPE maps is expensive.
    static TOKENIZER_CACHE: Mutex<Option<Arc<Qwen3TokBackend>>> = Mutex::new(None);

    fn with_cache<R>(f: impl FnOnce(&mut WarmModelCache) -> R) -> R {
        let mut guard = WARM_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let cache = guard.get_or_insert_with(|| WarmModelCache {
            qwen3: None,
            tokenizer: None,
            prompt_embeds: Vec::new(),
            dit: None,
            vae: None,
        });
        f(cache)
    }

    pub fn clear_warm_cache() {
        let mut guard = WARM_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }

    pub(super) fn get_prompt_embed(prompt: &str) -> Option<Tensor> {
        with_cache(|cache| {
            cache
                .prompt_embeds
                .iter()
                .find(|(p, _)| p == prompt)
                .map(|(_, t)| t.clone())
        })
    }

    pub(super) fn insert_prompt_embed(prompt: String, embed: Tensor) {
        with_cache(|cache| {
            if let Some((_, existing)) = cache.prompt_embeds.iter_mut().find(|(p, _)| *p == prompt)
            {
                *existing = embed;
                return;
            }
            if cache.prompt_embeds.len() >= MAX_PROMPT_CACHE {
                cache.prompt_embeds.remove(0);
            }
            cache.prompt_embeds.push((prompt, embed));
        });
    }

    pub(super) fn get_qwen3() -> Option<Arc<Qwen3Encoder>> {
        with_cache(|cache| cache.qwen3.clone())
    }

    pub(super) fn store_qwen3(model: Arc<Qwen3Encoder>) {
        with_cache(|cache| cache.qwen3 = Some(model));
    }

    pub(super) fn get_tokenizer() -> Option<Arc<Qwen3TokBackend>> {
        if let Some(tok) = TOKENIZER_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Some(tok);
        }
        with_cache(|cache| cache.tokenizer.clone())
    }

    pub(super) fn store_tokenizer(tok: Arc<Qwen3TokBackend>) {
        *TOKENIZER_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(tok.clone());
        with_cache(|cache| cache.tokenizer = Some(tok));
    }

    pub(super) fn get_dit() -> Option<Arc<Flux2Klein>> {
        with_cache(|cache| cache.dit.clone())
    }

    pub(super) fn store_dit(model: Arc<Flux2Klein>) {
        with_cache(|cache| cache.dit = Some(model));
    }

    pub(super) fn get_vae() -> Option<Arc<Flux2Vae>> {
        with_cache(|cache| cache.vae.clone())
    }

    pub(super) fn store_vae(model: Arc<Flux2Vae>) {
        with_cache(|cache| cache.vae = Some(model));
    }
}

#[cfg(feature = "candle-cpu")]
pub fn clear_warm_cache() {
    warm_cache::clear_warm_cache();
}

#[cfg(not(feature = "candle-cpu"))]
pub fn clear_warm_cache() {}

pub fn shutdown() {
    request_cancel();
    clear_warm_cache();
    #[cfg(all(feature = "candle-cpu", target_os = "trueos"))]
    igpu_attn::shutdown();
}

pub fn run_generation<F, P>(
    cfg: &GenerationConfig,
    mut on_progress: F,
    mut on_preview: P,
) -> Result<GenerationOutcome, String>
where
    F: FnMut(StageProgress),
    P: FnMut(PreviewFrame),
{
    clear_cancel();
    reset_fallback_tiers();
    if !cfg.warm_ram {
        clear_warm_cache();
    }
    let inventory = inspect_models();
    if !inventory.ready() {
        let missing: Vec<&str> = inventory
            .assets
            .iter()
            .filter(|a| a.required && !a.present)
            .map(|a| a.rel_path)
            .collect();
        return Err(format!(
            "Missing {} required seedfile(s) under {}: {}",
            missing.len(),
            inventory.root.display(),
            missing.join(", ")
        ));
    }

    let output_path = refined_output_path(cfg.init_image.as_deref(), cfg.denoise, cfg.seed);
    let (w, h) = validate_generation_extent(cfg.width, cfg.height)?;

    let res = run_candle_pipeline(
        &inventory.root,
        cfg,
        &output_path,
        &mut on_progress,
        &mut on_preview,
    );
    if !cfg.warm_ram {
        clear_warm_cache();
    }
    res?;

    Ok(GenerationOutcome {
        status_note: format!("Saved {} ({w}x{h})", output_path.display()),
        output_path,
    })
}

#[cfg(feature = "candle-cpu")]
fn render_latent_preview_rgb(
    packed_latent: &candle_core::Tensor,
    height: usize,
    width: usize,
) -> Option<Vec<u8>> {
    use candle_core::IndexOp;
    use candle_transformers::models::flux;

    let unpacked = flux::klein::unpack_latents(packed_latent, height, width)
        .and_then(|t| flux::klein::unpatchify_latents(&t))
        .ok()?;
    let (_b, c, lh, lw) = unpacked.dims4().ok()?;
    if c == 0 || lh == 0 || lw == 0 {
        return None;
    }
    let flat = unpacked
        .i(0)
        .and_then(|t| t.permute((1, 2, 0)))
        .and_then(|t| t.contiguous())
        .and_then(|t| t.flatten_all())
        .and_then(|t| t.to_vec1::<f32>())
        .ok()?;
    if flat.len() != lh * lw * c {
        return None;
    }

    let pixels = lh * lw;
    let mut small = vec![0f32; pixels * 3];
    let b1 = (c / 3).max(1);
    let b2 = ((2 * c) / 3).max(b1 + 1).min(c);
    let mut mean = [0f32; 3];
    for i in 0..pixels {
        let row = &flat[i * c..(i + 1) * c];
        let r: f32 = row[..b1].iter().sum::<f32>() / (b1 as f32);
        let g: f32 = row[b1..b2].iter().sum::<f32>() / ((b2 - b1).max(1) as f32);
        let b: f32 = row[b2..c].iter().sum::<f32>() / ((c - b2).max(1) as f32);
        small[i * 3] = r;
        small[i * 3 + 1] = g;
        small[i * 3 + 2] = b;
        mean[0] += r;
        mean[1] += g;
        mean[2] += b;
    }
    for m in &mut mean {
        *m /= pixels as f32;
    }
    let mut var = [0f32; 3];
    for i in 0..pixels {
        for ch in 0..3 {
            let d = small[i * 3 + ch] - mean[ch];
            var[ch] += d * d;
        }
    }
    let mut inv_scale = [1f32; 3];
    for ch in 0..3 {
        let std = (var[ch] / pixels as f32).sqrt().max(1e-4);
        inv_scale[ch] = 1.0 / (5.0 * std);
    }
    for i in 0..pixels {
        for ch in 0..3 {
            let v = (small[i * 3 + ch] - mean[ch]) * inv_scale[ch] + 0.5;
            small[i * 3 + ch] = v.clamp(0.0, 1.0);
        }
    }

    let mut rgb = vec![0u8; width * height * 3];
    let sx_scale = lw as f32 / width as f32;
    let sy_scale = lh as f32 / height as f32;
    for y in 0..height {
        let sy = ((y as f32 + 0.5) * sy_scale - 0.5).clamp(0.0, (lh - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(lh - 1);
        let fy = sy - y0 as f32;
        for x in 0..width {
            let sx = ((x as f32 + 0.5) * sx_scale - 0.5).clamp(0.0, (lw - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(lw - 1);
            let fx = sx - x0 as f32;

            let i00 = (y0 * lw + x0) * 3;
            let i10 = (y0 * lw + x1) * 3;
            let i01 = (y1 * lw + x0) * 3;
            let i11 = (y1 * lw + x1) * 3;
            let dst = (y * width + x) * 3;
            for ch in 0..3 {
                let top = small[i00 + ch] * (1.0 - fx) + small[i10 + ch] * fx;
                let bot = small[i01 + ch] * (1.0 - fx) + small[i11 + ch] * fx;
                let val = top * (1.0 - fy) + bot * fy;
                rgb[dst + ch] = (val * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Some(rgb)
}

#[cfg(all(feature = "candle-cpu", target_os = "trueos"))]
mod multi_ap {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    /// Yield back to the AP's cooperative executor between chunks after this slice
    /// so UI (`shell3`), audio, and networking sharing the AP never stall for full ops.
    const YIELD_SLICE: Duration = Duration::from_millis(12);

    static EXTRA_AP_WORKERS: AtomicUsize = AtomicUsize::new(3);
    static LOGGED_DISPATCH: AtomicBool = AtomicBool::new(false);
    static POOL: Mutex<Option<WorkerPool>> = Mutex::new(None);
    thread_local! {
        static IN_RANGE_RUNNER: Cell<bool> = const { Cell::new(false) };
    }

    #[derive(Clone, Copy)]
    struct JobDesc {
        total_units: usize,
        chunk: usize,
        ctx_heap_ptr: usize,
        run_range: fn(usize, std::ops::Range<usize>),
    }

    struct PoolState {
        epoch: usize,
        shutdown: bool,
        done_workers: usize,
        job: Option<JobDesc>,
    }

    struct PoolShared {
        state: Mutex<PoolState>,
        wake: Condvar,
        done: Condvar,
        cursor: AtomicUsize,
        worker_count: AtomicUsize,
    }

    impl PoolShared {
        fn new() -> Self {
            Self {
                state: Mutex::new(PoolState {
                    epoch: 0,
                    shutdown: false,
                    done_workers: 0,
                    job: None,
                }),
                wake: Condvar::new(),
                done: Condvar::new(),
                cursor: AtomicUsize::new(0),
                worker_count: AtomicUsize::new(0),
            }
        }

        #[inline]
        fn drain_job(&self, job: JobDesc) {
            let mut last_yield = Instant::now();
            loop {
                let start = self.cursor.fetch_add(job.chunk, Ordering::Relaxed);
                if start >= job.total_units {
                    break;
                }
                let end = job.total_units.min(start + job.chunk);
                (job.run_range)(job.ctx_heap_ptr, start..end);
                if last_yield.elapsed() >= YIELD_SLICE {
                    std::thread::yield_now();
                    last_yield = Instant::now();
                }
            }
        }
    }

    struct WorkerPool {
        shared: Arc<PoolShared>,
        handles: Vec<std::thread::JoinHandle<()>>,
        placements: Vec<Option<trueos::worker::Placement>>,
        target_workers: usize,
        avoid_igpu_slot: Option<u32>,
    }

    impl WorkerPool {
        fn spawn(target_workers: usize) -> Self {
            let shared = Arc::new(PoolShared::new());
            let mut handles = Vec::with_capacity(target_workers);
            let mut placements = Vec::with_capacity(target_workers);
            let caller_slot = trueos::worker::placement().map(|p| p.cpu_slot);
            let avoid_igpu_slot = super::igpu_attn::worker_slot();
            let mut used_slots = 0u64;
            if let Some(s) = caller_slot
                && s < 64
            {
                used_slots |= 1u64 << s;
            }
            if let Some(s) = avoid_igpu_slot
                && s < 64
            {
                used_slots |= 1u64 << s;
            }

            let max_attempts = target_workers.saturating_mul(3).saturating_add(8);
            let mut attempts = 0usize;
            while handles.len() < target_workers && attempts < max_attempts {
                attempts += 1;
                let worker_shared = Arc::clone(&shared);
                let (ready_tx, ready_rx) = std::sync::mpsc::channel();
                let blocked_mask = used_slots;
                let spawn_res = std::thread::Builder::new()
                    .name("flux-math".to_owned())
                    .spawn(move || {
                        let placement = trueos::worker::placement();
                        let accept = match placement {
                            Some(p) if p.cpu_slot < 64 => (blocked_mask & (1u64 << p.cpu_slot)) == 0,
                            Some(_) => true,
                            None => false,
                        };
                        let _ = ready_tx.send((placement, accept));
                        if !accept {
                            return;
                        }
                        let mut seen_epoch = 0usize;
                        loop {
                            let job = {
                                let mut st = worker_shared
                                    .state
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                while !st.shutdown && st.epoch == seen_epoch {
                                    st = worker_shared
                                        .wake
                                        .wait(st)
                                        .unwrap_or_else(|e| e.into_inner());
                                }
                                if st.shutdown {
                                    break;
                                }
                                seen_epoch = st.epoch;
                                st.job
                            };
                            if let Some(job) = job {
                                worker_shared.drain_job(job);
                                let last = {
                                    let mut st = worker_shared
                                        .state
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner());
                                    st.done_workers += 1;
                                    st.done_workers >= worker_shared.worker_count.load(Ordering::Acquire)
                                };
                                if last {
                                    worker_shared.done.notify_one();
                                }
                            }
                        }
                    });
                let Ok(handle) = spawn_res else {
                    break;
                };
                match ready_rx.recv() {
                    Ok((placement, true)) => {
                        if let Some(p) = placement
                            && p.cpu_slot < 64
                        {
                            used_slots |= 1u64 << p.cpu_slot;
                        }
                        placements.push(placement);
                        handles.push(handle);
                    }
                    Ok((_, false)) => {
                        let _ = handle.join();
                    }
                    Err(_) => {
                        let _ = handle.join();
                        break;
                    }
                }
            }

            shared.worker_count.store(handles.len(), Ordering::Release);
            Self {
                shared,
                handles,
                placements,
                target_workers,
                avoid_igpu_slot,
            }
        }

        fn dispatch(
            &mut self,
            total_units: usize,
            ctx_heap_ptr: usize,
            run_range: fn(usize, std::ops::Range<usize>),
        ) {
            let worker_count = self.handles.len();
            if worker_count == 0 {
                run_range(ctx_heap_ptr, 0..total_units);
                return;
            }
            let chunk = total_units.div_ceil((worker_count + 1) * 8).max(1);
            let job = JobDesc {
                total_units,
                chunk,
                ctx_heap_ptr,
                run_range,
            };
            {
                let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                self.shared.cursor.store(0, Ordering::Relaxed);
                st.done_workers = 0;
                st.job = Some(job);
                st.epoch = st.epoch.wrapping_add(1).max(1);
            }
            self.shared.wake.notify_all();

            self.shared.drain_job(job);

            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            while st.done_workers < worker_count {
                st = self.shared.done.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            st.job = None;
        }

        fn shutdown(&mut self) {
            if self.handles.is_empty() {
                return;
            }
            {
                let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.shutdown = true;
                st.epoch = st.epoch.wrapping_add(1).max(1);
            }
            self.shared.wake.notify_all();
            for handle in self.handles.drain(..) {
                let _ = handle.join();
            }
        }
    }

    impl Drop for WorkerPool {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    pub(super) struct RunnerGuard;

    impl Drop for RunnerGuard {
        fn drop(&mut self) {
            candle_core::quantized::repack::set_external_range_runner(None);
            let pool = POOL.lock().unwrap_or_else(|e| e.into_inner()).take();
            drop(pool);
        }
    }

    pub(super) fn install_runner(extra_ap_workers: usize) -> RunnerGuard {
        EXTRA_AP_WORKERS.store(extra_ap_workers, Ordering::Relaxed);
        LOGGED_DISPATCH.store(false, Ordering::Relaxed);
        let old = POOL.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(old);
        candle_core::quantized::repack::set_external_range_runner(Some(range_runner));
        RunnerGuard
    }

    pub(super) fn reset_pool() {
        LOGGED_DISPATCH.store(false, Ordering::Relaxed);
        let old = POOL.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(old);
    }

    pub(super) fn service_lane_capacity() -> usize {
        trueos::worker::capacity()
    }

    pub(super) fn caller_placement() -> Option<trueos::worker::Placement> {
        trueos::worker::placement()
    }

    fn range_runner(
        total_units: usize,
        ctx_heap_ptr: usize,
        run_range: fn(usize, std::ops::Range<usize>),
    ) {
        if total_units < 64 || trueos::worker::cancellation_requested() {
            run_range(ctx_heap_ptr, 0..total_units);
            return;
        }
        let reentrant = IN_RANGE_RUNNER.with(|flag| {
            if flag.get() {
                true
            } else {
                flag.set(true);
                false
            }
        });
        if reentrant {
            run_range(ctx_heap_ptr, 0..total_units);
            return;
        }
        struct ResetFlag;
        impl Drop for ResetFlag {
            fn drop(&mut self) {
                IN_RANGE_RUNNER.with(|flag| flag.set(false));
            }
        }
        let _reset = ResetFlag;

        let extra_ap_workers = EXTRA_AP_WORKERS.load(Ordering::Relaxed);
        if extra_ap_workers == 0 {
            if !LOGGED_DISPATCH.swap(true, Ordering::Relaxed) {
                let caller = trueos::worker::placement();
                super::note_cpu_fallback(2);
                super::log_event(&format!(
                    "stage 3/4: multi-ap disabled caller={caller:?} (total=1 AP)"
                ));
            }
            run_range(ctx_heap_ptr, 0..total_units);
            return;
        }

        let current_igpu_slot = super::igpu_attn::worker_slot();
        let mut guard = POOL.lock().unwrap_or_else(|e| e.into_inner());
        let needs_respawn = guard.as_ref().is_none_or(|p| {
            p.target_workers != extra_ap_workers || p.avoid_igpu_slot != current_igpu_slot
        });
        if needs_respawn {
            drop(guard.take());
            *guard = Some(WorkerPool::spawn(extra_ap_workers));
        }

        let pool = guard.as_mut().expect("worker pool initialized");
        if !LOGGED_DISPATCH.swap(true, Ordering::Relaxed) {
            let caller = trueos::worker::placement();
            let active_aps = 1 + pool.placements.len();
            if pool.placements.is_empty() {
                super::note_cpu_fallback(2);
            }
            super::log_event(&format!(
                "stage 3/4: multi-ap coop pool active caller={caller:?} avoid_igpu={current_igpu_slot:?} workers={:?} (total={active_aps} APs)",
                pool.placements
            ));
        }
        pool.dispatch(total_units, ctx_heap_ptr, run_range);
    }
}

#[cfg(all(feature = "candle-cpu", not(target_os = "trueos")))]
mod multi_ap {
    pub(super) struct RunnerGuard;

    impl Drop for RunnerGuard {
        fn drop(&mut self) {
            candle_core::quantized::repack::set_external_range_runner(None);
        }
    }

    pub(super) fn install_runner(_extra_ap_workers: usize) -> RunnerGuard {
        RunnerGuard
    }

    pub(super) fn reset_pool() {}

    pub(super) fn service_lane_capacity() -> usize {
        0
    }

    pub(super) fn caller_placement() -> Option<&'static str> {
        None
    }
}

#[cfg(feature = "candle-cpu")]
fn format_progress_rate(
    prefix: &str,
    loaded: usize,
    total: usize,
    bytes: u64,
    total_bytes: u64,
    started: std::time::Instant,
) -> (f64, u64, String) {
    let secs = started.elapsed().as_secs_f64().max(0.01);
    let mb_s = (bytes as f64 / (1024.0 * 1024.0)) / secs;
    let rem_bytes = total_bytes.saturating_sub(bytes) as f64;
    let eta_s = if bytes > 0 {
        (rem_bytes / (bytes as f64 / secs)).round() as u64
    } else {
        0
    };
    let label = format!(
        "{prefix} {loaded}/{total} ({:.1}/{:.1} GiB, {:.1} MB/s, ETA {}s)",
        bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        total_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        mb_s,
        eta_s
    );
    (mb_s, eta_s, label)
}

#[cfg(feature = "candle-cpu")]
fn run_candle_pipeline<F, P>(
    model_dir: &Path,
    cfg: &GenerationConfig,
    output_path: &Path,
    on_progress: &mut F,
    on_preview: &mut P,
) -> Result<(), String>
where
    F: FnMut(StageProgress),
    P: FnMut(PreviewFrame),
{
    use candle_core::{DType, Device, IndexOp};
    use candle_transformers::models::flux;
    use std::sync::Arc;
    use std::time::Instant;
    use tokenizers::Tokenizer;

    let (width, height) = validate_generation_extent(cfg.width, cfg.height)?;
    let device = Device::Cpu;
    let dtype = DType::F32;
    let repack_cache = !cfg.low_ram;
    candle_core::quantized::repack::set_x86_repack_cache_enabled(repack_cache);
    let _runner_guard = multi_ap::install_runner(cfg.extra_ap_workers);
    let candle_threads = candle_core::utils::get_num_threads();
    let avail_par = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let ap_target = if cfg!(target_os = "trueos") {
        1 + cfg.extra_ap_workers
    } else {
        1
    };
    log_event(&format!(
        "run start (klein-4b): res={}x{} steps={} low_ram={} warm_ram={} igpu_attn={} txt_trim={} seed={} repack_cache={} io_backend={} candle_threads={} avail_par={} ap_target={} service_lane_cap={} caller_placement={:?}",
        width,
        height,
        cfg.steps,
        cfg.low_ram,
        cfg.warm_ram,
        cfg.igpu_attn,
        cfg.txt_trim,
        cfg.seed,
        repack_cache,
        IO_BACKEND_NAME,
        candle_threads,
        avail_par,
        ap_target,
        multi_ap::service_lane_capacity(),
        multi_ap::caller_placement()
    ));

    let embed_key = format!("{}|{}", if cfg.txt_trim { "trim" } else { "pad512" }, cfg.prompt);
    let baked_embed = crate::presets::lookup_preset_embed(cfg.prompt.as_str(), &device);
    let cached_embed = if baked_embed.is_some() {
        baked_embed
    } else if cfg.warm_ram {
        warm_cache::get_prompt_embed(embed_key.as_str())
    } else {
        None
    };

    let prompt_embeds = if let Some(emb) = cached_embed {
        log_event("stage 1/4: baked/warm prompt embedding hit (0.0s, zero Qwen3)");
        on_progress(StageProgress {
            stage: 1,
            total_stages: 4,
            percent: 25,
            label: "Preset/warm embedding hit (0.0s, zero Qwen3)...".to_owned(),
        });
        emb
    } else {
        let (has_qwen, _) = inspect_asset_or_parts(&model_dir.join("klein4b/Qwen3-4B-Q8_0.gguf"));
        let (has_tok, _) = inspect_asset_or_parts(&model_dir.join("klein4b/tokenizer.json"));
        if !has_qwen || !has_tok {
            return Err("Custom prompt needs Qwen3-4B-Q8_0.gguf + tokenizer.json; press ALT+e for zero-Qwen baked presets".to_owned());
        }
        let tokenizer = if let Some(tok) = warm_cache::get_tokenizer() {
            log_event("stage 1/4: tokenizer cache hit (0.0s)");
            tok
        } else {
            on_progress(StageProgress {
                stage: 1,
                total_stages: 4,
                percent: 1,
                label: "Loading Qwen3 tokenizer...".to_owned(),
            });
            let tok_path = model_dir.join("klein4b/tokenizer.json");
            let read_started = Instant::now();
            let mut reader = PartReader::open(&tok_path)?;
            let mut tok_bytes = Vec::with_capacity(reader.total_len as usize);
            std::io::Read::read_to_end(&mut reader, &mut tok_bytes)
                .map_err(|e| format!("Qwen3 tokenizer read: {e}"))?;
            let read_s = read_started.elapsed().as_secs_f32();
            on_progress(StageProgress {
                stage: 1,
                total_stages: 4,
                percent: 2,
                label: "Parsing Qwen3 tokenizer...".to_owned(),
            });
            let parse_started = Instant::now();
            let (tok, backend_name) = match crate::qwen3_tok::FastQwen3Tokenizer::from_json_bytes(&tok_bytes) {
                Ok(fast) => (warm_cache::Qwen3TokBackend::Fast(fast), "fast-arena"),
                Err(fast_err) => {
                    log_event(&format!(
                        "stage 1/4: fast tokenizer fallback ({fast_err}); using tokenizers crate"
                    ));
                    note_cpu_fallback(1);
                    let hf = Tokenizer::from_bytes(&tok_bytes)
                        .map_err(|e| format!("Qwen3 tokenizer parse: {e}"))?;
                    (warm_cache::Qwen3TokBackend::Hf(hf), "hf-tokenizers")
                }
            };
            drop(tok_bytes);
            let parse_s = parse_started.elapsed().as_secs_f32();
            log_event(&format!(
                "stage 1/4: tokenizer loaded (backend={backend_name}, read={read_s:.2}s, parse={parse_s:.2}s, bytes={})",
                reader.total_len
            ));
            let tok = Arc::new(tok);
            warm_cache::store_tokenizer(tok.clone());
            tok
        };

        let qwen3 = if let Some(cached) = if cfg.warm_ram {
            warm_cache::get_qwen3()
        } else {
            None
        } {
            log_event("stage 1/4: warm Qwen3-4B cache hit (0.0s)");
            on_progress(StageProgress {
                stage: 1,
                total_stages: 4,
                percent: 18,
                label: "Encoding prompt with warm Qwen3-4B...".to_owned(),
            });
            cached
        } else {
            on_progress(StageProgress {
                stage: 1,
                total_stages: 4,
                percent: 4,
                label: "Loading Qwen3-4B-Q8_0 (27/36 layers)...".to_owned(),
            });
            let load_started = Instant::now();
            let mut last_report = Instant::now();
            let qwen_path = model_dir.join("klein4b/Qwen3-4B-Q8_0.gguf");
            let mut reader = PartReader::open(&qwen_path)?;
            let total_bytes = reader.total_len.max(1);
            log_event("stage 1/4: loading Qwen3-4B-Q8_0.gguf (layers 0..27, offset-sorted)...");
            let max_layer = *flux::klein::QWEN3_OUTPUT_LAYERS
                .iter()
                .max()
                .unwrap_or(&27);
            let encoder = flux::klein::Qwen3Encoder::from_gguf_reader_with_progress(
                &mut reader,
                max_layer,
                &device,
                |loaded, total, bytes| {
                    if loaded == total || loaded % 64 == 0 {
                        log_event(&format!(
                            "stage 1/4: Qwen3 tensor {loaded}/{total} ({:.2}/{:.2} GiB)",
                            bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                            total_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
                        ));
                    }
                    if loaded == total || last_report.elapsed().as_secs() >= 2 {
                        last_report = Instant::now();
                        let (_, _, label) = format_progress_rate(
                            "Loading Qwen3-4B",
                            loaded,
                            total,
                            bytes,
                            total_bytes,
                            load_started,
                        );
                        let pct = 4 + ((bytes * 14) / total_bytes) as u16;
                        on_progress(StageProgress {
                            stage: 1,
                            total_stages: 4,
                            percent: pct.min(18),
                            label,
                        });
                    }
                },
            )
            .map_err(|e| format!("Qwen3 load: {e}"))?;
            log_event(&format!(
                "stage 1/4: Qwen3-4B loaded in {:.1}s",
                load_started.elapsed().as_secs_f32()
            ));
            let encoder = Arc::new(encoder);
            if cfg.warm_ram {
                warm_cache::store_qwen3(encoder.clone());
            }
            encoder
        };

        let formatted = flux::klein::format_klein_prompt(cfg.prompt.as_str());
        let raw_ids = tokenizer.encode(formatted.as_str())?;
        let real_len = raw_ids.len().min(flux::klein::QWEN3_MAX_SEQ_LEN).max(1);
        // Trim: run Qwen3 over the real tokens only (causal => identical rows).
        let enc_len = if cfg.txt_trim { real_len } else { flux::klein::QWEN3_MAX_SEQ_LEN };
        let mut input_ids = vec![flux::klein::QWEN3_PAD_TOKEN_ID; enc_len];
        let copy_len = real_len.min(raw_ids.len());
        input_ids[..copy_len].copy_from_slice(&raw_ids[..copy_len]);
        let mut attention_mask = vec![0u8; enc_len];
        for m in &mut attention_mask[..real_len] {
            *m = 1;
        }
        let preview_end = real_len.min(raw_ids.len());
        let tail_start = preview_end.saturating_sub(8);
        log_event(&format!(
            "stage 1/4: Qwen3 tokens real_len={real_len} enc_len={enc_len} first={:?} tail={:?}",
            &raw_ids[..preview_end.min(6)],
            &raw_ids[tail_start..preview_end]
        ));

        let fwd_started = Instant::now();
        let mut last_fwd_report = Instant::now();
        let out = qwen3
            .encode_hidden_states(
                &input_ids,
                &attention_mask,
                &flux::klein::QWEN3_OUTPUT_LAYERS,
                |done, total| {
                    if done == total || last_fwd_report.elapsed().as_secs() >= 2 {
                        last_fwd_report = Instant::now();
                        let pct = 18 + ((done * 7) / total.max(1)) as u16;
                        on_progress(StageProgress {
                            stage: 1,
                            total_stages: 4,
                            percent: pct.min(25),
                            label: format!("Encoding prompt Qwen3-4B layer {done}/{total}..."),
                        });
                    }
                },
            )
            .map_err(|e| format!("Qwen3 forward: {e}"))?;
        log_event(&format!(
            "stage 1/4: Qwen3 forward done in {:.1}s shape={:?}",
            fwd_started.elapsed().as_secs_f32(),
            out.shape()
        ));
        if cfg.warm_ram {
            warm_cache::insert_prompt_embed(embed_key.clone(), out.clone());
        }
        drop(tokenizer);
        if !cfg.warm_ram {
            on_progress(StageProgress {
                stage: 1,
                total_stages: 4,
                percent: 26,
                label: "Releasing Qwen3-4B weights...".to_owned(),
            });
            let drop_started = Instant::now();
            drop(qwen3);
            log_event(&format!(
                "stage 1/4: Qwen3-4B dropped in {:.2}s",
                drop_started.elapsed().as_secs_f32()
            ));
        }
        out
    };

    let dit = if let Some(cached) = if cfg.warm_ram {
        warm_cache::get_dit()
    } else {
        None
    } {
        log_event("stage 2/4: warm FLUX.2-klein-4B cache hit (0.0s)");
        on_progress(StageProgress {
            stage: 2,
            total_stages: 4,
            percent: 50,
            label: "WarmRAM cache hit — FLUX.2 [klein] 4B ready...".to_owned(),
        });
        cached
    } else {
        on_progress(StageProgress {
            stage: 2,
            total_stages: 4,
            percent: 27,
            label: "Loading FLUX.2 [klein] 4B weights (Q8_0)...".to_owned(),
        });
        let load_started = Instant::now();
        let mut last_report = Instant::now();
        let gguf_path = model_dir.join("klein4b/flux-2-klein-4b-Q8_0.gguf");
        let mut reader = PartReader::open(&gguf_path)?;
        let total_bytes = reader.total_len.max(1);
        log_event("stage 2/4: loading flux-2-klein-4b-Q8_0.gguf (offset-sorted)...");
        let vb =
            candle_transformers::quantized_var_builder::VarBuilder::from_gguf_reader_with_progress(
                &mut reader,
                &device,
                |loaded, total, bytes| {
                    if loaded == total || loaded % 32 == 0 {
                        log_event(&format!(
                            "stage 2/4: klein gguf tensor {loaded}/{total} ({:.2}/{:.2} GiB)",
                            bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                            total_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
                        ));
                    }
                    if loaded == total || last_report.elapsed().as_secs() >= 2 {
                        last_report = Instant::now();
                        let (_, _, label) = format_progress_rate(
                            "Loading FLUX.2-klein",
                            loaded,
                            total,
                            bytes,
                            total_bytes,
                            load_started,
                        );
                        let pct = 27 + ((bytes * 22) / total_bytes) as u16;
                        on_progress(StageProgress {
                            stage: 2,
                            total_stages: 4,
                            percent: pct.min(49),
                            label,
                        });
                    }
                },
            )
            .map_err(|e| format!("klein gguf: {e}"))?;
        let klein_cfg = flux::klein::KleinConfig::klein_4b();
        let built = flux::klein::Flux2Klein::new(&klein_cfg, vb)
            .map_err(|e| format!("klein model: {e}"))?;
        log_event(&format!(
            "stage 2/4: FLUX.2-klein-4B loaded in {:.1}s",
            load_started.elapsed().as_secs_f32()
        ));
        let built = Arc::new(built);
        if cfg.warm_ram {
            warm_cache::store_dit(built.clone());
        }
        built
    };

    let igpu_guard: Option<igpu_attn::Guard>;
    let load_or_get_vae = || -> Result<Arc<crate::vae::Flux2Vae>, String> {
        if let Some(cached) = if cfg.warm_ram {
            warm_cache::get_vae()
        } else {
            None
        } {
            log_event("vae: warm FLUX.2 VAE cache hit (0.0s)");
            Ok(cached)
        } else {
            let vae_load_started = Instant::now();
            let vb = var_builder_from_parts(
                &model_dir.join("klein4b/flux2-vae.safetensors"),
                dtype,
                &device,
            )
            .map_err(|e| format!("VAE weights: {e}"))?;
            let built =
                crate::vae::Flux2Vae::new(vb).map_err(|e| format!("VAE load (enc+dec): {e}"))?;
            log_event(&format!(
                "vae: loaded FLUX.2 enc+dec in {:.2}s",
                vae_load_started.elapsed().as_secs_f32()
            ));
            let built = Arc::new(built);
            if cfg.warm_ram {
                warm_cache::store_vae(built.clone());
            }
            Ok(built)
        }
    };

    let latents = {
        if let Err(e) = device.set_seed(cfg.seed) {
            log_event(&format!("set_seed warning: {e}"));
        }
        let (noise, img_ids) = flux::klein::prepare_latents(height, width, &device)
            .map_err(|e| format!("latents: {e}"))?;
        let txt_ids = flux::klein::prepare_txt_ids(prompt_embeds.dim(1).unwrap_or(512), &device)
            .map_err(|e| format!("txt_ids: {e}"))?;
        let image_seq_len = noise.dim(1).map_err(|e| format!("seq_len: {e}"))?;
        let full_sigmas = flux::klein::get_schedule(cfg.steps, image_seq_len);

        // Shut down cooperative math pool BEFORE leasing dedicated `igpu-attn` lane.
        multi_ap::reset_pool();
        igpu_guard = Some(igpu_attn::install(cfg.igpu_attn));

        let (start_latents, sigmas_slice) = if let Some(ref init_path) = cfg.init_image {
            on_progress(StageProgress {
                stage: 3,
                total_stages: 4,
                percent: 51,
                label: format!("Encoding 3D snapshot {} via FLUX.2 VAE...", init_path.display()),
            });
            let (iw, ih, rgb) = load_png_rgb_resized(init_path, width, height)?;
            on_preview(PreviewFrame {
                width: iw,
                height: ih,
                title: format!("hflux · init {iw}x{ih} · {}", init_path.display()),
                rgb: rgb.clone(),
                is_final: false,
            });
            let mut chw = vec![0f32; 3 * height * width];
            let plane = height * width;
            for y in 0..height {
                for x in 0..width {
                    let si = (y * width + x) * 3;
                    let di = y * width + x;
                    chw[di] = (rgb[si] as f32 / 127.5) - 1.0;
                    chw[plane + di] = (rgb[si + 1] as f32 / 127.5) - 1.0;
                    chw[2 * plane + di] = (rgb[si + 2] as f32 / 127.5) - 1.0;
                }
            }
            let img_tensor = candle_core::Tensor::from_vec(chw, (1, 3, height, width), &device)
                .map_err(|e| format!("init tensor: {e}"))?;
            let vae = load_or_get_vae()?;
            let enc_started = Instant::now();
            let z_init = vae
                .encode_packed(&img_tensor)
                .map_err(|e| format!("VAE encode_packed: {e}"))?;
            log_event(&format!(
                "stage 3/4: VAE encoded {}x{} -> {:?} in {:.2}s",
                width,
                height,
                z_init.shape(),
                enc_started.elapsed().as_secs_f32()
            ));
            let denoise = cfg.denoise.clamp(0.05, 1.0);
            let start_idx = (((1.0 - denoise) * cfg.steps as f32).round() as usize)
                .min(cfg.steps.saturating_sub(1));
            let sigma_start = full_sigmas[start_idx];
            // Rectified Flow forward blend: x_t = (1 - sigma) * z_render + sigma * noise
            let blended = (&z_init * (1.0 - sigma_start))
                .and_then(|a| (&noise * sigma_start).and_then(|b| a + b))
                .map_err(|e| format!("noise blend: {e}"))?;
            log_event(&format!(
                "stage 3/4: half-FLUX denoise={denoise:.2} start_idx={start_idx}/{} sigma_start={sigma_start:.4} active_sigmas={:?}",
                cfg.steps,
                &full_sigmas[start_idx..]
            ));
            (blended, &full_sigmas[start_idx..])
        } else {
            log_event(&format!(
                "stage 3/4: pure txt2img image_seq_len={image_seq_len} sigmas={full_sigmas:?}"
            ));
            (noise, &full_sigmas[..])
        };

        if let Some(rgb) = render_latent_preview_rgb(&start_latents, height, width) {
            on_preview(PreviewFrame {
                width: width as u32,
                height: height as u32,
                title: format!(
                    "hflux · {width}x{height} · noised start ({} steps left)",
                    sigmas_slice.len().saturating_sub(1)
                ),
                rgb,
                is_final: false,
            });
        }
        run_klein_denoise_with_progress(
            &dit,
            &start_latents,
            &img_ids,
            &prompt_embeds,
            &txt_ids,
            sigmas_slice,
            height,
            width,
            on_progress,
            on_preview,
        )
        .map_err(|e| format!("klein denoise: {e}"))?
    };

    on_progress(StageProgress {
        stage: 4,
        total_stages: 4,
        percent: 90,
        label: "Decoding 32-ch FLUX.2 VAE...".to_owned(),
    });
    let vae_started = Instant::now();
    let img = {
        let vae = load_or_get_vae()?;
        vae.decode_packed(&latents, height, width)
            .map_err(|e| format!("VAE decode: {e}"))?
    };

    let img = img
        .clamp(-1f32, 1f32)
        .and_then(|t| t + 1.0)
        .and_then(|t| t * 127.5)
        .and_then(|t| t.to_dtype(DType::U8))
        .and_then(|t| t.i(0))
        .map_err(|e| format!("postprocess: {e}"))?;
    let (c, h, w) = img.dims3().map_err(|e| format!("dims: {e}"))?;
    if c != 3 {
        return Err(format!("expected 3 RGB channels, got {c}"));
    }
    let rgb = img
        .permute((1, 2, 0))
        .and_then(|t| t.contiguous())
        .and_then(|t| t.flatten_all())
        .and_then(|t| t.to_vec1::<u8>())
        .map_err(|e| format!("rgb readback: {e}"))?;

    let decoded_seconds = vae_started.elapsed().as_secs_f32();
    log_event(&format!(
        "stage 4/4: VAE decoded {w}x{h} in {decoded_seconds:.1}s; encoding PNG"
    ));
    on_progress(StageProgress {
        stage: 4,
        total_stages: 4,
        percent: 96,
        label: format!("Encoding & saving {w}x{h} PNG -> {}", output_path.display()),
    });

    let saved = match save_rgb_png_no_overwrite(w as u32, h as u32, &rgb, output_path) {
        Ok(saved) => saved,
        Err(error) => {
            // The decoded image is already valid in memory. Keep it available
            // to the preview and Ctrl+S retry even when the backing device is
            // temporarily unavailable or has been poisoned by the block layer.
            on_preview(PreviewFrame {
                width: w as u32,
                height: h as u32,
                title: format!("hflux · {w}x{h} · decoded · save failed"),
                rgb,
                is_final: true,
            });
            log_event(&format!(
                "stage 4/4: VAE decoded {w}x{h} in {decoded_seconds:.1}s, save failed: {error}"
            ));
            return Err(format!("decoded {w}x{h}, save failed: {error}"));
        }
    };
    on_preview(PreviewFrame {
        width: w as u32,
        height: h as u32,
        title: format!("hflux · {w}x{h} · saved {}", saved.display()),
        rgb,
        is_final: true,
    });
    log_event(&format!(
        "stage 4/4: VAE decoded {w}x{h} in {:.1}s -> saved {}",
        decoded_seconds,
        saved.display()
    ));
    let (cv_calls, cv_disp, cv_pack_ns, cv_gpu_ns, cv_copy_ns) = igpu_attn::take_conv_profile();
    if cv_calls > 0 {
        log_event(&format!(
            "stage 4/4: vae-igpu conv3x3 calls={cv_calls} dispatches={cv_disp} pack={:.2}s gpu={:.2}s copy={:.2}s",
            cv_pack_ns as f32 * 1e-9,
            cv_gpu_ns as f32 * 1e-9,
            cv_copy_ns as f32 * 1e-9,
        ));
    }
    drop(igpu_guard);

    on_progress(StageProgress {
        stage: 4,
        total_stages: 4,
        percent: 100,
        label: format!("Done ({w}x{h}) -> {}", saved.display()),
    });
    Ok(())
}

#[cfg(feature = "candle-cpu")]
#[allow(clippy::too_many_arguments)]
fn run_klein_denoise_with_progress<F, P>(
    model: &candle_transformers::models::flux::klein::Flux2Klein,
    latents: &candle_core::Tensor,
    img_ids: &candle_core::Tensor,
    txt: &candle_core::Tensor,
    txt_ids: &candle_core::Tensor,
    sigmas: &[f64],
    height: usize,
    width: usize,
    on_progress: &mut F,
    on_preview: &mut P,
) -> candle_core::Result<candle_core::Tensor>
where
    F: FnMut(StageProgress),
    P: FnMut(PreviewFrame),
{
    let total_steps = sigmas.len().saturating_sub(1).max(1);
    let b_sz = latents.dim(0)?;
    let dev = latents.device();
    let mut img = latents.clone();
    let denoise_started = std::time::Instant::now();
    let ctx = model.prepare_context(img_ids, txt, txt_ids)?;
    let _ = candle_core::quantized::repack::take_q8_profile();
    let _ = igpu_attn::take_profile();
    log_event(&format!(
        "stage 3/4: step-invariant context (txt_in + RoPE, txt_len={}) built once in {:.2}s",
        txt.dim(1)?,
        denoise_started.elapsed().as_secs_f32()
    ));
    for (step_idx, window) in sigmas.windows(2).enumerate() {
        if is_cancelled() {
            return Err(candle_core::Error::Msg("cancelled by user".to_owned()));
        }
        let [sigma, sigma_next] = *window else {
            continue;
        };
        let step_num = step_idx + 1;
        on_progress(StageProgress {
            stage: 3,
            total_stages: 4,
            percent: 50 + ((step_idx * 40) / total_steps) as u16,
            label: format!("Denoising step {step_num}/{total_steps}: embed..."),
        });
        log_event(&format!(
            "stage 3/4: denoise step {step_num}/{total_steps} sigma={sigma:.4}->{sigma_next:.4}"
        ));
        let step_started = std::time::Instant::now();
        let mut block_started = step_started;
        let mut completed_blocks = 0usize;
        let t_vec = candle_core::Tensor::full(sigma as f32, b_sz, dev)?;
        let pred = model.forward_prepared(
            &img,
            &ctx,
            &t_vec,
            |phase, done, total| {
                let block_s = block_started.elapsed().as_secs_f32();
                block_started = std::time::Instant::now();
                if phase == "double" || phase == "single" {
                    completed_blocks += 1;
                }
                log_event(&format!(
                    "stage 3/4: step {step_num}/{total_steps} {phase} {done}/{total} ({block_s:.1}s)"
                ));
                let step_total_blocks = 25usize;
                let global_done = step_idx * step_total_blocks + completed_blocks;
                let global_total = total_steps * step_total_blocks;
                let avg_blk = denoise_started.elapsed().as_secs_f64() / global_done.max(1) as f64;
                let rem_s =
                    ((global_total.saturating_sub(global_done)) as f64 * avg_blk).round() as u64;
                let pct = 50 + ((global_done * 40) / global_total.max(1)) as u16;
                let eta_suffix = if global_done > 0 {
                    format!(", ~{avg_blk:.1}s/blk, ETA {rem_s}s")
                } else {
                    String::new()
                };
                on_progress(StageProgress {
                    stage: 3,
                    total_stages: 4,
                    percent: pct.min(89),
                    label: format!(
                        "Denoising step {step_num}/{total_steps}: {phase} {done}/{total}{eta_suffix}"
                    ),
                });
            },
        )?;
        if let Ok(x0_est) = (&img - (&pred * sigma)?)
            && let Some(rgb) = render_latent_preview_rgb(&x0_est, height, width)
        {
            on_preview(PreviewFrame {
                width: width as u32,
                height: height as u32,
                title: format!("FLUX.2-klein · {width}x{height} · step {step_num}/{total_steps}"),
                rgb,
                is_final: false,
            });
        }
        img = (img + pred * (sigma_next - sigma))?;
        let step_s = step_started.elapsed().as_secs_f32();
        let (q_ns, mm_ns, q8_calls, _q8_units) = candle_core::quantized::repack::take_q8_profile();
        let (ig_pack_ns, ig_gpu_ns, ig_copy_ns, ig_wait_ns, ig_calls) = igpu_attn::take_profile();
        let (q8g_calls, q8g_tiles, q8g_gpu_ns, q8g_pack_ns) = igpu_attn::take_q8_profile();
        let q_s = q_ns as f32 * 1e-9;
        let mm_s = mm_ns as f32 * 1e-9;
        let ig_p_s = ig_pack_ns as f32 * 1e-9;
        let ig_g_s = ig_gpu_ns as f32 * 1e-9;
        let ig_c_s = ig_copy_ns as f32 * 1e-9;
        let ig_w_s = ig_wait_ns as f32 * 1e-9;
        let ig_s = ig_p_s + ig_g_s + ig_c_s;
        let other_s = (step_s - q_s - mm_s - ig_w_s).max(0.0);
        let q8g_suffix = if q8g_calls > 0 {
            format!(
                " | q8_igpu={q8g_calls} tiles={q8g_tiles} pack={:.2}s gpu={:.2}s",
                q8g_pack_ns as f32 * 1e-9,
                q8g_gpu_ns as f32 * 1e-9,
            )
        } else {
            String::new()
        };
        log_event(&format!(
            "stage 3/4: denoise step {step_num}/{total_steps} done in {step_s:.1}s (q8_mm={mm_s:.2}s quant={q_s:.2}s calls={q8_calls} | igpu={ig_s:.2}s wait={ig_w_s:.2}s pack={ig_p_s:.2}s gpu={ig_g_s:.2}s copy={ig_c_s:.2}s calls={ig_calls}{q8g_suffix} | other={other_s:.2}s)"
        ));
    }
    Ok(img)
}

#[cfg(all(feature = "candle-cpu", target_os = "trueos"))]
mod igpu_attn {
    use std::sync::{Mutex, mpsc};
    use std::sync::atomic::{AtomicBool, Ordering};
    use candle_core::Tensor;
    use candle_transformers::models::flux::model::AsyncFlashAttnJob;
    use trueos::vgpu::{
        BUFFER_USAGE_MAP_READ, BUFFER_USAGE_MAP_WRITE, BUFFER_USAGE_STORAGE, Capabilities, Device,
        VVideoMem,
    };

    const ARENA_BYTES: usize = 32 * 1024 * 1024;
    const HEAD_DIM: usize = 128;
    const MAX_HEADS: usize = 24;
    const MAX_SEQ_LEN: usize = 8192;
    const MAX_GROUPS: usize = 4096;
    const QUERIES_PER_GROUP: usize = 12;

    struct IgpuArena {
        dev: Device,
        mem: VVideoMem,
    }

    enum GpuJob {
        Sync {
            heads: usize,
            seq_len: usize,
            scale: f32,
            q_ptr: usize,
            k_ptr: usize,
            v_ptr: usize,
            out_ptr: usize,
            len: usize,
            reply: mpsc::Sender<bool>,
        },
        Async {
            heads: usize,
            seq_len: usize,
            scale: f32,
            q: Tensor,
            k: Tensor,
            v: Tensor,
            reply: mpsc::Sender<Option<Vec<f32>>>,
        },
        Conv3x3 {
            inp_ptr: usize,
            wt_ptr: usize,
            bias_ptr: usize,
            has_bias: bool,
            c_in: usize,
            c_out: usize,
            h: usize,
            w: usize,
            reply: mpsc::Sender<Option<Vec<f32>>>,
        },
        Q8Matmul {
            tiles_ptr: usize,
            lhs_ptr: usize,
            m: usize,
            kb: usize,
            n_tiles_gpu: usize,
            reply: mpsc::Sender<Option<Vec<f32>>>,
        },
    }

    static ARENA: Mutex<Option<IgpuArena>> = Mutex::new(None);
    static WORKER: Mutex<Option<mpsc::Sender<GpuJob>>> = Mutex::new(None);
    static WORKER_SLOT: std::sync::atomic::AtomicU32 =
        std::sync::atomic::AtomicU32::new(u32::MAX);
    static LOGGED_FIRST_OK: AtomicBool = AtomicBool::new(false);
    static LOGGED_FIRST_CONV_OK: AtomicBool = AtomicBool::new(false);
    static LOGGED_FIRST_Q8_OK: AtomicBool = AtomicBool::new(false);

    pub(super) fn worker_slot() -> Option<u32> {
        let slot = WORKER_SLOT.load(Ordering::Acquire);
        (slot != u32::MAX).then_some(slot)
    }
    static DISABLED_ON_ERROR: AtomicBool = AtomicBool::new(false);
    static CONV_DISABLED_ON_ERROR: AtomicBool = AtomicBool::new(false);
    static Q8_DISABLED_ON_ERROR: AtomicBool = AtomicBool::new(false);
    static USE_BATCH_API: AtomicBool = AtomicBool::new(true);
    static ATTN_INFLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static Q8_INFLIGHT: AtomicBool = AtomicBool::new(false);

    static PROF_PACK_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static PROF_GPU_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static PROF_COPY_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static PROF_WAIT_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static PROF_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    static CONV_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static CONV_DISPATCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static CONV_PACK_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static CONV_GPU_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static CONV_COPY_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    static Q8_GPU_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static Q8_GPU_TILES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static Q8_GPU_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static Q8_PACK_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    pub(super) fn take_profile() -> (u64, u64, u64, u64, u64) {
        (
            PROF_PACK_NS.swap(0, Ordering::Relaxed),
            PROF_GPU_NS.swap(0, Ordering::Relaxed),
            PROF_COPY_NS.swap(0, Ordering::Relaxed),
            PROF_WAIT_NS.swap(0, Ordering::Relaxed),
            PROF_CALLS.swap(0, Ordering::Relaxed),
        )
    }

    pub(super) fn take_conv_profile() -> (u64, u64, u64, u64, u64) {
        (
            CONV_CALLS.swap(0, Ordering::Relaxed),
            CONV_DISPATCHES.swap(0, Ordering::Relaxed),
            CONV_PACK_NS.swap(0, Ordering::Relaxed),
            CONV_GPU_NS.swap(0, Ordering::Relaxed),
            CONV_COPY_NS.swap(0, Ordering::Relaxed),
        )
    }

    pub(super) fn take_q8_profile() -> (u64, u64, u64, u64) {
        (
            Q8_GPU_CALLS.swap(0, Ordering::Relaxed),
            Q8_GPU_TILES.swap(0, Ordering::Relaxed),
            Q8_GPU_NS.swap(0, Ordering::Relaxed),
            Q8_PACK_NS.swap(0, Ordering::Relaxed),
        )
    }

    fn clear_hooks() {
        candle_transformers::models::flux::model::set_external_flash_attn_runner(None);
        candle_transformers::models::flux::model::set_external_flash_attn_async_submit(None);
        candle_nn::conv::set_external_conv3x3_runner(None);
        candle_core::quantized::repack::set_external_q8_split_runner(None);
    }

    enum WorkerHandle {
        Coop(std::thread::JoinHandle<Option<IgpuArena>>),
        Leased(trueos::worker::JoinHandle<Option<IgpuArena>>),
    }

    impl WorkerHandle {
        fn join(self) -> Option<IgpuArena> {
            match self {
                Self::Coop(h) => h.join().ok().flatten(),
                Self::Leased(h) => h.join_blocking().ok().flatten(),
            }
        }
    }

    pub(super) struct Guard {
        worker: Option<WorkerHandle>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            clear_hooks();
            *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = None;
            if let Some(handle) = self.worker.take() {
                if let Some(arena) = handle.join() {
                    *ARENA.lock().unwrap_or_else(|e| e.into_inner()) = Some(arena);
                }
            }
        }
    }

    pub(super) fn shutdown() {
        clear_hooks();
        *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(arena) = ARENA.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let IgpuArena { dev, mem } = arena;
            // Destroy pinned 32 MiB VVideoMem before closing the vgpu device so
            // the VMX slot never retains pinned pages or quarantines on restart.
            drop(mem);
            let _ = dev.close();
            super::log_event("igpu-attn: arena destroyed and vgpu device closed cleanly");
        }
    }

    pub(super) fn install(enabled: bool) -> Guard {
        LOGGED_FIRST_OK.store(false, Ordering::Relaxed);
        LOGGED_FIRST_CONV_OK.store(false, Ordering::Relaxed);
        LOGGED_FIRST_Q8_OK.store(false, Ordering::Relaxed);
        ATTN_INFLIGHT.store(0, Ordering::Relaxed);
        Q8_INFLIGHT.store(false, Ordering::Relaxed);
        if !enabled {
            super::note_gpu_fallback(2);
            clear_hooks();
            return Guard { worker: None };
        }
        DISABLED_ON_ERROR.store(false, Ordering::Relaxed);
        let env_no_vae = std::env::var("TRUEOS_FLUX_IGPU_VAE")
            .ok()
            .is_some_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("false"));
        let env_no_q8 = std::env::var("TRUEOS_FLUX_IGPU_Q8")
            .ok()
            .is_some_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("false"));
        CONV_DISABLED_ON_ERROR.store(env_no_vae, Ordering::Relaxed);
        Q8_DISABLED_ON_ERROR.store(env_no_q8, Ordering::Relaxed);
        let arena = {
            let mut guard = ARENA.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                match Device::open(Capabilities::DEFAULT).and_then(|dev| {
                    let usage =
                        BUFFER_USAGE_STORAGE | BUFFER_USAGE_MAP_READ | BUFFER_USAGE_MAP_WRITE;
                    match dev.allocate_vvideo_mem(ARENA_BYTES, usage) {
                        Ok(mem) => Ok(IgpuArena { dev, mem }),
                        Err(e) => {
                            let _ = dev.close();
                            Err(e)
                        }
                    }
                }) {
                    Ok(mut arena) => {
                        super::log_event("igpu-attn: allocated 32 MiB VVideoMem arena");
                        run_new_shader_smoke(&mut arena);
                        *guard = Some(arena);
                    }
                    Err(rc) => {
                        super::note_gpu_fallback(2);
                        super::log_event(&format!(
                            "igpu-attn: init failed rc={rc}; staying on CPU"
                        ));
                        return Guard { worker: None };
                    }
                }
            }
            guard.take()
        };
        let Some(arena) = arena else {
            return Guard { worker: None };
        };
        let caller_slot = trueos::worker::placement().map(|p| p.cpu_slot);
        const MAX_IGPU_SPAWN_ATTEMPTS: usize = 8;
        let env_disable_batch = std::env::var("TRUEOS_FLUX_BATCH")
            .ok()
            .is_some_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("false"));
        let batch_supported = !env_disable_batch
            && matches!(arena.dev.flux_batch_poll_v1(0, 1), Err(-22));
        USE_BATCH_API.store(batch_supported, Ordering::Relaxed);
        if batch_supported {
            // Non-spinning `FluxBatchV1` submit + poll yields cooperatively via
            // `sleep(1 ms)` between polls, so it does not need a pinned `LaneLease`
            // and never traps a P-core in ring 0. Still avoid the caller's own AP so
            // `quant` and poll wakes do not contend on the same core.
            let mut pending_arena = Some(arena);
            let mut attempts = 0usize;
            while let Some(arena) = pending_arena.take() {
                attempts += 1;
                let (tx, rx) = mpsc::channel::<GpuJob>();
                let (ready_tx, ready_rx) = mpsc::channel::<Result<(), IgpuArena>>();
                match std::thread::Builder::new()
                    .name("flux-igpu-batch".to_owned())
                    .spawn(move || gpu_worker_loop(arena, rx, ready_tx, caller_slot, true))
                {
                    Ok(handle) => match ready_rx.recv() {
                        Ok(Ok(())) => {
                            *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
                            candle_transformers::models::flux::model::set_external_flash_attn_runner(
                                Some(run_attn),
                            );
                            candle_transformers::models::flux::model::set_external_flash_attn_async_submit(
                                Some(submit_attn_async),
                            );
                            if !CONV_DISABLED_ON_ERROR.load(Ordering::Relaxed) {
                                candle_nn::conv::set_external_conv3x3_runner(Some(run_conv3x3));
                            }
                            if !Q8_DISABLED_ON_ERROR.load(Ordering::Relaxed) {
                                candle_core::quantized::repack::set_external_q8_split_runner(
                                    Some((submit_q8_split, finish_q8_split)),
                                );
                            }
                            return Guard {
                                worker: Some(WorkerHandle::Coop(handle)),
                            };
                        }
                        Ok(Err(returned_arena)) => {
                            let _ = handle.join();
                            if attempts < MAX_IGPU_SPAWN_ATTEMPTS {
                                pending_arena = Some(returned_arena);
                                continue;
                            }
                            // Last resort on saturated machines: accept caller slot rather
                            // than dropping to CPU, or leave on CPU? Keep behavior safe:
                            *ARENA.lock().unwrap_or_else(|e| e.into_inner()) = Some(returned_arena);
                            super::note_gpu_fallback(2);
                            super::log_event(&format!(
                                "igpu-attn: coop batch worker could not avoid caller slot {caller_slot:?} after {attempts} attempts; staying on CPU"
                            ));
                            return Guard { worker: None };
                        }
                        Err(_) => {
                            if let Ok(Some(returned_arena)) = handle.join() {
                                *ARENA.lock().unwrap_or_else(|e| e.into_inner()) = Some(returned_arena);
                            }
                            super::note_gpu_fallback(2);
                            return Guard { worker: None };
                        }
                    },
                    Err(err) => {
                        super::log_event(&format!(
                            "igpu-attn: coop batch thread spawn failed ({err}); falling back to leased lane"
                        ));
                        USE_BATCH_API.store(false, Ordering::Relaxed);
                        return Guard { worker: None };
                    }
                }
            }
            return Guard { worker: None };
        }

        let mut pending_arena = Some(arena);
        let mut attempts = 0usize;

        // Legacy sync fallback: lease a dedicated `trueos::worker` lane exclusively so
        // `multi_ap::range_runner` cannot share the AP where `flux_flash_attn` spins in
        // ring 0. Never enter `rx.recv()` on the caller's own AP.
        while let Some(arena) = pending_arena.take() {
            attempts += 1;
            let (tx, rx) = mpsc::channel::<GpuJob>();
            let (ready_tx, ready_rx) = mpsc::channel::<Result<(), IgpuArena>>();
            match trueos::worker::spawn_with_preference(
                trueos::worker::CorePreference::Any,
                move || gpu_worker_loop(arena, rx, ready_tx, caller_slot, false),
            ) {
                Ok(handle) => match ready_rx.recv() {
                    Ok(Ok(())) => {
                        *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
                        candle_transformers::models::flux::model::set_external_flash_attn_runner(
                            Some(run_attn),
                        );
                        candle_transformers::models::flux::model::set_external_flash_attn_async_submit(
                            Some(submit_attn_async),
                        );
                        if !CONV_DISABLED_ON_ERROR.load(Ordering::Relaxed) {
                            candle_nn::conv::set_external_conv3x3_runner(Some(run_conv3x3));
                        }
                        return Guard {
                            worker: Some(WorkerHandle::Leased(handle)),
                        };
                    }
                    Ok(Err(returned_arena)) => {
                        let _ = handle.join_blocking();
                        if attempts < MAX_IGPU_SPAWN_ATTEMPTS {
                            pending_arena = Some(returned_arena);
                            continue;
                        }
                        *ARENA.lock().unwrap_or_else(|e| e.into_inner()) = Some(returned_arena);
                        super::note_gpu_fallback(2);
                        super::log_event(&format!(
                            "igpu-attn: could not avoid caller slot {caller_slot:?} after {attempts} attempts; staying on CPU"
                        ));
                        return Guard { worker: None };
                    }
                    Err(_) => {
                        if let Ok(Some(returned_arena)) = handle.join_blocking() {
                            *ARENA.lock().unwrap_or_else(|e| e.into_inner()) = Some(returned_arena);
                        }
                        super::note_gpu_fallback(2);
                        super::log_event("igpu-attn: worker handshake failed; staying on CPU");
                        return Guard { worker: None };
                    }
                },
                Err(err) => {
                    super::note_gpu_fallback(2);
                    super::log_event(&format!(
                        "igpu-attn: worker lane spawn failed ({err:?}); staying on CPU"
                    ));
                    return Guard { worker: None };
                }
            }
        }
        Guard { worker: None }
    }

    fn gpu_worker_loop(
        mut arena: IgpuArena,
        rx: mpsc::Receiver<GpuJob>,
        ready_tx: mpsc::Sender<Result<(), IgpuArena>>,
        caller_slot: Option<u32>,
        coop_batch: bool,
    ) -> Option<IgpuArena> {
        let placement = trueos::worker::placement();
        if let (Some(c), Some(p)) = (caller_slot, placement)
            && c == p.cpu_slot
        {
            let _ = ready_tx.send(Err(arena));
            return None;
        }
        if let Some(p) = placement {
            WORKER_SLOT.store(p.cpu_slot, Ordering::Release);
        }
        let _ = ready_tx.send(Ok(()));
        struct ClearSlot;
        impl Drop for ClearSlot {
            fn drop(&mut self) {
                WORKER_SLOT.store(u32::MAX, Ordering::Release);
            }
        }
        let _clear_slot = ClearSlot;
        super::log_event(&format!(
            "igpu-attn: {} active on {placement:?}",
            if coop_batch {
                "coop non-spinning FluxBatchV1 worker"
            } else {
                "dedicated sync GPU worker lane"
            }
        ));
        while let Ok(job) = rx.recv() {
            match job {
                GpuJob::Sync {
                    heads,
                    seq_len,
                    scale,
                    q_ptr,
                    k_ptr,
                    v_ptr,
                    out_ptr,
                    len,
                    reply,
                } => {
                    let (ok, fatal) = if DISABLED_ON_ERROR.load(Ordering::Relaxed) {
                        (false, false)
                    } else {
                        let q = unsafe { std::slice::from_raw_parts(q_ptr as *const f32, len) };
                        let k = unsafe { std::slice::from_raw_parts(k_ptr as *const f32, len) };
                        let v = unsafe { std::slice::from_raw_parts(v_ptr as *const f32, len) };
                        let out =
                            unsafe { std::slice::from_raw_parts_mut(out_ptr as *mut f32, len) };
                        exec_attn_on_arena(&mut arena, heads, seq_len, scale, q, k, v, out)
                    };
                    let _ = reply.send(ok);
                    if fatal {
                        if let Ok(mut w) = WORKER.lock() {
                            *w = None;
                        }
                        return None;
                    }
                }
                GpuJob::Async {
                    heads,
                    seq_len,
                    scale,
                    q,
                    k,
                    v,
                    reply,
                } => {
                    let (res, fatal) = if DISABLED_ON_ERROR.load(Ordering::Relaxed) {
                        (None, false)
                    } else {
                        let expected = heads * seq_len * HEAD_DIM;
                        let (qs, ql) = q.storage_and_layout();
                        let (ks, kl) = k.storage_and_layout();
                        let (vs, vl) = v.storage_and_layout();
                        match (
                            (&*qs, ql.contiguous_offsets()),
                            (&*ks, kl.contiguous_offsets()),
                            (&*vs, vl.contiguous_offsets()),
                        ) {
                            (
                                (
                                    candle_core::Storage::Cpu(candle_core::CpuStorage::F32(qb)),
                                    Some((q0, q1)),
                                ),
                                (
                                    candle_core::Storage::Cpu(candle_core::CpuStorage::F32(kb)),
                                    Some((k0, k1)),
                                ),
                                (
                                    candle_core::Storage::Cpu(candle_core::CpuStorage::F32(vb)),
                                    Some((v0, v1)),
                                ),
                            ) if q1 - q0 == expected
                                && k1 - k0 == expected
                                && v1 - v0 == expected =>
                            {
                                let mut out = vec![0f32; expected];
                                let (ok, fatal) = exec_attn_on_arena(
                                    &mut arena,
                                    heads,
                                    seq_len,
                                    scale,
                                    &qb[q0..q1],
                                    &kb[k0..k1],
                                    &vb[v0..v1],
                                    &mut out,
                                );
                                (ok.then_some(out), fatal)
                            }
                            _ => (None, false),
                        }
                    };
                    let _ = reply.send(res);
                    if fatal {
                        if let Ok(mut w) = WORKER.lock() {
                            *w = None;
                        }
                        return None;
                    }
                }
                GpuJob::Conv3x3 {
                    inp_ptr,
                    wt_ptr,
                    bias_ptr,
                    has_bias,
                    c_in,
                    c_out,
                    h,
                    w,
                    reply,
                } => {
                    let (res, fatal) = if CONV_DISABLED_ON_ERROR.load(Ordering::Relaxed) {
                        (None, false)
                    } else {
                        let inp = unsafe {
                            std::slice::from_raw_parts(inp_ptr as *const f32, c_in * h * w)
                        };
                        let wt = unsafe {
                            std::slice::from_raw_parts(wt_ptr as *const f32, c_out * c_in * 9)
                        };
                        let bias = if has_bias {
                            Some(unsafe {
                                std::slice::from_raw_parts(bias_ptr as *const f32, c_out)
                            })
                        } else {
                            None
                        };
                        exec_conv3x3_on_arena(&mut arena, inp, wt, bias, c_in, c_out, h, w)
                    };
                    let _ = reply.send(res);
                    if fatal {
                        if let Ok(mut w) = WORKER.lock() {
                            *w = None;
                        }
                        return None;
                    }
                }
                GpuJob::Q8Matmul {
                    tiles_ptr,
                    lhs_ptr,
                    m,
                    kb,
                    n_tiles_gpu,
                    reply,
                } => {
                    let (res, fatal) = if Q8_DISABLED_ON_ERROR.load(Ordering::Relaxed) {
                        (None, false)
                    } else {
                        let tiles = unsafe {
                            std::slice::from_raw_parts(
                                tiles_ptr as *const u8,
                                n_tiles_gpu * kb * 544,
                            )
                        };
                        let lhs = unsafe {
                            std::slice::from_raw_parts(lhs_ptr as *const u8, m * kb * 40)
                        };
                        exec_q8_on_arena(&mut arena, tiles, lhs, m, kb, n_tiles_gpu)
                    };
                    let _ = reply.send(res);
                    if fatal {
                        if let Ok(mut w) = WORKER.lock() {
                            *w = None;
                        }
                        return None;
                    }
                }
            }
        }
        Some(arena)
    }

    fn run_new_shader_smoke(arena: &mut IgpuArena) {
        // 1. Smoke test `flux_q8_matmul_dp4a_v1` (m=8, kb=2 (k=64), n=32).
        {
            let (m, kb, n) = (8usize, 2usize, 32usize);
            let n_tiles = n / 16;
            let tiles_bytes = n_tiles * kb * 544;
            let lhs_bytes = m * kb * 40;
            let out_bytes = m * n * 4;
            let tiles_off = 0usize;
            let lhs_off = tiles_bytes.next_multiple_of(64);
            let out_off = (lhs_off + lhs_bytes).next_multiple_of(64);

            let mut w_f32 = vec![0.0f32; n * kb * 32];
            let mut a_f32 = vec![0.0f32; m * kb * 32];
            let mut ref_out = vec![0.0f32; m * n];
            let buf = arena.mem.as_bytes_mut();
            buf[tiles_off..out_off + out_bytes].fill(0);

            for nt in 0..n_tiles {
                for b in 0..kb {
                    let base = tiles_off + (nt * kb + b) * 544;
                    for col in 0..16 {
                        let d_f16 = f32_to_f16_bits(0.5);
                        buf[base + col * 2..base + col * 2 + 2].copy_from_slice(&d_f16.to_le_bytes());
                        for g4 in 0..8 {
                            for j in 0..4 {
                                let q = (((nt * 16 + col) * 7 + b * 11 + g4 * 3 + j) % 15) as i32 - 7;
                                let u = (q + 128) as u8;
                                buf[base + 32 + (g4 * 16 + col) * 4 + j] = u;
                                w_f32[(nt * 16 + col) * (kb * 32) + b * 32 + g4 * 4 + j] = q as f32 * 0.5;
                            }
                        }
                    }
                }
            }
            for r in 0..m {
                for b in 0..kb {
                    let base = lhs_off + (r * kb + b) * 40;
                    let d: f32 = 0.25;
                    let mut sum_q = 0i32;
                    for g4 in 0..8 {
                        for j in 0..4 {
                            let q = ((r * 5 + b * 13 + g4 * 7 + j) % 11) as i32 - 5;
                            sum_q += q;
                            buf[base + 8 + g4 * 4 + j] = q as i8 as u8;
                            a_f32[r * (kb * 32) + b * 32 + g4 * 4 + j] = q as f32 * d;
                        }
                    }
                    let bsum128 = 128.0 * sum_q as f32;
                    buf[base..base + 4].copy_from_slice(&d.to_le_bytes());
                    buf[base + 4..base + 8].copy_from_slice(&bsum128.to_le_bytes());
                }
            }
            for r in 0..m {
                for c in 0..n {
                    let mut acc = 0.0f32;
                    for k_i in 0..kb * 32 {
                        acc += a_f32[r * kb * 32 + k_i] * w_f32[c * kb * 32 + k_i];
                    }
                    ref_out[r * n + c] = acc;
                }
            }
            let _ = arena.mem.flush(0, out_off);
            let t0 = std::time::Instant::now();
            match arena.dev.flux_q8_matmul_dp4a_v1(
                &arena.mem,
                tiles_off,
                lhs_off,
                out_off,
                m as u32,
                kb as u32,
                n as u32,
            ) {
                Ok(()) => {
                    let ms = t0.elapsed().as_secs_f32() * 1000.0;
                    let _ = arena.mem.invalidate(out_off, out_bytes);
                    let got_bytes = &arena.mem.as_bytes()[out_off..out_off + out_bytes];
                    let mut max_err = 0.0f32;
                    for (i, ch) in got_bytes.chunks_exact(4).enumerate() {
                        let v = f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
                        max_err = max_err.max((v - ref_out[i]).abs());
                    }
                    super::log_event(&format!(
                        "igpu-smoke: flux_q8_matmul_dp4a OK max_err={max_err:.6} time={ms:.2}ms"
                    ));
                }
                Err(rc) => {
                    super::log_event(&format!("igpu-smoke: flux_q8_matmul_dp4a ERR rc={rc}"));
                }
            }
        }

        // 2. Smoke test `flux_conv3x3_f16_v1` (c_in=4, c_out=8, h=8, w=16, bias=true).
        {
            let (c_in, c_out, h, w) = (4usize, 8usize, 8usize, 16usize);
            let sp = h * w;
            let inp_bytes = c_in * sp * 2;
            let wt_bytes = c_out * c_in * 9 * 2;
            let b_bytes = c_out * 4;
            let out_bytes = c_out * sp * 4;
            let inp_off = 0usize;
            let wt_off = inp_bytes.next_multiple_of(64);
            let b_off = (wt_off + wt_bytes).next_multiple_of(64);
            let out_off = (b_off + b_bytes).next_multiple_of(64);

            let mut inp_f = vec![0.0f32; c_in * sp];
            let mut wt_f = vec![0.0f32; c_out * c_in * 9];
            let mut b_f = vec![0.0f32; c_out];
            let buf = arena.mem.as_bytes_mut();
            buf[inp_off..out_off + out_bytes].fill(0);
            for (i, v) in inp_f.iter_mut().enumerate() {
                *v = ((i * 7 + 3) % 13) as f32 * 0.125 - 0.75;
                buf[inp_off + i * 2..inp_off + i * 2 + 2]
                    .copy_from_slice(&f32_to_f16_bits(*v).to_le_bytes());
            }
            for (i, v) in wt_f.iter_mut().enumerate() {
                *v = ((i * 5 + 1) % 9) as f32 * 0.125 - 0.5;
                buf[wt_off + i * 2..wt_off + i * 2 + 2]
                    .copy_from_slice(&f32_to_f16_bits(*v).to_le_bytes());
            }
            for (i, v) in b_f.iter_mut().enumerate() {
                *v = i as f32 * 0.25 - 0.5;
                buf[b_off + i * 4..b_off + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
            let _ = arena.mem.flush(0, out_off);
            let t0 = std::time::Instant::now();
            match arena.dev.flux_conv3x3_f16_v1(
                &arena.mem,
                inp_off,
                wt_off,
                b_off,
                out_off,
                c_in as u32,
                c_out as u32,
                h as u32,
                w as u32,
                true,
            ) {
                Ok(()) => {
                    let ms = t0.elapsed().as_secs_f32() * 1000.0;
                    let _ = arena.mem.invalidate(out_off, out_bytes);
                    let got_bytes = &arena.mem.as_bytes()[out_off..out_off + out_bytes];
                    let mut max_err = 0.0f32;
                    for oc in 0..c_out {
                        for y in 0..h {
                            for x in 0..w {
                                let mut acc = b_f[oc];
                                for ic in 0..c_in {
                                    for ky in 0..3isize {
                                        let iy = y as isize + ky - 1;
                                        if iy < 0 || iy >= h as isize {
                                            continue;
                                        }
                                        for kx in 0..3isize {
                                            let ix = x as isize + kx - 1;
                                            if ix < 0 || ix >= w as isize {
                                                continue;
                                            }
                                            let iv = inp_f[ic * sp + iy as usize * w + ix as usize];
                                            let wv = wt_f[(oc * c_in + ic) * 9 + (ky * 3 + kx) as usize];
                                            acc += iv * wv;
                                        }
                                    }
                                }
                                let idx = oc * sp + y * w + x;
                                let ch = &got_bytes[idx * 4..idx * 4 + 4];
                                let v = f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
                                max_err = max_err.max((v - acc).abs());
                            }
                        }
                    }
                    super::log_event(&format!(
                        "igpu-smoke: flux_conv3x3_f16 OK max_err={max_err:.6} time={ms:.2}ms"
                    ));
                }
                Err(rc) => {
                    super::log_event(&format!("igpu-smoke: flux_conv3x3_f16 ERR rc={rc}"));
                }
            }
        }

        // Note: `flux_batch` smoke test disabled at startup so an experimental batch
        // submission can never quarantine `DirectRcsLane::Codec` before inference.
    }

    fn compute_max_chunk(heads: usize, seq_len: usize) -> usize {
        let groups_q = seq_len.div_ceil(QUERIES_PER_GROUP).max(1);
        let mut max_chunk = (ARENA_BYTES / (seq_len * HEAD_DIM * 10))
            .min(MAX_GROUPS / groups_q)
            .min(heads);
        while max_chunk > 0 {
            let in_b = max_chunk * seq_len * HEAD_DIM * 2;
            let k_o = in_b.next_multiple_of(64);
            let v_o = (k_o + in_b).next_multiple_of(64);
            let o_o = (v_o + in_b).next_multiple_of(64);
            let o_b = max_chunk * seq_len * HEAD_DIM * 4;
            if o_o + o_b <= ARENA_BYTES {
                break;
            }
            max_chunk -= 1;
        }
        max_chunk
    }

    fn exec_attn_on_arena(
        arena: &mut IgpuArena,
        heads: usize,
        seq_len: usize,
        scale: f32,
        q: &[f32],
        k: &[f32],
        v: &[f32],
        out: &mut [f32],
    ) -> (bool, bool) {
        let max_chunk = compute_max_chunk(heads, seq_len);
        if max_chunk == 0 {
            return (false, false);
        }

        let mut head_start = 0usize;
        let mut chunks = 0usize;
        while head_start < heads {
            let chunk_heads = (heads - head_start).min(max_chunk);
            let elem_off = head_start * seq_len * HEAD_DIM;
            let elem_len = chunk_heads * seq_len * HEAD_DIM;
            let in_bytes = elem_len * 2;
            let out_bytes = elem_len * 4;

            let q_off = 0usize;
            let k_off = in_bytes.next_multiple_of(64);
            let v_off = (k_off + in_bytes).next_multiple_of(64);
            let out_off = (v_off + in_bytes).next_multiple_of(64);

            let t_pack = std::time::Instant::now();
            {
                let buf = arena.mem.as_bytes_mut();
                pack_f32_to_f16(&q[elem_off..elem_off + elem_len], &mut buf[q_off..q_off + in_bytes]);
                pack_f32_to_f16(&k[elem_off..elem_off + elem_len], &mut buf[k_off..k_off + in_bytes]);
                pack_f32_to_f16(&v[elem_off..elem_off + elem_len], &mut buf[v_off..v_off + in_bytes]);
            }
            PROF_PACK_NS.fetch_add(t_pack.elapsed().as_nanos() as u64, Ordering::Relaxed);

            let t_gpu = std::time::Instant::now();
            if let Err(rc) = arena.mem.flush(0, v_off + in_bytes) {
                super::log_event(&format!("igpu-attn: flush failed rc={rc}; falling back to CPU"));
                super::note_gpu_fallback(2);
                DISABLED_ON_ERROR.store(true, Ordering::Relaxed);
                return (false, false);
            }
            let dispatch_res = if USE_BATCH_API.load(Ordering::Relaxed) {
                let desc = trueos::vgpu::FluxComputeDescV1 {
                    op: trueos::vgpu::FLUX_COMPUTE_OP_FLASH_ATTN_F32,
                    off0: q_off as u64,
                    off1: k_off as u64,
                    off2: v_off as u64,
                    off3: out_off as u64,
                    p0: chunk_heads as u32,
                    p1: seq_len as u32,
                    p2: scale.to_bits(),
                    ..Default::default()
                };
                match arena.dev.flux_batch_submit_v1(&arena.mem, &[desc], 0) {
                    Ok(seq) => loop {
                        match arena
                            .dev
                            .flux_batch_poll_v1(seq, trueos::vgpu::FLUX_BATCH_MAX_TIMEOUT_MS)
                        {
                            Ok(trueos::vgpu::FLUX_BATCH_STATUS_DONE) => break Ok(()),
                            Ok(_) => std::thread::sleep(std::time::Duration::from_millis(1)),
                            Err(rc) => break Err(rc),
                        }
                    },
                    Err(-95) | Err(-22) => {
                        USE_BATCH_API.store(false, Ordering::Relaxed);
                        super::note_gpu_fallback(1);
                        arena.dev.flux_flash_attn_f32_v1(
                            &arena.mem,
                            q_off,
                            k_off,
                            v_off,
                            out_off,
                            chunk_heads as u32,
                            seq_len as u32,
                            scale,
                        )
                    }
                    Err(rc) => Err(rc),
                }
            } else {
                super::note_gpu_fallback(1);
                arena.dev.flux_flash_attn_f32_v1(
                    &arena.mem,
                    q_off,
                    k_off,
                    v_off,
                    out_off,
                    chunk_heads as u32,
                    seq_len as u32,
                    scale,
                )
            };
            if let Err(rc) = dispatch_res {
                super::log_event(&format!(
                    "igpu-attn: dispatch failed rc={rc} (heads={chunk_heads} seq={seq_len}); falling back to CPU"
                ));
                super::note_gpu_fallback(2);
                DISABLED_ON_ERROR.store(true, Ordering::Relaxed);
                let fatal = rc == trueos::vgpu::ERR_DEVICE_LOST || rc == trueos::vgpu::ERR_IO;
                return (false, fatal);
            }
            if let Err(rc) = arena.mem.invalidate(out_off, out_bytes) {
                super::log_event(&format!(
                    "igpu-attn: invalidate failed rc={rc}; falling back to CPU"
                ));
                super::note_gpu_fallback(2);
                DISABLED_ON_ERROR.store(true, Ordering::Relaxed);
                return (false, false);
            }
            PROF_GPU_NS.fetch_add(t_gpu.elapsed().as_nanos() as u64, Ordering::Relaxed);

            let t_copy = std::time::Instant::now();
            let src_bytes = &arena.mem.as_bytes()[out_off..out_off + out_bytes];
            unsafe {
                std::ptr::copy_nonoverlapping(
                    src_bytes.as_ptr(),
                    out[elem_off..elem_off + elem_len].as_mut_ptr().cast::<u8>(),
                    out_bytes,
                );
            }
            PROF_COPY_NS.fetch_add(t_copy.elapsed().as_nanos() as u64, Ordering::Relaxed);

            head_start += chunk_heads;
            chunks += 1;
        }
        PROF_CALLS.fetch_add(1, Ordering::Relaxed);

        if !LOGGED_FIRST_OK.swap(true, Ordering::Relaxed) {
            super::log_event(&format!(
                "igpu-attn: active heads={heads} seq_len={seq_len} chunks={chunks} max_chunk={max_chunk}"
            ));
        }
        (true, false)
    }

    fn attn_dims_supported(heads: usize, seq_len: usize, head_dim: usize) -> bool {
        !DISABLED_ON_ERROR.load(Ordering::Relaxed)
            && head_dim == HEAD_DIM
            && heads > 0
            && heads <= MAX_HEADS
            && seq_len > 0
            && seq_len <= MAX_SEQ_LEN
            && compute_max_chunk(heads, seq_len) > 0
    }

    fn poll_flux_batch(arena: &IgpuArena, seq: u64) -> Result<(), i32> {
        loop {
            match arena
                .dev
                .flux_batch_poll_v1(seq, trueos::vgpu::FLUX_BATCH_MAX_TIMEOUT_MS)
            {
                Ok(trueos::vgpu::FLUX_BATCH_STATUS_DONE) => return Ok(()),
                Ok(_) => std::thread::sleep(std::time::Duration::from_millis(1)),
                Err(rc) => return Err(rc),
            }
        }
    }

    fn exec_conv3x3_on_arena(
        arena: &mut IgpuArena,
        inp: &[f32],
        wt: &[f32],
        bias: Option<&[f32]>,
        c_in: usize,
        c_out: usize,
        h: usize,
        w: usize,
    ) -> (Option<Vec<f32>>, bool) {
        let spatial = h * w;
        // Pick `oc_chunk` (multiple of 4) and halo-padded `strip_h` fitting 32 MiB.
        let mut oc_chunk = c_out.next_multiple_of(4).min(c_out);
        if oc_chunk == 0 {
            return (None, false);
        }
        let mut strip_h = 0usize;
        while oc_chunk > 0 {
            let wt_b = (oc_chunk * c_in * 9 * 2).next_multiple_of(64);
            let b_b = (oc_chunk * 4).max(4).next_multiple_of(64);
            let fixed = wt_b + b_b + 64;
            if fixed < ARENA_BYTES {
                let per_row_in = c_in * w * 2;
                let per_row_out = oc_chunk * w * 4;
                let max_in_rows = (ARENA_BYTES - fixed) / (per_row_in + per_row_out).max(1);
                if max_in_rows >= h {
                    strip_h = h;
                    break;
                } else if max_in_rows >= 4 {
                    strip_h = (max_in_rows - 2).min(h);
                    break;
                }
            }
            if oc_chunk <= 4 {
                break;
            }
            oc_chunk = (oc_chunk / 2).next_multiple_of(4).max(4).min(oc_chunk - 1);
        }
        if strip_h == 0 || oc_chunk == 0 {
            return (None, false);
        }

        let mut out = vec![0.0f32; c_out * spatial];
        let mut dispatches = 0u64;
        let has_bias = u32::from(bias.is_some());
        let use_batch = USE_BATCH_API.load(Ordering::Relaxed);

        let mut oc_start = 0usize;
        while oc_start < c_out {
            let oc_len = (c_out - oc_start).min(oc_chunk);
            let wt_off = 0usize;
            let wt_elems = oc_len * c_in * 9;
            let wt_bytes = wt_elems * 2;
            let b_off = wt_bytes.next_multiple_of(64);
            let b_bytes = (oc_len * 4).max(4);
            let inp_off = (b_off + b_bytes).next_multiple_of(64);

            let t_pack = std::time::Instant::now();
            {
                let buf = arena.mem.as_bytes_mut();
                let wt_src = &wt[oc_start * c_in * 9..(oc_start + oc_len) * c_in * 9];
                pack_f32_to_f16(wt_src, &mut buf[wt_off..wt_off + wt_bytes]);
                if let Some(bs) = bias {
                    let b_src = &bs[oc_start..oc_start + oc_len];
                    for (i, v) in b_src.iter().enumerate() {
                        buf[b_off + i * 4..b_off + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
                    }
                } else {
                    buf[b_off..b_off + 4].fill(0);
                }
            }
            CONV_PACK_NS.fetch_add(t_pack.elapsed().as_nanos() as u64, Ordering::Relaxed);

            let mut y0 = 0usize;
            while y0 < h {
                let y1 = (y0 + strip_h).min(h);
                let y_in0 = y0.saturating_sub(1);
                let y_in1 = (y1 + 1).min(h);
                let in_h = y_in1 - y_in0;
                let drop_top = y0 - y_in0;
                let keep_h = y1 - y0;

                let inp_elems = c_in * in_h * w;
                let inp_bytes = inp_elems * 2;
                let out_off = (inp_off + inp_bytes).next_multiple_of(64);
                let out_bytes = oc_len * in_h * w * 4;
                if out_off + out_bytes > ARENA_BYTES {
                    CONV_DISABLED_ON_ERROR.store(true, Ordering::Relaxed);
                    return (None, false);
                }

                let t_p2 = std::time::Instant::now();
                {
                    let buf = arena.mem.as_bytes_mut();
                    let row_dst_bytes = w * 2;
                    let mut dst_pos = inp_off;
                    for ic in 0..c_in {
                        let base = ic * spatial + y_in0 * w;
                        let len = in_h * w;
                        pack_f32_to_f16(&inp[base..base + len], &mut buf[dst_pos..dst_pos + len * 2]);
                        dst_pos += in_h * row_dst_bytes;
                    }
                }
                CONV_PACK_NS.fetch_add(t_p2.elapsed().as_nanos() as u64, Ordering::Relaxed);

                let t_gpu = std::time::Instant::now();
                if let Err(rc) = arena.mem.flush(0, out_off) {
                    super::log_event(&format!(
                        "vae-igpu: conv3x3 flush failed rc={rc}; falling back to CPU"
                    ));
                    CONV_DISABLED_ON_ERROR.store(true, Ordering::Relaxed);
                    return (None, false);
                }
                let res = if use_batch {
                    let desc = trueos::vgpu::FluxComputeDescV1 {
                        op: trueos::vgpu::FLUX_COMPUTE_OP_CONV3X3_F16,
                        off0: inp_off as u64,
                        off1: wt_off as u64,
                        off2: b_off as u64,
                        off3: out_off as u64,
                        p0: c_in as u32,
                        p1: oc_len as u32,
                        p2: in_h as u32,
                        p3: w as u32,
                        p4: has_bias,
                        ..Default::default()
                    };
                    match arena.dev.flux_batch_submit_v1(&arena.mem, &[desc], 0) {
                        Ok(seq) => poll_flux_batch(arena, seq),
                        Err(rc) => Err(rc),
                    }
                } else {
                    arena.dev.flux_conv3x3_f16_v1(
                        &arena.mem,
                        inp_off,
                        wt_off,
                        b_off,
                        out_off,
                        c_in as u32,
                        oc_len as u32,
                        in_h as u32,
                        w as u32,
                        has_bias != 0,
                    )
                };
                if let Err(rc) = res {
                    super::log_event(&format!(
                        "vae-igpu: conv3x3 failed rc={rc} (c_in={c_in} oc={oc_len} h={in_h} w={w}); falling back to CPU"
                    ));
                    CONV_DISABLED_ON_ERROR.store(true, Ordering::Relaxed);
                    let fatal = rc == trueos::vgpu::ERR_DEVICE_LOST || rc == trueos::vgpu::ERR_IO;
                    return (None, fatal);
                }
                if let Err(rc) = arena.mem.invalidate(out_off, out_bytes) {
                    super::log_event(&format!(
                        "vae-igpu: conv3x3 invalidate failed rc={rc}; falling back to CPU"
                    ));
                    CONV_DISABLED_ON_ERROR.store(true, Ordering::Relaxed);
                    return (None, false);
                }
                CONV_GPU_NS.fetch_add(t_gpu.elapsed().as_nanos() as u64, Ordering::Relaxed);

                let t_cp = std::time::Instant::now();
                let src_bytes = &arena.mem.as_bytes()[out_off..out_off + out_bytes];
                let strip_plane_bytes = in_h * w * 4;
                let keep_off_bytes = drop_top * w * 4;
                let keep_bytes = keep_h * w * 4;
                for oc in 0..oc_len {
                    let s0 = oc * strip_plane_bytes + keep_off_bytes;
                    let d0 = (oc_start + oc) * spatial + y0 * w;
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            src_bytes.as_ptr().add(s0),
                            out.as_mut_ptr().add(d0).cast::<u8>(),
                            keep_bytes,
                        );
                    }
                }
                CONV_COPY_NS.fetch_add(t_cp.elapsed().as_nanos() as u64, Ordering::Relaxed);
                dispatches += 1;
                y0 = y1;
            }
            oc_start += oc_len;
        }
        CONV_CALLS.fetch_add(1, Ordering::Relaxed);
        CONV_DISPATCHES.fetch_add(dispatches, Ordering::Relaxed);
        if !LOGGED_FIRST_CONV_OK.swap(true, Ordering::Relaxed) {
            super::log_event(&format!(
                "vae-igpu: conv3x3 active c_in={c_in} c_out={c_out} {h}x{w} oc_chunk={oc_chunk} strip_h={strip_h} dispatches={dispatches}"
            ));
        }
        (Some(out), false)
    }

    fn exec_q8_on_arena(
        arena: &mut IgpuArena,
        tiles: &[u8],
        lhs: &[u8],
        m: usize,
        kb: usize,
        n_tiles_gpu: usize,
    ) -> (Option<Vec<f32>>, bool) {
        let n_gpu = n_tiles_gpu * 16;
        let lhs_off = 0usize;
        let lhs_bytes = lhs.len();
        let tiles_off = lhs_bytes.next_multiple_of(64);
        let tiles_bytes = tiles.len();
        let out_off = (tiles_off + tiles_bytes).next_multiple_of(64);
        let out_bytes = m * n_gpu * 4;
        if out_off + out_bytes > ARENA_BYTES {
            return (None, false);
        }

        let t_pack = std::time::Instant::now();
        {
            let buf = arena.mem.as_bytes_mut();
            buf[lhs_off..lhs_off + lhs_bytes].copy_from_slice(lhs);
            buf[tiles_off..tiles_off + tiles_bytes].copy_from_slice(tiles);
        }
        Q8_PACK_NS.fetch_add(t_pack.elapsed().as_nanos() as u64, Ordering::Relaxed);

        let t_gpu = std::time::Instant::now();
        if let Err(rc) = arena.mem.flush(0, out_off) {
            super::log_event(&format!("q8-igpu: flush failed rc={rc}; disabling q8 offload"));
            Q8_DISABLED_ON_ERROR.store(true, Ordering::Relaxed);
            return (None, false);
        }
        let desc = trueos::vgpu::FluxComputeDescV1 {
            op: trueos::vgpu::FLUX_COMPUTE_OP_Q8_MATMUL_DP4A,
            off0: tiles_off as u64,
            off1: lhs_off as u64,
            off2: out_off as u64,
            p0: m as u32,
            p1: kb as u32,
            p2: n_gpu as u32,
            ..Default::default()
        };
        let res = match arena.dev.flux_batch_submit_v1(&arena.mem, &[desc], 0) {
            Ok(seq) => poll_flux_batch(arena, seq),
            Err(rc) => Err(rc),
        };
        if let Err(rc) = res {
            super::log_event(&format!(
                "q8-igpu: dp4a failed rc={rc} (m={m} kb={kb} n={n_gpu}); disabling q8 offload"
            ));
            Q8_DISABLED_ON_ERROR.store(true, Ordering::Relaxed);
            let fatal = rc == trueos::vgpu::ERR_DEVICE_LOST || rc == trueos::vgpu::ERR_IO;
            return (None, fatal);
        }
        if let Err(rc) = arena.mem.invalidate(out_off, out_bytes) {
            super::log_event(&format!("q8-igpu: invalidate failed rc={rc}; disabling q8 offload"));
            Q8_DISABLED_ON_ERROR.store(true, Ordering::Relaxed);
            return (None, false);
        }
        let mut out = vec![0.0f32; m * n_gpu];
        let src_bytes = &arena.mem.as_bytes()[out_off..out_off + out_bytes];
        unsafe {
            std::ptr::copy_nonoverlapping(
                src_bytes.as_ptr(),
                out.as_mut_ptr().cast::<u8>(),
                out_bytes,
            );
        }
        Q8_GPU_NS.fetch_add(t_gpu.elapsed().as_nanos() as u64, Ordering::Relaxed);
        Q8_GPU_CALLS.fetch_add(1, Ordering::Relaxed);
        Q8_GPU_TILES.fetch_add(n_tiles_gpu as u64, Ordering::Relaxed);
        if !LOGGED_FIRST_Q8_OK.swap(true, Ordering::Relaxed) {
            super::log_event(&format!(
                "q8-igpu: dp4a active m={m} kb={kb} n_gpu={n_gpu} (arena={} MiB)",
                (out_off + out_bytes).div_ceil(1024 * 1024)
            ));
        }
        (Some(out), false)
    }

    fn run_conv3x3(
        inp: &[f32],
        weight: &[f32],
        bias: Option<&[f32]>,
        c_in: usize,
        c_out: usize,
        h: usize,
        w: usize,
    ) -> Option<Vec<f32>> {
        if CONV_DISABLED_ON_ERROR.load(Ordering::Relaxed) {
            return None;
        }
        let tx = WORKER.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(GpuJob::Conv3x3 {
            inp_ptr: inp.as_ptr() as usize,
            wt_ptr: weight.as_ptr() as usize,
            bias_ptr: bias.map(|b| b.as_ptr() as usize).unwrap_or(0),
            has_bias: bias.is_some(),
            c_in,
            c_out,
            h,
            w,
            reply: reply_tx,
        })
        .ok()?;
        reply_rx.recv().ok().flatten()
    }

    fn submit_q8_split(
        tiles_ptr: usize,
        lhs_ptr: usize,
        m: usize,
        kb: usize,
        n_tiles_total: usize,
    ) -> Option<(usize, usize)> {
        if Q8_DISABLED_ON_ERROR.load(Ordering::Relaxed)
            || !USE_BATCH_API.load(Ordering::Relaxed)
            || ATTN_INFLIGHT.load(Ordering::Acquire) != 0
        {
            return None;
        }
        let lhs_aligned = (m * kb * 40).next_multiple_of(64);
        let avail = ARENA_BYTES.checked_sub(lhs_aligned + 128)?;
        let per_tile = kb * 544 + m * 16 * 4;
        let max_tiles = avail / per_tile.max(1);
        let n_tiles_gpu = (n_tiles_total / 4).min(max_tiles);
        if n_tiles_gpu < 4 || n_tiles_gpu >= n_tiles_total {
            return None;
        }
        if Q8_INFLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        let tx = match WORKER.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            Some(tx) => tx,
            None => {
                Q8_INFLIGHT.store(false, Ordering::Release);
                return None;
            }
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        if tx
            .send(GpuJob::Q8Matmul {
                tiles_ptr,
                lhs_ptr,
                m,
                kb,
                n_tiles_gpu,
                reply: reply_tx,
            })
            .is_err()
        {
            Q8_INFLIGHT.store(false, Ordering::Release);
            return None;
        }
        let handle = Box::into_raw(Box::new(reply_rx)) as usize;
        Some((n_tiles_gpu, handle))
    }

    fn finish_q8_split(
        handle: usize,
        dst_ptr: usize,
        m: usize,
        n_tiles_gpu: usize,
        n_full: usize,
    ) -> bool {
        let reply_rx = unsafe { Box::from_raw(handle as *mut mpsc::Receiver<Option<Vec<f32>>>) };
        let res = reply_rx.recv().ok().flatten();
        Q8_INFLIGHT.store(false, Ordering::Release);
        let Some(gpu_out) = res else {
            return false;
        };
        let n_gpu = n_tiles_gpu * 16;
        if gpu_out.len() != m * n_gpu {
            return false;
        }
        let dst = dst_ptr as *mut f32;
        for row in 0..m {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    gpu_out.as_ptr().add(row * n_gpu),
                    dst.add(row * n_full),
                    n_gpu,
                );
            }
        }
        true
    }

    fn submit_attn_async(
        heads: usize,
        seq_len: usize,
        head_dim: usize,
        scale: f32,
        q: Tensor,
        k: Tensor,
        v: Tensor,
    ) -> Option<AsyncFlashAttnJob> {
        if !attn_dims_supported(heads, seq_len, head_dim) {
            return None;
        }
        let tx = WORKER.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        let (reply_tx, reply_rx) = mpsc::channel();
        ATTN_INFLIGHT.fetch_add(1, Ordering::AcqRel);
        if tx
            .send(GpuJob::Async {
                heads,
                seq_len,
                scale,
                q,
                k,
                v,
                reply: reply_tx,
            })
            .is_err()
        {
            ATTN_INFLIGHT.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(AsyncFlashAttnJob(Box::new(move || {
            let t_wait = std::time::Instant::now();
            let res = reply_rx.recv().ok().flatten();
            ATTN_INFLIGHT.fetch_sub(1, Ordering::AcqRel);
            PROF_WAIT_NS.fetch_add(t_wait.elapsed().as_nanos() as u64, Ordering::Relaxed);
            res
        })))
    }

    fn run_attn(
        heads: usize,
        seq_len: usize,
        head_dim: usize,
        scale: f32,
        q: &[f32],
        k: &[f32],
        v: &[f32],
        out: &mut [f32],
    ) -> bool {
        if !attn_dims_supported(heads, seq_len, head_dim) {
            return false;
        }
        let expected = heads * seq_len * HEAD_DIM;
        if q.len() != expected || k.len() != expected || v.len() != expected || out.len() != expected
        {
            return false;
        }
        let Some(tx) = WORKER.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return false;
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        ATTN_INFLIGHT.fetch_add(1, Ordering::AcqRel);
        if tx
            .send(GpuJob::Sync {
                heads,
                seq_len,
                scale,
                q_ptr: q.as_ptr() as usize,
                k_ptr: k.as_ptr() as usize,
                v_ptr: v.as_ptr() as usize,
                out_ptr: out.as_mut_ptr() as usize,
                len: expected,
                reply: reply_tx,
            })
            .is_err()
        {
            ATTN_INFLIGHT.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        let t_wait = std::time::Instant::now();
        let ok = reply_rx.recv().unwrap_or(false);
        ATTN_INFLIGHT.fetch_sub(1, Ordering::AcqRel);
        PROF_WAIT_NS.fetch_add(t_wait.elapsed().as_nanos() as u64, Ordering::Relaxed);
        ok
    }

    fn pack_f32_to_f16(src: &[f32], dst_bytes: &mut [u8]) {
        debug_assert_eq!(dst_bytes.len(), src.len() * 2);
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("f16c") && src.len().is_multiple_of(8) {
            unsafe { pack_f32_to_f16_f16c(src, dst_bytes) };
            return;
        }
        for (x, out) in src.iter().zip(dst_bytes.chunks_exact_mut(2)) {
            out.copy_from_slice(&f32_to_f16_bits(*x).to_le_bytes());
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx,f16c")]
    unsafe fn pack_f32_to_f16_f16c(src: &[f32], dst_bytes: &mut [u8]) {
        use core::arch::x86_64::{
            _MM_FROUND_TO_NEAREST_INT, __m128i, _mm_storeu_si128, _mm256_cvtps_ph, _mm256_loadu_ps,
        };
        let mut i = 0usize;
        let n = src.len();
        while i < n {
            unsafe {
                let v = _mm256_loadu_ps(src.as_ptr().add(i));
                let h = _mm256_cvtps_ph::<_MM_FROUND_TO_NEAREST_INT>(v);
                _mm_storeu_si128(dst_bytes.as_mut_ptr().add(i * 2).cast::<__m128i>(), h);
            }
            i += 8;
        }
    }

    fn f32_to_f16_bits(v: f32) -> u16 {
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xff) as i32;
        let mant = bits & 0x007f_ffff;
        if exp == 255 {
            return sign | 0x7c00 | if mant != 0 { 0x0200 | ((mant >> 13) as u16) } else { 0 };
        }
        let unbiased = exp - 127 + 15;
        if unbiased >= 31 {
            return sign | 0x7c00;
        }
        if unbiased <= 0 {
            if unbiased < -10 {
                return sign;
            }
            let m = (mant | 0x0080_0000) >> (14 - unbiased);
            return sign | ((m + 1) >> 1) as u16;
        }
        let rounded = mant + 0x0000_1000;
        if rounded & 0x0080_0000 != 0 {
            sign | (((unbiased + 1) as u16) << 10)
        } else {
            sign | ((unbiased as u16) << 10) | ((rounded >> 13) as u16)
        }
    }
}

#[cfg(all(feature = "candle-cpu", not(target_os = "trueos")))]
mod igpu_attn {
    pub(super) struct Guard;
    pub(super) fn install(_enabled: bool) -> Guard {
        Guard
    }
    pub(super) fn take_profile() -> (u64, u64, u64, u64, u64) {
        (0, 0, 0, 0, 0)
    }
    pub(super) fn take_conv_profile() -> (u64, u64, u64, u64, u64) {
        (0, 0, 0, 0, 0)
    }
    pub(super) fn take_q8_profile() -> (u64, u64, u64, u64) {
        (0, 0, 0, 0)
    }
}

#[cfg(not(feature = "candle-cpu"))]
fn run_candle_pipeline<F, P>(
    _model_dir: &Path,
    _cfg: &GenerationConfig,
    _output_path: &Path,
    on_progress: &mut F,
    _on_preview: &mut P,
) -> Result<(), String>
where
    F: FnMut(StageProgress),
    P: FnMut(PreviewFrame),
{
    on_progress(StageProgress {
        stage: 1,
        total_stages: 4,
        percent: 100,
        label: "Model weights verified; rebuild flux with `--features candle-cpu` to execute Candle inference.".to_owned(),
    });
    Err(
        "All model files are present, but this build omits `candle-cpu` (compile with `--features candle-cpu` once Candle/iGPU kernels are enabled for the target).".to_owned(),
    )
}

#[cfg(feature = "candle-cpu")]
pub fn save_rgb_png_no_overwrite(
    width: u32,
    height: u32,
    rgb: &[u8],
    preferred_path: &Path,
) -> Result<PathBuf, String> {
    let out_dir = preferred_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(common_flux_dir);

    let mut encoded = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut encoded, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("png header: {e}"))?;
        writer
            .write_image_data(rgb)
            .map_err(|e| format!("png data: {e}"))?;
    }

    let stem = preferred_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("flux");
    let ext = preferred_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("png");

    #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
    {
        let out_dir_str = out_dir.display().to_string();
        match trueos::async_fs::block_on(trueos::async_fs::exists(out_dir_str.as_bytes())) {
            Ok(true) => {}
            Ok(false) => {
                trueos::async_fs::block_on(trueos::async_fs::create_dir_all(
                    out_dir_str.as_bytes(),
                ))
                .map_err(|rc| format!("create dir {out_dir_str}: rc={rc}"))?;
            }
            Err(rc) => return Err(format!("stat dir {out_dir_str}: rc={rc}")),
        }

        let mut chosen_path = None;
        for suffix in 0u32..1000 {
            let candidate = if suffix == 0 {
                preferred_path.to_path_buf()
            } else {
                out_dir.join(format!("{stem}-{suffix}.{ext}"))
            };
            let cand_str = candidate.display().to_string();
            match trueos::async_fs::block_on(trueos::async_fs::exists(cand_str.as_bytes())) {
                Ok(true) => continue,
                Ok(false) => {
                    chosen_path = Some((candidate, cand_str));
                    break;
                }
                Err(rc) => return Err(format!("stat {cand_str}: rc={rc}")),
            }
        }
        let Some((chosen, chosen_str)) = chosen_path else {
            return Err(format!(
                "save {}: too many existing files with same timestamp",
                preferred_path.display()
            ));
        };
        trueos::async_fs::block_on(trueos::async_fs::write_file(
            chosen_str.as_bytes(),
            &encoded,
        ))
        .map_err(|rc| format!("write {chosen_str}: rc={rc}"))?;
        Ok(chosen)
    }

    #[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
    {
        use std::io::Write;
        fs::create_dir_all(&out_dir)
            .map_err(|e| format!("create dir {}: {e}", out_dir.display()))?;
        let mut chosen_path = preferred_path.to_path_buf();
        let mut file = None;
        for suffix in 0u32..1000 {
            let candidate = if suffix == 0 {
                preferred_path.to_path_buf()
            } else {
                out_dir.join(format!("{stem}-{suffix}.{ext}"))
            };
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(f) => {
                    chosen_path = candidate;
                    file = Some(f);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("open {}: {e}", candidate.display())),
            }
        }
        let Some(mut file) = file else {
            return Err(format!(
                "save {}: too many existing files with same timestamp",
                preferred_path.display()
            ));
        };
        for chunk in encoded.chunks(64 * 1024) {
            file.write_all(chunk)
                .map_err(|e| format!("write {}: {e}", chosen_path.display()))?;
        }
        file.flush()
            .map_err(|e| format!("flush {}: {e}", chosen_path.display()))?;
        Ok(chosen_path)
    }
}

#[cfg(not(feature = "candle-cpu"))]
pub fn save_rgb_png_no_overwrite(
    _width: u32,
    _height: u32,
    _rgb: &[u8],
    _preferred_path: &Path,
) -> Result<PathBuf, String> {
    Err("PNG save requires `candle-cpu` feature".to_owned())
}
