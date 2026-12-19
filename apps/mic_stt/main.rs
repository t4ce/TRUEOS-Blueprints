use std::{
    env, fs,
    io::{self, Write},
    path::Path,
    time::Duration,
};

use crossterm::{
    cursor::{Hide, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use oxiwhisper::{InferenceBuffer, TranscribeOptions, WhisperModel};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Gauge, List, ListItem, ListState, Paragraph, Wrap},
};
use trueos::logl::{self, level};

const WHISPER_SAMPLE_RATE: usize = 16_000;
const FLUSH_SECONDS: u32 = 12;
const FLUSH_SAMPLES_16K: usize = WHISPER_SAMPLE_RATE * FLUSH_SECONDS as usize;
const MAX_TRANSCRIPT_LINES: usize = 12;

/// Generic microphone source abstraction so future `vmic` backends
/// (Intel HDA line-in, USB mic, ESP32 remote mic) look identical to STT.
trait MicSource {
    fn name(&self) -> &str;
    fn start(&mut self) -> Result<(), String>;
    fn stop(&mut self);
    /// Pull any available 16 kHz mono i16 PCM samples into `out`.
    fn poll_pcm_16k(&mut self, out: &mut Vec<i16>) -> Result<usize, String>;
    fn is_running(&self) -> bool;
}

fn vmic_read_bytes(path: &[u8]) -> Result<Vec<u8>, i32> {
    trueos::async_fs::block_on(trueos::async_fs::read_file(path))
}

fn vmic_error_text(code: i32) -> &'static str {
    match code {
        -2 => "mic I/O error",
        -3 => "mic buffer out of space",
        -4 => "invalid vmic request",
        -8 => "mic disconnected / unavailable",
        -9 => "mic busy (held by another app)",
        -19 => "mic permission denied",
        _ => "vmic request failed",
    }
}

/// Kernel `vFile:vmic/` microphone source (48 kHz stereo s16le -> 16 kHz mono).
struct VmicSource {
    label: String,
    open_path: Vec<u8>,
    running: bool,
    sample_accum: usize,
}

impl VmicSource {
    fn new(label: impl Into<String>, source_id: &str) -> Self {
        let open_path = if source_id == "default" {
            b"vFile:vmic/open".to_vec()
        } else {
            format!("vFile:vmic/open/{source_id}").into_bytes()
        };
        Self {
            label: label.into(),
            open_path,
            running: false,
            sample_accum: 0,
        }
    }
}

impl MicSource for VmicSource {
    fn name(&self) -> &str {
        &self.label
    }

    fn start(&mut self) -> Result<(), String> {
        if self.running {
            return Ok(());
        }
        vmic_read_bytes(&self.open_path)
            .map_err(|code| format!("{} (code {code})", vmic_error_text(code)))?;
        self.running = true;
        self.sample_accum = 0;
        Ok(())
    }

    fn stop(&mut self) {
        if self.running {
            let _ = vmic_read_bytes(b"vFile:vmic/close");
            self.running = false;
        }
    }

    fn poll_pcm_16k(&mut self, out: &mut Vec<i16>) -> Result<usize, String> {
        if !self.running {
            return Ok(0);
        }
        let mut pushed = 0usize;
        // Drain up to 8 chunks (~160 ms) per tick so the TUI stays responsive.
        for _ in 0..8 {
            let bytes = match vmic_read_bytes(b"vFile:vmic/read") {
                Ok(b) => b,
                Err(code) => {
                    self.running = false;
                    return Err(format!("{} (code {code})", vmic_error_text(code)));
                }
            };
            if bytes.is_empty() {
                break;
            }
            // Wire format: 48 kHz stereo signed 16-bit little-endian -> 16 kHz mono.
            let mut i = 0usize;
            while i + 3 < bytes.len() {
                let l = i16::from_le_bytes([bytes[i], bytes[i + 1]]) as i32;
                let r = i16::from_le_bytes([bytes[i + 2], bytes[i + 3]]) as i32;
                if self.sample_accum % 3 == 0 {
                    out.push(((l + r) / 2) as i16);
                    pushed += 1;
                }
                self.sample_accum = self.sample_accum.wrapping_add(1);
                i += 4;
            }
        }
        Ok(pushed)
    }

    fn is_running(&self) -> bool {
        self.running
    }
}

impl Drop for VmicSource {
    fn drop(&mut self) {
        self.stop();
    }
}

fn discover_vmic_sources() -> Vec<Box<dyn MicSource>> {
    let mut sources: Vec<Box<dyn MicSource>> = vec![
        Box::new(VmicSource::new("vmic: default", "default")),
    ];
    if let Ok(bytes) = vmic_read_bytes(b"vFile:vmic/list") {
        if let Ok(text) = core::str::from_utf8(&bytes) {
            for line in text.lines() {
                let mut parts = line.split_whitespace();
                let Some(id) = parts.next() else { continue };
                let state = parts.next().unwrap_or("unknown");
                let label = format!("vmic: {id} ({state})");
                sources.push(Box::new(VmicSource::new(label, id)));
            }
        }
    } else {
        sources.push(Box::new(VmicSource::new(
            "vmic: esp32-rtp (unavailable)",
            "esp32-rtp",
        )));
    }
    sources
}

struct WhisperTranscriber {
    model: WhisperModel,
    buffer: InferenceBuffer,
}

impl WhisperTranscriber {
    fn try_load() -> Result<Self, String> {
        for path in model_path_candidates() {
            if fs::metadata(&path).is_ok() {
                let model = WhisperModel::from_file(Path::new(&path))
                    .map_err(|e| format!("load {path}: {e}"))?;
                let buffer = model.create_buffer();
                return Ok(Self { model, buffer });
            }
        }
        Err("ggml-tiny.bin not found".into())
    }

    fn transcribe_16k(&mut self, samples: &[i16]) -> Result<String, String> {
        let mut f32_samples = Vec::with_capacity(samples.len());
        for &s in samples {
            f32_samples.push(s as f32 / 32768.0);
        }
        let opts = TranscribeOptions::default();
        self.model
            .transcribe_with_buffer(&f32_samples, &opts, &mut self.buffer)
            .map_err(|e| format!("transcribe: {e}"))
    }
}

fn model_path_candidates() -> Vec<String> {
    let mut paths = Vec::new();
    if let Ok(v) = env::var("MIC_STT_MODEL").or_else(|_| env::var("ESP32_STT_MODEL")) {
        if !v.is_empty() {
            paths.push(v);
        }
    }
    if let Ok(root) = env::var("TRUEOS_APP_FS_ROOT") {
        paths.push(format!("{root}/models/ggml-tiny.bin"));
        paths.push(format!("{root}/ggml-tiny.bin"));
    }
    if let Ok(common) = env::var("TRUEOS_APP_COMMON").or_else(|_| env::var("TRUEOS_APP_FS_COMMON")) {
        paths.push(format!("{common}/models/ggml-tiny.bin"));
        paths.push(format!("{common}/mic_stt/ggml-tiny.bin"));
    }
    paths.push("models/ggml-tiny.bin".into());
    paths.push("ggml-tiny.bin".into());
    paths.push("/common/models/ggml-tiny.bin".into());
    paths.push("/common/mic_stt/ggml-tiny.bin".into());
    paths
}

struct ScreenGuard;
impl ScreenGuard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen, Hide)?;
        Ok(Self)
    }
}
impl Drop for ScreenGuard {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = execute!(out, Show, LeaveAlternateScreen);
        let _ = out.flush();
        let _ = terminal::disable_raw_mode();
    }
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut out = io::stdout();
        let _ = execute!(out, Show, LeaveAlternateScreen);
        let _ = out.flush();
        let _ = terminal::disable_raw_mode();
        default_hook(info);
    }));
}

struct App {
    sources: Vec<Box<dyn MicSource>>,
    selected: usize,
    running: bool,
    pcm_buf: Vec<i16>,
    transcript_lines: Vec<String>,
    status_note: String,
    transcriber: Option<WhisperTranscriber>,
}

impl App {
    fn new() -> Self {
        let sources = discover_vmic_sources();
        let (transcriber, status_note) = match WhisperTranscriber::try_load() {
            Ok(t) => (Some(t), "Whisper model loaded.".into()),
            Err(e) => (None, format!("Whisper unavailable: {e}")),
        };
        Self {
            sources,
            selected: 0,
            running: false,
            pcm_buf: Vec::with_capacity(FLUSH_SAMPLES_16K),
            transcript_lines: Vec::new(),
            status_note,
            transcriber,
        }
    }

    fn model_label(&self) -> &'static str {
        if self.transcriber.is_some() {
            "ready"
        } else {
            "missing"
        }
    }

    fn stop_active(&mut self) {
        if self.running {
            self.sources[self.selected].stop();
            self.running = false;
        }
    }

    fn toggle_capture(&mut self) {
        if self.running {
            self.sources[self.selected].stop();
            self.running = false;
            self.status_note = "Stopped.".into();
        } else {
            match self.sources[self.selected].start() {
                Ok(()) => {
                    self.running = true;
                    self.pcm_buf.clear();
                    self.status_note = format!("Listening on {}", self.sources[self.selected].name());
                }
                Err(e) => {
                    self.status_note = format!("Start failed: {e}");
                }
            }
        }
    }

    fn select_source(&mut self, index: usize) {
        let next = index % self.sources.len();
        if next != self.selected {
            self.stop_active();
            self.selected = next;
            self.status_note = format!("Selected {}", self.sources[self.selected].name());
        }
    }

    fn poll_audio(&mut self) -> bool {
        if !self.running {
            return false;
        }
        let mut dirty = false;
        match self.sources[self.selected].poll_pcm_16k(&mut self.pcm_buf) {
            Ok(n) if n > 0 => dirty = true,
            Ok(_) => {}
            Err(e) => {
                self.status_note = format!("Capture error: {e}");
                self.sources[self.selected].stop();
                self.running = false;
                dirty = true;
            }
        }

        if self.pcm_buf.len() >= FLUSH_SAMPLES_16K {
            if let Some(t) = self.transcriber.as_mut() {
                match t.transcribe_16k(&self.pcm_buf) {
                    Ok(text) => {
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            self.transcript_lines.push(trimmed.to_string());
                            if self.transcript_lines.len() > MAX_TRANSCRIPT_LINES {
                                self.transcript_lines.remove(0);
                            }
                        }
                        self.status_note = "Transcribed window.".into();
                    }
                    Err(e) => self.status_note = format!("STT error: {e}"),
                }
            } else {
                self.status_note = "Window full (no Whisper model).".into();
            }
            self.pcm_buf.clear();
            dirty = true;
        }
        dirty
    }
}

fn render(frame: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(app.sources.len() as u16 + 2),
            Constraint::Length(3),
            Constraint::Min(6),
            Constraint::Length(3),
        ])
        .split(frame.area());

    let (state_label, state_color) = if app.running {
        ("RECORDING", Color::Green)
    } else {
        ("STOPPED", Color::Yellow)
    };
    let model_color = if app.transcriber.is_some() {
        Color::Green
    } else {
        Color::Red
    };
    let header_line = Line::from(vec![
        Span::raw("  State: "),
        Span::styled(
            state_label,
            Style::default().fg(state_color).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  |  Model: "),
        Span::styled(app.model_label(), Style::default().fg(model_color)),
        Span::raw("  |  Space/s/Enter start/stop · Tab/↑↓ source · c clear · F10 park · q quit"),
    ]);
    frame.render_widget(
        Paragraph::new(header_line).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" TRUEOS MicStt "),
        ),
        chunks[0],
    );

    let items: Vec<ListItem> = app
        .sources
        .iter()
        .map(|s| ListItem::new(Line::from(s.name())))
        .collect();
    let mut list_state = ListState::default().with_selected(Some(app.selected));
    let source_list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan))
                .title(" Audio Sources "),
        )
        .highlight_style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("> ");
    frame.render_stateful_widget(source_list, chunks[1], &mut list_state);

    let buf_ms = (app.pcm_buf.len() as u64 * 1000) / WHISPER_SAMPLE_RATE as u64;
    let total_ms = FLUSH_SECONDS as u64 * 1000;
    let pct = ((app.pcm_buf.len() as u64 * 100) / FLUSH_SAMPLES_16K as u64).min(100) as u16;
    let gauge_color = if app.running {
        Color::Green
    } else {
        Color::DarkGray
    };
    frame.render_widget(
        Gauge::default()
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Capture Buffer "),
            )
            .gauge_style(Style::default().fg(gauge_color))
            .percent(pct)
            .label(format!("{buf_ms}ms / {total_ms}ms")),
        chunks[2],
    );

    let transcript_text: Vec<Line> = if app.transcript_lines.is_empty() {
        vec![Line::from(Span::styled(
            "(transcript output will appear here)",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        app.transcript_lines
            .iter()
            .map(|l| Line::from(l.as_str()))
            .collect()
    };
    frame.render_widget(
        Paragraph::new(transcript_text)
            .wrap(Wrap { trim: false })
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Transcript "),
            ),
        chunks[3],
    );

    frame.render_widget(
        Paragraph::new(format!("  {}", app.status_note)).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Status "),
        ),
        chunks[4],
    );
}

fn interact(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> io::Result<bool> {
    let mut dirty = true;
    loop {
        if app.poll_audio() {
            dirty = true;
        }
        if dirty {
            terminal.draw(|f| render(f, app))?;
            dirty = false;
        }
        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('q'))
                    {
                        return Ok(false);
                    }
                    match key.code {
                        KeyCode::F(10) => return Ok(true),
                        KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc => return Ok(false),
                        KeyCode::Tab | KeyCode::Down | KeyCode::Char('j') => {
                            app.select_source(app.selected + 1);
                            dirty = true;
                        }
                        KeyCode::BackTab | KeyCode::Up | KeyCode::Char('k') => {
                            let prev = if app.selected == 0 {
                                app.sources.len() - 1
                            } else {
                                app.selected - 1
                            };
                            app.select_source(prev);
                            dirty = true;
                        }
                        KeyCode::Char(' ')
                        | KeyCode::Char('s')
                        | KeyCode::Char('S')
                        | KeyCode::Enter => {
                            app.toggle_capture();
                            dirty = true;
                        }
                        KeyCode::Char('c') | KeyCode::Char('C') => {
                            app.transcript_lines.clear();
                            app.status_note = "Transcript cleared.".into();
                            dirty = true;
                        }
                        _ => {}
                    }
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
        app.stop_active();
        return Ok(());
    }
}

fn main() {
    install_panic_hook();
    logl::log(level::INFO, "mic_stt: start");
    if let Err(err) = run() {
        logl::log(level::WARN, format!("mic_stt: error: {err}").as_str());
        eprintln!("mic_stt: {err}");
        std::process::exit(1);
    }
    logl::log(level::INFO, "mic_stt: exit");
}
