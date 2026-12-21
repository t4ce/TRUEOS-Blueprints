mod engine;
mod igpu_wgpu;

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

const THREAD_PRESETS: &[usize] = &[10, 16, 24, 32];

enum WorkerEvent {
    Progress(StageProgress),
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
    cpu_threads: usize,
    seed: u64,
    adapter_label: String,
    inventory: ModelInventory,
    running: bool,
    run_started: Option<Instant>,
    last_tick: Instant,
    progress: Option<StageProgress>,
    status: String,
    last_timings: Option<String>,
    rx: Option<Receiver<WorkerEvent>>,
    worker_handle: Option<thread::JoinHandle<()>>,
}

impl App {
    fn new() -> Self {
        let inventory = engine::inspect_models();
        let adapter_label = igpu_wgpu::adapter_label();
        let status = if inventory.ready() {
            format!(
                "Ready — all {} FLUX.2 [klein] 4B assets found",
                inventory.assets.len()
            )
        } else {
            format!(
                "Models missing ({}/{}) in {}",
                inventory.missing_count(),
                inventory.assets.len(),
                inventory.root.display()
            )
        };
        let initial_prompt = PRESET_PROMPTS[0].to_owned();
        let initial_cursor = initial_prompt.chars().count();
        let avail = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(10);
        let default_threads = avail.min(24);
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
            cpu_threads: default_threads,
            seed: 42,
            adapter_label,
            inventory,
            running: false,
            run_started: None,
            last_tick: Instant::now(),
            progress: None,
            status,
            last_timings: None,
            rx: None,
            worker_handle: None,
        }
    }

    fn cycle_threads(&mut self) {
        let max_t = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(32);
        let next = THREAD_PRESETS
            .iter()
            .copied()
            .filter(|&n| n <= max_t)
            .find(|&n| n > self.cpu_threads)
            .unwrap_or_else(|| THREAD_PRESETS[0].min(max_t));
        self.cpu_threads = next;
    }

    fn submit(&mut self) {
        if self.running || self.prompt.trim().is_empty() {
            return;
        }
        self.inventory = engine::inspect_models();
        let cfg = GenerationConfig {
            prompt: self.prompt.trim().to_owned(),
            resolution: self.resolution,
            steps: self.steps,
            warm_ram: self.warm_ram,
            igpu_attn: self.igpu_attn,
            txt_trim: self.txt_trim,
            cpu_threads: self.cpu_threads,
            seed: self.seed,
        };
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.running = true;
        let now = Instant::now();
        self.run_started = Some(now);
        self.last_tick = now;
        self.progress = Some(StageProgress {
            stage: 0,
            total_stages: 4,
            percent: 2,
            label: "Initializing FLUX.2 [klein] 4B pipeline...".to_owned(),
        });
        self.status = "Generating...".to_owned();

        let spawn_res = thread::Builder::new()
            .name("flux-infer".to_owned())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let tx_prog = tx.clone();
                let result = engine::run_generation(&cfg, move |stage| {
                    let _ = tx_prog.send(WorkerEvent::Progress(stage));
                });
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
                WorkerEvent::Finished(Ok(outcome)) => {
                    self.running = false;
                    self.run_started = None;
                    self.last_timings = Some(outcome.timings.summary());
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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--bench" || a == "--smoke") {
        if let Err(err) = run_bench(&args) {
            eprintln!("flux-offline bench error: {err}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(err) = run_tui() {
        engine::log_event(&format!("fatal error: {err}"));
        eprintln!("flux-offline: {err}");
        std::process::exit(1);
    }
}

fn run_bench(args: &[String]) -> Result<(), String> {
    let mut resolution = Resolution::Square512;
    let mut steps = 4usize;
    let mut igpu = true;
    let mut txt_trim = true;
    let mut warm_ram = true;
    let mut threads = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(16)
        .min(24);
    let mut seed = 42u64;
    let mut runs = 1usize;
    let mut prompt = PRESET_PROMPTS[0].to_owned();

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--res" if i + 1 < args.len() => {
                i += 1;
                resolution = match args[i].as_str() {
                    "256" | "256x256" => Resolution::Square256,
                    "512" | "512x512" => Resolution::Square512,
                    "768" | "768x512" => Resolution::Wide768x512,
                    "1024" | "1024x1024" => Resolution::Square1024,
                    "1360" | "1360x768" => Resolution::Wide1360x768,
                    "1080" | "1920" | "1920x1080" | "fhd" => Resolution::FullHd1920x1080,
                    other => return Err(format!("unknown --res {other}")),
                };
            }
            "--steps" if i + 1 < args.len() => {
                i += 1;
                steps = args[i].parse().map_err(|_| "invalid --steps")?;
            }
            "--igpu" if i + 1 < args.len() => {
                i += 1;
                igpu = matches!(args[i].as_str(), "on" | "1" | "true");
            }
            "--txt-trim" if i + 1 < args.len() => {
                i += 1;
                txt_trim = matches!(args[i].as_str(), "on" | "1" | "true");
            }
            "--warm" if i + 1 < args.len() => {
                i += 1;
                warm_ram = matches!(args[i].as_str(), "on" | "1" | "true");
            }
            "--threads" if i + 1 < args.len() => {
                i += 1;
                threads = args[i].parse().map_err(|_| "invalid --threads")?;
            }
            "--seed" if i + 1 < args.len() => {
                i += 1;
                seed = args[i].parse().map_err(|_| "invalid --seed")?;
            }
            "--runs" if i + 1 < args.len() => {
                i += 1;
                runs = args[i].parse().map_err(|_| "invalid --runs")?;
            }
            "--prompt" if i + 1 < args.len() => {
                i += 1;
                prompt = args[i].clone();
            }
            _ => {}
        }
        i += 1;
    }

    eprintln!("Adapter: {}", igpu_wgpu::adapter_label());
    for run_idx in 0..runs {
        let cfg = GenerationConfig {
            prompt: prompt.clone(),
            resolution,
            steps,
            warm_ram,
            igpu_attn: igpu,
            txt_trim,
            cpu_threads: threads,
            seed: seed.wrapping_add(run_idx as u64),
        };
        eprintln!(
            "=== Bench run {}/{} (res={} steps={} igpu={} txt_trim={} threads={} seed={}) ===",
            run_idx + 1,
            runs,
            resolution.label(),
            steps,
            if igpu { "ON" } else { "OFF" },
            if txt_trim { "ON" } else { "OFF" },
            threads,
            cfg.seed,
        );
        let outcome = engine::run_generation(&cfg, |p| {
            eprintln!("[{}/{} {:>3}%] {}", p.stage, p.total_stages, p.percent, p.label);
        })?;
        eprintln!("OK -> {}", outcome.status_note);
    }
    engine::shutdown();
    Ok(())
}

fn run_tui() -> io::Result<()> {
    let mut app = App::new();
    let _guard = ScreenGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;
    terminal.draw(|f| render(f, &app))?;
    interact(&mut terminal, &mut app)?;
    app.stop_worker_cleanly();
    engine::shutdown();
    Ok(())
}

fn interact(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> io::Result<()> {
    let mut dirty = true;
    loop {
        if app.poll_worker() {
            dirty = true;
        }
        if app.running && app.last_tick.elapsed() >= Duration::from_secs(1) {
            app.last_tick = Instant::now();
            dirty = true;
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
                        return Ok(());
                    }
                    if key.modifiers.contains(KeyModifiers::ALT) {
                        match key.code {
                            KeyCode::Char('q') => return Ok(()),
                            KeyCode::Char('r') => app.resolution = app.resolution.next(),
                            KeyCode::Char('g') => app.igpu_attn = !app.igpu_attn,
                            KeyCode::Char('t') => app.txt_trim = !app.txt_trim,
                            KeyCode::Char('a') => app.cycle_threads(),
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
                            KeyCode::Esc => return Ok(()),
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
            Constraint::Length(8),
        ])
        .split(frame.area());

    let settings = vec![
        Line::from(format!(
            " iGPU  {:<3}       [g]  |  TxtTrim {:<3}  [t]  |  Thr {:>2}  [a]  |  Warm {:<3} [w]  |  Example [e]",
            if app.igpu_attn { "ON" } else { "OFF" },
            if app.txt_trim { "ON" } else { "OFF" },
            app.cpu_threads,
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
                .title(" FLUX.2 (Ubuntu Offline)   ALT + [key] "),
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
            format!(
                "[{}/{}] {}{}",
                p.stage, p.total_stages, p.label, elapsed_suffix
            ),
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

    let mut inv_lines = vec![
        Line::from(vec![
            Span::styled("GPU: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(app.adapter_label.as_str()),
            Span::raw("   Models: "),
            Span::raw(app.inventory.root.display().to_string()),
        ]),
        Line::from(vec![
            Span::styled("Status: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(app.status.as_str()),
        ]),
    ];
    if let Some(ref t) = app.last_timings {
        inv_lines.push(Line::from(vec![
            Span::styled("Last: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(t.as_str(), Style::default().fg(Color::Yellow)),
        ]));
    }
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
                .title(" Offline Model Inventory & Timings "),
        ),
        chunks[3],
    );
}
