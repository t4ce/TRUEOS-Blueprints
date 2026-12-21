mod engine;
mod qwen3_tok;
mod ui4_preview;

use crossterm::{
    cursor::{Hide, Show},
    event::{
        self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind,
        KeyModifiers,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use engine::{GenerationConfig, ModelInventory, Resolution, StageProgress};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Gauge, Paragraph, Wrap},
};
use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const PRESET_PROMPTS: &[&str] = &[
    "A rusty robot walking on a sunlit beach, cinematic 35mm photography",
    "Isometric voxel workshop with glowing VNNI server racks and copper pipes",
    "Minimalist architectural concrete atrium with dramatic morning light shafts",
    "Retro-futuristic CRT workstation running an operating system kernel debugger",
    "Botanical glasshouse in rain, moody emerald lighting, high detail",
    "A Buffet with all sorts of tasty dishes, elegantly arranged on a wooden grand table",
];

enum WorkerEvent {
    Progress(StageProgress),
    Preview(engine::PreviewFrame),
    Finished(Result<engine::GenerationOutcome, String>),
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(idx, _)| idx)
        .unwrap_or(s.len())
}

struct App {
    preset_index: usize,
    prompt: String,
    cursor: usize,
    input_width: std::cell::Cell<u16>,
    resolution: Resolution,
    steps: usize,
    warm_ram: bool,
    igpu_attn: bool,
    txt_trim: bool,
    extra_ap_workers: usize,
    seed: u64,
    inventory: ModelInventory,
    running: bool,
    run_started: Option<Instant>,
    last_tick: Instant,
    last_log_heartbeat: Instant,
    progress: Option<StageProgress>,
    status: String,
    last_output: Option<String>,
    last_image: Option<(u32, u32, Vec<u8>)>,
    last_suggested_path: Option<std::path::PathBuf>,
    preview: ui4_preview::Ui4Preview,
    rx: Option<Receiver<WorkerEvent>>,
    worker_handle: Option<thread::JoinHandle<()>>,
}

impl App {
    fn new() -> Self {
        let inventory = engine::inspect_models();
        let status = if inventory.ready() {
            format!(
                "Ready — all {} FLUX.2 [klein] 4B assets found",
                inventory.assets.len()
            )
        } else {
            format!(
                "Seed required — {}/{} assets missing in {}",
                inventory.missing_count(),
                inventory.assets.len(),
                inventory.root.display()
            )
        };
        let initial_prompt = PRESET_PROMPTS[0].to_owned();
        let initial_cursor = initial_prompt.chars().count();
        Self {
            preset_index: 0,
            prompt: initial_prompt,
            cursor: initial_cursor,
            input_width: std::cell::Cell::new(80),
            resolution: Resolution::Square512,
            steps: 4,
            warm_ram: true,
            igpu_attn: true,
            txt_trim: true,
            extra_ap_workers: 9,
            seed: 42,
            inventory,
            running: false,
            run_started: None,
            last_tick: Instant::now(),
            last_log_heartbeat: Instant::now(),
            progress: None,
            status,
            last_output: None,
            last_image: None,
            last_suggested_path: None,
            preview: ui4_preview::Ui4Preview::new(),
            rx: None,
            worker_handle: None,
        }
    }

    fn save_last_image(&mut self) {
        let Some((w, h, ref rgb)) = self.last_image else {
            self.status = "No final image to save yet".to_owned();
            return;
        };
        let preferred = self
            .last_suggested_path
            .clone()
            .unwrap_or_else(engine::next_output_path);
        match engine::save_rgb_png_no_overwrite(w, h, rgb, &preferred) {
            Ok(saved) => {
                let s = saved.display().to_string();
                engine::log_event(&format!("manual save OK: {s}"));
                self.last_output = Some(s.clone());
                self.status = format!("Saved {s}");
            }
            Err(err) => {
                engine::log_event(&format!("manual save error: {err}"));
                self.status = format!("Save error: {err}");
            }
        }
    }

    fn refresh_inventory(&mut self) {
        self.inventory = engine::inspect_models();
    }

    fn submit(&mut self) {
        if self.running || self.prompt.trim().is_empty() {
            return;
        }
        self.refresh_inventory();
        let cfg = GenerationConfig {
            prompt: self.prompt.trim().to_owned(),
            resolution: self.resolution,
            steps: self.steps,
            low_ram: false,
            warm_ram: self.warm_ram,
            igpu_attn: self.igpu_attn,
            txt_trim: self.txt_trim,
            extra_ap_workers: self.extra_ap_workers,
            seed: self.seed,
        };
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
            label: "Initializing FLUX.2 [klein] 4B pipeline...".to_owned(),
        });
        self.status = "Generating...".to_owned();
        let (pw, ph) = self.resolution.dims();
        if let Err(err) =
            self.preview
                .reset_white(pw as u32, ph as u32, "FLUX.2 [klein] 4B — Generating...")
        {
            engine::log_event(&format!("ui4 preview error: {err}"));
        }

        let spawn_res = thread::Builder::new()
            .name("flux-infer".to_owned())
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
                        self.last_suggested_path = Some(engine::next_output_path());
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

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            *s
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.as_str()
        } else {
            "<non-string panic payload>"
        };
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_owned());
        engine::log_event(&format!("PANIC: {msg} at {loc}"));
        default_hook(info);
    }));
}

fn main() {
    install_panic_hook();
    #[cfg(not(target_os = "trueos"))]
    if std::env::args().any(|a| a == "--smoke") {
        if let Err(err) = run_smoke() {
            eprintln!("flux smoke error: {err}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(err) = run() {
        engine::log_event(&format!("fatal error: {err}"));
        eprintln!("flux: {err}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "trueos"))]
fn run_smoke() -> Result<(), String> {
    let cfg1 = GenerationConfig {
        prompt: PRESET_PROMPTS[0].to_owned(),
        resolution: Resolution::Square256,
        steps: 4,
        low_ram: false,
        warm_ram: true,
        igpu_attn: false,
        txt_trim: true,
        extra_ap_workers: 3,
        seed: 42,
    };
    eprintln!("=== Smoke run 1 (cold, prompt 0, 256x256, warm_ram=true, low_ram=false) ===");
    let out1 = engine::run_generation(
        &cfg1,
        |p| eprintln!("[{}/{} {:>3}%] {}", p.stage, p.total_stages, p.percent, p.label),
        |f| eprintln!("  preview: {} ({}x{})", f.title, f.width, f.height),
    )?;
    eprintln!("Smoke run 1 OK: {}", out1.output_path.display());

    let cfg2 = GenerationConfig {
        prompt: PRESET_PROMPTS[2].to_owned(),
        resolution: Resolution::Square256,
        steps: 4,
        low_ram: false,
        warm_ram: true,
        igpu_attn: false,
        txt_trim: true,
        extra_ap_workers: 3,
        seed: 43,
    };
    eprintln!("=== Smoke run 2 (warm, prompt 2, 256x256) ===");
    let out2 = engine::run_generation(
        &cfg2,
        |p| eprintln!("[{}/{} {:>3}%] {}", p.stage, p.total_stages, p.percent, p.label),
        |f| eprintln!("  preview: {} ({}x{})", f.title, f.width, f.height),
    )?;
    eprintln!("Smoke run 2 OK: {}", out2.output_path.display());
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

            interact(&mut terminal, &mut app)
        })();

        #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
        let ticket = lease
            .release_to_shell()
            .map_err(|e| io::Error::other(e.to_string()))?;

        let should_park = park?;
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
        app.preview.close();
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
                let elapsed_s = app
                    .run_started
                    .map(|t| t.elapsed().as_secs())
                    .unwrap_or(0);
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
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('q'))
                    {
                        return Ok(false);
                    }
                    if key.modifiers.contains(KeyModifiers::ALT) {
                        match key.code {
                            KeyCode::Char('q') => return Ok(false),
                            KeyCode::Char('r') => app.resolution = app.resolution.next(),
                            KeyCode::Char('g') => {
                                app.igpu_attn = !app.igpu_attn;
                            }
                            KeyCode::Char('t') => {
                                app.txt_trim = !app.txt_trim;
                            }
                            KeyCode::Char('a') => {
                                app.extra_ap_workers = if app.extra_ap_workers >= 15 {
                                    3
                                } else {
                                    app.extra_ap_workers + 3
                                };
                            }
                            KeyCode::Char('w') => {
                                app.warm_ram = !app.warm_ram;
                                if !app.warm_ram && !app.running {
                                    engine::clear_warm_cache();
                                    app.status = "Warm RAM cache cleared".to_owned();
                                }
                            }
                            KeyCode::Char('+') | KeyCode::Char('=') => {
                                app.steps = (app.steps + 1).min(16);
                            }
                            KeyCode::Char('-') => {
                                app.steps = app.steps.saturating_sub(1).max(1);
                            }
                            KeyCode::Char('s') => {
                                app.seed = app.seed.wrapping_add(1);
                            }
                            KeyCode::Char('e') => {
                                app.preset_index = (app.preset_index + 1) % PRESET_PROMPTS.len();
                                app.prompt = PRESET_PROMPTS[app.preset_index].to_owned();
                                app.cursor = app.prompt.chars().count();
                            }
                            _ => {}
                        }
                    } else {
                        match key.code {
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
                            KeyCode::Home => {
                                app.cursor = 0;
                            }
                            KeyCode::End => {
                                app.cursor = app.prompt.chars().count();
                            }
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
            Constraint::Length(4),
            Constraint::Min(5),
            Constraint::Length(3),
            Constraint::Length(6),
        ])
        .split(frame.area());

    let settings = vec![
        Line::from(format!(
            " iGPU  {:<3}       [g]  |  TxtTrim {:<3}  [t]  |  AP  {:>2}  [a]  |  Warm {:<3} [w]  |  Example [e]",
            if app.igpu_attn { "ON" } else { "OFF" },
            if app.txt_trim { "ON" } else { "OFF" },
            app.extra_ap_workers,
            if app.warm_ram { "ON" } else { "OFF" },
        )),
        Line::from(format!(
            " Res   {:<7}   [r]  |  Steps  {:>2}  [+/-]  |  Seed {:<2} [s]  |  Quit     [q]",
            app.resolution.label(),
            app.steps,
            app.seed,
        )),
    ];
    frame.render_widget(
        Paragraph::new(settings).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" FLUX.2   ALT + [key] "),
        ),
        chunks[0],
    );

    let input_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" Active Prompt (Enter to run) ");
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
        Span::styled("Models root: ", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(app.inventory.root.display().to_string()),
        Span::raw("   Status: "),
        Span::raw(app.status.as_str()),
    ])];
    for asset in &app.inventory.assets {
        let marker = if asset.present { "[OK]" } else { "[MISSING]" };
        let color = if asset.present {
            Color::Green
        } else {
            Color::Red
        };
        inv_lines.push(Line::from(vec![
            Span::styled(format!(" {marker:<9} "), Style::default().fg(color)),
            Span::raw(format!("{:<35} ({})", asset.rel_path, asset.approx_size)),
        ]));
    }
    frame.render_widget(
        Paragraph::new(inv_lines).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Offline Model Inventory "),
        ),
        chunks[3],
    );
}
