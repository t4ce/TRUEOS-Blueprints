mod engine;
mod presets;
mod qwen3_tok;
mod ui4_preview;
#[cfg(feature = "candle-cpu")]
mod vae;

use crossterm::{
    cursor::{Hide, Show},
    event::{
        self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind,
        KeyModifiers,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use engine::{GenerationConfig, ModelInventory, StageProgress};
use flux_cartridge::{CartridgeEntry, FluxCartridge};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Gauge, Paragraph, Wrap},
};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const DENOISE_PRESETS: &[f32] = &[0.35, 0.45, 0.55, 0.65, 0.75, 0.85];

enum WorkerEvent {
    Progress(StageProgress),
    Preview(engine::PreviewFrame),
    Finished(Result<engine::GenerationOutcome, String>),
}

struct CartridgePicker {
    entries: Vec<CartridgeEntry>,
    selected: usize,
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(idx, _)| idx)
        .unwrap_or(s.len())
}

fn active_step_count(total_steps: usize, denoise: f32) -> usize {
    let start_idx = (((1.0 - denoise.clamp(0.05, 1.0)) * total_steps as f32).round() as usize)
        .min(total_steps.saturating_sub(1));
    total_steps.saturating_sub(start_idx).max(1)
}

struct App {
    snapshots: Vec<PathBuf>,
    snapshot_idx: usize,
    selected_snapshot_extent: Option<(u32, u32)>,
    preset_index: usize,
    prompt: String,
    cursor: usize,
    input_width: std::cell::Cell<u16>,
    steps: usize,
    denoise_idx: usize,
    warm_ram: bool,
    igpu_attn: bool,
    extra_ap_workers: usize,
    seed: u64,
    inventory: ModelInventory,
    running: bool,
    run_started: Option<Instant>,
    last_tick: Instant,
    last_log_heartbeat: Instant,
    progress: Option<StageProgress>,
    status: String,
    last_image: Option<(u32, u32, Vec<u8>)>,
    last_suggested_path: Option<PathBuf>,
    preview: ui4_preview::Ui4Preview,
    cartridge_picker: Option<CartridgePicker>,
    rx: Option<Receiver<WorkerEvent>>,
    worker_handle: Option<thread::JoinHandle<()>>,
}

impl App {
    fn new() -> Self {
        let inventory = engine::inspect_models();
        let snapshots = engine::list_3drf_snapshots();
        let selected_snapshot_extent = snapshots
            .first()
            .and_then(|path| engine::read_png_dimensions(path).ok());
        let preset_index = snapshots
            .first()
            .and_then(|p| p.file_name().and_then(|n| n.to_str()))
            .map(presets::match_animal_preset_index)
            .unwrap_or(presets::GENERIC_PRESET_INDEX);
        let initial_prompt = presets::PRESETS[preset_index].prompt.to_owned();
        let initial_cursor = initial_prompt.chars().count();

        let status = if !inventory.ready() {
            format!(
                "Seed required — {}/2 core files missing in {}",
                inventory.missing_count(),
                inventory.root.display()
            )
        } else if snapshots.is_empty() {
            format!(
                "Ready (zero-Qwen presets OK) — take a shot in 3DFluxRefine -> {} (ALT+r rescan)",
                engine::common_flux_dir().display()
            )
        } else {
            format!(
                "Ready — {} snapshot(s) in {}",
                snapshots.len(),
                engine::common_flux_dir().display()
            )
        };

        let app = Self {
            snapshots,
            snapshot_idx: 0,
            selected_snapshot_extent,
            preset_index,
            prompt: initial_prompt,
            cursor: initial_cursor,
            input_width: std::cell::Cell::new(80),
            steps: 6,
            denoise_idx: 2, // 0.55 default -> 3/6 DiT steps
            warm_ram: true,
            igpu_attn: true,
            extra_ap_workers: 9,
            seed: 42,
            inventory,
            running: false,
            run_started: None,
            last_tick: Instant::now(),
            last_log_heartbeat: Instant::now(),
            progress: None,
            status,
            last_image: None,
            last_suggested_path: None,
            preview: ui4_preview::Ui4Preview::new(),
            cartridge_picker: None,
            rx: None,
            worker_handle: None,
        };
        app
    }

    fn selected_snapshot(&self) -> Option<&PathBuf> {
        self.snapshots.get(self.snapshot_idx)
    }

    fn refresh_selected_snapshot_extent(&mut self) {
        self.selected_snapshot_extent = self
            .selected_snapshot()
            .and_then(|path| engine::read_png_dimensions(path).ok());
    }

    fn denoise(&self) -> f32 {
        DENOISE_PRESETS[self.denoise_idx]
    }

    fn preview_selected_snapshot(&mut self) {
        let Some(path) = self.selected_snapshot().cloned() else {
            return;
        };
        match engine::load_png_rgb(&path) {
            Ok((iw, ih, rgb)) => {
                self.selected_snapshot_extent = Some((iw, ih));
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("snapshot");
                let _ = self.preview.present_rgb(
                    iw,
                    ih,
                    &format!("hflux · input {iw}x{ih} · {name}"),
                    &rgb,
                );
            }
            Err(err) => {
                self.status = format!("Snapshot preview err: {err}");
            }
        }
    }

    fn rescan_snapshots(&mut self) {
        let prev = self.selected_snapshot().cloned();
        self.snapshots = engine::list_3drf_snapshots();
        if let Some(prev) = prev {
            self.snapshot_idx = self
                .snapshots
                .iter()
                .position(|p| p == &prev)
                .unwrap_or(0);
        } else {
            self.snapshot_idx = 0;
        }
        self.status = if self.snapshots.is_empty() {
            format!("No PNG shots found in {}", engine::common_flux_dir().display())
        } else {
            format!(
                "Found {} shot(s) in {}",
                self.snapshots.len(),
                engine::common_flux_dir().display()
            )
        };
        self.refresh_selected_snapshot_extent();
        self.sync_preset_to_snapshot();
        self.preview_selected_snapshot();
    }

    fn sync_preset_to_snapshot(&mut self) {
        if let Some(name) = self
            .selected_snapshot()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
        {
            let idx = presets::match_animal_preset_index(name);
            self.preset_index = idx;
            self.prompt = presets::PRESETS[idx].prompt.to_owned();
            self.cursor = self.prompt.chars().count();
        }
    }

    fn save_last_image(&mut self) {
        let Some((w, h, rgb)) = self.last_image.clone() else {
            self.status = "No refined image to save yet".to_owned();
            return;
        };
        let preferred = self
            .last_suggested_path
            .clone()
            .unwrap_or_else(engine::next_output_path);
        match engine::save_rgb_png_no_overwrite(w, h, &rgb, &preferred) {
            Ok(saved) => {
                let s = saved.display().to_string();
                engine::log_event(&format!("manual save OK: {s}"));
                let title = format!("hflux · {w}x{h} · saved {s}");
                if let Err(err) = self.preview.present_rgb(w, h, &title, &rgb) {
                    engine::log_event(&format!("ui4 preview error after save: {err}"));
                }
                self.status = format!("Saved {s}");
            }
            Err(err) => {
                engine::log_event(&format!("manual save error: {err}"));
                self.status = format!("Save error: {err}");
            }
        }
    }

    fn save_cartridge(&mut self) {
        if self.running {
            self.status = "Wait for the current run before saving a cartridge".to_owned();
            return;
        }
        if self.prompt.trim().is_empty() {
            self.status = "Cannot save an empty prompt as a cartridge".to_owned();
            return;
        }
        let (width, height) = self
            .selected_snapshot_extent
            .unwrap_or(engine::DEFAULT_GENERATION_EXTENT);
        let cartridge = FluxCartridge {
            origin: "hflux".to_owned(),
            name: flux_cartridge::display_name(&self.prompt),
            prompt: self.prompt.trim().to_owned(),
            width,
            height,
            steps: self.steps as u32,
            seed: self.seed,
            denoise: Some(self.denoise()),
            igpu_attn: self.igpu_attn,
            extra_ap_workers: self.extra_ap_workers as u32,
        };
        match flux_cartridge::save(&cartridge) {
            Ok(path) => {
                engine::log_event(&format!("saved cartridge: {}", path.display()));
                self.status = format!("Saved cartridge {}", path.display());
            }
            Err(err) => {
                engine::log_event(&format!("cartridge save error: {err}"));
                self.status = format!("Cartridge save error: {err}");
            }
        }
    }

    fn open_cartridges(&mut self) {
        if self.running {
            self.status = "Wait for the current run before choosing a cartridge".to_owned();
            return;
        }
        match flux_cartridge::scan() {
            Ok(scan) => {
                let skipped = scan.skipped;
                let count = scan.entries.len();
                self.cartridge_picker = Some(CartridgePicker {
                    entries: scan.entries,
                    selected: 0,
                });
                self.status = if count == 0 {
                    format!(
                        "No FLUX cartridges in {} ({skipped} invalid skipped)",
                        flux_cartridge::cartridge_dir().display()
                    )
                } else {
                    format!("Choose from {count} cartridge(s)")
                };
            }
            Err(err) => self.status = format!("Cartridge scan error: {err}"),
        }
    }

    fn run_selected_cartridge(&mut self) {
        let selected = self
            .cartridge_picker
            .as_ref()
            .and_then(|picker| picker.entries.get(picker.selected))
            .cloned();
        let Some(entry) = selected else {
            return;
        };
        let CartridgeEntry { path, cartridge } = entry;
        self.prompt = cartridge.prompt.trim().to_owned();
        self.cursor = self.prompt.chars().count();
        self.steps = (cartridge.steps as usize).clamp(4, 12);
        if let Some(denoise) = cartridge.denoise {
            self.denoise_idx = DENOISE_PRESETS
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    (**a - denoise)
                        .abs()
                        .total_cmp(&(**b - denoise).abs())
                })
                .map(|(index, _)| index)
                .unwrap_or(self.denoise_idx);
        }
        self.seed = cartridge.seed;
        self.igpu_attn = cartridge.igpu_attn;
        self.extra_ap_workers = (cartridge.extra_ap_workers as usize).clamp(3, 15);
        self.cartridge_picker = None;
        self.status = format!("Running cartridge {}", path.display());
        self.submit();
    }

    fn submit(&mut self) {
        if self.running || self.prompt.trim().is_empty() {
            return;
        }
        let extent = if self.selected_snapshot().is_some() {
            match self.selected_snapshot_extent {
                Some(extent) => extent,
                None => {
                    self.status = "Selected snapshot PNG header is unreadable".to_owned();
                    return;
                }
            }
        } else {
            engine::DEFAULT_GENERATION_EXTENT
        };
        if let Err(reason) = engine::validate_generation_extent(extent.0, extent.1) {
            self.status = reason;
            return;
        }
        self.inventory = engine::inspect_models();
        let cfg = GenerationConfig {
            prompt: self.prompt.trim().to_owned(),
            width: extent.0,
            height: extent.1,
            steps: self.steps,
            denoise: self.denoise(),
            init_image: self.selected_snapshot().cloned(),
            low_ram: false,
            warm_ram: self.warm_ram,
            igpu_attn: self.igpu_attn,
            txt_trim: true,
            extra_ap_workers: self.extra_ap_workers,
            seed: self.seed,
        };
        self.last_suggested_path = Some(engine::refined_output_path(
            cfg.init_image.as_deref(),
            cfg.denoise,
            cfg.seed,
        ));
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.running = true;
        let now = Instant::now();
        self.run_started = Some(now);
        self.last_tick = now;
        self.last_log_heartbeat = now;
        self.progress = Some(StageProgress {
            stage: 0,
            total_stages: 4,
            percent: 2,
            label: "Initializing Half-FLUX (3D-to-latent)...".to_owned(),
        });
        self.status = "Refining...".to_owned();

        let spawn_res = thread::Builder::new()
            .name("hflux-infer".to_owned())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let tx_prog = tx.clone();
                let tx_prev = tx.clone();
                let result = engine::run_generation(
                    &cfg,
                    move |stage| {
                        let _ = tx_prog.send(WorkerEvent::Progress(stage));
                    },
                    move |frame| {
                        let _ = tx_prev.send(WorkerEvent::Preview(frame));
                    },
                );
                let _ = tx.send(WorkerEvent::Finished(result));
            });
        match spawn_res {
            Ok(handle) => {
                self.worker_handle = Some(handle);
            }
            Err(err) => {
                self.running = false;
                self.run_started = None;
                self.rx = None;
                self.status = format!("Error spawning worker: {err}");
            }
        }
    }

    fn poll_worker(&mut self) -> bool {
        let Some(rx) = &self.rx else {
            return false;
        };
        let mut changed = false;
        while let Ok(ev) = rx.try_recv() {
            changed = true;
            match ev {
                WorkerEvent::Progress(stage) => {
                    self.status = stage.label.clone();
                    self.progress = Some(stage);
                }
                WorkerEvent::Preview(frame) => {
                    if let Err(err) =
                        self.preview
                            .present_rgb(frame.width, frame.height, &frame.title, &frame.rgb)
                    {
                        engine::log_event(&format!("ui4 preview error: {err}"));
                    }
                    if frame.is_final {
                        self.last_image = Some((frame.width, frame.height, frame.rgb));
                    }
                }
                WorkerEvent::Finished(Ok(outcome)) => {
                    self.running = false;
                    self.run_started = None;
                    self.last_suggested_path = Some(outcome.output_path);
                    self.status = outcome.status_note;
                }
                WorkerEvent::Finished(Err(err)) => {
                    self.running = false;
                    self.run_started = None;
                    engine::log_event(&format!("run error: {err}"));
                    self.progress = None;
                    self.status = format!("Error: {err}");
                }
            }
        }
        if !self.running {
            self.rx = None;
            if let Some(handle) = self.worker_handle.take() {
                let _ = handle.join();
            }
        }
        changed
    }

    fn stop_worker_cleanly(&mut self) {
        if self.worker_handle.is_some() {
            engine::request_cancel();
            if let Some(handle) = self.worker_handle.take() {
                let _ = handle.join();
            }
            self.running = false;
            self.rx = None;
        }
    }
}

struct ScreenGuard;
impl ScreenGuard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste, Hide)?;
        Ok(Self)
    }
}
impl Drop for ScreenGuard {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = execute!(out, DisableBracketedPaste, Show, LeaveAlternateScreen);
        let _ = out.flush();
        let _ = terminal::disable_raw_mode();
    }
}

fn main() {
    #[cfg(not(target_os = "trueos"))]
    {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == "--bake-presets") {
            let out = args
                .windows(2)
                .find(|w| w[0] == "--out")
                .map(|w| PathBuf::from(&w[1]))
                .unwrap_or_else(|| PathBuf::from("assets/preset_embeds.bin"));
            if let Err(err) = run_bake_presets(&out) {
                eprintln!("hflux bake-presets error: {err}");
                std::process::exit(1);
            }
            return;
        }
        if args.iter().any(|a| a == "--smoke") {
            let init = args
                .windows(2)
                .find(|w| w[0] == "--init")
                .map(|w| PathBuf::from(&w[1]));
            let preset_idx = args
                .windows(2)
                .find(|w| w[0] == "--preset")
                .and_then(|w| w[1].parse::<usize>().ok())
                .unwrap_or(0)
                .min(presets::PRESETS.len() - 1);
            let denoise = args
                .windows(2)
                .find(|w| w[0] == "--denoise")
                .and_then(|w| w[1].parse::<f32>().ok())
                .unwrap_or(0.55);
            let steps = args
                .windows(2)
                .find(|w| w[0] == "--steps")
                .and_then(|w| w[1].parse::<usize>().ok())
                .unwrap_or(6);
            if let Err(err) = run_smoke(init, preset_idx, denoise, steps) {
                eprintln!("hflux smoke error: {err}");
                std::process::exit(1);
            }
            return;
        }
    }
    if let Err(err) = run() {
        engine::log_event(&format!("fatal error: {err}"));
        eprintln!("hflux: {err}");
        std::process::exit(1);
    }
}

#[cfg(all(not(target_os = "trueos"), feature = "candle-cpu"))]
fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127;
    let mant = bits & 0x007f_ffff;
    if exp > 15 {
        sign | 0x7c00
    } else if exp >= -14 {
        let e = ((exp + 15) as u16) << 10;
        let m = ((mant + 0x1000) >> 13) as u16;
        let out = sign | e.wrapping_add(m);
        out
    } else if exp >= -24 {
        let m = (mant | 0x0080_0000) >> (1 - (exp + 14));
        sign | ((m + 0x1000) >> 13) as u16
    } else {
        sign
    }
}

#[cfg(all(not(target_os = "trueos"), feature = "candle-cpu"))]
fn run_bake_presets(out_path: &std::path::Path) -> Result<(), String> {
    use candle_core::Device;
    use candle_transformers::models::flux;
    use std::fs;
    use tokenizers::Tokenizer;

    let model_dir = engine::model_root();
    let tok_path = model_dir.join("klein4b/tokenizer.json");
    let qwen_path = model_dir.join("klein4b/Qwen3-4B-Q8_0.gguf");
    eprintln!("Baking {} presets from {}", presets::PRESETS.len(), model_dir.display());
    let tok = Tokenizer::from_file(&tok_path)
        .map_err(|e| format!("tokenizer {}: {e}", tok_path.display()))?;
    let mut file = fs::File::open(&qwen_path)
        .map_err(|e| format!("open {}: {e}", qwen_path.display()))?;
    let device = Device::Cpu;
    let max_layer = *flux::klein::QWEN3_OUTPUT_LAYERS.iter().max().unwrap_or(&27);
    let qwen3 = flux::klein::Qwen3Encoder::from_gguf_reader_with_progress(
        &mut file,
        max_layer,
        &device,
        |_, _, _| {},
    )
    .map_err(|e| format!("Qwen3 load: {e}"))?;

    let mut blob = Vec::new();
    blob.extend_from_slice(b"HFP1");
    blob.extend_from_slice(&(presets::PRESETS.len() as u32).to_le_bytes());

    for preset in presets::PRESETS {
        let formatted = flux::klein::format_klein_prompt(preset.prompt);
        let enc = tok
            .encode(formatted.as_str(), false)
            .map_err(|e| format!("encode {}: {e}", preset.tag))?;
        let raw_ids = enc.get_ids();
        let real_len = raw_ids.len().min(flux::klein::QWEN3_MAX_SEQ_LEN).max(1);
        let input_ids = raw_ids[..real_len].to_vec();
        let attention_mask = vec![1u8; real_len];
        let out = qwen3
            .encode_hidden_states(
                &input_ids,
                &attention_mask,
                &flux::klein::QWEN3_OUTPUT_LAYERS,
                |_, _| {},
            )
            .map_err(|e| format!("Qwen3 fwd {}: {e}", preset.tag))?;
        let (_b, seq_len, dim) = out.dims3().map_err(|e| format!("dims: {e}"))?;
        let flat = out
            .flatten_all()
            .and_then(|t| t.to_vec1::<f32>())
            .map_err(|e| format!("to_vec1: {e}"))?;

        let pbytes = preset.prompt.as_bytes();
        blob.extend_from_slice(&(pbytes.len() as u16).to_le_bytes());
        blob.extend_from_slice(pbytes);
        blob.extend_from_slice(&(seq_len as u32).to_le_bytes());
        blob.extend_from_slice(&(dim as u32).to_le_bytes());
        for v in flat {
            blob.extend_from_slice(&f32_to_f16_bits(v).to_le_bytes());
        }
        eprintln!("  baked {:<15} seq_len={seq_len} dim={dim}", preset.tag);
    }

    if let Some(parent) = out_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(out_path, &blob).map_err(|e| format!("write {}: {e}", out_path.display()))?;
    eprintln!("Wrote {} ({} bytes)", out_path.display(), blob.len());
    Ok(())
}

#[cfg(all(not(target_os = "trueos"), not(feature = "candle-cpu")))]
fn run_bake_presets(_out_path: &std::path::Path) -> Result<(), String> {
    Err("bake-presets requires candle-cpu".to_owned())
}

#[cfg(not(target_os = "trueos"))]
fn run_smoke(
    init_image: Option<PathBuf>,
    preset_idx: usize,
    denoise: f32,
    steps: usize,
) -> Result<(), String> {
    let (width, height) = match init_image.as_deref() {
        Some(path) => {
            let extent = engine::read_png_dimensions(path)?;
            engine::validate_generation_extent(extent.0, extent.1)?;
            extent
        }
        None => engine::DEFAULT_GENERATION_EXTENT,
    };
    let cfg = GenerationConfig {
        prompt: presets::PRESETS[preset_idx].prompt.to_owned(),
        width,
        height,
        steps,
        denoise,
        init_image,
        low_ram: false,
        warm_ram: true,
        igpu_attn: false,
        txt_trim: true,
        extra_ap_workers: 3,
        seed: 42,
    };
    let active = active_step_count(cfg.steps, cfg.denoise);
    eprintln!(
        "=== hflux smoke ({width}x{height}, preset={}, steps={active}/{}, denoise={:.2}, init={:?}) ===",
        presets::PRESETS[preset_idx].tag,
        cfg.steps,
        cfg.denoise,
        cfg.init_image
    );
    let started = Instant::now();
    let out = engine::run_generation(
        &cfg,
        |p| eprintln!("[{}/{} {:>3}%] {}", p.stage, p.total_stages, p.percent, p.label),
        |f| eprintln!("  preview: {} ({}x{})", f.title, f.width, f.height),
    )?;
    eprintln!(
        "hflux smoke OK in {:.2}s -> {}",
        started.elapsed().as_secs_f32(),
        out.output_path.display()
    );
    engine::clear_warm_cache();
    Ok(())
}

fn run() -> io::Result<()> {
    #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
    let mut lease = trueos::vshell::terminal_initial_lease()
        .map_err(|e| io::Error::other(e.to_string()))?;

    let mut app = App::new();

    loop {
        let park = (|| -> io::Result<bool> {
            let _guard = ScreenGuard::enter()?;
            let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
            terminal.clear()?;
            terminal.draw(|f| render(f, &app))?;

            #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
            lease
                .acknowledge_ready()
                .map_err(|e| io::Error::other(e.to_string()))?;
            app.preview_selected_snapshot();

            interact(&mut terminal, &mut app)
        })();

        #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
        let release = lease.release_to_shell();

        let should_park = park?;
        app.preview.close();
        #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
        let ticket = release.map_err(|e| io::Error::other(e.to_string()))?;
        #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
        if should_park {
            lease = ticket
                .wait_for_reentry()
                .map_err(|e| io::Error::other(e.to_string()))?;
            continue;
        }
        #[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
        let _ = should_park;
        app.stop_worker_cleanly();
        engine::shutdown();
        return Ok(());
    }
}

fn interact(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> io::Result<bool> {
    let mut dirty = true;
    loop {
        if app.poll_worker() {
            dirty = true;
        }
        if app.preview.poll_save_requested() {
            app.save_last_image();
            dirty = true;
        }
        if app.running && app.last_tick.elapsed() >= Duration::from_secs(1) {
            app.last_tick = Instant::now();
            dirty = true;
            if app.last_log_heartbeat.elapsed() >= Duration::from_secs(10) {
                app.last_log_heartbeat = Instant::now();
                let elapsed_s = app.run_started.map(|t| t.elapsed().as_secs()).unwrap_or(0);
                let label = app
                    .progress
                    .as_ref()
                    .map(|p| p.label.as_str())
                    .unwrap_or(app.status.as_str());
                engine::log_event(&format!("heartbeat elapsed={elapsed_s}s {label}"));
            }
        }
        if dirty {
            terminal.draw(|f| render(f, app))?;
            dirty = false;
        }
        if event::poll(Duration::from_millis(60))? {
            match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    dirty = true;
                    if app.cartridge_picker.is_some() {
                        match key.code {
                            KeyCode::Esc => {
                                app.cartridge_picker = None;
                                app.status = "Cartridge selection closed".to_owned();
                            }
                            KeyCode::Up => {
                                if let Some(picker) = app.cartridge_picker.as_mut()
                                    && !picker.entries.is_empty()
                                {
                                    picker.selected = if picker.selected == 0 {
                                        picker.entries.len() - 1
                                    } else {
                                        picker.selected - 1
                                    };
                                }
                            }
                            KeyCode::Down => {
                                if let Some(picker) = app.cartridge_picker.as_mut()
                                    && !picker.entries.is_empty()
                                {
                                    picker.selected = (picker.selected + 1) % picker.entries.len();
                                }
                            }
                            KeyCode::Enter => app.run_selected_cartridge(),
                            _ => {}
                        }
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('q'))
                    {
                        return Ok(false);
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('s')
                    {
                        app.save_last_image();
                        dirty = true;
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::ALT) {
                        match key.code {
                            KeyCode::Char('q') => return Ok(false),
                            KeyCode::Char('r') => app.rescan_snapshots(),
                            KeyCode::Char('i') => {
                                if !app.snapshots.is_empty() {
                                    app.snapshot_idx = (app.snapshot_idx + 1) % app.snapshots.len();
                                    app.refresh_selected_snapshot_extent();
                                    app.sync_preset_to_snapshot();
                                    app.preview_selected_snapshot();
                                } else {
                                    app.rescan_snapshots();
                                }
                            }
                            KeyCode::Char('d') => {
                                app.denoise_idx = (app.denoise_idx + 1) % DENOISE_PRESETS.len();
                            }
                            KeyCode::Char('g') => {
                                app.igpu_attn = !app.igpu_attn;
                            }
                            KeyCode::Char('+') | KeyCode::Char('=') => {
                                app.steps = (app.steps + 1).min(12);
                            }
                            KeyCode::Char('-') => {
                                app.steps = app.steps.saturating_sub(1).max(4);
                            }
                            KeyCode::Char('s') => {
                                app.seed = app.seed.wrapping_add(1);
                            }
                            KeyCode::Char('e') => {
                                app.preset_index = (app.preset_index + 1) % presets::PRESETS.len();
                                app.prompt = presets::PRESETS[app.preset_index].prompt.to_owned();
                                app.cursor = app.prompt.chars().count();
                            }
                            KeyCode::Char('c') => app.save_cartridge(),
                            KeyCode::Char('o') => app.open_cartridges(),
                            _ => {}
                        }
                    } else {
                        match key.code {
                            KeyCode::F(10) => return Ok(true),
                            KeyCode::Esc => return Ok(false),
                            KeyCode::Up => {
                                let w = app.input_width.get().max(1) as usize;
                                app.cursor = app.cursor.saturating_sub(w);
                            }
                            KeyCode::Down => {
                                let w = app.input_width.get().max(1) as usize;
                                let len = app.prompt.chars().count();
                                app.cursor = (app.cursor + w).min(len);
                            }
                            KeyCode::Left => {
                                app.cursor = app.cursor.saturating_sub(1);
                            }
                            KeyCode::Right => {
                                let len = app.prompt.chars().count();
                                app.cursor = (app.cursor + 1).min(len);
                            }
                            KeyCode::Home => app.cursor = 0,
                            KeyCode::End => app.cursor = app.prompt.chars().count(),
                            KeyCode::Enter => app.submit(),
                            KeyCode::Backspace => {
                                if app.cursor > 0 {
                                    let idx = char_to_byte_idx(&app.prompt, app.cursor - 1);
                                    app.prompt.remove(idx);
                                    app.cursor -= 1;
                                }
                            }
                            KeyCode::Delete => {
                                if app.cursor < app.prompt.chars().count() {
                                    let idx = char_to_byte_idx(&app.prompt, app.cursor);
                                    app.prompt.remove(idx);
                                }
                            }
                            KeyCode::Char(c) => {
                                let idx = char_to_byte_idx(&app.prompt, app.cursor);
                                app.prompt.insert(idx, c);
                                app.cursor += 1;
                            }
                            _ => {}
                        }
                    }
                }
                Event::Paste(text) => {
                    let idx = char_to_byte_idx(&app.prompt, app.cursor);
                    app.prompt.insert_str(idx, &text);
                    app.cursor += text.chars().count();
                    dirty = true;
                }
                Event::Resize(_, _) => {
                    terminal.clear()?;
                    dirty = true;
                }
                _ => {}
            }
        }
    }
}

fn render(frame: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            Constraint::Length(5),
            Constraint::Min(4),
            Constraint::Length(3),
            Constraint::Length(5),
        ])
        .split(frame.area());

    let shot_name = app
        .selected_snapshot()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str());
    let shot_label = match (shot_name, app.selected_snapshot_extent) {
        (Some(name), Some((width, height))) => format!("{name} ({width}x{height})"),
        (Some(name), None) => name.to_owned(),
        (None, _) => "<none — take shot in 3DFluxRefine>".to_owned(),
    };
    let active_steps = active_step_count(app.steps, app.denoise());

    let settings = vec![
        Line::from(format!(
            " Shot [{}/{}] {:<34} [i] Next  [r] Rescan",
            if app.snapshots.is_empty() {
                0
            } else {
                app.snapshot_idx + 1
            },
            app.snapshots.len(),
            shot_label,
        )),
        Line::from(format!(
            " Denoise {:.2} ({active_steps}/{} steps) [d]  |  Steps {:>2} [+/-]  |  Seed {:<3} [s]",
            app.denoise(),
            app.steps,
            app.steps,
            app.seed,
        )),
        Line::from(format!(
            " iGPU {:<3} [g]  |  Preset {:<14} [e]  |  Cartridge save [c]  open [o]",
            if app.igpu_attn { "ON" } else { "OFF" },
            presets::PRESETS[app.preset_index].tag,
        )),
    ];
    frame.render_widget(
        Paragraph::new(settings).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" hflux — Half-FLUX 3D Refiner   ALT + [key] · Ctrl+S save · F10 park "),
        ),
        chunks[0],
    );

    let input_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" Prompt (presets = zero-Qwen instant, Enter to refine) ");
    let input_inner = input_block.inner(chunks[1]);
    app.input_width.set(input_inner.width);
    frame.render_widget(
        Paragraph::new(app.prompt.as_str())
            .wrap(Wrap { trim: false })
            .block(input_block),
        chunks[1],
    );
    if input_inner.width > 0 && input_inner.height > 0 {
        let cursor = app.cursor.min(app.prompt.chars().count()) as u16;
        let col = cursor % input_inner.width;
        let row = (cursor / input_inner.width).min(input_inner.height - 1);
        frame.set_cursor_position((input_inner.x + col, input_inner.y + row));
    }

    let elapsed_suffix = app
        .run_started
        .filter(|_| app.running)
        .map(|t| {
            let s = t.elapsed().as_secs();
            format!(" [{:02}:{:02}]", s / 60, s % 60)
        })
        .unwrap_or_default();
    let (pct, gauge_label) = match &app.progress {
        Some(p) => (
            p.percent.min(100),
            format!("[{}/{}] {}{}", p.stage, p.total_stages, p.label, elapsed_suffix),
        ),
        None => (0, app.status.clone()),
    };
    let (cpu_fb, gpu_fb) = engine::fallback_tiers();
    let prog_title = format!(" Progress · CPU{cpu_fb} GPU{gpu_fb} ");
    let prog_border_style = if cpu_fb == 0 && gpu_fb == 0 {
        Style::default().fg(Color::Green)
    } else {
        Style::default().fg(Color::Yellow)
    };
    frame.render_widget(
        Gauge::default()
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(prog_border_style)
                    .title(prog_title),
            )
            .gauge_style(Style::default().fg(Color::Green))
            .percent(pct)
            .label(gauge_label),
        chunks[2],
    );

    let mut inv_lines = vec![Line::from(vec![
        Span::styled("Models: ", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(app.inventory.root.display().to_string()),
        Span::raw("   Bridge: "),
        Span::raw(engine::common_flux_dir().display().to_string()),
    ])];
    for asset in &app.inventory.assets {
        let marker = if asset.present { "[OK]" } else { "[MISSING]" };
        let color = if asset.present { Color::Green } else { Color::Red };
        inv_lines.push(Line::from(vec![
            Span::styled(format!(" {marker:<9} "), Style::default().fg(color)),
            Span::raw(format!("{:<35} ({})", asset.rel_path, asset.approx_size)),
        ]));
    }
    frame.render_widget(
        Paragraph::new(inv_lines).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Required Seedfiles "),
        ),
        chunks[3],
    );

    if let Some(picker) = &app.cartridge_picker {
        render_cartridge_picker(frame, picker);
    }
}

fn render_cartridge_picker(frame: &mut Frame, picker: &CartridgePicker) {
    let area = frame.area();
    let width = area.width.saturating_sub(4).min(88);
    let height = area.height.saturating_sub(4).min(18);
    let rect = Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title_top(" FLUX.2 Cartridges · choose guided-input settings ")
        .title_bottom(Line::from(" Up/Down select  Enter run on current shot  Esc close ").centered());
    let inner = block.inner(rect);
    if inner.height == 0 || inner.width == 0 {
        frame.render_widget(block, rect);
        return;
    }
    let lines = if picker.entries.is_empty() {
        vec![Line::from(format!(
            " No cartridges in {}",
            flux_cartridge::cartridge_dir().display()
        ))]
    } else {
        let visible = inner.height as usize;
        let start = picker
            .selected
            .saturating_sub(visible.saturating_sub(1))
            .min(picker.entries.len().saturating_sub(visible));
        picker
            .entries
            .iter()
            .enumerate()
            .skip(start)
            .take(visible)
            .map(|(index, entry)| {
                let cartridge = &entry.cartridge;
                let denoise = cartridge
                    .denoise
                    .map(|value| format!("{value:.2}"))
                    .unwrap_or_else(|| "auto".to_owned());
                let text = format!(
                    " {} {:<40} {:<5} d={} {} steps · seed {}",
                    if index == picker.selected { ">" } else { " " },
                    cartridge.name,
                    cartridge.origin,
                    denoise,
                    cartridge.steps,
                    cartridge.seed,
                );
                if index == picker.selected {
                    Line::from(Span::styled(
                        text,
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ))
                } else {
                    Line::from(text)
                }
            })
            .collect()
    };
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}
