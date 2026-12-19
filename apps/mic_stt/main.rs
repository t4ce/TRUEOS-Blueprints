use std::{
    env, fs,
    io::{self, Write},
    net::UdpSocket,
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

const RTP_PORT: u16 = 5004;
const RTP_PAYLOAD_TYPE: u8 = 96;
const RTP_SAMPLE_RATE: u32 = 48_000;
const WHISPER_SAMPLE_RATE: usize = 16_000;
const FLUSH_SECONDS: u32 = 12;
const FLUSH_SAMPLES_16K: usize = WHISPER_SAMPLE_RATE * FLUSH_SECONDS as usize;
const UDP_BUFFER_BYTES: usize = 2048;
const MAX_TRANSCRIPT_LINES: usize = 12;

/// Generic microphone source abstraction so future `vlayer` `vmic` backends
/// (Intel HDA line-in, USB mic, ESP32 remote mic) look identical to STT.
trait MicSource {
    fn name(&self) -> &'static str;
    fn start(&mut self) -> Result<(), String>;
    fn stop(&mut self);
    /// Pull any available 16 kHz mono i16 PCM samples into `out`.
    fn poll_pcm_16k(&mut self, out: &mut Vec<i16>) -> Result<usize, String>;
    fn is_running(&self) -> bool;
}

/// Placeholder for the future `vlayer` `vmic` kernel API.
struct VmicSource {
    label: &'static str,
    running: bool,
}

impl VmicSource {
    fn new(label: &'static str) -> Self {
        Self {
            label,
            running: false,
        }
    }
}

impl MicSource for VmicSource {
    fn name(&self) -> &'static str {
        self.label
    }

    fn start(&mut self) -> Result<(), String> {
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) {
        self.running = false;
    }

    fn poll_pcm_16k(&mut self, _out: &mut Vec<i16>) -> Result<usize, String> {
        // Wired once vlayer exposes the vmic PCM capture shim.
        Ok(0)
    }

    fn is_running(&self) -> bool {
        self.running
    }
}

/// Legacy RTP/UDP L16 stereo 48 kHz source (for ESP32 mic fallback).
struct RtpUdpSource {
    socket: Option<UdpSocket>,
    buf: [u8; UDP_BUFFER_BYTES],
    sample_accum: usize,
}

impl RtpUdpSource {
    fn new() -> Self {
        Self {
            socket: None,
            buf: [0u8; UDP_BUFFER_BYTES],
            sample_accum: 0,
        }
    }
}

impl MicSource for RtpUdpSource {
    fn name(&self) -> &'static str {
        "rtp-udp (esp32 :5004)"
    }

    fn start(&mut self) -> Result<(), String> {
        if self.socket.is_some() {
            return Ok(());
        }
        let addr = format!("0.0.0.0:{RTP_PORT}");
        let sock = UdpSocket::bind(&addr).map_err(|e| format!("bind {addr}: {e}"))?;
        sock.set_nonblocking(true)
            .map_err(|e| format!("nonblocking: {e}"))?;
        self.socket = Some(sock);
        Ok(())
    }

    fn stop(&mut self) {
        self.socket = None;
    }

    fn poll_pcm_16k(&mut self, out: &mut Vec<i16>) -> Result<usize, String> {
        let Some(sock) = self.socket.as_ref() else {
            return Ok(0);
        };
        let mut pushed = 0usize;
        loop {
            match sock.recv_from(&mut self.buf) {
                Ok((len, _)) => {
                    if let Some(payload) = parse_rtp_payload(&self.buf[..len]) {
                        // L16 big-endian stereo @ 48 kHz -> mono @ 16 kHz (3:1 decimation)
                        let mut i = 0usize;
                        while i + 3 < payload.len() {
                            let l = i16::from_be_bytes([payload[i], payload[i + 1]]) as i32;
                            let r = i16::from_be_bytes([payload[i + 2], payload[i + 3]]) as i32;
                            if self.sample_accum % 3 == 0 {
                                out.push(((l + r) / 2) as i16);
                                pushed += 1;
                            }
                            self.sample_accum = self.sample_accum.wrapping_add(1);
                            i += 4;
                        }
                    }
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(format!("recv_from: {e}")),
            }
        }
        Ok(pushed)
    }

    fn is_running(&self) -> bool {
        self.socket.is_some()
    }
}

fn parse_rtp_payload(packet: &[u8]) -> Option<&[u8]> {
    if packet.len() < 12 {
        return None;
    }
    let version = packet[0] >> 6;
    if version != 2 {
        return None;
    }
    let cc = (packet[0] & 0x0f) as usize;
    let pt = packet[1] & 0x7f;
    if pt != RTP_PAYLOAD_TYPE {
        return None;
    }
    let offset = 12 + cc * 4;
    if packet.len() <= offset {
        return None;
    }
    Some(&packet[offset..])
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
        let sources: Vec<Box<dyn MicSource>> = vec![
            Box::new(VmicSource::new("vmic: default (pending vlayer)")),
            Box::new(VmicSource::new("vmic: hda line-in (pending vlayer)")),
            Box::new(RtpUdpSource::new()),
        ];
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
