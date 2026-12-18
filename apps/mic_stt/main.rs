use std::{
    env, fs,
    io::{self, Read, Write},
    net::UdpSocket,
    path::Path,
    time::Duration,
};

use oxiwhisper::{InferenceBuffer, TranscribeOptions, WhisperModel};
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
            .map(|res| res.text)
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

fn render_tui(
    sources: &[Box<dyn MicSource>],
    selected: usize,
    running: bool,
    model_status: &str,
    buffered_samples: usize,
    lines: &[String],
    status_note: &str,
) {
    let mut out = io::stdout();
    // Clear screen & home cursor
    let _ = write!(out, "\x1b[2J\x1b[H");
    let _ = writeln!(out, "=== MicStt (TRUEOS) ===");
    let _ = writeln!(
        out,
        "State: {} | Model: {} | Buffer: {}ms/{}ms",
        if running { "RECORDING" } else { "STOPPED" },
        model_status,
        (buffered_samples as u64 * 1000) / WHISPER_SAMPLE_RATE as u64,
        FLUSH_SECONDS as u64 * 1000,
    );
    let _ = writeln!(out, "Sources (Tab to switch, Space/s to start/stop, q to quit):");
    for (idx, src) in sources.iter().enumerate() {
        let marker = if idx == selected { ">" } else { " " };
        let _ = writeln!(out, "  {marker} {}", src.name());
    }
    let _ = writeln!(out, "------------------------------------------------------------");
    if lines.is_empty() {
        let _ = writeln!(out, "(transcript output will appear here)");
    } else {
        for line in lines {
            let _ = writeln!(out, "{line}");
        }
    }
    let _ = writeln!(out, "------------------------------------------------------------");
    if !status_note.is_empty() {
        let _ = writeln!(out, "{status_note}");
    }
    let _ = out.flush();
}

fn main() {
    logl::log(level::INFO, "mic_stt: start");

    let mut sources: Vec<Box<dyn MicSource>> = vec![
        Box::new(VmicSource::new("vmic: default (pending vlayer)")),
        Box::new(VmicSource::new("vmic: hda line-in (pending vlayer)")),
        Box::new(RtpUdpSource::new()),
    ];
    let mut selected: usize = 0;
    let mut running = false;
    let mut pcm_buf: Vec<i16> = Vec::with_capacity(FLUSH_SAMPLES_16K);
    let mut transcript_lines: Vec<String> = Vec::new();
    let mut status_note = String::new();

    let mut transcriber = match WhisperTranscriber::try_load() {
        Ok(t) => {
            status_note = "Whisper model loaded.".into();
            Some(t)
        }
        Err(e) => {
            status_note = format!("Whisper unavailable: {e}");
            None
        }
    };

    let model_label = if transcriber.is_some() {
        "ready"
    } else {
        "missing"
    };

    render_tui(
        &sources,
        selected,
        running,
        model_label,
        pcm_buf.len(),
        &transcript_lines,
        &status_note,
    );

    let mut stdin = io::stdin();
    let mut key = [0u8; 1];

    loop {
        let mut dirty = false;

        if running {
            match sources[selected].poll_pcm_16k(&mut pcm_buf) {
                Ok(n) if n > 0 => dirty = true,
                Ok(_) => {}
                Err(e) => {
                    status_note = format!("capture error: {e}");
                    sources[selected].stop();
                    running = false;
                    dirty = true;
                }
            }

            if pcm_buf.len() >= FLUSH_SAMPLES_16K {
                if let Some(t) = transcriber.as_mut() {
                    match t.transcribe_16k(&pcm_buf) {
                        Ok(text) => {
                            let trimmed = text.trim();
                            if !trimmed.is_empty() {
                                transcript_lines.push(trimmed.to_string());
                                if transcript_lines.len() > MAX_TRANSCRIPT_LINES {
                                    transcript_lines.remove(0);
                                }
                            }
                            status_note = "transcribed window".into();
                        }
                        Err(e) => status_note = format!("stt error: {e}"),
                    }
                } else {
                    status_note = "window full (no whisper model)".into();
                }
                pcm_buf.clear();
                dirty = true;
            }
        }

        // Simple blocking-free poll would require raw termios; read 1 byte when available.
        // Kept minimal for initial pack/bring-up.
        if let Ok(1) = stdin.read(&mut key) {
            match key[0] {
                b'q' | b'Q' => {
                    sources[selected].stop();
                    break;
                }
                b'\t' => {
                    if running {
                        sources[selected].stop();
                        running = false;
                    }
                    selected = (selected + 1) % sources.len();
                    status_note = format!("selected {}", sources[selected].name());
                    dirty = true;
                }
                b' ' | b's' | b'S' => {
                    if running {
                        sources[selected].stop();
                        running = false;
                        status_note = "stopped".into();
                    } else {
                        match sources[selected].start() {
                            Ok(()) => {
                                running = true;
                                pcm_buf.clear();
                                status_note = format!("listening on {}", sources[selected].name());
                            }
                            Err(e) => {
                                status_note = format!("start failed: {e}");
                            }
                        }
                    }
                    dirty = true;
                }
                _ => {}
            }
        }

        if dirty {
            render_tui(
                &sources,
                selected,
                running,
                model_label,
                pcm_buf.len(),
                &transcript_lines,
                &status_note,
            );
        }

        std::thread::sleep(Duration::from_millis(25));
    }

    logl::log(level::INFO, "mic_stt: exit");
}
