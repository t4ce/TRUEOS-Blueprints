use crate::igpu_wgpu;
use std::fs;
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    Square256,
    Square512,
    Wide768x512,
    Square1024,
    Wide1360x768,
    FullHd1920x1080,
}

impl Resolution {
    pub fn next(self) -> Self {
        match self {
            Self::Square512 => Self::Wide768x512,
            Self::Wide768x512 => Self::Square1024,
            Self::Square1024 => Self::Wide1360x768,
            Self::Wide1360x768 => Self::FullHd1920x1080,
            Self::FullHd1920x1080 => Self::Square256,
            Self::Square256 => Self::Square512,
        }
    }

    /// 16-aligned internal generation dimensions required by FLUX.2 patchified latents.
    pub fn dims(self) -> (usize, usize) {
        match self {
            Self::Square256 => (256, 256),
            Self::Square512 => (512, 512),
            Self::Wide768x512 => (768, 512),
            Self::Square1024 => (1024, 1024),
            Self::Wide1360x768 => (1360, 768),
            Self::FullHd1920x1080 => (1920, 1088),
        }
    }

    /// Final output dimensions (center-cropped when internal height is 16-padded).
    pub fn output_dims(self) -> (usize, usize) {
        match self {
            Self::FullHd1920x1080 => (1920, 1080),
            other => other.dims(),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Square256 => "256x256",
            Self::Square512 => "512x512",
            Self::Wide768x512 => "768x512",
            Self::Square1024 => "1024x1024",
            Self::Wide1360x768 => "1360x768",
            Self::FullHd1920x1080 => "1920x1080",
        }
    }
}

#[derive(Clone, Debug)]
pub struct GenerationConfig {
    pub prompt: String,
    pub resolution: Resolution,
    pub steps: usize,
    pub warm_ram: bool,
    pub igpu_attn: bool,
    pub txt_trim: bool,
    pub cpu_threads: usize,
    pub seed: u64,
}

#[derive(Clone, Debug, Default)]
pub struct RunTimings {
    pub qwen_s: f32,
    pub dit_load_s: f32,
    pub denoise_s: f32,
    pub vae_s: f32,
    pub total_s: f32,
    pub igpu_attn_calls: u64,
    pub igpu_attn_s: f32,
    pub igpu_q8_calls: u64,
    pub igpu_q8_s: f32,
    pub igpu_conv_calls: u64,
    pub igpu_conv_s: f32,
}

impl RunTimings {
    pub fn summary(&self) -> String {
        format!(
            "total={:.2}s (qwen={:.2}s dit_ld={:.2}s denoise={:.2}s vae={:.2}s | gpu attn:{}/{:.2}s q8:{}/{:.2}s conv:{}/{:.2}s)",
            self.total_s,
            self.qwen_s,
            self.dit_load_s,
            self.denoise_s,
            self.vae_s,
            self.igpu_attn_calls,
            self.igpu_attn_s,
            self.igpu_q8_calls,
            self.igpu_q8_s,
            self.igpu_conv_calls,
            self.igpu_conv_s,
        )
    }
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

pub struct GenerationOutcome {
    pub output_path: PathBuf,
    pub status_note: String,
    pub timings: RunTimings,
}

static CPU_FALLBACK_TIER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static GPU_FALLBACK_TIER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static CANCEL_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn reset_fallback_tiers() {
    CPU_FALLBACK_TIER.store(0, std::sync::atomic::Ordering::Relaxed);
    GPU_FALLBACK_TIER.store(0, std::sync::atomic::Ordering::Relaxed);
}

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

pub fn model_root() -> PathBuf {
    if let Ok(root) = std::env::var("TRUEOS_FLUX_MODELS")
        && !root.trim().is_empty()
    {
        return PathBuf::from(root);
    }
    let candidates = [
        PathBuf::from("models"),
        PathBuf::from("../models"),
        PathBuf::from("/run/media/t4ce/Data 1,0 TB/TrueOSSeedFs/flux/models"),
    ];
    for c in &candidates {
        if c.join("klein4b/flux-2-klein-4b-Q8_0.gguf").is_file() {
            return c.clone();
        }
    }
    PathBuf::from("/run/media/t4ce/Data 1,0 TB/TrueOSSeedFs/flux/models")
}

pub fn output_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("TRUEOS_FLUX_OUT_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    PathBuf::from("output")
}

pub fn next_output_path() -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    output_dir().join(format!("flux-{ts}.png"))
}

pub fn inspect_models() -> ModelInventory {
    let root = model_root();
    let required = [
        (
            "klein4b/Qwen3-4B-Q8_0.gguf",
            "Qwen3-4B text encoder (Q8_0)",
            "~4.0 GB",
        ),
        ("klein4b/tokenizer.json", "Qwen3 tokenizer", "~11 MB"),
        (
            "klein4b/flux-2-klein-4b-Q8_0.gguf",
            "FLUX.2 [klein] 4B DiT (Q8_0)",
            "~4.0 GB",
        ),
        (
            "klein4b/flux2-vae.safetensors",
            "FLUX.2 32-ch AutoEncoder (VAE)",
            "~321 MB",
        ),
    ];

    let assets = required
        .into_iter()
        .map(|(rel_path, role, approx_size)| {
            let full = root.join(rel_path);
            let (present, bytes) = match fs::metadata(&full) {
                Ok(m) if m.is_file() && m.len() > 0 => (true, m.len()),
                _ => (false, 0),
            };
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

static LOG_FILE_LOCK: Mutex<()> = Mutex::new(());

pub fn log_event(message: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _guard = LOG_FILE_LOCK.lock();
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("flux-offline.log")
    {
        use std::io::Write;
        let _ = writeln!(file, "[{ts}] {message}");
    }
}

pub fn save_rgb_png_no_overwrite(
    width: u32,
    height: u32,
    rgb: &[u8],
    preferred: &Path,
) -> Result<PathBuf, String> {
    if let Some(parent) = preferred.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let mut target = preferred.to_path_buf();
    if target.exists() {
        let stem = preferred
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("flux");
        let ext = preferred
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("png");
        for i in 1u32..10_000 {
            let cand = preferred.with_file_name(format!("{stem}-{i}.{ext}"));
            if !cand.exists() {
                target = cand;
                break;
            }
        }
    }
    let file = fs::File::create(&target).map_err(|e| format!("create {}: {e}", target.display()))?;
    let mut encoder = png::Encoder::new(io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| format!("png header: {e}"))?;
    writer
        .write_image_data(rgb)
        .map_err(|e| format!("png write: {e}"))?;
    Ok(target)
}

// ---------------------------------------------------------------------------
// Configurable Rayon thread pool for candle quantized repack runner
// ---------------------------------------------------------------------------

mod cpu_pool {
    use std::sync::{Arc, Mutex};

    static POOL: Mutex<Option<(usize, Arc<rayon::ThreadPool>)>> = Mutex::new(None);

    pub struct RunnerGuard;

    impl Drop for RunnerGuard {
        fn drop(&mut self) {
            candle_core::quantized::repack::set_external_range_runner(None);
        }
    }

    pub fn install(num_threads: usize) -> RunnerGuard {
        let threads = num_threads.max(1);
        let mut guard = POOL.lock().unwrap_or_else(|e| e.into_inner());
        let needs_rebuild = match guard.as_ref() {
            Some((n, _)) => *n != threads,
            None => true,
        };
        if needs_rebuild {
            if let Ok(pool) = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .thread_name(|i| format!("flux-cpu-{i}"))
                .build()
            {
                *guard = Some((threads, Arc::new(pool)));
            }
        }
        drop(guard);
        candle_core::quantized::repack::set_external_range_runner(Some(dispatch_range));
        RunnerGuard
    }

    fn dispatch_range(
        total_units: usize,
        ctx_ptr: usize,
        run_range: fn(usize, std::ops::Range<usize>),
    ) {
        if total_units <= 1 {
            if total_units == 1 {
                run_range(ctx_ptr, 0..1);
            }
            return;
        }
        let pool_opt = POOL
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(_, p)| p.clone());
        let Some(pool) = pool_opt else {
            run_range(ctx_ptr, 0..total_units);
            return;
        };
        let n_threads = pool.current_num_threads().min(total_units).max(1);
        if n_threads <= 1 {
            run_range(ctx_ptr, 0..total_units);
            return;
        }
        pool.scope(|s| {
            let base = total_units / n_threads;
            let rem = total_units % n_threads;
            let mut start = 0usize;
            for tid in 0..n_threads {
                let len = base + usize::from(tid < rem);
                let end = start + len;
                if tid + 1 == n_threads {
                    // Run last slice on caller thread to avoid extra wakeup latency
                    run_range(ctx_ptr, start..end);
                } else {
                    s.spawn(move |_| {
                        run_range(ctx_ptr, start..end);
                    });
                }
                start = end;
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Buffered reader & Safetensors loader
// ---------------------------------------------------------------------------

const PART_CACHE_BYTES: usize = 1024 * 1024;

struct BufferedFile {
    file: fs::File,
    total_len: u64,
    pos: u64,
    cache: Vec<u8>,
    cache_start: u64,
    cache_len: usize,
}

impl BufferedFile {
    fn open(path: &Path) -> Result<Self, String> {
        let file = fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let total_len = file
            .metadata()
            .map_err(|e| format!("metadata {}: {e}", path.display()))?
            .len();
        Ok(Self {
            file,
            total_len,
            pos: 0,
            cache: vec![0u8; PART_CACHE_BYTES],
            cache_start: 0,
            cache_len: 0,
        })
    }
}

impl Read for BufferedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.total_len {
            return Ok(0);
        }
        let cache_end = self.cache_start.saturating_add(self.cache_len as u64);
        if self.pos >= self.cache_start && self.pos < cache_end {
            let in_cache = (self.pos - self.cache_start) as usize;
            let avail = (self.cache_len - in_cache).min(buf.len());
            buf[..avail].copy_from_slice(&self.cache[in_cache..in_cache + avail]);
            self.pos += avail as u64;
            return Ok(avail);
        }
        self.file.seek(io::SeekFrom::Start(self.pos))?;
        if buf.len() >= PART_CACHE_BYTES {
            let n = self.file.read(buf)?;
            self.pos += n as u64;
            return Ok(n);
        }
        let filled = self.file.read(&mut self.cache)?;
        self.cache_start = self.pos;
        self.cache_len = filled;
        if filled == 0 {
            return Ok(0);
        }
        let avail = filled.min(buf.len());
        buf[..avail].copy_from_slice(&self.cache[..avail]);
        self.pos += avail as u64;
        Ok(avail)
    }
}

impl Seek for BufferedFile {
    fn seek(&mut self, style: io::SeekFrom) -> io::Result<u64> {
        let next = match style {
            io::SeekFrom::Start(n) => i128::from(n),
            io::SeekFrom::End(n) => i128::from(self.total_len) + i128::from(n),
            io::SeekFrom::Current(n) => i128::from(self.pos) + i128::from(n),
        };
        if next < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.pos = u64::try_from(next).unwrap_or(u64::MAX);
        Ok(self.pos)
    }
}

#[derive(serde::Deserialize)]
struct SafetensorEntry {
    dtype: String,
    shape: Vec<usize>,
    data_offsets: [u64; 2],
}

struct SafetensorsBackend {
    reader: Mutex<BufferedFile>,
    data_base: u64,
    tensors: std::collections::HashMap<String, SafetensorEntry>,
}

impl SafetensorsBackend {
    fn open(target: &Path) -> Result<Self, String> {
        let mut reader = BufferedFile::open(target)?;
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
            reader: Mutex::new(reader),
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

impl candle_nn::var_builder::SimpleBackend for SafetensorsBackend {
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
        let entry = self.tensors.get(name).ok_or_else(|| {
            candle_core::Error::CannotFindTensor {
                path: name.to_owned(),
            }
        })?;
        let src_dtype = Self::parse_dtype(&entry.dtype)?;
        let [start, end] = entry.data_offsets;
        let len = usize::try_from(end.saturating_sub(start))
            .map_err(|_| candle_core::Error::Msg("tensor byte length overflow".to_owned()))?;
        let mut raw = vec![0u8; len];
        {
            let mut reader = self
                .reader
                .lock()
                .map_err(|_| candle_core::Error::Msg("safetensors reader poisoned".to_owned()))?;
            reader.seek(io::SeekFrom::Start(self.data_base + start))?;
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

fn var_builder_from_file<'a>(
    target: &Path,
    dtype: candle_core::DType,
    dev: &candle_core::Device,
) -> Result<candle_nn::VarBuilder<'a>, String> {
    let backend = SafetensorsBackend::open(target)?;
    Ok(candle_nn::VarBuilder::from_backend(
        Box::new(backend),
        dtype,
        dev.clone(),
    ))
}

// ---------------------------------------------------------------------------
// Warm RAM cache (matches TRUEOS Flux Blueprint)
// ---------------------------------------------------------------------------

mod warm_cache {
    use candle_core::Tensor;
    use candle_transformers::models::flux::klein::{AutoEncoderFlux2, Flux2Klein, Qwen3Encoder};
    use std::sync::{Arc, Mutex};
    use tokenizers::Tokenizer;

    #[derive(Default)]
    struct Cache {
        prompt_embeds: Vec<(String, Tensor)>,
        qwen3: Option<Arc<Qwen3Encoder>>,
        tokenizer: Option<Arc<Tokenizer>>,
        dit: Option<Arc<Flux2Klein>>,
        vae: Option<Arc<AutoEncoderFlux2>>,
    }

    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

    fn with_cache<R>(f: impl FnOnce(&mut Cache) -> R) -> R {
        let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let cache = guard.get_or_insert_with(Cache::default);
        f(cache)
    }

    pub fn clear_warm_cache() {
        with_cache(|cache| {
            cache.prompt_embeds.clear();
            cache.qwen3 = None;
            cache.tokenizer = None;
            cache.dit = None;
            cache.vae = None;
        });
    }

    pub fn get_prompt_embed(key: &str) -> Option<Tensor> {
        with_cache(|cache| {
            cache
                .prompt_embeds
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, t)| t.clone())
        })
    }

    pub fn insert_prompt_embed(key: String, embed: Tensor) {
        with_cache(|cache| {
            if let Some((_, slot)) = cache.prompt_embeds.iter_mut().find(|(k, _)| k == &key) {
                *slot = embed;
            } else {
                if cache.prompt_embeds.len() >= 8 {
                    cache.prompt_embeds.remove(0);
                }
                cache.prompt_embeds.push((key, embed));
            }
        });
    }

    pub fn get_qwen3() -> Option<Arc<Qwen3Encoder>> {
        with_cache(|c| c.qwen3.clone())
    }
    pub fn store_qwen3(m: Arc<Qwen3Encoder>) {
        with_cache(|c| c.qwen3 = Some(m));
    }
    pub fn get_tokenizer() -> Option<Arc<Tokenizer>> {
        with_cache(|c| c.tokenizer.clone())
    }
    pub fn store_tokenizer(t: Arc<Tokenizer>) {
        with_cache(|c| c.tokenizer = Some(t));
    }
    pub fn get_dit() -> Option<Arc<Flux2Klein>> {
        with_cache(|c| c.dit.clone())
    }
    pub fn store_dit(m: Arc<Flux2Klein>) {
        with_cache(|c| c.dit = Some(m));
    }
    pub fn get_vae() -> Option<Arc<AutoEncoderFlux2>> {
        with_cache(|c| c.vae.clone())
    }
    pub fn store_vae(m: Arc<AutoEncoderFlux2>) {
        with_cache(|c| c.vae = Some(m));
    }
}

pub fn clear_warm_cache() {
    warm_cache::clear_warm_cache();
}

pub fn shutdown() {
    request_cancel();
    clear_warm_cache();
    igpu_wgpu::shutdown();
}

// ---------------------------------------------------------------------------
// End-to-end FLUX.2 [klein] 4B generation pipeline
// ---------------------------------------------------------------------------

pub fn run_generation<F>(
    cfg: &GenerationConfig,
    mut on_progress: F,
) -> Result<GenerationOutcome, String>
where
    F: FnMut(StageProgress),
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

    let preferred_out = next_output_path();
    let (saved_path, timings) =
        run_candle_pipeline(&inventory.root, cfg, &preferred_out, &mut on_progress)?;
    if !cfg.warm_ram {
        clear_warm_cache();
    }

    let status_note = format!("Saved {} | {}", saved_path.display(), timings.summary());
    Ok(GenerationOutcome {
        output_path: saved_path,
        status_note,
        timings,
    })
}

fn format_progress_rate(
    prefix: &str,
    loaded: usize,
    total: usize,
    bytes: u64,
    total_bytes: u64,
    started: Instant,
) -> String {
    let secs = started.elapsed().as_secs_f64().max(0.01);
    let mb_s = (bytes as f64 / (1024.0 * 1024.0)) / secs;
    let rem_bytes = total_bytes.saturating_sub(bytes) as f64;
    let eta_s = if bytes > 0 {
        (rem_bytes / (bytes as f64 / secs)).round() as u64
    } else {
        0
    };
    format!(
        "{prefix} {loaded}/{total} ({:.1}/{:.1} GiB, {:.1} MB/s, ETA {}s)",
        bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        total_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        mb_s,
        eta_s
    )
}

fn run_candle_pipeline<F>(
    model_dir: &Path,
    cfg: &GenerationConfig,
    preferred_output: &Path,
    on_progress: &mut F,
) -> Result<(PathBuf, RunTimings), String>
where
    F: FnMut(StageProgress),
{
    use candle_core::{DType, Device, IndexOp};
    use candle_transformers::models::flux;
    use tokenizers::Tokenizer;

    let total_started = Instant::now();
    let mut timings = RunTimings::default();

    let (width, height) = cfg.resolution.dims();
    let device = Device::Cpu;
    let dtype = DType::F32;

    candle_core::quantized::repack::set_x86_repack_cache_enabled(true);
    let _cpu_guard = cpu_pool::install(cfg.cpu_threads);
    let avail_par = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    log_event(&format!(
        "run start (ubuntu-offline klein-4b): res={}x{} steps={} warm_ram={} igpu={} txt_trim={} cpu_threads={}/{} seed={} adapter={}",
        width,
        height,
        cfg.steps,
        cfg.warm_ram,
        cfg.igpu_attn,
        cfg.txt_trim,
        cfg.cpu_threads,
        avail_par,
        cfg.seed,
        igpu_wgpu::adapter_label(),
    ));

    // Stage 1: Qwen3-4B prompt encoding
    let qwen_started = Instant::now();
    let embed_key = format!("{}|{}", if cfg.txt_trim { "trim" } else { "pad512" }, cfg.prompt);
    let prompt_embeds = if let Some(emb) = if cfg.warm_ram {
        warm_cache::get_prompt_embed(&embed_key)
    } else {
        None
    } {
        log_event("stage 1/4: warm prompt cache hit (0.0s)");
        on_progress(StageProgress {
            stage: 1,
            total_stages: 4,
            percent: 25,
            label: "WarmRAM prompt cache hit — reusing Qwen3-4B embeddings...".to_owned(),
        });
        emb
    } else {
        let tokenizer = if let Some(tok) = warm_cache::get_tokenizer() {
            tok
        } else {
            on_progress(StageProgress {
                stage: 1,
                total_stages: 4,
                percent: 3,
                label: "Loading Qwen3 tokenizer...".to_owned(),
            });
            let tok_path = model_dir.join("klein4b/tokenizer.json");
            let tok = Tokenizer::from_file(&tok_path)
                .map_err(|e| format!("tokenizer {}: {e}", tok_path.display()))?;
            let tok = Arc::new(tok);
            if cfg.warm_ram {
                warm_cache::store_tokenizer(tok.clone());
            }
            tok
        };

        let qwen3 = if let Some(cached) = if cfg.warm_ram {
            warm_cache::get_qwen3()
        } else {
            None
        } {
            cached
        } else {
            on_progress(StageProgress {
                stage: 1,
                total_stages: 4,
                percent: 4,
                label: "Loading Qwen3-4B (Q8_0)...".to_owned(),
            });
            let load_started = Instant::now();
            let mut last_report = Instant::now();
            let qwen_path = model_dir.join("klein4b/Qwen3-4B-Q8_0.gguf");
            let mut reader = BufferedFile::open(&qwen_path)?;
            let total_bytes = reader.total_len.max(1);
            let max_layer = *flux::klein::QWEN3_OUTPUT_LAYERS.iter().max().unwrap_or(&27);
            let encoder = flux::klein::Qwen3Encoder::from_gguf_reader_with_progress(
                &mut reader,
                max_layer,
                &device,
                |loaded, total, bytes| {
                    if loaded == total || last_report.elapsed().as_secs() >= 1 {
                        last_report = Instant::now();
                        let label = format_progress_rate(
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
                "stage 1/4: Qwen3-4B loaded in {:.2}s",
                load_started.elapsed().as_secs_f32()
            ));
            let encoder = Arc::new(encoder);
            if cfg.warm_ram {
                warm_cache::store_qwen3(encoder.clone());
            }
            encoder
        };

        let formatted = flux::klein::format_klein_prompt(cfg.prompt.as_str());
        let encoding = tokenizer
            .encode(formatted.as_str(), false)
            .map_err(|e| format!("tokenize: {e}"))?;
        let raw_ids = encoding.get_ids();
        let real_len = raw_ids.len().min(flux::klein::QWEN3_MAX_SEQ_LEN).max(1);
        let enc_len = if cfg.txt_trim {
            real_len
        } else {
            flux::klein::QWEN3_MAX_SEQ_LEN
        };
        let mut input_ids = vec![flux::klein::QWEN3_PAD_TOKEN_ID; enc_len];
        let copy_len = real_len.min(raw_ids.len());
        input_ids[..copy_len].copy_from_slice(&raw_ids[..copy_len]);
        let mut attention_mask = vec![0u8; enc_len];
        for m in &mut attention_mask[..real_len] {
            *m = 1;
        }
        log_event(&format!(
            "stage 1/4: Qwen3 tokens real_len={real_len} enc_len={enc_len}"
        ));

        let fwd_started = Instant::now();
        let mut last_fwd_report = Instant::now();
        let out = qwen3
            .encode_hidden_states(
                &input_ids,
                &attention_mask,
                &flux::klein::QWEN3_OUTPUT_LAYERS,
                |done, total| {
                    if done == total || last_fwd_report.elapsed().as_secs() >= 1 {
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
            "stage 1/4: Qwen3 forward done in {:.2}s shape={:?}",
            fwd_started.elapsed().as_secs_f32(),
            out.shape()
        ));
        if cfg.warm_ram {
            warm_cache::insert_prompt_embed(embed_key, out.clone());
        }
        out
    };
    timings.qwen_s = qwen_started.elapsed().as_secs_f32();

    // Stage 2: Load FLUX.2-klein-4B DiT
    let dit_started = Instant::now();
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
        let mut reader = BufferedFile::open(&gguf_path)?;
        let total_bytes = reader.total_len.max(1);
        let vb =
            candle_transformers::quantized_var_builder::VarBuilder::from_gguf_reader_with_progress(
                &mut reader,
                &device,
                |loaded, total, bytes| {
                    if loaded == total || last_report.elapsed().as_secs() >= 1 {
                        last_report = Instant::now();
                        let label = format_progress_rate(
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
        let built =
            flux::klein::Flux2Klein::new(&klein_cfg, vb).map_err(|e| format!("klein model: {e}"))?;
        log_event(&format!(
            "stage 2/4: FLUX.2-klein-4B loaded in {:.2}s",
            load_started.elapsed().as_secs_f32()
        ));
        let built = Arc::new(built);
        if cfg.warm_ram {
            warm_cache::store_dit(built.clone());
        }
        built
    };
    timings.dit_load_s = dit_started.elapsed().as_secs_f32();

    // Stage 3: Denoising with optional UHD 770 iGPU offload
    let igpu_guard = igpu_wgpu::install(cfg.igpu_attn);
    let denoise_started = Instant::now();
    let latents = {
        let _ = device.set_seed(cfg.seed);
        let (latents, img_ids) =
            flux::klein::prepare_latents(height, width, &device).map_err(|e| format!("latents: {e}"))?;
        let txt_ids = flux::klein::prepare_txt_ids(prompt_embeds.dim(1).unwrap_or(512), &device)
            .map_err(|e| format!("txt_ids: {e}"))?;
        let image_seq_len = latents.dim(1).map_err(|e| format!("seq_len: {e}"))?;
        let sigmas = flux::klein::get_schedule(cfg.steps, image_seq_len);
        log_event(&format!(
            "stage 3/4: image_seq_len={image_seq_len} sigmas={sigmas:?}"
        ));
        run_klein_denoise_with_progress(
            &dit,
            &latents,
            &img_ids,
            &prompt_embeds,
            &txt_ids,
            &sigmas,
            &mut timings,
            on_progress,
        )
        .map_err(|e| format!("klein denoise: {e}"))?
    };
    timings.denoise_s = denoise_started.elapsed().as_secs_f32();
    if !cfg.warm_ram {
        drop(dit);
    }

    // Stage 4: 32-ch FLUX.2 VAE Decode & Save PNG
    on_progress(StageProgress {
        stage: 4,
        total_stages: 4,
        percent: 90,
        label: "Decoding 32-ch FLUX.2 VAE & writing PNG...".to_owned(),
    });
    let vae_started = Instant::now();
    let img = {
        let vae = if let Some(cached) = if cfg.warm_ram {
            warm_cache::get_vae()
        } else {
            None
        } {
            cached
        } else {
            let vb = var_builder_from_file(
                &model_dir.join("klein4b/flux2-vae.safetensors"),
                dtype,
                &device,
            )
            .map_err(|e| format!("VAE weights: {e}"))?;
            let built =
                flux::klein::AutoEncoderFlux2::new(vb).map_err(|e| format!("VAE load: {e}"))?;
            let built = Arc::new(built);
            if cfg.warm_ram {
                warm_cache::store_vae(built.clone());
            }
            built
        };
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

    let (out_w, out_h) = cfg.resolution.output_dims();
    let (final_w, final_h, final_rgb) = if out_w == w && out_h < h {
        let crop_top = (h - out_h) / 2;
        let row_bytes = w * 3;
        let start = crop_top * row_bytes;
        let end = start + out_h * row_bytes;
        (out_w, out_h, &rgb[start..end])
    } else {
        (w, h, rgb.as_slice())
    };

    let saved = save_rgb_png_no_overwrite(final_w as u32, final_h as u32, final_rgb, preferred_output)?;
    timings.vae_s = vae_started.elapsed().as_secs_f32();
    let (cv_calls, cv_disp, cv_pack_ns, cv_gpu_ns, cv_copy_ns) = igpu_wgpu::take_conv_profile();
    timings.igpu_conv_calls = cv_calls;
    timings.igpu_conv_s = (cv_pack_ns + cv_gpu_ns + cv_copy_ns) as f32 * 1e-9;
    if cv_calls > 0 {
        log_event(&format!(
            "stage 4/4: vae-igpu conv3x3 calls={cv_calls} dispatches={cv_disp} pack={:.2}s gpu={:.2}s",
            cv_pack_ns as f32 * 1e-9,
            cv_gpu_ns as f32 * 1e-9,
        ));
    }
    drop(igpu_guard);

    timings.total_s = total_started.elapsed().as_secs_f32();
    log_event(&format!(
        "run done: saved={} {}",
        saved.display(),
        timings.summary()
    ));

    on_progress(StageProgress {
        stage: 4,
        total_stages: 4,
        percent: 100,
        label: format!("Done ({w}x{h}) -> {}", saved.display()),
    });
    Ok((saved, timings))
}

#[allow(clippy::too_many_arguments)]
fn run_klein_denoise_with_progress<F>(
    model: &candle_transformers::models::flux::klein::Flux2Klein,
    latents: &candle_core::Tensor,
    img_ids: &candle_core::Tensor,
    txt: &candle_core::Tensor,
    txt_ids: &candle_core::Tensor,
    sigmas: &[f64],
    timings: &mut RunTimings,
    on_progress: &mut F,
) -> candle_core::Result<candle_core::Tensor>
where
    F: FnMut(StageProgress),
{
    let total_steps = sigmas.len().saturating_sub(1).max(1);
    let b_sz = latents.dim(0)?;
    let dev = latents.device();
    let mut img = latents.clone();
    let denoise_started = Instant::now();
    let ctx = model.prepare_context(img_ids, txt, txt_ids)?;
    let _ = candle_core::quantized::repack::take_q8_profile();
    let _ = igpu_wgpu::take_profile();
    let _ = igpu_wgpu::take_q8_profile();
    log_event(&format!(
        "stage 3/4: context built (txt_len={}) in {:.2}s",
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
        let step_started = Instant::now();
        let mut completed_blocks = 0usize;
        let t_vec = candle_core::Tensor::full(sigma as f32, b_sz, dev)?;
        let pred = model.forward_prepared(&img, &ctx, &t_vec, |phase, done, total| {
            if phase == "double" || phase == "single" {
                completed_blocks += 1;
            }
            let step_total_blocks = 25usize;
            let global_done = step_idx * step_total_blocks + completed_blocks;
            let global_total = total_steps * step_total_blocks;
            let avg_blk = denoise_started.elapsed().as_secs_f64() / global_done.max(1) as f64;
            let rem_s =
                ((global_total.saturating_sub(global_done)) as f64 * avg_blk).round() as u64;
            let pct = 50 + ((global_done * 40) / global_total.max(1)) as u16;
            on_progress(StageProgress {
                stage: 3,
                total_stages: 4,
                percent: pct.min(89),
                label: format!(
                    "Denoising step {step_num}/{total_steps}: {phase} {done}/{total}, ~{avg_blk:.2}s/blk, ETA {rem_s}s"
                ),
            });
        })?;
        img = (img + pred * (sigma_next - sigma))?;

        let step_s = step_started.elapsed().as_secs_f32();
        let (q_ns, mm_ns, q8_calls, _q8_units) = candle_core::quantized::repack::take_q8_profile();
        let (ig_pack_ns, ig_gpu_ns, ig_copy_ns, ig_wait_ns, ig_calls) = igpu_wgpu::take_profile();
        let (q8g_calls, q8g_tiles, q8g_gpu_ns, q8g_pack_ns) = igpu_wgpu::take_q8_profile();

        timings.igpu_attn_calls += ig_calls;
        timings.igpu_attn_s += (ig_pack_ns + ig_gpu_ns + ig_copy_ns) as f32 * 1e-9;
        timings.igpu_q8_calls += q8g_calls;
        timings.igpu_q8_s += (q8g_pack_ns + q8g_gpu_ns) as f32 * 1e-9;

        let q_s = q_ns as f32 * 1e-9;
        let mm_s = mm_ns as f32 * 1e-9;
        let ig_p_s = ig_pack_ns as f32 * 1e-9;
        let ig_g_s = ig_gpu_ns as f32 * 1e-9;
        let ig_w_s = ig_wait_ns as f32 * 1e-9;
        let ig_s = ig_p_s + ig_g_s;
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
            "stage 3/4: denoise step {step_num}/{total_steps} done in {step_s:.2}s (q8_mm={mm_s:.2}s quant={q_s:.2}s calls={q8_calls} | igpu={ig_s:.2}s wait={ig_w_s:.2}s pack={ig_p_s:.2}s gpu={ig_g_s:.2}s calls={ig_calls}{q8g_suffix} | other={other_s:.2}s)"
        ));
    }
    Ok(img)
}
