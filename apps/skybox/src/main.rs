#![no_std]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use trueos::ui4_scene::{Damage, Error as Ui4Error, Frame, SkyboxRenderParams, UI4_VISUAL_SOFT_CAP_HZ};
use trueos::{clock, logl, vshell, vsys};

include!(concat!(env!("OUT_DIR"), "/skybox_meta.rs"));

const SKYBOX_RGB565: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/skybox_rgb565.bin"));
const SKYBOX_GPU_PACKAGE: &[u8] = include_bytes!("../assets/skybox.stpkg");

const DEFAULT_FRAME_X: i32 = 64;
const DEFAULT_FRAME_Y: i32 = 64;
const DEFAULT_FRAME_WIDTH: u32 = 768;
const DEFAULT_FRAME_HEIGHT: u32 = 512;
const WINDOW_FRAME_X: i32 = 80;
const WINDOW_FRAME_Y: i32 = 72;
const WINDOW_FRAME_WIDTH: u32 = 1920;
const WINDOW_FRAME_HEIGHT: u32 = 1080;
const TEST_RIG_WIDTH: u32 = 2560;
const TEST_RIG_HEIGHT: u32 = 1440;
const MAX_FRAME_WIDTH: u32 = 2560;
const MAX_FRAME_HEIGHT: u32 = 1440;
const DEFAULT_ACTIVE_SLEEP_MS: u64 = 16;
const DEFAULT_IDLE_SLEEP_MS: u64 = 24;
const DEFAULT_FOV_Y_DEGREES: f32 = 72.0;
const DEFAULT_SMOOTH: f32 = 0.28;
const TUI_REFRESH_NS: u64 = 500_000_000;
const PI: f32 = 3.141_592_7;
const TAU: f32 = 6.283_185_5;
const INV_PI: f32 = 0.318_309_87;
const HALF_INV_PI: f32 = 0.159_154_94;

#[derive(Clone, Copy)]
struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
}

impl Vec3 {
    const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }

    fn mul(self, rhs: f32) -> Self {
        Self::new(self.x * rhs, self.y * rhs, self.z * rhs)
    }

    fn normalized(self) -> Self {
        let len2 = self.x * self.x + self.y * self.y + self.z * self.z;
        if len2 <= 0.0 {
            return Self::new(0.0, 1.0, 0.0);
        }
        self.mul(1.0 / libm::sqrtf(len2))
    }
}

struct TuneConfig {
    fov_y_deg: f32,
    smooth: f32,
    active_sleep_ms: u64,
    idle_sleep_ms: u64,
    spin_deg_per_sec: f32,
    cpu_clear_on_gpu: bool,
    force_cpu: bool,
    tui_enabled: bool,
}

impl TuneConfig {
    const fn new() -> Self {
        Self {
            fov_y_deg: DEFAULT_FOV_Y_DEGREES,
            smooth: DEFAULT_SMOOTH,
            active_sleep_ms: DEFAULT_ACTIVE_SLEEP_MS,
            idle_sleep_ms: DEFAULT_IDLE_SLEEP_MS,
            spin_deg_per_sec: 0.0,
            cpu_clear_on_gpu: false,
            force_cpu: false,
            tui_enabled: true,
        }
    }
}

struct TuiSession {
    lease: Option<vshell::TerminalLease>,
}

impl TuiSession {
    fn open() -> Self {
        let Ok(lease) = vshell::terminal_initial_lease() else {
            return Self { lease: None };
        };
        vshell::attached_write(b"\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H");
        if lease.acknowledge_ready().is_err() {
            vshell::attached_write(b"\x1b[?25h\x1b[?1049l");
            let _ = lease.release_to_shell();
            return Self { lease: None };
        }
        Self { lease: Some(lease) }
    }

    fn is_active(&self) -> bool {
        self.lease.is_some()
    }

    fn write(&self, bytes: &[u8]) {
        if self.lease.is_some() {
            vshell::attached_write(bytes);
        } else {
            vsys::write_out(bytes);
        }
    }

    fn close(&mut self) {
        if let Some(lease) = self.lease.take() {
            vshell::attached_write(b"\x1b[?25h\x1b[?1049l");
            let _ = lease.release_to_shell();
        }
    }
}

impl Drop for TuiSession {
    fn drop(&mut self) {
        self.close();
    }
}

struct FrameStats {
    frames: u64,
    retries: u64,
    begin_us_sum: u64,
    begin_us_max: u64,
    render_us_sum: u64,
    render_us_max: u64,
    total_us_sum: u64,
    total_us_max: u64,
    window_started_ns: u64,
    window_frames: u64,
    fps_x10: u32,
    last_tui_ns: u64,
    last_note: String,
}

impl FrameStats {
    fn new(now_ns: u64) -> Self {
        Self {
            frames: 0,
            retries: 0,
            begin_us_sum: 0,
            begin_us_max: 0,
            render_us_sum: 0,
            render_us_max: 0,
            total_us_sum: 0,
            total_us_max: 0,
            window_started_ns: now_ns,
            window_frames: 0,
            fps_x10: 0,
            last_tui_ns: 0,
            last_note: String::new(),
        }
    }

    fn reset(&mut self, now_ns: u64) {
        self.frames = 0;
        self.retries = 0;
        self.begin_us_sum = 0;
        self.begin_us_max = 0;
        self.render_us_sum = 0;
        self.render_us_max = 0;
        self.total_us_sum = 0;
        self.total_us_max = 0;
        self.window_started_ns = now_ns;
        self.window_frames = 0;
        self.fps_x10 = 0;
    }

    fn record_frame(&mut self, begin_us: u64, render_us: u64, total_us: u64, now_ns: u64) {
        self.frames = self.frames.saturating_add(1);
        self.begin_us_sum = self.begin_us_sum.saturating_add(begin_us);
        self.begin_us_max = self.begin_us_max.max(begin_us);
        self.render_us_sum = self.render_us_sum.saturating_add(render_us);
        self.render_us_max = self.render_us_max.max(render_us);
        self.total_us_sum = self.total_us_sum.saturating_add(total_us);
        self.total_us_max = self.total_us_max.max(total_us);
        self.window_frames = self.window_frames.saturating_add(1);
        let elapsed_ns = now_ns.saturating_sub(self.window_started_ns);
        if elapsed_ns >= 1_000_000_000 {
            let fps_x10 = (self.window_frames.saturating_mul(10_000_000_000))
                .checked_div(elapsed_ns)
                .unwrap_or(0);
            self.fps_x10 = fps_x10.min(u32::MAX as u64) as u32;
            self.window_started_ns = now_ns;
            self.window_frames = 0;
        }
    }

    fn note(&mut self, text: impl Into<String>) {
        self.last_note = text.into();
    }

    fn render_tui(
        &mut self,
        tui: &TuiSession,
        layout: Layout,
        view: View,
        gpu_ok: bool,
        tune: &TuneConfig,
        input: &str,
        now_ns: u64,
    ) {
        if !tune.tui_enabled || !tui.is_active() {
            return;
        }
        self.last_tui_ns = now_ns;
        let denom = self.frames.max(1);
        let begin_avg = self.begin_us_sum / denom;
        let render_avg = self.render_us_sum / denom;
        let total_avg = self.total_us_sum / denom;
        let mode = if gpu_ok && !tune.force_cpu {
            "GPU rgb565-rcs0"
        } else if gpu_ok {
            "CPU (forced)"
        } else {
            "CPU (fallback)"
        };
        let yaw_deg = view.yaw * (180.0 / PI);
        let pitch_deg = view.pitch * (180.0 / PI);
        let clear_label = if tune.cpu_clear_on_gpu { "clear" } else { "gpu-no-clear" };
        let panel = format!(
            "\x1b[H\x1b[J\
=== TRUEOS skybox control ===\r\n\
mode: {mode} | begin: {clear_label}\r\n\
view: {}x{} @ {},{} | src: {}x{} rgb565\r\n\
cam : yaw={:.1}d pitch={:.1}d fov={:.0}d spin={:.0}d/s\r\n\
loop: smooth={:.2} sleep={}ms/{}ms\r\n\
fps : {}.{} | frames={} retries={}\r\n\
time: begin avg={}us max={}us\r\n\
      rend  avg={}us max={}us\r\n\
      total avg={}us max={}us\r\n\
cmds: full|1080p|720p|window | size <w> <h> | pos <x> <y>\r\n\
      fov <deg> | smooth <0.05..1> | sleep <act> [idle]\r\n\
      spin <deg/s> | clear on|off | mode gpu|cpu | reset | tui off | quit\r\n\
note: {}\r\n\
> {input}",
            layout.width,
            layout.height,
            layout.x,
            layout.y,
            SKYBOX_WIDTH,
            SKYBOX_HEIGHT,
            yaw_deg,
            pitch_deg,
            tune.fov_y_deg,
            tune.spin_deg_per_sec,
            tune.smooth,
            tune.active_sleep_ms,
            tune.idle_sleep_ms,
            self.fps_x10 / 10,
            self.fps_x10 % 10,
            self.frames,
            self.retries,
            begin_avg,
            self.begin_us_max,
            render_avg,
            self.render_us_max,
            total_avg,
            self.total_us_max,
            self.last_note,
        );
        tui.write(panel.as_bytes());
    }
}

#[derive(Clone, Copy)]
struct View {
    yaw: f32,
    pitch: f32,
    target_yaw: f32,
    target_pitch: f32,
}

struct ShellInput {
    bytes: [u8; 128],
    len: usize,
}

impl ShellInput {
    const fn new() -> Self {
        Self {
            bytes: [0; 128],
            len: 0,
        }
    }

    fn current_line(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    fn poll(&mut self) -> (bool, Option<&str>) {
        let mut edited = false;
        while let Some(byte) = vshell::attached_read_byte() {
            match byte {
                b'\r' | b'\n' => {
                    if self.len == 0 {
                        continue;
                    }
                    let len = self.len;
                    self.len = 0;
                    return (true, core::str::from_utf8(&self.bytes[..len]).ok());
                }
                8 | 127 => {
                    if self.len > 0 {
                        self.len -= 1;
                        edited = true;
                    }
                }
                0x20..=0x7e => {
                    if self.len < self.bytes.len() {
                        self.bytes[self.len] = byte;
                        self.len += 1;
                        edited = true;
                    }
                }
                _ => {}
            }
        }
        (edited, None)
    }
}

#[derive(Clone, Copy)]
struct Layout {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl Layout {
    const fn default() -> Self {
        Self {
            x: DEFAULT_FRAME_X,
            y: DEFAULT_FRAME_Y,
            width: DEFAULT_FRAME_WIDTH,
            height: DEFAULT_FRAME_HEIGHT,
        }
    }

    const fn full_test_rig() -> Self {
        Self {
            x: 0,
            y: 0,
            width: TEST_RIG_WIDTH,
            height: TEST_RIG_HEIGHT,
        }
    }

    const fn window() -> Self {
        Self {
            x: WINDOW_FRAME_X,
            y: WINDOW_FRAME_Y,
            width: WINDOW_FRAME_WIDTH,
            height: WINDOW_FRAME_HEIGHT,
        }
    }

    fn clamp_size(&mut self) {
        self.width = self.width.clamp(64, MAX_FRAME_WIDTH);
        self.height = self.height.clamp(64, MAX_FRAME_HEIGHT);
    }
}

impl View {
    const fn new() -> Self {
        Self {
            yaw: 0.0,
            pitch: 0.08,
            target_yaw: 0.0,
            target_pitch: 0.08,
        }
    }

    fn update_from_pointer(&mut self, frame: &mut Frame, width: u32, height: u32, smooth: f32) {
        let mut latest = None;
        while let Ok(Some(event)) = frame.take_pointer_event() {
            latest = Some((event.local_x, event.local_y));
        }
        if let Some((local_x, local_y)) = latest {
            let x = clamp(local_x as f32 / width.max(1) as f32, 0.0, 1.0);
            let y = clamp(local_y as f32 / height.max(1) as f32, 0.0, 1.0);
            self.target_yaw = wrap_angle((x - 0.5) * TAU);
            self.target_pitch = clamp((0.5 - y) * PI * 0.86, -1.35, 1.35);
        }
        self.yaw = wrap_angle(self.yaw + shortest_angle_delta(self.yaw, self.target_yaw) * smooth);
        self.pitch += (self.target_pitch - self.pitch) * smooth;
    }

    fn advance_spin(&mut self, deg_per_sec: f32, dt_ns: u64) {
        if deg_per_sec == 0.0 || dt_ns == 0 {
            return;
        }
        let dt_s = (dt_ns.min(250_000_000) as f32) / 1_000_000_000.0;
        let delta = deg_per_sec * (PI / 180.0) * dt_s;
        self.target_yaw = wrap_angle(self.target_yaw + delta);
        self.yaw = self.target_yaw;
    }
}

fn main() {
    status_line("skybox: boot");
    status_line("skybox: commands: full 1440p window size <w> <h> pos <x> <y> status help");
    let mut layout = Layout::default();
    logl::log(
        logl::level::INFO,
        format_args!(
            "skybox: starting FluidX3D skybox {}x{} sampled as {}x{} -> {}x{}",
            SKYBOX_SOURCE_WIDTH,
            SKYBOX_SOURCE_HEIGHT,
            SKYBOX_WIDTH,
            SKYBOX_HEIGHT,
            layout.width,
            layout.height
        ),
    );

    let mut rgba = Vec::new();
    let mut view = View::new();
    let mut tune = TuneConfig::new();
    let start_ns = clock::monotonic_nanos();
    let mut stats = FrameStats::new(start_ns);
    let mut prev_tick_ns = start_ns;

    let Ok(mut frame) = Frame::open_visual(
        layout.x,
        layout.y,
        layout.width,
        layout.height,
        UI4_VISUAL_SOFT_CAP_HZ,
    ) else {
        status_line("skybox: frame create failed");
        logl::log(
            logl::level::ERROR,
            "skybox: failed to create ui4 visual scene frame",
        );
        return;
    };
    status_line("skybox: ui4 scene frame created");

    let mut gpu_ready = match frame.register_skybox_kernel(SKYBOX_GPU_PACKAGE) {
        Ok(()) => {
            status_line("skybox: GPU package registered");
            true
        }
        Err(error) => {
            let msg = format!("skybox: GPU package registration failed error={error:?}");
            status_line(msg.as_str());
            stats.note(msg);
            logl::log(
                logl::level::ERROR,
                format_args!("skybox: package error={error:?}"),
            );
            false
        }
    };

    if gpu_ready {
        match frame.upload_skybox_rgb565(SKYBOX_WIDTH as u32, SKYBOX_HEIGHT as u32, SKYBOX_RGB565) {
            Ok(()) => {
                status_line("skybox: rgb565 skybox uploaded");
                stats.note("gpu ready");
            }
            Err(error) => {
                gpu_ready = false;
                let msg = format!("rgb565 upload failed error={error:?}, cpu fallback");
                status_line(format!("skybox: {msg}").as_str());
                stats.note(msg);
            }
        }
    }

    loop {
        match present_skybox(
            &mut frame,
            layout.width,
            layout.height,
            view,
            &mut gpu_ready,
            &tune,
            &mut stats,
            &mut rgba,
        ) {
            Ok(PresentOutcome::Presented) => break,
            Ok(PresentOutcome::Retry) => {
                stats.retries = stats.retries.saturating_add(1);
                vsys::poll_once();
                vsys::sleep_ms(8);
            }
            Err(failure) => {
                report_present_failure("initial frame failed", failure);
                return;
            }
        }
    }
    status_line("skybox: first ui4 frame presented");
    let mut tui = TuiSession::open();
    if tui.is_active() {
        stats.note("tui lease active");
    } else {
        tune.tui_enabled = false;
        status_line("skybox: terminal handoff unavailable, using line commands");
    }
    let mut shell = ShellInput::new();
    stats.render_tui(
        &tui,
        layout,
        view,
        gpu_ready,
        &tune,
        shell.current_line(),
        clock::monotonic_nanos(),
    );

    let mut rendered_yaw = view.yaw;
    let mut rendered_pitch = view.pitch;
    let mut render_pending = false;
    let mut pending_resize = None;

    loop {
        let now_ns = clock::monotonic_nanos();
        let dt_ns = now_ns.saturating_sub(prev_tick_ns);
        prev_tick_ns = now_ns;

        match handle_resize_events(&mut frame, &mut layout, &mut pending_resize) {
            Ok(resized) => render_pending |= resized,
            Err(error) => {
                status_line(format!("skybox: resize failed error={error:?}").as_str());
                return;
            }
        }

        let (input_edited, maybe_command) = shell.poll();
        let mut command_ran = input_edited;
        if let Some(command) = maybe_command {
            command_ran = true;
            match handle_command(
                command,
                &mut frame,
                &mut layout,
                &mut tune,
                &mut stats,
                gpu_ready,
                now_ns,
            ) {
                CommandResult::Render => render_pending = true,
                CommandResult::NoRender => {}
                CommandResult::Quit => {
                    tui.close();
                    return;
                }
            }
        }

        view.update_from_pointer(&mut frame, layout.width, layout.height, tune.smooth);
        view.advance_spin(tune.spin_deg_per_sec, dt_ns);
        let moved = shortest_angle_delta(rendered_yaw, view.yaw).abs() > 0.001
            || (rendered_pitch - view.pitch).abs() > 0.001;
        if moved || render_pending {
            match present_skybox(
                &mut frame,
                layout.width,
                layout.height,
                view,
                &mut gpu_ready,
                &tune,
                &mut stats,
                &mut rgba,
            ) {
                Ok(PresentOutcome::Presented) => {
                    rendered_yaw = view.yaw;
                    rendered_pitch = view.pitch;
                    render_pending = false;
                }
                Ok(PresentOutcome::Retry) => {
                    stats.retries = stats.retries.saturating_add(1);
                }
                Err(failure) => {
                    tui.close();
                    report_present_failure("frame failed", failure);
                    return;
                }
            }
        }
        let after_ns = clock::monotonic_nanos();
        if command_ran || after_ns.saturating_sub(stats.last_tui_ns) >= TUI_REFRESH_NS {
            stats.render_tui(
                &tui,
                layout,
                view,
                gpu_ready,
                &tune,
                shell.current_line(),
                after_ns,
            );
        }
        vsys::poll_once();
        vsys::sleep_ms(if moved || render_pending {
            tune.active_sleep_ms
        } else {
            tune.idle_sleep_ms
        });
    }
}

enum CommandResult {
    Render,
    NoRender,
    Quit,
}

fn handle_resize_events(
    frame: &mut Frame,
    layout: &mut Layout,
    pending_resize: &mut Option<(u32, u32)>,
) -> Result<bool, Ui4Error> {
    while let Some(event) = frame.take_resize_event()? {
        *pending_resize = Some((event.width, event.height));
    }
    let Some((width, height)) = *pending_resize else {
        return Ok(false);
    };

    // UI4 owns the dock/free-resize placement. Accept its exact extent without
    // applying shell-command clamps or moving the window back to layout.x/y.
    match frame.resize(width, height) {
        Ok(()) => {
            *pending_resize = None;
            layout.width = width;
            layout.height = height;
            // Publishing the replacement commits UI4's pending geometry, even
            // when the cursor is stationary or the requested extent repeats.
            Ok(true)
        }
        Err(Ui4Error::Busy) => Ok(false),
        Err(error) => Err(error),
    }
}

fn handle_command(
    command: &str,
    frame: &mut Frame,
    layout: &mut Layout,
    tune: &mut TuneConfig,
    stats: &mut FrameStats,
    gpu_ok: bool,
    now_ns: u64,
) -> CommandResult {
    let mut parts = command.split_whitespace();
    let Some(op) = parts.next() else {
        return CommandResult::NoRender;
    };

    match op {
        "help" | "?" => {
            stats.note("full|1080p|720p|window size <w> <h> pos <x> <y> fov smooth sleep spin clear mode reset tui quit");
            if !tune.tui_enabled {
                status_line("skybox commands:");
                status_line("  full | 1440p       set 2560x1440 at 0,0");
                status_line("  1080p              set 1920x1080 at 0,0");
                status_line("  720p               set 1280x720 at 0,0");
                status_line("  window             set 1920x1080 at 80,72");
                status_line("  size <w> <h>       resize, clamped to 2560x1440");
                status_line("  size <w>x<h>       resize shorthand");
                status_line("  pos <x> <y>        move frame");
                status_line("  fov <deg>          vertical FOV (30..=120)");
                status_line("  smooth <0.05..1>   pointer smoothing factor");
                status_line("  sleep <act> [idle] loop sleep ms (0..=100)");
                status_line("  spin <deg/s>       auto-rotate for benchmarking");
                status_line("  clear on|off       toggle CPU clear on GPU path");
                status_line("  mode gpu|cpu       switch GPU vs CPU fallback");
                status_line("  reset              reset timing counters");
                status_line("  tui on|off         toggle live terminal panel");
                status_line("  status             print current frame");
                status_line("  quit               close skybox");
            }
            CommandResult::NoRender
        }
        "status" => {
            let msg = format!(
                "pos={}x{} size={}x{} fps={}.{} rend={}us",
                layout.x,
                layout.y,
                layout.width,
                layout.height,
                stats.fps_x10 / 10,
                stats.fps_x10 % 10,
                stats.render_us_sum / stats.frames.max(1)
            );
            stats.note(msg.clone());
            if !tune.tui_enabled {
                status_line(format!("skybox: {msg}").as_str());
            }
            CommandResult::NoRender
        }
        "fov" => {
            let Some(deg) = parts.next().and_then(parse_f32) else {
                stats.note("usage: fov <30..=120>");
                return CommandResult::NoRender;
            };
            tune.fov_y_deg = clamp(deg, 30.0, 120.0);
            stats.note(format!("fov={:.1}d", tune.fov_y_deg));
            CommandResult::Render
        }
        "smooth" => {
            let Some(val) = parts.next().and_then(parse_f32) else {
                stats.note("usage: smooth <0.05..=1.0>");
                return CommandResult::NoRender;
            };
            tune.smooth = clamp(val, 0.05, 1.0);
            stats.note(format!("smooth={:.2}", tune.smooth));
            CommandResult::NoRender
        }
        "sleep" => {
            let Some(active) = parts.next().and_then(parse_u32) else {
                stats.note("usage: sleep <active_ms> [idle_ms]");
                return CommandResult::NoRender;
            };
            tune.active_sleep_ms = (active as u64).min(100);
            if let Some(idle) = parts.next().and_then(parse_u32) {
                tune.idle_sleep_ms = (idle as u64).min(100);
            }
            stats.note(format!("sleep={}/{}ms", tune.active_sleep_ms, tune.idle_sleep_ms));
            CommandResult::NoRender
        }
        "spin" => {
            let Some(deg_s) = parts.next().and_then(parse_f32) else {
                stats.note("usage: spin <-180..=180>");
                return CommandResult::NoRender;
            };
            tune.spin_deg_per_sec = clamp(deg_s, -180.0, 180.0);
            stats.note(format!("spin={:.1}d/s", tune.spin_deg_per_sec));
            CommandResult::NoRender
        }
        "clear" => match parts.next() {
            Some("on") | Some("1") => {
                tune.cpu_clear_on_gpu = true;
                stats.reset(now_ns);
                stats.note("begin=clear (stats reset)");
                CommandResult::Render
            }
            Some("off") | Some("0") => {
                tune.cpu_clear_on_gpu = false;
                stats.reset(now_ns);
                stats.note("begin=gpu-no-clear (stats reset)");
                CommandResult::Render
            }
            _ => {
                stats.note("usage: clear on|off");
                CommandResult::NoRender
            }
        },
        "mode" => match parts.next() {
            Some("gpu") => {
                if gpu_ok {
                    tune.force_cpu = false;
                    stats.reset(now_ns);
                    stats.note("mode=gpu (stats reset)");
                    CommandResult::Render
                } else {
                    stats.note("gpu unavailable (fallback active)");
                    CommandResult::NoRender
                }
            }
            Some("cpu") => {
                tune.force_cpu = true;
                stats.reset(now_ns);
                stats.note("mode=cpu (stats reset)");
                CommandResult::Render
            }
            _ => {
                stats.note("usage: mode gpu|cpu");
                CommandResult::NoRender
            }
        },
        "reset" => {
            stats.reset(now_ns);
            stats.note("stats reset");
            CommandResult::NoRender
        }
        "tui" => match parts.next() {
            Some("on") | Some("1") => {
                tune.tui_enabled = true;
                stats.note("tui on");
                CommandResult::NoRender
            }
            Some("off") | Some("0") => {
                tune.tui_enabled = false;
                status_line("skybox: tui off (type 'tui on' to restore)");
                CommandResult::NoRender
            }
            _ => {
                stats.note("usage: tui on|off");
                CommandResult::NoRender
            }
        },
        "quit" | "exit" => {
            status_line("skybox: exit");
            CommandResult::Quit
        }
        "full" | "fullscreen" | "1440p" => apply_layout(frame, layout, Layout::full_test_rig()),
        "1080p" => apply_layout(
            frame,
            layout,
            Layout {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
        ),
        "720p" => apply_layout(
            frame,
            layout,
            Layout {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            },
        ),
        "window" | "small" => apply_layout(frame, layout, Layout::window()),
        "size" | "resize" => {
            let Some((width, height)) = parse_size(parts.next(), parts.next()) else {
                status_line("skybox: usage size <w> <h> or size <w>x<h>");
                return CommandResult::NoRender;
            };
            apply_layout(
                frame,
                layout,
                Layout {
                    x: layout.x,
                    y: layout.y,
                    width,
                    height,
                },
            )
        }
        "pos" | "move" => {
            let Some(x) = parts.next().and_then(parse_i32) else {
                status_line("skybox: usage pos <x> <y>");
                return CommandResult::NoRender;
            };
            let Some(y) = parts.next().and_then(parse_i32) else {
                status_line("skybox: usage pos <x> <y>");
                return CommandResult::NoRender;
            };
            if frame.set_position(x, y).is_ok() {
                layout.x = x;
                layout.y = y;
                status_line(
                    format!(
                        "skybox: pos={}x{} size={}x{}",
                        layout.x, layout.y, layout.width, layout.height
                    )
                    .as_str(),
                );
            } else {
                status_line("skybox: position failed");
            }
            CommandResult::NoRender
        }
        _ => {
            status_line("skybox: unknown command, try help");
            CommandResult::NoRender
        }
    }
}

fn apply_layout(frame: &mut Frame, layout: &mut Layout, mut requested: Layout) -> CommandResult {
    requested.clamp_size();
    let size_changed = layout.width != requested.width || layout.height != requested.height;
    let size_ok = !size_changed || frame.resize(requested.width, requested.height).is_ok();
    if !size_ok {
        status_line(
            format!(
                "skybox: resize failed requested={}x{} current={}x{}",
                requested.width, requested.height, layout.width, layout.height
            )
            .as_str(),
        );
        return CommandResult::NoRender;
    }

    let pos_changed = layout.x != requested.x || layout.y != requested.y;
    let pos_ok = !pos_changed || frame.set_position(requested.x, requested.y).is_ok();
    if !pos_ok {
        status_line("skybox: position failed after resize");
    }

    *layout = Layout {
        x: if pos_ok { requested.x } else { layout.x },
        y: if pos_ok { requested.y } else { layout.y },
        width: requested.width,
        height: requested.height,
    };
    status_line(
        format!(
            "skybox: pos={}x{} size={}x{}",
            layout.x, layout.y, layout.width, layout.height
        )
        .as_str(),
    );
    CommandResult::Render
}

fn parse_size(first: Option<&str>, second: Option<&str>) -> Option<(u32, u32)> {
    if let Some(first) = first {
        if let Some((w, h)) = first.split_once('x').or_else(|| first.split_once('X')) {
            return Some((parse_u32(w)?, parse_u32(h)?));
        }
    }
    Some((parse_u32(first?)?, parse_u32(second?)?))
}

fn parse_u32(value: &str) -> Option<u32> {
    value.parse::<u32>().ok()
}

fn parse_i32(value: &str) -> Option<i32> {
    value.parse::<i32>().ok()
}

fn parse_f32(value: &str) -> Option<f32> {
    value.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn status_line(text: &str) {
    vsys::write_out(text.as_bytes());
    vsys::write_out(b"\n");
}

enum PresentOutcome {
    Presented,
    Retry,
}

struct PresentFailure {
    stage: &'static str,
    error: Ui4Error,
}

fn report_present_failure(context: &str, failure: PresentFailure) {
    status_line(
        format!(
            "skybox: {} stage={} error={:?}",
            context, failure.stage, failure.error
        )
        .as_str(),
    );
}

fn present_skybox(
    frame: &mut Frame,
    width: u32,
    height: u32,
    view: View,
    gpu_ready: &mut bool,
    tune: &TuneConfig,
    stats: &mut FrameStats,
    rgba: &mut Vec<u8>,
) -> Result<PresentOutcome, PresentFailure> {
    let use_gpu = *gpu_ready && !tune.force_cpu;
    let t0 = clock::monotonic_nanos();
    let begin_result = if use_gpu && !tune.cpu_clear_on_gpu {
        frame.begin_gpu_frame()
    } else {
        frame.begin(trueos::ui4_scene::rgba(0, 0, 0, 255))
    };
    let t1 = clock::monotonic_nanos();
    match begin_result {
        Ok(()) => {}
        Err(Ui4Error::Busy) => return Ok(PresentOutcome::Retry),
        Err(error) => {
            return Err(PresentFailure {
                stage: "begin",
                error,
            });
        }
    }

    if use_gpu {
        let params = skybox_render_params(width, height, view, tune.fov_y_deg);
        match frame.render_skybox_rgb565(&params) {
            Ok(()) => {
                frame
                    .publish(Damage::full(width, height))
                    .map_err(|error| PresentFailure {
                        stage: "publish",
                        error,
                    })?;
                let t2 = clock::monotonic_nanos();
                stats.record_frame(
                    t1.saturating_sub(t0) / 1_000,
                    t2.saturating_sub(t1) / 1_000,
                    t2.saturating_sub(t0) / 1_000,
                    t2,
                );
                return Ok(PresentOutcome::Presented);
            }
            Err(Ui4Error::Busy) => {
                return Err(PresentFailure {
                    stage: "gpu-retirement",
                    error: Ui4Error::Busy,
                });
            }
            Err(error) => {
                let msg = format!("gpu render failed error={error:?}, cpu fallback");
                status_line(format!("skybox: {msg}").as_str());
                stats.note(msg);
            }
        }
        *gpu_ready = false;
    }

    let needed = width as usize * height as usize * 4;
    if rgba.len() != needed {
        rgba.resize(needed, 0);
    }
    render_skybox(rgba, width as usize, height as usize, view, tune.fov_y_deg);
    frame
        .write_opaque_rgba8(rgba)
        .map_err(|error| PresentFailure {
            stage: "cpu-write",
            error,
        })?;
    frame
        .publish(Damage::full(width, height))
        .map_err(|error| PresentFailure {
            stage: "publish",
            error,
        })?;
    let t2 = clock::monotonic_nanos();
    stats.record_frame(
        t1.saturating_sub(t0) / 1_000,
        t2.saturating_sub(t1) / 1_000,
        t2.saturating_sub(t0) / 1_000,
        t2,
    );
    Ok(PresentOutcome::Presented)
}

fn skybox_render_params(width: u32, height: u32, view: View, fov_y_deg: f32) -> SkyboxRenderParams {
    let aspect = width as f32 / height as f32;
    let half_fov = 0.5 * fov_y_deg * PI / 180.0;
    let tan_half = libm::tanf(half_fov);
    let sin_yaw = libm::sinf(view.yaw);
    let cos_yaw = libm::cosf(view.yaw);
    let sin_pitch = libm::sinf(view.pitch);
    let cos_pitch = libm::cosf(view.pitch);

    let forward = Vec3::new(sin_yaw * cos_pitch, cos_yaw * cos_pitch, sin_pitch);
    let right = Vec3::new(cos_yaw, -sin_yaw, 0.0);
    let up = Vec3::new(-sin_yaw * sin_pitch, -cos_yaw * sin_pitch, cos_pitch);

    SkyboxRenderParams {
        right_x: right.x,
        right_y: right.y,
        right_z: right.z,
        up_x: up.x,
        up_y: up.y,
        up_z: up.z,
        forward_x: forward.x,
        forward_y: forward.y,
        forward_z: forward.z,
        aspect_tan_half_fov_y: aspect * tan_half,
        tan_half_fov_y: tan_half,
        rect_x: 0,
        rect_y: 0,
        rect_width: width,
        rect_height: height,
    }
}

fn render_skybox(out: &mut [u8], width: usize, height: usize, view: View, fov_y_deg: f32) {
    let aspect = width as f32 / height as f32;
    let half_fov = 0.5 * fov_y_deg * PI / 180.0;
    let focal_y = libm::tanf(half_fov);
    let sin_yaw = libm::sinf(view.yaw);
    let cos_yaw = libm::cosf(view.yaw);
    let sin_pitch = libm::sinf(view.pitch);
    let cos_pitch = libm::cosf(view.pitch);

    let forward = Vec3::new(sin_yaw * cos_pitch, cos_yaw * cos_pitch, sin_pitch);
    let right = Vec3::new(cos_yaw, -sin_yaw, 0.0);
    let up = Vec3::new(-sin_yaw * sin_pitch, -cos_yaw * sin_pitch, cos_pitch);

    for y in 0..height {
        let camera_y = (1.0 - 2.0 * ((y as f32 + 0.5) / height as f32)) * focal_y;
        for x in 0..width {
            let camera_x = (2.0 * ((x as f32 + 0.5) / width as f32) - 1.0) * aspect * focal_y;
            let direction = forward
                .add(right.mul(camera_x))
                .add(up.mul(camera_y))
                .normalized();
            let [r, g, b] = sample_fluidx3d_skybox(direction);
            let offset = (x + y * width) * 4;
            out[offset] = r;
            out[offset + 1] = g;
            out[offset + 2] = b;
            out[offset + 3] = 255;
        }
    }
}

fn sample_fluidx3d_skybox(direction: Vec3) -> [u8; 3] {
    let direction = direction.normalized();
    let fu = SKYBOX_WIDTH as f32 * (libm::atan2f(direction.x, direction.y) * HALF_INV_PI + 0.5);
    let fv = SKYBOX_HEIGHT as f32 * (libm::asinf(clamp(direction.z, -1.0, 1.0)) * -INV_PI + 0.5);

    let ua = clamp(fu as i32 as f32, 0.0, (SKYBOX_WIDTH - 1) as f32) as usize;
    let va = clamp(fv as i32 as f32, 0.0, (SKYBOX_HEIGHT - 1) as f32) as usize;
    let ub = (ua + 1) % SKYBOX_WIDTH;
    let vb = (va + 1).min(SKYBOX_HEIGHT - 1);

    let u1 = fu - ua as f32;
    let v1 = fv - va as f32;
    let u0 = 1.0 - u1;
    let v0 = 1.0 - v1;

    let s00 = rgb565_at(ua, va);
    let s01 = rgb565_at(ua, vb);
    let s10 = rgb565_at(ub, va);
    let s11 = rgb565_at(ub, vb);

    color_mix(color_mix(s00, s01, v0), color_mix(s10, s11, v0), u0)
}

fn rgb565_at(x: usize, y: usize) -> [u8; 3] {
    let offset = (x + y * SKYBOX_WIDTH) * 2;
    if offset + 1 >= SKYBOX_RGB565.len() {
        return [0, 0, 0];
    }
    let value = u16::from_le_bytes([SKYBOX_RGB565[offset], SKYBOX_RGB565[offset + 1]]);
    let r5 = ((value >> 11) & 0x1f) as u8;
    let g6 = ((value >> 5) & 0x3f) as u8;
    let b5 = (value & 0x1f) as u8;
    [
        (r5 << 3) | (r5 >> 2),
        (g6 << 2) | (g6 >> 4),
        (b5 << 3) | (b5 >> 2),
    ]
}

fn color_mix(c1: [u8; 3], c2: [u8; 3], w: f32) -> [u8; 3] {
    let inverse = 1.0 - w;
    [
        clamp_u8(w * c1[0] as f32 + inverse * c2[0] as f32 + 0.5),
        clamp_u8(w * c1[1] as f32 + inverse * c2[1] as f32 + 0.5),
        clamp_u8(w * c1[2] as f32 + inverse * c2[2] as f32 + 0.5),
    ]
}

fn shortest_angle_delta(from: f32, to: f32) -> f32 {
    let mut delta = wrap_angle(to - from);
    if delta > PI {
        delta -= TAU;
    }
    delta
}

fn wrap_angle(mut angle: f32) -> f32 {
    while angle < 0.0 {
        angle += TAU;
    }
    while angle >= TAU {
        angle -= TAU;
    }
    angle
}

fn clamp(value: f32, min: f32, max: f32) -> f32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

fn clamp_u8(value: f32) -> u8 {
    clamp(value, 0.0, 255.0) as u8
}
