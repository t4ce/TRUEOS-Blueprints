use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    Square256,
    Square512,
    Wide768x512,
    Square1024,
    Wide1360x768,
}

impl Resolution {
    #[allow(dead_code)]
    pub const ALL: [Self; 5] = [
        Self::Square256,
        Self::Square512,
        Self::Wide768x512,
        Self::Square1024,
        Self::Wide1360x768,
    ];

    pub fn next(self) -> Self {
        match self {
            Self::Square512 => Self::Wide768x512,
            Self::Wide768x512 => Self::Square1024,
            Self::Square1024 => Self::Wide1360x768,
            Self::Wide1360x768 => Self::Square256,
            Self::Square256 => Self::Square512,
        }
    }

    pub fn dims(self) -> (usize, usize) {
        match self {
            Self::Square256 => (256, 256),
            Self::Square512 => (512, 512),
            Self::Wide768x512 => (768, 512),
            Self::Square1024 => (1024, 1024),
            Self::Wide1360x768 => (1360, 768),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Square256 => "256x256",
            Self::Square512 => "512x512",
            Self::Wide768x512 => "768x512",
            Self::Square1024 => "1024x1024",
            Self::Wide1360x768 => "1360x768",
        }
    }
}

/// Toggle default for Low-RAM mode (`true` keeps T5 in F16 and streams
/// `.partNN` tensors without double-buffering so 24 GiB hosts stay under the
/// 16–20 GiB VM arena; flip to `false` or press `m` in the TUI on 48 GiB hosts).
pub const DEFAULT_LOW_RAM_PROFILE: bool = true;

#[derive(Clone, Debug)]
pub struct GenerationConfig {
    pub prompt: String,
    pub resolution: Resolution,
    pub steps: usize,
    pub quantized: bool,
    pub low_ram: bool,
    pub seed: u64,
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
        self.assets.iter().all(|a| a.present)
    }

    pub fn missing_count(&self) -> usize {
        self.assets.iter().filter(|a| !a.present).count()
    }
}

pub fn model_root() -> PathBuf {
    if let Ok(root) = std::env::var("TRUEOS_FLUX_MODELS")
        && !root.trim().is_empty()
    {
        return PathBuf::from(root);
    }
    if cfg!(target_os = "trueos") {
        // Confined Blueprint appdir on TrueOSFS (`apps/flux/models`).
        return PathBuf::from("models");
    }
    if let Ok(app_root) = std::env::var("TRUEOS_APP_FS_ROOT")
        && !app_root.trim().is_empty()
    {
        return PathBuf::from(app_root).join("models");
    }
    PathBuf::from("models")
}

pub fn common_flux_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("TRUEOS_FLUX_OUT_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    if cfg!(target_os = "trueos") {
        // Shared `/common/flux` (`apps/common/flux` on TrueOSFS) so `img` can read outputs.
        return PathBuf::from("/common/flux");
    }
    PathBuf::from("common/flux")
}

pub fn next_output_path() -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    common_flux_dir().join(format!("flux-{ts}.png"))
}

pub fn inspect_models(quantized: bool) -> ModelInventory {
    let root = model_root();
    let denoiser = if quantized {
        ("flux1-schnell.gguf", "FLUX.1-schnell quantized denoiser", "~11.8 GB")
    } else {
        ("flux1-schnell.safetensors", "FLUX.1-schnell BF16 denoiser", "~23.8 GB")
    };
    let required = [
        ("t5/model.safetensors", "T5-v1.1-XXL FP16 encoder weights", "~9.1 GB"),
        ("t5/config.json", "T5-v1.1-XXL config", "~1 KB"),
        ("t5/t5-v1_1-xxl.tokenizer.json", "T5-v1.1-XXL tokenizer", "~2.4 MB"),
        ("clip/model.safetensors", "CLIP ViT-L/14 encoder weights", "~1.6 GB"),
        ("clip/tokenizer.json", "CLIP ViT-L/14 tokenizer", "~2.2 MB"),
        denoiser,
        ("ae.safetensors", "FLUX AutoEncoder (VAE)", "~320 MB"),
    ];

    let assets = required
        .into_iter()
        .map(|(rel_path, role, approx_size)| {
            let full = root.join(rel_path);
            let (present, bytes) = inspect_asset_or_parts(&full);
            AssetStatus {
                rel_path,
                role,
                approx_size,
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

pub fn log_event(message: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    #[cfg(target_os = "trueos")]
    {
        let _ = trueos::logl::log_record(
            trueos::logl::level::IMPORTANT,
            "blueprint/flux",
            message,
        );
    }
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("flux-run.log")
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
    pub viewer_session: Option<trueos::command_session::Session>,
    pub viewer_note: String,
}

pub fn run_generation<F>(
    cfg: &GenerationConfig,
    mut on_progress: F,
) -> Result<GenerationOutcome, String>
where
    F: FnMut(StageProgress),
{
    let inventory = inspect_models(cfg.quantized);
    if !inventory.ready() {
        let missing: Vec<&str> = inventory
            .assets
            .iter()
            .filter(|a| !a.present)
            .map(|a| a.rel_path)
            .collect();
        return Err(format!(
            "Missing {} model asset(s) under {}: {}",
            missing.len(),
            inventory.root.display(),
            missing.join(", ")
        ));
    }

    let out_dir = common_flux_dir();
    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("failed to create output dir {}: {e}", out_dir.display()))?;
    let output_path = next_output_path();

    run_candle_pipeline(&inventory.root, cfg, &output_path, &mut on_progress)?;

    let (viewer_session, viewer_note) = open_with_img(&output_path);
    Ok(GenerationOutcome {
        output_path,
        viewer_session,
        viewer_note,
    })
}

#[cfg(feature = "candle-cpu")]
fn run_candle_pipeline<F>(
    model_dir: &Path,
    cfg: &GenerationConfig,
    output_path: &Path,
    on_progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(StageProgress),
{
    use candle_core::{DType, Device, IndexOp, Module, Tensor};
    use candle_transformers::models::{clip, flux, t5};
    use std::time::Instant;
    use tokenizers::Tokenizer;

    let (width, height) = cfg.resolution.dims();
    let device = Device::Cpu;
    let dtype = DType::F32;
    let candle_threads = candle_core::utils::get_num_threads();
    let avail_par = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    log_event(&format!(
        "run start: res={}x{} steps={} quantized={} low_ram={} io_backend={} candle_threads={} avail_par={}",
        width, height, cfg.steps, cfg.quantized, cfg.low_ram, IO_BACKEND_NAME, candle_threads, avail_par
    ));

    let t5_dtype = if cfg.low_ram { DType::F16 } else { dtype };
    on_progress(StageProgress {
        stage: 1,
        total_stages: 4,
        percent: 5,
        label: if cfg.low_ram {
            "Loading & encoding with T5-v1.1-XXL (LowRAM F16 streaming)...".to_owned()
        } else {
            "Loading & encoding with T5-v1.1-XXL (F32)...".to_owned()
        },
    });
    let t5_started = Instant::now();
    let t5_emb = {
        let vb = var_builder_from_parts(&model_dir.join("t5/model.safetensors"), t5_dtype, &device)
            .map_err(|e| format!("T5 weights: {e}"))?;
        let config_str = fs::read_to_string(model_dir.join("t5/config.json"))
            .map_err(|e| format!("T5 config: {e}"))?;
        let config: t5::Config =
            serde_json::from_str(&config_str).map_err(|e| format!("T5 config parse: {e}"))?;
        let mut model = t5::T5EncoderModel::load(vb, &config).map_err(|e| format!("T5 load: {e}"))?;
        let t5_load_s = t5_started.elapsed().as_secs_f32();
        log_event(&format!("stage 1/4: T5 loaded in {t5_load_s:.1}s, encoding 256 tokens..."));
        let tokenizer = Tokenizer::from_file(model_dir.join("t5/t5-v1_1-xxl.tokenizer.json"))
            .map_err(|e| format!("T5 tokenizer: {e}"))?;
        let mut tokens = tokenizer
            .encode(cfg.prompt.as_str(), true)
            .map_err(|e| format!("T5 encode: {e}"))?
            .get_ids()
            .to_vec();
        tokens.resize(256, 0);
        let input_token_ids = Tensor::new(&tokens[..], &device)
            .and_then(|t| t.unsqueeze(0))
            .map_err(|e| format!("T5 tensor: {e}"))?;
        let fwd_started = Instant::now();
        let out = model
            .forward(&input_token_ids)
            .and_then(|t| t.to_dtype(dtype))
            .map_err(|e| format!("T5 forward: {e}"))?;
        log_event(&format!(
            "stage 1/4: T5 forward done in {:.1}s",
            fwd_started.elapsed().as_secs_f32()
        ));
        out
    };

    on_progress(StageProgress {
        stage: 2,
        total_stages: 4,
        percent: 25,
        label: "Loading & encoding with CLIP ViT-L/14...".to_owned(),
    });
    let clip_started = Instant::now();
    let clip_emb = {
        let vb = var_builder_from_parts(&model_dir.join("clip/model.safetensors"), dtype, &device)
            .map_err(|e| format!("CLIP weights: {e}"))?;
        let config = clip::text_model::ClipTextConfig {
            vocab_size: 49408,
            projection_dim: 768,
            activation: clip::text_model::Activation::QuickGelu,
            intermediate_size: 3072,
            embed_dim: 768,
            max_position_embeddings: 77,
            pad_with: None,
            num_hidden_layers: 12,
            num_attention_heads: 12,
        };
        let model = clip::text_model::ClipTextTransformer::new(vb.pp("text_model"), &config)
            .map_err(|e| format!("CLIP load: {e}"))?;
        let tokenizer = Tokenizer::from_file(model_dir.join("clip/tokenizer.json"))
            .map_err(|e| format!("CLIP tokenizer: {e}"))?;
        let tokens = tokenizer
            .encode(cfg.prompt.as_str(), true)
            .map_err(|e| format!("CLIP encode: {e}"))?
            .get_ids()
            .to_vec();
        let input_token_ids = Tensor::new(&tokens[..], &device)
            .and_then(|t| t.unsqueeze(0))
            .map_err(|e| format!("CLIP tensor: {e}"))?;
        let out = model.forward(&input_token_ids).map_err(|e| format!("CLIP forward: {e}"))?;
        log_event(&format!(
            "stage 2/4: CLIP done in {:.1}s",
            clip_started.elapsed().as_secs_f32()
        ));
        out
    };

    on_progress(StageProgress {
        stage: 3,
        total_stages: 4,
        percent: 32,
        label: "Loading FLUX.1-schnell weights...".to_owned(),
    });
    let latent = {
        let _ = cfg.seed;
        let flux_cfg = flux::model::Config::schnell();
        let img = flux::sampling::get_noise(1, height, width, &device)
            .and_then(|t| t.to_dtype(dtype))
            .map_err(|e| format!("noise: {e}"))?;
        let state = flux::sampling::State::new(&t5_emb, &clip_emb, &img)
            .map_err(|e| format!("flux state: {e}"))?;
        let timesteps = flux::sampling::get_schedule(cfg.steps, None);
        let denoised = if cfg.quantized {
            let load_started = Instant::now();
            let mut last_report = Instant::now();
            let gguf_path = model_dir.join("flux1-schnell.gguf");
            let mut reader = PartReader::open(&gguf_path)?;
            let total_bytes = reader.total_len.max(1);
            log_event("stage 3/4: loading flux1-schnell.gguf (offset-sorted)...");
            let model = {
                let vb = candle_transformers::quantized_var_builder::VarBuilder::from_gguf_reader_with_progress(
                    &mut reader,
                    &device,
                    |loaded, total, bytes| {
                        if loaded == total || loaded % 128 == 0 {
                            log_event(&format!(
                                "stage 3/4: gguf tensor {loaded}/{total} ({:.2}/{:.2} GiB)",
                                bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                                total_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
                            ));
                        }
                        if loaded == total || last_report.elapsed().as_secs() >= 2 {
                            last_report = Instant::now();
                            let secs = load_started.elapsed().as_secs_f64().max(0.01);
                            let mb_s = (bytes as f64 / (1024.0 * 1024.0)) / secs;
                            let rem_bytes = total_bytes.saturating_sub(bytes) as f64;
                            let eta_s = if bytes > 0 {
                                (rem_bytes / (bytes as f64 / secs)).round() as u64
                            } else {
                                0
                            };
                            let pct = 32 + ((bytes * 23) / total_bytes) as u16;
                            on_progress(StageProgress {
                                stage: 3,
                                total_stages: 4,
                                percent: pct.min(55),
                                label: format!(
                                    "Loading GGUF {loaded}/{total} ({:.1}/{:.1} GiB, {:.1} MB/s, ETA {}s)",
                                    bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                                    total_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                                    mb_s,
                                    eta_s
                                ),
                            });
                        }
                    },
                )
                .map_err(|e| format!("flux gguf: {e}"))?;
                log_event(&format!(
                    "stage 3/4: GGUF loaded in {:.1}s, constructing Flux model...",
                    load_started.elapsed().as_secs_f32()
                ));
                flux::quantized_model::Flux::new(&flux_cfg, vb)
                    .map_err(|e| format!("flux model: {e}"))?
            };
            log_event(&format!(
                "stage 3/4: Flux model constructed in {:.1}s total, starting {} denoise steps",
                load_started.elapsed().as_secs_f32(),
                cfg.steps
            ));
            run_quantized_denoise_with_progress(
                &model,
                &state.img,
                &state.img_ids,
                &state.txt,
                &state.txt_ids,
                &state.vec,
                &timesteps,
                4.0,
                on_progress,
            )
            .map_err(|e| format!("flux denoise: {e}"))?
        } else {
            let vb = var_builder_from_parts(
                &model_dir.join("flux1-schnell.safetensors"),
                dtype,
                &device,
            )
            .map_err(|e| format!("flux safetensors: {e}"))?;
            let model = flux::model::Flux::new(&flux_cfg, vb)
                .map_err(|e| format!("flux model: {e}"))?;
            run_denoise_with_progress(
                &model,
                &state.img,
                &state.img_ids,
                &state.txt,
                &state.txt_ids,
                &state.vec,
                &timesteps,
                4.0,
                on_progress,
            )
            .map_err(|e| format!("flux denoise: {e}"))?
        };
        flux::sampling::unpack(&denoised, height, width).map_err(|e| format!("unpack: {e}"))?
    };

    on_progress(StageProgress {
        stage: 4,
        total_stages: 4,
        percent: 90,
        label: "Decoding AutoEncoder & writing PNG...".to_owned(),
    });
    let ae_started = Instant::now();
    let img = {
        let vb = var_builder_from_parts(&model_dir.join("ae.safetensors"), dtype, &device)
            .map_err(|e| format!("AE weights: {e}"))?;
        let model = flux::autoencoder::AutoEncoder::new(&flux::autoencoder::Config::schnell(), vb)
            .map_err(|e| format!("AE load: {e}"))?;
        model.decode(&latent).map_err(|e| format!("AE decode: {e}"))?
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
        .and_then(|t| t.flatten_all())
        .and_then(|t| t.to_vec1::<u8>())
        .map_err(|e| format!("rgb readback: {e}"))?;
    write_png(output_path, w as u32, h as u32, &rgb)?;
    log_event(&format!(
        "stage 4/4: AE + PNG saved {} in {:.1}s",
        output_path.display(),
        ae_started.elapsed().as_secs_f32()
    ));

    on_progress(StageProgress {
        stage: 4,
        total_stages: 4,
        percent: 100,
        label: format!("Saved {}", output_path.display()),
    });
    Ok(())
}

#[cfg(feature = "candle-cpu")]
#[allow(clippy::too_many_arguments)]
fn run_quantized_denoise_with_progress<F>(
    model: &candle_transformers::models::flux::quantized_model::Flux,
    img: &candle_core::Tensor,
    img_ids: &candle_core::Tensor,
    txt: &candle_core::Tensor,
    txt_ids: &candle_core::Tensor,
    vec_: &candle_core::Tensor,
    timesteps: &[f64],
    guidance: f64,
    on_progress: &mut F,
) -> candle_core::Result<candle_core::Tensor>
where
    F: FnMut(StageProgress),
{
    let total_steps = timesteps.len().saturating_sub(1).max(1);
    let b_sz = img.dim(0)?;
    let dev = img.device();
    let guidance = candle_core::Tensor::full(guidance as f32, b_sz, dev)?;
    let mut img = img.clone();
    let denoise_started = std::time::Instant::now();
    for (step_idx, window) in timesteps.windows(2).enumerate() {
        let [t_curr, t_prev] = *window else {
            continue;
        };
        let step_num = step_idx + 1;
        on_progress(StageProgress {
            stage: 3,
            total_stages: 4,
            percent: 55 + ((step_idx * 35) / total_steps) as u16,
            label: format!("Denoising step {step_num}/{total_steps}: embed..."),
        });
        log_event(&format!("stage 3/4: denoise step {step_num}/{total_steps} start"));
        let step_started = std::time::Instant::now();
        let mut block_started = step_started;
        let mut completed_blocks = 0usize;
        let t_vec = candle_core::Tensor::full(t_curr as f32, b_sz, dev)?;
        let pred = model.forward_with_progress(
            &img,
            img_ids,
            txt,
            txt_ids,
            &t_vec,
            vec_,
            Some(&guidance),
            |phase, done, total| {
                let block_s = block_started.elapsed().as_secs_f32();
                block_started = std::time::Instant::now();
                if phase == "double" || phase == "single" {
                    completed_blocks += 1;
                }
                log_event(&format!(
                    "stage 3/4: step {step_num}/{total_steps} {phase} {done}/{total} ({block_s:.1}s)"
                ));
                let step_total_blocks = 57usize;
                let global_done = step_idx * step_total_blocks + completed_blocks;
                let global_total = total_steps * step_total_blocks;
                let avg_blk = denoise_started.elapsed().as_secs_f64() / global_done.max(1) as f64;
                let rem_s = ((global_total.saturating_sub(global_done)) as f64 * avg_blk).round() as u64;
                let pct = 55 + ((global_done * 35) / global_total.max(1)) as u16;
                let eta_suffix = if global_done > 0 {
                    format!(", ~{avg_blk:.1}s/blk, ETA {rem_s}s")
                } else {
                    String::new()
                };
                on_progress(StageProgress {
                    stage: 3,
                    total_stages: 4,
                    percent: pct.min(89),
                    label: format!("Denoising step {step_num}/{total_steps}: {phase} {done}/{total}{eta_suffix}"),
                });
            },
        )?;
        img = (img + pred * (t_prev - t_curr))?;
        log_event(&format!(
            "stage 3/4: denoise step {step_num}/{total_steps} done in {:.1}s",
            step_started.elapsed().as_secs_f32()
        ));
    }
    Ok(img)
}

#[cfg(feature = "candle-cpu")]
#[allow(clippy::too_many_arguments)]
fn run_denoise_with_progress<M, F>(
    model: &M,
    img: &candle_core::Tensor,
    img_ids: &candle_core::Tensor,
    txt: &candle_core::Tensor,
    txt_ids: &candle_core::Tensor,
    vec_: &candle_core::Tensor,
    timesteps: &[f64],
    guidance: f64,
    on_progress: &mut F,
) -> candle_core::Result<candle_core::Tensor>
where
    M: candle_transformers::models::flux::WithForward,
    F: FnMut(StageProgress),
{
    let total_steps = timesteps.len().saturating_sub(1).max(1);
    let b_sz = img.dim(0)?;
    let dev = img.device();
    let guidance = candle_core::Tensor::full(guidance as f32, b_sz, dev)?;
    let mut img = img.clone();
    let denoise_started = std::time::Instant::now();
    for (step_idx, window) in timesteps.windows(2).enumerate() {
        let [t_curr, t_prev] = *window else {
            continue;
        };
        let step_num = step_idx + 1;
        let eta_msg = if step_idx > 0 {
            let avg = denoise_started.elapsed().as_secs_f64() / step_idx as f64;
            let rem = (total_steps - step_idx) as f64 * avg;
            format!(", ~{:.0}s/step, ETA {:.0}s", avg, rem)
        } else {
            String::new()
        };
        on_progress(StageProgress {
            stage: 3,
            total_stages: 4,
            percent: 55 + ((step_idx * 35) / total_steps) as u16,
            label: format!("Denoising step {step_num}/{total_steps}{eta_msg}..."),
        });
        log_event(&format!("stage 3/4: denoise step {step_num}/{total_steps} start"));
        let step_started = std::time::Instant::now();
        let t_vec = candle_core::Tensor::full(t_curr as f32, b_sz, dev)?;
        let pred = model.forward(&img, img_ids, txt, txt_ids, &t_vec, vec_, Some(&guidance))?;
        img = (img + pred * (t_prev - t_curr))?;
        log_event(&format!(
            "stage 3/4: denoise step {step_num}/{total_steps} done in {:.1}s",
            step_started.elapsed().as_secs_f32()
        ));
    }
    Ok(img)
}

#[cfg(not(feature = "candle-cpu"))]
fn run_candle_pipeline<F>(
    _model_dir: &Path,
    _cfg: &GenerationConfig,
    _output_path: &Path,
    on_progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(StageProgress),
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
fn write_png(path: &Path, width: u32, height: u32, rgb: &[u8]) -> Result<(), String> {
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
    fs::write(path, &encoded).map_err(|e| format!("write {}: {e}", path.display()))
}

fn open_with_img(path: &Path) -> (Option<trueos::command_session::Session>, String) {
    use trueos::command_session::{KernelBackend, Launch, Session};

    let cmd = format!("img {}", path.display());
    match Session::open(
        &KernelBackend,
        Launch {
            script: cmd.clone(),
            terminal: None,
            stdin_open: false,
        },
    ) {
        Ok(session) => (Some(session), format!("Opened in img: {}", path.display())),
        Err(err) => (None, format!("img launch skipped ({err}); output at {}", path.display())),
    }
}
