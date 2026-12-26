//! Standalone userspace LFM2.5-350M Q8_0 inference worker for Lumen.
//!
//! Mirrors the Blueprint worker-thread pattern used by `apps/flux` (`std::thread`
//! + `std::sync::mpsc` command/event channels and a persistent multi-AP row pool
//! with cooperative yielding) without sharing any image-generation math or
//! relying on a kernel inference service.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use trueos_lfm25_cpu::{
    self as cpu, Q8_VNNI_ROWS_PER_TILE, Q8VnniActivation, Q8VnniProjector, Q8VnniRowPlan,
    Q8VnniRowRange,
};
use trueos_lfm25_model::lfm25::{self, LayerKind, NativeTensorDescriptor, TensorFormat, TensorRole};
use trueos_lfm25_model::lfm25_decode::{
    KV_CACHE_COUNT, LayerStateSlot, SHORTCONV_STATE_COUNT, state_slot_for_layer,
};

use crate::gguf::LoadedLfm25;

pub const MODEL_DIR: &str = "apps/lumen";
pub const GGUF_FILENAME: &str = "LFM2.5-350M-Q8_0.gguf";
#[allow(dead_code)]
pub const CPU_F32_FILENAME: &str = "LFM2.5-350M-Q8_0.cpu-f32.bin";
#[allow(dead_code)]
pub const PINNED_GGUF_BYTES: u64 = lfm25::PINNED_GGUF_BYTES as u64;

const HIDDEN: usize = lfm25::MODEL_HIDDEN_SIZE as usize;
const HEADS: usize = lfm25::MODEL_ATTENTION_HEADS as usize;
const KV_HEADS: usize = lfm25::MODEL_KV_HEADS as usize;
const HEAD_DIM: usize = lfm25::MODEL_HEAD_DIMENSION as usize;
const KV_ELEMENTS: usize = KV_HEADS * HEAD_DIM;
const MAX_CONTEXT: u32 = lfm25::MODEL_INITIAL_CONTEXT;
const ATTENTION_REDUCTION_TILE: usize = 256;
const MAX_REPLY_TOKENS: usize = 48;

const YIELD_SLICE: Duration = Duration::from_millis(12);
const MAX_EXTRA_AP_WORKERS: usize = 7;
const CPU_VNNI_VALUES_PER_SHARD: usize = 1_024 * 1_024;
const SCALAR_LM_HEAD_CHUNK_ROWS: usize = 2_048;

const SESSION_IMAGE_MAGIC: [u8; 8] = *b"LUMQ8S1\0";
const SESSION_IMAGE_VERSION: u32 = 1;
const SESSION_IMAGE_HEADER_BYTES: usize = 72;

static RESIDENT_MODEL: Mutex<Option<Arc<LoadedLfm25>>> = Mutex::new(None);

#[derive(Debug, Clone)]
pub struct ModelAsset {
    #[allow(dead_code)]
    pub name: &'static str,
    #[allow(dead_code)]
    pub path: PathBuf,
    pub exists: bool,
    #[allow(dead_code)]
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct ModelInventory {
    pub root: PathBuf,
    pub assets: Vec<ModelAsset>,
}

impl ModelInventory {
    pub fn ready(&self) -> bool {
        self.assets.iter().all(|asset| asset.exists)
    }

    pub fn missing_count(&self) -> usize {
        self.assets.iter().filter(|asset| !asset.exists).count()
    }
}

pub fn model_root() -> PathBuf {
    if let Ok(root) = std::env::var("TRUEOS_LUMEN_MODELS")
        && !root.trim().is_empty()
    {
        return PathBuf::from(root);
    }
    if cfg!(any(target_os = "trueos", target_os = "zkvm")) {
        // Confined Blueprint appdir on TRUEOSFS is `apps/lumen/`.
        if Path::new(GGUF_FILENAME).is_file() {
            return PathBuf::from(".");
        }
        return PathBuf::from(MODEL_DIR);
    }
    if let Ok(app_root) = std::env::var("TRUEOS_APP_FS_ROOT")
        && !app_root.trim().is_empty()
    {
        let root = PathBuf::from(app_root);
        if root.join(GGUF_FILENAME).is_file() {
            return root;
        }
    }
    if Path::new(GGUF_FILENAME).is_file() {
        return PathBuf::from(".");
    }
    PathBuf::from(MODEL_DIR)
}

pub fn inspect_models() -> ModelInventory {
    let root = model_root();
    let path = root.join(GGUF_FILENAME);
    let asset = match std::fs::metadata(&path) {
        Ok(meta) => ModelAsset {
            name: GGUF_FILENAME,
            path,
            exists: meta.is_file(),
            size_bytes: meta.len(),
        },
        Err(_) => ModelAsset {
            name: GGUF_FILENAME,
            path,
            exists: false,
            size_bytes: 0,
        },
    };
    ModelInventory {
        root,
        assets: vec![asset],
    }
}

fn load_or_get_model() -> Result<Arc<LoadedLfm25>, String> {
    if let Some(model) = RESIDENT_MODEL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return Ok(model);
    }
    let inventory = inspect_models();
    if !inventory.ready() {
        return Err(format!(
            "missing {}/{} LFM2.5 assets in {}",
            inventory.missing_count(),
            inventory.assets.len(),
            inventory.root.display()
        ));
    }
    let model_path = inventory.root.join(GGUF_FILENAME);
    let loaded = Arc::new(LoadedLfm25::load_from_path(&model_path)?);
    let mut slot = RESIDENT_MODEL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = slot.as_ref() {
        return Ok(Arc::clone(existing));
    }
    *slot = Some(Arc::clone(&loaded));
    Ok(loaded)
}

fn configured_extra_workers() -> usize {
    if let Ok(raw) = std::env::var("TRUEOS_LUMEN_EXTRA_WORKERS")
        && let Ok(parsed) = raw.trim().parse::<usize>()
    {
        return parsed.min(MAX_EXTRA_AP_WORKERS);
    }
    if cfg!(any(target_os = "trueos", target_os = "zkvm")) {
        MAX_EXTRA_AP_WORKERS
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get().saturating_sub(1))
            .unwrap_or(0)
            .min(MAX_EXTRA_AP_WORKERS)
    }
}

fn cpu_vnni_row_worker_cap(rows: usize, columns: usize, pool_cap: usize) -> Option<usize> {
    if rows == 0 || columns == 0 || pool_cap == 0 {
        return None;
    }
    let values = rows.checked_mul(columns)?;
    let work_cap = (values / CPU_VNNI_VALUES_PER_SHARD).max(1);
    let tile_cap = rows.div_ceil(Q8_VNNI_ROWS_PER_TILE);
    Some(pool_cap.min(work_cap).min(tile_cap))
}

#[derive(Clone)]
struct RowJob {
    model: Arc<LoadedLfm25>,
    descriptor: NativeTensorDescriptor,
    activation: Arc<Q8VnniActivation>,
    projector: Option<Q8VnniProjector>,
    ranges: Arc<[Q8VnniRowRange]>,
    results: Arc<Mutex<Vec<Result<(usize, Vec<f32>), String>>>>,
}

struct PoolState {
    epoch: usize,
    shutdown: bool,
    done_workers: usize,
    job: Option<RowJob>,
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

    fn drain_job(&self, job: &RowJob) {
        let mut last_yield = Instant::now();
        loop {
            let index = self.cursor.fetch_add(1, Ordering::Relaxed);
            let Some(&range) = job.ranges.get(index) else {
                break;
            };
            let result = project_range(
                &job.model,
                job.projector,
                job.descriptor,
                &job.activation,
                range,
            )
            .map(|values| (range.first_row(), values));
            job.results
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(result);
            if last_yield.elapsed() >= YIELD_SLICE {
                std::thread::yield_now();
                last_yield = Instant::now();
            }
        }
    }
}

struct RowWorkerPool {
    shared: Arc<PoolShared>,
    handles: Vec<thread::JoinHandle<()>>,
}

impl RowWorkerPool {
    fn spawn(target_workers: usize) -> Self {
        let shared = Arc::new(PoolShared::new());
        let mut handles = Vec::with_capacity(target_workers);

        #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
        {
            let mut used_slots = 0u64;
            if let Some(caller) = trueos::worker::placement()
                && caller.cpu_slot < 64
            {
                used_slots |= 1u64 << caller.cpu_slot;
            }
            let max_attempts = target_workers.saturating_mul(3).saturating_add(8);
            let mut attempts = 0usize;
            while handles.len() < target_workers && attempts < max_attempts {
                attempts += 1;
                let worker_shared = Arc::clone(&shared);
                let (ready_tx, ready_rx) = mpsc::channel();
                let blocked_mask = used_slots;
                let spawn_res = thread::Builder::new()
                    .name(String::from("lumen-math"))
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
                        row_worker_loop(worker_shared);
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
        }

        #[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
        {
            for _ in 0..target_workers {
                let worker_shared = Arc::clone(&shared);
                let Ok(handle) = thread::Builder::new()
                    .name(String::from("lumen-math"))
                    .spawn(move || row_worker_loop(worker_shared))
                else {
                    break;
                };
                handles.push(handle);
            }
        }

        shared.worker_count.store(handles.len(), Ordering::Release);
        Self { shared, handles }
    }

    fn total_lanes(&self) -> usize {
        self.handles.len() + 1
    }

    fn project_matrix(
        &mut self,
        model: &Arc<LoadedLfm25>,
        projector: Option<Q8VnniProjector>,
        descriptor: NativeTensorDescriptor,
        activation: &Arc<Q8VnniActivation>,
        output: &mut [f32],
    ) -> Result<(), String> {
        let rows = descriptor.ggml_ne1 as usize;
        let columns = descriptor.ggml_ne0 as usize;
        if output.len() != rows {
            return Err(format!("projection output length {} != {rows}", output.len()));
        }

        let worker_cap = cpu_vnni_row_worker_cap(rows, columns, self.total_lanes())
            .ok_or_else(|| String::from("invalid projection shape"))?;

        if worker_cap <= 1 || self.handles.is_empty() {
            let mut first_row = 0usize;
            let mut last_yield = Instant::now();
            while first_row < rows {
                let count = (rows - first_row).min(SCALAR_LM_HEAD_CHUNK_ROWS);
                let chunk = project_rows_slice(
                    model,
                    projector,
                    descriptor,
                    activation,
                    first_row,
                    &mut output[first_row..first_row + count],
                );
                chunk?;
                first_row += count;
                if last_yield.elapsed() >= YIELD_SLICE {
                    std::thread::yield_now();
                    last_yield = Instant::now();
                }
            }
            return Ok(());
        }

        let tile_cap = rows.div_ceil(Q8_VNNI_ROWS_PER_TILE);
        let plan_ranges = (worker_cap * 2).min(tile_cap).max(1);
        let plan = Q8VnniRowPlan::lower(rows, plan_ranges)
            .map_err(|error| format!("row plan error: {error:?}"))?;
        let ranges: Arc<[Q8VnniRowRange]> = plan.ranges().to_vec().into();
        let results = Arc::new(Mutex::new(Vec::with_capacity(ranges.len())));
        let job = RowJob {
            model: Arc::clone(model),
            descriptor,
            activation: Arc::clone(activation),
            projector,
            ranges,
            results: Arc::clone(&results),
        };

        let worker_count = self.handles.len();
        {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            self.shared.cursor.store(0, Ordering::Relaxed);
            st.done_workers = 0;
            st.job = Some(job.clone());
            st.epoch = st.epoch.wrapping_add(1).max(1);
        }
        self.shared.wake.notify_all();

        self.shared.drain_job(&job);

        {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            while st.done_workers < worker_count {
                st = self.shared.done.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            st.job = None;
        }

        let chunks = results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect::<Vec<_>>();
        for chunk in chunks {
            let (first_row, values) = chunk?;
            let end = first_row
                .checked_add(values.len())
                .ok_or_else(|| String::from("projection range overflow"))?;
            let dest = output
                .get_mut(first_row..end)
                .ok_or_else(|| String::from("projection range out of bounds"))?;
            dest.copy_from_slice(&values);
        }
        Ok(())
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

impl Drop for RowWorkerPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn row_worker_loop(shared: Arc<PoolShared>) {
    let mut seen_epoch = 0usize;
    loop {
        let job = {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            while !st.shutdown && st.epoch == seen_epoch {
                st = shared.wake.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            if st.shutdown {
                break;
            }
            seen_epoch = st.epoch;
            st.job.clone()
        };
        if let Some(job) = job {
            shared.drain_job(&job);
            let last = {
                let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.done_workers += 1;
                st.done_workers >= shared.worker_count.load(Ordering::Acquire)
            };
            if last {
                shared.done.notify_one();
            }
        }
    }
}

fn project_range(
    model: &LoadedLfm25,
    projector: Option<Q8VnniProjector>,
    descriptor: NativeTensorDescriptor,
    activation: &Q8VnniActivation,
    range: Q8VnniRowRange,
) -> Result<Vec<f32>, String> {
    let mut out = vec![0.0f32; range.row_count()];
    project_rows_slice(model, projector, descriptor, activation, range.first_row(), &mut out)?;
    Ok(out)
}

fn project_rows_slice(
    model: &LoadedLfm25,
    projector: Option<Q8VnniProjector>,
    descriptor: NativeTensorDescriptor,
    activation: &Q8VnniActivation,
    first_row: usize,
    output: &mut [f32],
) -> Result<(), String> {
    let rows = descriptor.ggml_ne1 as usize;
    let columns = descriptor.ggml_ne0 as usize;
    let matrix = model.q8_matrix(descriptor)?;

    if let Some(proj) = projector {
        match proj.project_rows(matrix, rows, columns, activation, first_row, output) {
            Ok(()) => return Ok(()),
            Err(cpu::Error::UnsupportedCpu) => {
                // Fall back to scalar dot products if this CPU lane lacks VNNI.
            }
            Err(error) => return Err(format!("VNNI project_rows failed: {error:?}")),
        }
    }

    let row_bytes =
        cpu::q8_row_bytes(columns).map_err(|error| format!("q8_row_bytes failed: {error:?}"))?;
    let act_blocks = activation.native_blocks();
    for (offset, dest) in output.iter_mut().enumerate() {
        let row_idx = first_row + offset;
        let start = row_idx * row_bytes;
        let end = start + row_bytes;
        let row = matrix
            .get(start..end)
            .ok_or_else(|| String::from("scalar row out of bounds"))?;
        *dest = cpu::q8_row_dot_q8(row, act_blocks)
            .map_err(|error| format!("q8_row_dot_q8 failed: {error:?}"))?;
    }
    Ok(())
}

#[derive(Default)]
struct KvCache {
    keys: Vec<u16>,
    values: Vec<u16>,
}

struct Lfm25Session {
    position: u32,
    stepped_tokens: Vec<u32>,
    shortconv: Vec<Vec<[f32; 2]>>,
    kv: Vec<KvCache>,
}

impl Lfm25Session {
    fn new() -> Result<Self, String> {
        let mut shortconv = Vec::new();
        shortconv
            .try_reserve_exact(SHORTCONV_STATE_COUNT)
            .map_err(|_| String::from("out of memory allocating shortconv slots"))?;
        for _ in 0..SHORTCONV_STATE_COUNT {
            shortconv.push(vec![[0.0f32; 2]; HIDDEN]);
        }
        let mut kv = Vec::new();
        kv.try_reserve_exact(KV_CACHE_COUNT)
            .map_err(|_| String::from("out of memory allocating kv slots"))?;
        for _ in 0..KV_CACHE_COUNT {
            kv.push(KvCache::default());
        }
        Ok(Self {
            position: 0,
            stepped_tokens: Vec::new(),
            shortconv,
            kv,
        })
    }

    const fn position(&self) -> u32 {
        self.position
    }

    fn descriptor(layer: Option<u8>, role: TensorRole) -> Result<NativeTensorDescriptor, String> {
        let layer_byte = layer.unwrap_or(0xff);
        lfm25::generated::TENSORS
            .iter()
            .copied()
            .find(|descriptor| descriptor.layer == layer_byte && descriptor.role == role as u8)
            .ok_or_else(|| format!("missing descriptor layer={layer_byte} role={role:?}"))
    }

    fn project_many(
        pool: &mut RowWorkerPool,
        model: &Arc<LoadedLfm25>,
        projector: Option<Q8VnniProjector>,
        descriptors: &[NativeTensorDescriptor],
        input: &[f32],
    ) -> Result<Vec<Vec<f32>>, String> {
        let row_bytes =
            cpu::q8_row_bytes(input.len()).map_err(|error| format!("row_bytes: {error:?}"))?;
        let mut outputs = Vec::with_capacity(descriptors.len());
        for descriptor in descriptors {
            let rows = descriptor.ggml_ne1 as usize;
            if TensorFormat::from_raw(descriptor.format) != Some(TensorFormat::Q8_0)
                || descriptor.ggml_ne0 as usize != input.len()
                || descriptor.native_bytes as usize != rows * row_bytes
            {
                return Err(format!("bad projection descriptor {}", descriptor.tensor_id));
            }
            outputs.push(vec![0.0f32; rows]);
        }
        let activation = Arc::new(
            Q8VnniActivation::quantize(input)
                .map_err(|error| format!("quantize activation: {error:?}"))?,
        );
        for (descriptor, output) in descriptors.iter().zip(&mut outputs) {
            pool.project_matrix(model, projector, *descriptor, &activation, output)?;
        }
        Ok(outputs)
    }

    fn project(
        pool: &mut RowWorkerPool,
        model: &Arc<LoadedLfm25>,
        projector: Option<Q8VnniProjector>,
        descriptor: NativeTensorDescriptor,
        input: &[f32],
    ) -> Result<Vec<f32>, String> {
        Self::project_many(pool, model, projector, core::slice::from_ref(&descriptor), input)?
            .pop()
            .ok_or_else(|| String::from("missing projection output"))
    }

    fn step_token(
        &mut self,
        model: &Arc<LoadedLfm25>,
        pool: &mut RowWorkerPool,
        projector: Option<Q8VnniProjector>,
        token: u32,
        compute_logits: bool,
    ) -> Result<Option<u32>, String> {
        if self.position >= MAX_CONTEXT {
            return Err(format!("context exhausted at position {}", self.position));
        }
        if token >= lfm25::MODEL_VOCABULARY_SIZE {
            return Err(format!("token id out of range: {token}"));
        }

        // Token embedding
        let emb_desc = Self::descriptor(None, TensorRole::TokenEmbedding)?;
        let emb_row_bytes =
            cpu::q8_row_bytes(HIDDEN).map_err(|error| format!("emb row_bytes: {error:?}"))?;
        let emb_matrix = model.q8_matrix(emb_desc)?;
        let row_start = (token as usize) * emb_row_bytes;
        let row_end = row_start + emb_row_bytes;
        let emb_row = emb_matrix
            .get(row_start..row_end)
            .ok_or_else(|| format!("embedding row {token} out of bounds"))?;
        let mut hidden = vec![0.0f32; HIDDEN];
        cpu::dequantize_q8_row(emb_row, &mut hidden)
            .map_err(|error| format!("dequantize embedding: {error:?}"))?;

        let pos = self.position;
        for layer in 0..lfm25::MODEL_LAYER_COUNT {
            let layer_u8 = layer as u8;
            let op_norm_weights = model.f32_tensor(Self::descriptor(Some(layer_u8), TensorRole::OperatorNorm)?)?;
            let normed = cpu::rms_norm(&hidden, op_norm_weights)
                .map_err(|error| format!("op rms_norm L{layer}: {error:?}"))?;

            let branch = match lfm25::LAYER_SCHEDULE[layer] {
                LayerKind::ShortConv => {
                    let slot = match state_slot_for_layer(layer_u8) {
                        Some(LayerStateSlot::ShortConv(slot))
                            if (slot as usize) < self.shortconv.len() =>
                        {
                            slot as usize
                        }
                        _ => return Err(format!("invalid shortconv slot L{layer}")),
                    };
                    let projected = Self::project(
                        pool,
                        model,
                        projector,
                        Self::descriptor(Some(layer_u8), TensorRole::ShortConvInput)?,
                        &normed,
                    )?;
                    if projected.len() != 3 * HIDDEN {
                        return Err(format!("shortconv proj shape L{layer}"));
                    }
                    let kernel = model.f32_tensor(Self::descriptor(
                        Some(layer_u8),
                        TensorRole::ShortConvKernel,
                    )?)?;
                    if kernel.len() != 3 * HIDDEN {
                        return Err(format!("shortconv kernel shape L{layer}"));
                    }
                    let (b, rest) = projected.split_at(HIDDEN);
                    let (c, x) = rest.split_at(HIDDEN);
                    let mut mixed = Vec::with_capacity(HIDDEN);
                    for channel in 0..HIDDEN {
                        let st = self.shortconv[slot][channel];
                        let kbase = channel * 3;
                        let (out_val, oldest, newest) = cpu::shortconv_channel(
                            b[channel],
                            c[channel],
                            x[channel],
                            st[0],
                            st[1],
                            [kernel[kbase], kernel[kbase + 1], kernel[kbase + 2]],
                        )
                        .map_err(|error| format!("shortconv L{layer} ch{channel}: {error:?}"))?;
                        self.shortconv[slot][channel] = [oldest, newest];
                        mixed.push(out_val);
                    }
                    Self::project(
                        pool,
                        model,
                        projector,
                        Self::descriptor(Some(layer_u8), TensorRole::ShortConvOutput)?,
                        &mixed,
                    )?
                }
                LayerKind::Attention => {
                    let slot = match state_slot_for_layer(layer_u8) {
                        Some(LayerStateSlot::KvCache(slot)) if (slot as usize) < self.kv.len() => {
                            slot as usize
                        }
                        _ => return Err(format!("invalid kv slot L{layer}")),
                    };
                    let descriptors = [
                        Self::descriptor(Some(layer_u8), TensorRole::Query)?,
                        Self::descriptor(Some(layer_u8), TensorRole::Key)?,
                        Self::descriptor(Some(layer_u8), TensorRole::Value)?,
                    ];
                    let mut projections =
                        Self::project_many(pool, model, projector, &descriptors, &normed)?
                            .into_iter();
                    let mut query = projections
                        .next()
                        .ok_or_else(|| String::from("missing Q"))?;
                    let mut key = projections
                        .next()
                        .ok_or_else(|| String::from("missing K"))?;
                    let value = projections
                        .next()
                        .ok_or_else(|| String::from("missing V"))?;
                    if query.len() != HEADS * HEAD_DIM
                        || key.len() != KV_ELEMENTS
                        || value.len() != KV_ELEMENTS
                    {
                        return Err(format!("attention QKV shape L{layer}"));
                    }
                    let q_norm = model.f32_tensor(Self::descriptor(
                        Some(layer_u8),
                        TensorRole::QueryNorm,
                    )?)?;
                    let k_norm = model.f32_tensor(Self::descriptor(
                        Some(layer_u8),
                        TensorRole::KeyNorm,
                    )?)?;
                    for head in query.chunks_exact_mut(HEAD_DIM) {
                        cpu::rms_norm_head_in_place(head, q_norm)
                            .map_err(|error| format!("q norm L{layer}: {error:?}"))?;
                        cpu::rope_neox_in_place(head, pos)
                            .map_err(|error| format!("q rope L{layer}: {error:?}"))?;
                    }
                    for head in key.chunks_exact_mut(HEAD_DIM) {
                        cpu::rms_norm_head_in_place(head, k_norm)
                            .map_err(|error| format!("k norm L{layer}: {error:?}"))?;
                        cpu::rope_neox_in_place(head, pos)
                            .map_err(|error| format!("k rope L{layer}: {error:?}"))?;
                    }

                    let expected_cache = (pos as usize) * KV_ELEMENTS;
                    if self.kv[slot].keys.len() != expected_cache
                        || self.kv[slot].values.len() != expected_cache
                    {
                        return Err(format!("kv cache length mismatch L{layer}"));
                    }
                    self.kv[slot]
                        .keys
                        .try_reserve_exact(KV_ELEMENTS)
                        .map_err(|_| String::from("out of memory growing KV keys"))?;
                    self.kv[slot]
                        .values
                        .try_reserve_exact(KV_ELEMENTS)
                        .map_err(|_| String::from("out of memory growing KV values"))?;
                    for val in key {
                        self.kv[slot].keys.push(
                            cpu::f16_cache_bits(val)
                                .map_err(|error| format!("k f16 L{layer}: {error:?}"))?,
                        );
                    }
                    for val in value {
                        self.kv[slot].values.push(
                            cpu::f16_cache_bits(val)
                                .map_err(|error| format!("v f16 L{layer}: {error:?}"))?,
                        );
                    }

                    let positions = pos as usize + 1;
                    let padded_positions =
                        (positions + ATTENTION_REDUCTION_TILE - 1) & !(ATTENTION_REDUCTION_TILE - 1);
                    let mut context = vec![0.0f32; HIDDEN];
                    let scale = 1.0 / libm::sqrtf(HEAD_DIM as f32);
                    let mut scores = Vec::with_capacity(positions);
                    let mut values = Vec::with_capacity(positions);
                    let mut query_values = [0.0f32; HEAD_DIM];
                    let mut key_values = [0.0f32; HEAD_DIM];

                    for query_head in 0..HEADS {
                        scores.clear();
                        let q_start = query_head * HEAD_DIM;
                        for dim in 0..HEAD_DIM {
                            let bits = cpu::f16_cache_bits(query[q_start + dim])
                                .map_err(|error| format!("q f16 L{layer}: {error:?}"))?;
                            query_values[dim] = cpu::f16_cache_f32(bits);
                        }
                        let kv_head = cpu::gqa_kv_head(query_head, HEADS, KV_HEADS)
                            .map_err(|error| format!("gqa L{layer}: {error:?}"))?;
                        for cache_pos in 0..positions {
                            let k_start = cache_pos * KV_ELEMENTS + kv_head * HEAD_DIM;
                            for dim in 0..HEAD_DIM {
                                key_values[dim] =
                                    cpu::f16_cache_f32(self.kv[slot].keys[k_start + dim]);
                            }
                            let dot = cpu::f32_dot_pinned(&query_values, &key_values)
                                .map_err(|error| format!("qk dot L{layer}: {error:?}"))?;
                            scores.push(dot * scale);
                        }
                        cpu::softmax_in_place(&mut scores)
                            .map_err(|error| format!("softmax L{layer}: {error:?}"))?;
                        for weight in &mut scores {
                            let bits = cpu::f16_cache_bits(*weight)
                                .map_err(|error| format!("attn weight f16 L{layer}: {error:?}"))?;
                            *weight = cpu::f16_cache_f32(bits);
                        }
                        for dim in 0..HEAD_DIM {
                            values.clear();
                            for cache_pos in 0..positions {
                                let v_idx = cache_pos * KV_ELEMENTS + kv_head * HEAD_DIM + dim;
                                values.push(cpu::f16_cache_f32(self.kv[slot].values[v_idx]));
                            }
                            context[q_start + dim] =
                                cpu::f32_dot_pinned_padded(&values, &scores, padded_positions)
                                    .map_err(|error| format!("av dot L{layer}: {error:?}"))?;
                        }
                    }

                    Self::project(
                        pool,
                        model,
                        projector,
                        Self::descriptor(Some(layer_u8), TensorRole::AttentionOutput)?,
                        &context,
                    )?
                }
            };

            hidden = cpu::add(&hidden, &branch)
                .map_err(|error| format!("op residual L{layer}: {error:?}"))?;

            let ffn_norm_weights =
                model.f32_tensor(Self::descriptor(Some(layer_u8), TensorRole::FfnNorm)?)?;
            let ffn_in = cpu::rms_norm(&hidden, ffn_norm_weights)
                .map_err(|error| format!("ffn rms_norm L{layer}: {error:?}"))?;

            let ffn_descs = [
                Self::descriptor(Some(layer_u8), TensorRole::FfnGate)?,
                Self::descriptor(Some(layer_u8), TensorRole::FfnUp)?,
            ];
            let mut ffn_projs =
                Self::project_many(pool, model, projector, &ffn_descs, &ffn_in)?.into_iter();
            let gate = ffn_projs
                .next()
                .ok_or_else(|| String::from("missing FfnGate"))?;
            let up = ffn_projs
                .next()
                .ok_or_else(|| String::from("missing FfnUp"))?;
            if gate.len() != up.len() {
                return Err(format!("ffn gate/up shape L{layer}"));
            }
            let mut activated = Vec::with_capacity(gate.len());
            for (&g, &u) in gate.iter().zip(&up) {
                activated.push(
                    cpu::silu_mul_f32_pinned(g, u)
                        .map_err(|error| format!("silu L{layer}: {error:?}"))?,
                );
            }
            let ffn_out = Self::project(
                pool,
                model,
                projector,
                Self::descriptor(Some(layer_u8), TensorRole::FfnDown)?,
                &activated,
            )?;
            hidden = cpu::add(&hidden, &ffn_out)
                .map_err(|error| format!("ffn residual L{layer}: {error:?}"))?;
        }

        self.position = self
            .position
            .checked_add(1)
            .ok_or_else(|| String::from("position overflow"))?;
        self.stepped_tokens.push(token);

        if !compute_logits {
            return Ok(None);
        }

        let final_norm_weights =
            model.f32_tensor(Self::descriptor(None, TensorRole::TokenEmbeddingNorm)?)?;
        let final_norm = cpu::rms_norm(&hidden, final_norm_weights)
            .map_err(|error| format!("final rms_norm: {error:?}"))?;
        let scores = Self::project(pool, model, projector, emb_desc, &final_norm)?;
        let (best_token, _) = scores
            .iter()
            .copied()
            .enumerate()
            .reduce(|best, candidate| if candidate.1 > best.1 { candidate } else { best })
            .ok_or_else(|| String::from("empty logits"))?;
        Ok(Some(
            u32::try_from(best_token).map_err(|_| String::from("token overflow"))?,
        ))
    }

    fn export_checkpoint(&self) -> Result<Vec<u8>, String> {
        let positions = self.position as usize;
        if self.position > MAX_CONTEXT
            || self.shortconv.len() != SHORTCONV_STATE_COUNT
            || self.kv.len() != KV_CACHE_COUNT
        {
            return Err(String::from("invalid session state for checkpoint"));
        }
        let expected_kv = positions
            .checked_mul(KV_ELEMENTS)
            .ok_or_else(|| String::from("kv size overflow"))?;
        let shortconv_bytes = SHORTCONV_STATE_COUNT * HIDDEN * 2 * 4;
        let kv_bytes = KV_CACHE_COUNT * expected_kv * 2 * 2;
        let total = SESSION_IMAGE_HEADER_BYTES + shortconv_bytes + kv_bytes;

        let mut image = Vec::new();
        image
            .try_reserve_exact(total)
            .map_err(|_| String::from("out of memory exporting checkpoint"))?;
        image.extend_from_slice(&SESSION_IMAGE_MAGIC);
        image.extend_from_slice(&SESSION_IMAGE_VERSION.to_le_bytes());
        image.extend_from_slice(&self.position.to_le_bytes());
        image.extend_from_slice(&0u64.to_le_bytes()); // reserved sequence
        image.extend_from_slice(&(SHORTCONV_STATE_COUNT as u32).to_le_bytes());
        image.extend_from_slice(&(HIDDEN as u32).to_le_bytes());
        image.extend_from_slice(&(KV_CACHE_COUNT as u32).to_le_bytes());
        image.extend_from_slice(&(KV_ELEMENTS as u32).to_le_bytes());
        image.extend_from_slice(&lfm25::PINNED_GGUF_SHA256);

        for state in &self.shortconv {
            for channel in state {
                image.extend_from_slice(&channel[0].to_bits().to_le_bytes());
                image.extend_from_slice(&channel[1].to_bits().to_le_bytes());
            }
        }
        for cache in &self.kv {
            if cache.keys.len() != expected_kv || cache.values.len() != expected_kv {
                return Err(String::from("kv cache length mismatch during checkpoint"));
            }
            for &val in &cache.keys {
                image.extend_from_slice(&val.to_le_bytes());
            }
            for &val in &cache.values {
                image.extend_from_slice(&val.to_le_bytes());
            }
        }
        if image.len() != total {
            return Err(String::from("checkpoint byte total mismatch"));
        }
        Ok(image)
    }

    fn import_checkpoint(image: &[u8]) -> Result<Self, String> {
        if image.len() < SESSION_IMAGE_HEADER_BYTES
            || &image[..8] != SESSION_IMAGE_MAGIC.as_slice()
        {
            return Err(String::from("invalid checkpoint header magic"));
        }
        let version = read_u32(image, 8)?;
        let position = read_u32(image, 12)?;
        let _seq = read_u64(image, 16)?;
        let shortconv_count = read_u32(image, 24)? as usize;
        let hidden = read_u32(image, 28)? as usize;
        let kv_count = read_u32(image, 32)? as usize;
        let kv_elements = read_u32(image, 36)? as usize;
        let hash = &image[40..72];

        if version != SESSION_IMAGE_VERSION
            || position > MAX_CONTEXT
            || shortconv_count != SHORTCONV_STATE_COUNT
            || hidden != HIDDEN
            || kv_count != KV_CACHE_COUNT
            || kv_elements != KV_ELEMENTS
            || hash != lfm25::PINNED_GGUF_SHA256.as_slice()
        {
            return Err(String::from("incompatible checkpoint metadata"));
        }

        let expected_kv = (position as usize)
            .checked_mul(KV_ELEMENTS)
            .ok_or_else(|| String::from("checkpoint kv overflow"))?;
        let shortconv_bytes = SHORTCONV_STATE_COUNT * HIDDEN * 2 * 4;
        let kv_bytes = KV_CACHE_COUNT * expected_kv * 2 * 2;
        let expected_len = SESSION_IMAGE_HEADER_BYTES + shortconv_bytes + kv_bytes;
        if image.len() != expected_len {
            return Err(format!(
                "checkpoint length {} != expected {expected_len}",
                image.len()
            ));
        }

        let mut session = Self::new()?;
        let mut cursor = SESSION_IMAGE_HEADER_BYTES;
        for state in &mut session.shortconv {
            for channel in state {
                channel[0] = f32::from_bits(read_u32(image, cursor)?);
                cursor += 4;
                channel[1] = f32::from_bits(read_u32(image, cursor)?);
                cursor += 4;
            }
        }
        for cache in &mut session.kv {
            cache
                .keys
                .try_reserve_exact(expected_kv)
                .map_err(|_| String::from("out of memory restoring KV keys"))?;
            cache
                .values
                .try_reserve_exact(expected_kv)
                .map_err(|_| String::from("out of memory restoring KV values"))?;
            for _ in 0..expected_kv {
                cache.keys.push(read_u16(image, cursor)?);
                cursor += 2;
            }
            for _ in 0..expected_kv {
                cache.values.push(read_u16(image, cursor)?);
                cursor += 2;
            }
        }
        if cursor != image.len() {
            return Err(String::from("checkpoint cursor mismatch"));
        }
        session.position = position;
        Ok(session)
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| String::from("checkpoint truncated u16"))?;
    Ok(u16::from_le_bytes(
        slice.try_into().map_err(|_| String::from("bad u16"))?,
    ))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| String::from("checkpoint truncated u32"))?;
    Ok(u32::from_le_bytes(
        slice.try_into().map_err(|_| String::from("bad u32"))?,
    ))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, String> {
    let slice = bytes
        .get(offset..offset + 8)
        .ok_or_else(|| String::from("checkpoint truncated u64"))?;
    Ok(u64::from_le_bytes(
        slice.try_into().map_err(|_| String::from("bad u64"))?,
    ))
}

fn append_tail(tail: &[u32], suffix: Vec<u32>) -> Result<Vec<u32>, String> {
    if tail.is_empty() || tail.len() > 2 {
        return Err(format!("invalid reply tail length {}", tail.len()));
    }
    let mut tokens = Vec::with_capacity(tail.len() + suffix.len());
    tokens.extend_from_slice(tail);
    tokens.extend(suffix);
    Ok(tokens)
}

fn run_generation(
    model: &Arc<LoadedLfm25>,
    pool: &mut RowWorkerPool,
    projector: Option<Q8VnniProjector>,
    session: &mut Lfm25Session,
    prompt_tokens: &[u32],
) -> Result<WorkerReply, String> {
    if prompt_tokens.is_empty() {
        return Err(String::from("empty prompt token sequence"));
    }
    let tokenizer = model.tokenizer();
    let mut next_token = None;
    for (idx, &token) in prompt_tokens.iter().enumerate() {
        if idx + 1 == prompt_tokens.len() {
            next_token = session.step_token(model, pool, projector, token, true)?;
        } else {
            let _ = session.step_token(model, pool, projector, token, false)?;
        }
    }

    let mut generated = Vec::new();
    let mut stopped = false;
    for idx in 0..MAX_REPLY_TOKENS {
        let token = next_token.ok_or_else(|| String::from("missing next token"))?;
        if tokenizer.is_stop(token) {
            stopped = true;
            break;
        }
        generated.push(token);
        if idx + 1 == MAX_REPLY_TOKENS {
            break;
        }
        next_token = session.step_token(model, pool, projector, token, true)?;
    }

    let text = tokenizer
        .decode(&generated, false)
        .map_err(|error| format!("decode failed: {error:?}"))?;
    let mut reply_tail = [0u32; 2];
    let reply_tail_len = if stopped {
        reply_tail[0] = next_token.ok_or_else(|| String::from("missing stop token"))?;
        1
    } else if let Some(&last) = generated.last() {
        reply_tail[0] = last;
        reply_tail[1] = tokenizer.im_end_id();
        2
    } else {
        reply_tail[0] = tokenizer.im_end_id();
        1
    };

    Ok(WorkerReply {
        text,
        reply_tail,
        reply_tail_len,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRole {
    System,
    User,
    Assistant,
    Tool,
}

impl ChatRole {
    const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

pub struct ResponsesTurnRequest {
    pub messages: Vec<ChatMessage>,
    pub max_output_tokens: usize,
    pub stream_tx: Sender<ResponsesStreamEvent>,
    pub cancel: Arc<AtomicBool>,
}

impl core::fmt::Debug for ResponsesTurnRequest {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ResponsesTurnRequest")
            .field("messages_len", &self.messages.len())
            .field("max_output_tokens", &self.max_output_tokens)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub enum ResponsesStreamEvent {
    Started {
        input_tokens: usize,
        cached_tokens: usize,
        raw_tokens: usize,
    },
    PrefillProgress {
        done: usize,
        total: usize,
        elapsed_ms: u64,
    },
    TextDelta(String),
    Completed {
        full_text: String,
        is_tool_call: bool,
        input_tokens: usize,
        cached_tokens: usize,
        output_tokens: usize,
    },
    Error(String),
}

fn encode_text_with_tool_markers(
    model: &LoadedLfm25,
    text: &str,
    out: &mut Vec<u32>,
) -> Result<(), String> {
    const START: &str = "<|tool_call_start|>";
    const END: &str = "<|tool_call_end|>";
    let tok = model.tokenizer();
    let mut rest = text;
    while !rest.is_empty() {
        let next_start = rest.find(START);
        let next_end = rest.find(END);
        match (next_start, next_end) {
            (Some(s), Some(e)) if s < e => {
                if s > 0 {
                    out.extend(
                        tok.encode(&rest[..s])
                            .map_err(|err| format!("encode text: {err:?}"))?,
                    );
                }
                out.push(model.tool_call_start_id());
                rest = &rest[s + START.len()..];
            }
            (_, Some(e)) => {
                if e > 0 {
                    out.extend(
                        tok.encode(&rest[..e])
                            .map_err(|err| format!("encode text: {err:?}"))?,
                    );
                }
                out.push(model.tool_call_end_id());
                rest = &rest[e + END.len()..];
            }
            (Some(s), None) => {
                if s > 0 {
                    out.extend(
                        tok.encode(&rest[..s])
                            .map_err(|err| format!("encode text: {err:?}"))?,
                    );
                }
                out.push(model.tool_call_start_id());
                rest = &rest[s + START.len()..];
            }
            (None, None) => {
                out.extend(
                    tok.encode(rest)
                        .map_err(|err| format!("encode text: {err:?}"))?,
                );
                break;
            }
        }
    }
    Ok(())
}

fn encode_single_message(model: &LoadedLfm25, msg: &ChatMessage) -> Result<Vec<u32>, String> {
    let tok = model.tokenizer();
    let mut out = Vec::new();
    out.push(tok.im_start_id());
    out.extend(
        tok.encode(msg.role.as_str())
            .map_err(|err| format!("encode role: {err:?}"))?,
    );
    out.extend(
        tok.encode("\n")
            .map_err(|err| format!("encode nl: {err:?}"))?,
    );
    if msg.role == ChatRole::Assistant {
        encode_text_with_tool_markers(model, &msg.content, &mut out)?;
    } else {
        out.extend(
            tok.encode(&msg.content)
                .map_err(|err| format!("encode content: {err:?}"))?,
        );
    }
    out.push(tok.im_end_id());
    out.extend(
        tok.encode("\n")
            .map_err(|err| format!("encode nl: {err:?}"))?,
    );
    Ok(out)
}

fn encode_chat_messages(
    model: &LoadedLfm25,
    messages: &[ChatMessage],
    max_prompt_tokens: usize,
) -> Result<(Vec<u32>, usize), String> {
    let tok = model.tokenizer();
    let assistant_open = {
        let mut t = Vec::new();
        t.push(tok.im_start_id());
        t.extend(
            tok.encode("assistant\n")
                .map_err(|err| format!("encode assistant open: {err:?}"))?,
        );
        t
    };

    let mut encoded: Vec<(ChatRole, Vec<u32>)> = Vec::with_capacity(messages.len());
    for msg in messages {
        encoded.push((msg.role, encode_single_message(model, msg)?));
    }

    // Keep the leading system message (if any) and drop oldest middle messages if needed.
    let fixed_overhead = 1 + assistant_open.len();
    let budget = max_prompt_tokens.saturating_sub(fixed_overhead);
    let total_len = |items: &[(ChatRole, Vec<u32>)]| -> usize {
        items.iter().map(|(_, toks)| toks.len()).sum()
    };
    let raw_tokens = fixed_overhead + total_len(&encoded);

    if total_len(&encoded) > budget {
        let keep_head = usize::from(
            encoded
                .first()
                .is_some_and(|(role, _)| *role == ChatRole::System),
        );
        while encoded.len() > keep_head + 1 && total_len(&encoded) > budget {
            encoded.remove(keep_head);
        }
    }

    let mut tokens = Vec::with_capacity(fixed_overhead + total_len(&encoded).min(budget));
    tokens.push(tok.bos_id());
    for (_, msg_toks) in encoded {
        if tokens.len() + msg_toks.len() + assistant_open.len() <= max_prompt_tokens {
            tokens.extend(msg_toks);
        } else {
            // Truncate this final oversized message tail cleanly so context never overflows.
            let remaining = max_prompt_tokens.saturating_sub(tokens.len() + assistant_open.len() + 2);
            if remaining > 0 {
                let take = remaining.min(msg_toks.len());
                tokens.extend_from_slice(&msg_toks[..take]);
                tokens.push(tok.im_end_id());
                tokens.extend(
                    tok.encode("\n")
                        .map_err(|err| format!("encode nl: {err:?}"))?,
                );
            }
        }
    }
    tokens.extend(assistant_open);
    Ok((tokens, raw_tokens))
}

fn run_responses_turn(
    model: &Arc<LoadedLfm25>,
    pool: &mut RowWorkerPool,
    projector: Option<Q8VnniProjector>,
    http_session: &mut Option<Lfm25Session>,
    req: &ResponsesTurnRequest,
) -> Result<(), String> {
    if req.cancel.load(Ordering::Acquire) {
        return Err(String::from("client cancelled"));
    }
    let start = Instant::now();
    let max_output = req.max_output_tokens.clamp(1, 1_024);
    let max_prompt = (MAX_CONTEXT as usize).saturating_sub(max_output + 16);
    let (prompt_tokens, raw_tokens) = encode_chat_messages(model, &req.messages, max_prompt)?;
    if prompt_tokens.is_empty() {
        return Err(String::from("empty chat prompt"));
    }

    let can_reuse = http_session.as_ref().is_some_and(|session| {
        !session.stepped_tokens.is_empty()
            && session.stepped_tokens.len() < prompt_tokens.len()
            && prompt_tokens.starts_with(&session.stepped_tokens)
    });

    let cached_tokens = if can_reuse {
        http_session.as_ref().unwrap().stepped_tokens.len()
    } else {
        *http_session = Some(Lfm25Session::new()?);
        0
    };

    let input_tokens = prompt_tokens.len();
    let _ = req.stream_tx.send(ResponsesStreamEvent::Started {
        input_tokens,
        cached_tokens,
        raw_tokens,
    });

    let session = http_session.as_mut().unwrap();
    let uncached = &prompt_tokens[cached_tokens..];
    let total_uncached = uncached.len();
    let mut last_progress = Instant::now();
    let mut next_token = None;
    for (idx, &token) in uncached.iter().enumerate() {
        if req.cancel.load(Ordering::Acquire) {
            return Err(String::from("client cancelled"));
        }
        if idx + 1 == total_uncached {
            next_token = session.step_token(model, pool, projector, token, true)?;
        } else {
            let _ = session.step_token(model, pool, projector, token, false)?;
        }
        let done = idx + 1;
        if done == total_uncached
            || done % 32 == 0
            || last_progress.elapsed() >= Duration::from_secs(2)
        {
            last_progress = Instant::now();
            let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            let _ = req.stream_tx.send(ResponsesStreamEvent::PrefillProgress {
                done,
                total: total_uncached,
                elapsed_ms,
            });
        }
    }

    let tokenizer = model.tokenizer();
    let tool_start_id = model.tool_call_start_id();
    let tool_end_id = model.tool_call_end_id();
    let mut generated = Vec::new();
    let mut is_tool_call = false;
    let mut emitted_utf8_len = 0usize;

    for idx in 0..max_output {
        if req.cancel.load(Ordering::Acquire) {
            return Err(String::from("client cancelled"));
        }
        let token = next_token.ok_or_else(|| String::from("missing next token"))?;
        if tokenizer.is_stop(token) {
            break;
        }
        if idx == 0 && token == tool_start_id {
            is_tool_call = true;
        }
        generated.push(token);

        if is_tool_call {
            if token == tool_end_id {
                break;
            }
        } else if let Ok(bytes) = tokenizer.decode(&generated, false) {
            if idx == 0 && bytes.starts_with(b"<|tool_call_start|>") {
                is_tool_call = true;
            } else if bytes.len() > emitted_utf8_len {
                let tail = &bytes[emitted_utf8_len..];
                let valid_len = match core::str::from_utf8(tail) {
                    Ok(_) => tail.len(),
                    Err(err) => err.valid_up_to(),
                };
                if valid_len > 0 {
                    let delta = String::from_utf8_lossy(&tail[..valid_len]).into_owned();
                    emitted_utf8_len += valid_len;
                    let _ = req.stream_tx.send(ResponsesStreamEvent::TextDelta(delta));
                }
            }
        }

        if idx + 1 == max_output {
            break;
        }
        next_token = session.step_token(model, pool, projector, token, true)?;
    }

    let full_bytes = tokenizer
        .decode(&generated, false)
        .map_err(|err| format!("decode failed: {err:?}"))?;
    let full_text = String::from_utf8_lossy(&full_bytes).into_owned();

    // Flush any remaining UTF-8 tail if not a tool call.
    if !is_tool_call && full_bytes.len() > emitted_utf8_len {
        let tail = String::from_utf8_lossy(&full_bytes[emitted_utf8_len..]).into_owned();
        if !tail.is_empty() {
            let _ = req.stream_tx.send(ResponsesStreamEvent::TextDelta(tail));
        }
    }

    let _ = req.stream_tx.send(ResponsesStreamEvent::Completed {
        full_text,
        is_tool_call,
        input_tokens,
        cached_tokens,
        output_tokens: generated.len(),
    });
    Ok(())
}

#[derive(Debug, Clone)]
pub struct WorkerReply {
    pub text: Vec<u8>,
    pub reply_tail: [u32; 2],
    pub reply_tail_len: usize,
}

#[derive(Debug)]
pub enum WorkerCommand {
    OpenTemplate {
        system_prompt: String,
    },
    SubmitPrompt {
        turn: u64,
        reply_tail: Vec<u32>,
        prompt: String,
    },
    SubmitToolResult {
        #[allow(dead_code)]
        turn: u64,
        reply_tail: Vec<u32>,
        result: String,
    },
    RunResponses(ResponsesTurnRequest),
    RequestCheckpoint,
    Restore {
        checkpoint: Vec<u8>,
    },
    Close,
}

#[derive(Debug)]
pub enum WorkerEvent {
    Ready {
        position: u32,
        backend: &'static str,
        workers: usize,
    },
    ReplyReady(WorkerReply),
    CheckpointReady {
        bytes: Vec<u8>,
    },
    Error(String),
}

pub struct LumenWorker {
    tx: Sender<WorkerCommand>,
    rx: Receiver<WorkerEvent>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LumenWorker {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
        let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvent>();
        let handle = thread::Builder::new()
            .name(String::from("lumen-worker"))
            .spawn(move || worker_loop(cmd_rx, evt_tx))
            .expect("spawn lumen worker thread");
        Self {
            tx: cmd_tx,
            rx: evt_rx,
            handle: Some(handle),
        }
    }

    pub fn send(&self, cmd: WorkerCommand) -> Result<(), String> {
        self.tx
            .send(cmd)
            .map_err(|_| String::from("lumen worker channel closed"))
    }

    pub fn clone_sender(&self) -> Sender<WorkerCommand> {
        self.tx.clone()
    }

    pub fn try_recv(&self) -> Result<Option<WorkerEvent>, String> {
        match self.rx.try_recv() {
            Ok(event) => Ok(Some(event)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(String::from("lumen worker disconnected")),
        }
    }

    pub fn close(mut self) {
        let _ = self.tx.send(WorkerCommand::Close);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn ensure_runtime(
    model: &mut Option<Arc<LoadedLfm25>>,
    pool: &mut Option<RowWorkerPool>,
    projector: &mut Option<Q8VnniProjector>,
) -> Result<(Arc<LoadedLfm25>, &'static str, usize), String> {
    if model.is_none() {
        *model = Some(load_or_get_model()?);
    }
    if projector.is_none() {
        *projector = Q8VnniProjector::detect().ok();
    }
    if pool.is_none() {
        *pool = Some(RowWorkerPool::spawn(configured_extra_workers()));
    }
    let backend = if projector.is_some() {
        "cpu-vnni"
    } else {
        "cpu-scalar"
    };
    let workers = pool.as_ref().map_or(1, RowWorkerPool::total_lanes);
    Ok((Arc::clone(model.as_ref().unwrap()), backend, workers))
}

fn worker_loop(cmd_rx: Receiver<WorkerCommand>, evt_tx: Sender<WorkerEvent>) {
    let mut model: Option<Arc<LoadedLfm25>> = None;
    let mut pool: Option<RowWorkerPool> = None;
    let mut projector: Option<Q8VnniProjector> = None;
    let mut session: Option<Lfm25Session> = None;
    let mut http_session: Option<Lfm25Session> = None;

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            WorkerCommand::OpenTemplate { system_prompt } => {
                let outcome = (|| -> Result<(u32, &'static str, usize), String> {
                    let (loaded, backend, workers) =
                        ensure_runtime(&mut model, &mut pool, &mut projector)?;
                    let mut fresh = Lfm25Session::new()?;
                    if !system_prompt.is_empty() {
                        let tokens = loaded
                            .tokenizer()
                            .encode_system_prefix(&system_prompt)
                            .map_err(|error| format!("system tokenize: {error:?}"))?;
                        let active_pool = pool.as_mut().unwrap();
                        for token in tokens {
                            let _ = fresh.step_token(&loaded, active_pool, projector, token, false)?;
                        }
                    }
                    let pos = fresh.position();
                    session = Some(fresh);
                    Ok((pos, backend, workers))
                })();
                match outcome {
                    Ok((position, backend, workers)) => {
                        let _ = evt_tx.send(WorkerEvent::Ready {
                            position,
                            backend,
                            workers,
                        });
                    }
                    Err(error) => {
                        let _ = evt_tx.send(WorkerEvent::Error(error));
                    }
                }
            }
            WorkerCommand::SubmitPrompt {
                turn,
                reply_tail,
                prompt,
            } => {
                let outcome = (|| -> Result<WorkerReply, String> {
                    let loaded = model
                        .as_ref()
                        .ok_or_else(|| String::from("model not opened"))?
                        .clone();
                    let active_pool = pool
                        .as_mut()
                        .ok_or_else(|| String::from("worker pool not initialized"))?;
                    let active_session = session
                        .as_mut()
                        .ok_or_else(|| String::from("session not initialized"))?;
                    let tokens = if turn == 0 {
                        if active_session.position() == 0 {
                            loaded
                                .tokenizer()
                                .encode_user_turn(&prompt)
                                .map_err(|error| format!("encode_user_turn: {error:?}"))?
                        } else {
                            loaded
                                .tokenizer()
                                .encode_user_after_system_prefix(&prompt)
                                .map_err(|error| {
                                    format!("encode_user_after_system_prefix: {error:?}")
                                })?
                        }
                    } else {
                        let suffix = loaded
                            .tokenizer()
                            .encode_followup_user_turn(&prompt)
                            .map_err(|error| format!("encode_followup_user_turn: {error:?}"))?;
                        append_tail(&reply_tail, suffix)?
                    };
                    run_generation(&loaded, active_pool, projector, active_session, &tokens)
                })();
                match outcome {
                    Ok(reply) => {
                        let _ = evt_tx.send(WorkerEvent::ReplyReady(reply));
                    }
                    Err(error) => {
                        let _ = evt_tx.send(WorkerEvent::Error(error));
                    }
                }
            }
            WorkerCommand::SubmitToolResult {
                turn: _,
                reply_tail,
                result,
            } => {
                let outcome = (|| -> Result<WorkerReply, String> {
                    let loaded = model
                        .as_ref()
                        .ok_or_else(|| String::from("model not opened"))?
                        .clone();
                    let active_pool = pool
                        .as_mut()
                        .ok_or_else(|| String::from("worker pool not initialized"))?;
                    let active_session = session
                        .as_mut()
                        .ok_or_else(|| String::from("session not initialized"))?;
                    let suffix = loaded
                        .tokenizer()
                        .encode_tool_result_after_assistant(&result)
                        .map_err(|error| format!("encode_tool_result: {error:?}"))?;
                    let tokens = append_tail(&reply_tail, suffix)?;
                    run_generation(&loaded, active_pool, projector, active_session, &tokens)
                })();
                match outcome {
                    Ok(reply) => {
                        let _ = evt_tx.send(WorkerEvent::ReplyReady(reply));
                    }
                    Err(error) => {
                        let _ = evt_tx.send(WorkerEvent::Error(error));
                    }
                }
            }
            WorkerCommand::RunResponses(req) => {
                let outcome = (|| -> Result<(), String> {
                    let (loaded, _backend, _workers) =
                        ensure_runtime(&mut model, &mut pool, &mut projector)?;
                    let active_pool = pool.as_mut().unwrap();
                    run_responses_turn(&loaded, active_pool, projector, &mut http_session, &req)
                })();
                if let Err(error) = outcome {
                    let _ = req.stream_tx.send(ResponsesStreamEvent::Error(error));
                }
            }
            WorkerCommand::RequestCheckpoint => {
                let outcome = session
                    .as_ref()
                    .ok_or_else(|| String::from("no active session to checkpoint"))
                    .and_then(Lfm25Session::export_checkpoint);
                match outcome {
                    Ok(bytes) => {
                        let _ = evt_tx.send(WorkerEvent::CheckpointReady { bytes });
                    }
                    Err(error) => {
                        let _ = evt_tx.send(WorkerEvent::Error(error));
                    }
                }
            }
            WorkerCommand::Restore { checkpoint } => {
                let outcome = (|| -> Result<(u32, &'static str, usize), String> {
                    let (_loaded, backend, workers) =
                        ensure_runtime(&mut model, &mut pool, &mut projector)?;
                    let restored = Lfm25Session::import_checkpoint(&checkpoint)?;
                    let pos = restored.position();
                    session = Some(restored);
                    Ok((pos, backend, workers))
                })();
                match outcome {
                    Ok((position, backend, workers)) => {
                        let _ = evt_tx.send(WorkerEvent::Ready {
                            position,
                            backend,
                            workers,
                        });
                    }
                    Err(error) => {
                        let _ = evt_tx.send(WorkerEvent::Error(error));
                    }
                }
            }
            WorkerCommand::Close => {
                if let Some(mut active_pool) = pool.take() {
                    active_pool.shutdown();
                }
                break;
            }
        }
    }

    if let Some(mut active_pool) = pool.take() {
        active_pool.shutdown();
    }
}
