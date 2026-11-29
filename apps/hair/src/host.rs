use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr, thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use hair::SunAngle;
use libloading::Library;

use crate::{
    Controls, TILT_LIMIT,
    hair_rope::{HairMotion, WIND_HEADING_COUNT},
    scene::Scene,
    shoot_clip::ShootClip,
    sky_light::{Key, MAX_KELVIN, MIN_KELVIN},
    spin_clip::SpinClip,
};

const TARGET_HZ: u64 = 45;
const FRAME_TIME: Duration = Duration::from_nanos(1_000_000_000 / TARGET_HZ);
const HELP: &str =
    "Hold A/D to orbit · Mouse wheel zooms · Left-drag sideways to roll or vertically to tilt";
const SPIN_KEYS: &str = "Hold J/K to spin the avatar · ramps from 45°/s to 112.5°/s";
const ROD_KEYS: &str = "1 wind strength · 2 wind direction · Shift reverses number steps";
const LIGHT_KEYS: &str =
    "4 sheen · 6 Kelvin +400 K · 7 sun angle or automatic sweep · Shift reverses number steps";
const WATER_KEYS: &str = "I/K volume  J/L flow speed  U/O viscosity";
const RADIANS_PER_PIXEL: f32 = 0.008;
const TURN_RADIANS_PER_SECOND: f32 = std::f32::consts::FRAC_PI_4;
const MAX_SPIN_RADIANS_PER_SECOND: f32 = 2.5 * TURN_RADIANS_PER_SECOND;
const SPIN_RAMP_SECONDS: f32 = 0.30;
const ZOOM_PER_NOTCH: f32 = 1.15;
const FARTHEST_ZOOM: f32 = 1.0 / 3.0;
const WIND_STRENGTH_MAX: u8 = 100;
const WIND_STRENGTH_STEP: u8 = 10;
const MAX_SHEEN: u8 = 9;
const KELVIN_STEP: u16 = 400;
const SUN_ANGLES: [&str; 5] = ["Centered", "High", "Clockwise", "Low", "Counterclockwise"];
const SUN_SWEEP_START: SunAngle = SunAngle::Sweep(-1.0);
const SUN_SWEEP_TRAVERSE_SECONDS: f64 = 4.0;

pub(crate) enum MotionClip {
    Spin(SpinClip),
    Shoot(ShootClip),
}

impl MotionClip {
    fn name(&self) -> &'static str {
        match self {
            Self::Spin(_) => "Spin",
            Self::Shoot(_) => "Shoot",
        }
    }

    fn duration(&self) -> f32 {
        match self {
            Self::Spin(clip) => clip.duration(),
            Self::Shoot(clip) => clip.duration(),
        }
    }

    pub(crate) fn pose_at(&self, seconds: f32, mut controls: Controls) -> Controls {
        match self {
            Self::Spin(clip) => controls.body_yaw = clip.yaw_at(seconds),
            Self::Shoot(clip) => controls.head_motion = Some(clip.pose_at(seconds)),
        }
        controls
    }
}

#[derive(Default)]
struct TurnKeys {
    orbit: [bool; 2],
    spin: [bool; 2],
    spin_ramp_elapsed: f32,
    replay_clip: bool,
}

impl TurnKeys {
    fn set(&mut self, scancode: i32, pressed: bool, repeat: bool, water: bool) -> bool {
        let held = match scancode {
            KEY_A => &mut self.orbit[0],
            KEY_D => &mut self.orbit[1],
            KEY_J if !water => &mut self.spin[0],
            KEY_K if !water => &mut self.spin[1],
            _ => return false,
        };
        if !repeat && *held != pressed {
            *held = pressed;
            if matches!(scancode, KEY_J | KEY_K) {
                self.spin_ramp_elapsed = 0.0;
            }
        }
        true
    }

    fn advance(&mut self, controls: &mut Controls, elapsed: Duration) {
        let elapsed = elapsed.as_secs_f32().min(0.1);
        let [left, right] = self.orbit;
        let orbit = i8::from(right) - i8::from(left);
        if orbit != 0 {
            controls.view_orbit = (controls.view_orbit
                + f32::from(orbit) * elapsed * TURN_RADIANS_PER_SECOND)
                .rem_euclid(std::f32::consts::TAU);
        }

        let [left, right] = self.spin;
        let spin = i8::from(right) - i8::from(left);
        if spin == 0 {
            return;
        }

        // Integrate the linear ramp separately from any time at full speed.
        let ramp_start = self.spin_ramp_elapsed;
        let ramp_time = elapsed.min(SPIN_RAMP_SECONDS - ramp_start);
        self.spin_ramp_elapsed = (ramp_start + ramp_time).min(SPIN_RAMP_SECONDS);
        let ramp_progress = (ramp_start + self.spin_ramp_elapsed) / (2.0 * SPIN_RAMP_SECONDS);
        let ramp_rate = TURN_RADIANS_PER_SECOND
            + ramp_progress * (MAX_SPIN_RADIANS_PER_SECOND - TURN_RADIANS_PER_SECOND);
        let angle = ramp_time * ramp_rate + (elapsed - ramp_time) * MAX_SPIN_RADIANS_PER_SECOND;
        controls.body_yaw =
            (controls.body_yaw + f32::from(spin) * angle).rem_euclid(std::f32::consts::TAU);
    }
}

pub(crate) fn run(
    width: u32,
    height: u32,
    mut controls: Controls,
    frames: Option<usize>,
    mut scene: Scene,
    clip: Option<MotionClip>,
) -> Result<()> {
    let pitch = c_int::try_from(width.checked_mul(4).context("window width is too large")?)?;
    let size = (pitch as usize)
        .checked_mul(height as usize)
        .context("window extent is too large")?;
    ensure!(width > 0 && height > 0, "window extent must be positive");
    let video = Video::open(c_int::try_from(width)?, c_int::try_from(height)?)?;
    if frames.is_none() && matches!(video.driver(), Some(b"offscreen" | b"dummy")) {
        bail!(
            "SDL selected a headless video driver. Use --frames for a smoke test or --snapshot for a still image."
        );
    }
    if frames.is_none() && rod_controls_active(&controls) {
        controls.sun_angle = SUN_SWEEP_START;
    }

    eprintln!("Hair · {HELP}");
    if controls.water {
        eprintln!("Hair · {WATER_KEYS}");
    } else {
        if let Some(clip) = &clip {
            eprintln!(
                "Hair · {} clip {:.3}s · Space replays",
                clip.name(),
                clip.duration()
            );
        }
        if !matches!(&clip, Some(MotionClip::Spin(_))) {
            eprintln!("Hair · {SPIN_KEYS}");
        }
        if matches!(&clip, Some(MotionClip::Shoot(_))) {
            eprintln!("Hair · 8 compare stabilized and original hair response");
        }
        if controls.curl_demo {
            eprintln!("Hair · 9 toggle curl and hairband flex · 1/2 wind strength and direction");
        }
        if rod_controls_active(&controls) {
            eprintln!("Hair · {ROD_KEYS}");
            eprintln!("Hair · {LIGHT_KEYS}");
        }
    }
    let mut fps = None;
    let mut turns = TurnKeys::default();
    video.set_title(&window_title(&controls, fps, clip.as_ref()));
    let mut pixels = vec![0; size];
    let mut shown = 0;
    let mut report_count = 0;
    let mut report_start = Instant::now();
    let mut previous_frame = report_start;
    let mut clip_start = report_start;
    let mut sun_sweep_started = report_start;
    let mut last_clip_frame = None;
    let clip_intervals = clip
        .as_ref()
        .map(|clip| (clip.duration() * TARGET_HZ as f32).ceil() as usize);
    while frames.is_none_or(|limit| shown < limit) {
        let now = Instant::now();
        let previous_tuning = controls.rod_tuning;
        let previous_lights = controls.light_levels;
        let previous_sun_angle = controls.sun_angle;
        let previous_stabilize = controls.stabilize_head_motion;
        let previous_curls = controls.flex_curls;
        if !video.poll(&mut controls, &mut turns) {
            break;
        }
        turns.advance(&mut controls, now.duration_since(previous_frame));
        previous_frame = now;

        let mut posed = controls;
        if let Some((clip, intervals)) = clip.as_ref().zip(clip_intervals) {
            if std::mem::take(&mut turns.replay_clip) {
                clip_start = now;
                last_clip_frame = None;
                scene.reset_rods(clip.pose_at(0.0, controls))?;
            }
            let frame =
                (now.duration_since(clip_start).as_nanos() / FRAME_TIME.as_nanos()) as usize;
            let pose_at = |frame: usize| {
                clip.pose_at(
                    (frame as f32 / TARGET_HZ as f32).min(clip.duration()),
                    controls,
                )
            };
            // Catch up a few simulation frames after a slow draw. Keep the
            // authored playback clock in sync after a long window stall.
            let first = last_clip_frame
                .map_or(0, |last| last + 1)
                .max(frame.saturating_sub(4));
            for step in first..=frame {
                scene.advance(pose_at(step));
            }
            if frame >= intervals && last_clip_frame.is_none_or(|last| last < intervals) {
                eprintln!("Hair · {} clip finished · Space replays", clip.name());
            }
            last_clip_frame = Some(frame);
            posed = pose_at(frame);
        } else {
            scene.advance(posed);
        }
        if matches!(controls.sun_angle, SunAngle::Sweep(_)) {
            if !matches!(previous_sun_angle, SunAngle::Sweep(_)) {
                sun_sweep_started = now;
            }
            posed.sun_angle = SunAngle::Sweep(sun_sweep_position(now - sun_sweep_started));
        }
        scene.draw(posed, &mut pixels);
        video.present(&pixels, pitch)?;
        shown += 1;
        report_count += 1;
        let report_interval = report_start.elapsed();
        let report_due = report_interval >= Duration::from_secs(1);
        if report_due {
            fps = Some(report_count as f32 / report_interval.as_secs_f32());
            report_start = Instant::now();
            report_count = 0;
        }
        if report_due
            || previous_tuning != controls.rod_tuning
            || previous_lights != controls.light_levels
            || previous_sun_angle != controls.sun_angle
            || previous_stabilize != controls.stabilize_head_motion
            || previous_curls != controls.flex_curls
        {
            video.set_title(&window_title(&controls, fps, clip.as_ref()));
        }
        thread::sleep(FRAME_TIME.saturating_sub(now.elapsed()));
    }
    if frames.is_some() {
        eprintln!("Presented {shown} frames with SDL2.");
    }
    Ok(())
}

fn window_title(controls: &Controls, fps: Option<f32>, clip: Option<&MotionClip>) -> String {
    let fps = fps.map_or_else(String::new, |fps| format!(" · {fps:.1} FPS"));
    if controls.water {
        format!(
            "Hair · Water{fps} · A/D orbit · Volume {:.2}× · Flow {:.2}× · Viscosity {:.3} · {WATER_KEYS}",
            controls.water_volume, controls.flow.speed, controls.flow.viscosity,
        )
    } else if rod_controls_active(controls) {
        let motion = match clip {
            Some(MotionClip::Spin(_)) => "Spin clip · Space replay",
            Some(MotionClip::Shoot(_)) if controls.stabilize_head_motion => {
                "Shoot · Space replay · Stabilized (8)"
            }
            Some(MotionClip::Shoot(_)) => "Shoot · Space replay · Original (8)",
            None => "J/K spin",
        };
        let curls = if controls.curl_demo {
            if controls.flex_curls {
                " · Flex on (9)"
            } else {
                " · Flex off (9)"
            }
        } else {
            ""
        };
        let light = match controls.light_levels.key {
            Key::Neutral => "White".to_owned(),
            Key::Sunrise => "Sunrise".to_owned(),
            Key::Kelvin(temperature) => format!("Kelvin {temperature} K (6)"),
        };
        let sun = match controls.sun_angle {
            SunAngle::Preset(index) => SUN_ANGLES[usize::from(index)],
            SunAngle::Sweep(_) => "Sweep",
        };
        format!(
            "Hair guides{fps}{curls} · {motion} · {light} · Sheen {}/{MAX_SHEEN} (4) · Sun {sun} (7) · A/D orbit · Root 3px · Taper from 50% · Wind {}% toward {} (1/2)",
            controls.light_levels.sheen,
            controls.rod_tuning.wind_strength_percent,
            controls.rod_tuning.wind_heading_label(),
        )
    } else if let Some(motion) = controls.hair_motion {
        format!("Hair · {}{fps} · {SPIN_KEYS} · {HELP}", motion.label())
    } else {
        format!("Hair{fps} · {SPIN_KEYS} · {HELP}")
    }
}

fn rod_controls_active(controls: &Controls) -> bool {
    !controls.water && controls.hair_motion == Some(HairMotion::Rod)
}

fn sun_sweep_position(elapsed: Duration) -> f32 {
    let phase = (elapsed.as_secs_f64() / SUN_SWEEP_TRAVERSE_SECONDS) % 2.0;
    (1.0 - 2.0 * (phase - 1.0).abs()) as f32
}

fn cycle_index(value: u8, count: u8, backward: bool) -> u8 {
    let step = if backward { count - 1 } else { 1 };
    (value + step) % count
}

fn rod_key(controls: &mut Controls, scancode: i32, repeat: bool, modifiers: u16) {
    if repeat || !rod_controls_active(controls) {
        return;
    }
    let backward = modifiers & MOD_SHIFT != 0;
    match scancode {
        KEY_1 => {
            let strength = &mut controls.rod_tuning.wind_strength_percent;
            *strength = match (backward, *strength) {
                (true, 0) => WIND_STRENGTH_MAX,
                (true, value) => value.saturating_sub(WIND_STRENGTH_STEP),
                (false, WIND_STRENGTH_MAX) => 0,
                (false, value) => value
                    .saturating_add(WIND_STRENGTH_STEP)
                    .min(WIND_STRENGTH_MAX),
            };
        }
        KEY_2 => {
            let heading = &mut controls.rod_tuning.wind_heading;
            *heading = cycle_index(*heading, WIND_HEADING_COUNT, backward);
        }
        KEY_4 => {
            let sheen = &mut controls.light_levels.sheen;
            *sheen = cycle_index(*sheen, MAX_SHEEN + 1, backward);
        }
        KEY_6 => {
            controls.light_kelvin = if backward {
                controls
                    .light_kelvin
                    .saturating_sub(KELVIN_STEP)
                    .max(MIN_KELVIN)
            } else {
                controls
                    .light_kelvin
                    .saturating_add(KELVIN_STEP)
                    .min(MAX_KELVIN)
            };
            controls.light_levels.key = Key::Kelvin(controls.light_kelvin);
        }
        KEY_7 => {
            let sweep_index = SUN_ANGLES.len() as u8;
            let index = match controls.sun_angle {
                SunAngle::Preset(index) => index,
                SunAngle::Sweep(_) => sweep_index,
            };
            let next = cycle_index(index, sweep_index + 1, backward);
            controls.sun_angle = if next == sweep_index {
                SUN_SWEEP_START
            } else {
                SunAngle::Preset(next)
            };
        }
        _ => (),
    }
}

fn wheel_zoom(zoom: f32, wheel: MouseWheelEvent, precise_y: Option<f32>) -> f32 {
    let steps = precise_y
        .filter(|steps| steps.is_finite() && *steps != 0.0)
        .unwrap_or(wheel.y as f32);
    let steps = if wheel.direction == MOUSE_WHEEL_FLIPPED {
        -steps
    } else {
        steps
    };
    (zoom * ZOOM_PER_NOTCH.powf(steps)).clamp(FARTHEST_ZOOM, 1.0)
}

const INIT_VIDEO: u32 = 0x20;
const WINDOW_CENTERED: c_int = 0x2fff_0000;
const WINDOW_RESIZABLE: u32 = 0x20;
const WINDOW_HIGH_DPI: u32 = 0x2000;
const TEXTURE_STREAMING: c_int = 1;
const RGBA32: u32 = if cfg!(target_endian = "little") {
    376_840_196 // SDL_PIXELFORMAT_ABGR8888
} else {
    373_694_468 // SDL_PIXELFORMAT_RGBA8888
};

const QUIT: u32 = 0x100;
const WINDOW_EVENT: u32 = 0x200;
const WINDOW_FOCUS_LOST: u8 = 13;
const WINDOW_CLOSE: u8 = 14;
const KEY_DOWN: u32 = 0x300;
const KEY_UP: u32 = 0x301;
const MOUSE_MOTION: u32 = 0x400;
const MOUSE_WHEEL: u32 = 0x403;
const MOUSE_LEFT_MASK: u32 = 1; // SDL_BUTTON_LMASK
const MOUSE_WHEEL_FLIPPED: u32 = 1;
const KEY_A: i32 = 4;
const KEY_D: i32 = 7;
const KEY_1: i32 = 30;
const KEY_2: i32 = 31;
const KEY_4: i32 = 33;
const KEY_6: i32 = 35;
const KEY_7: i32 = 36;
const KEY_8: i32 = 37;
const KEY_9: i32 = 38;
const KEY_SPACE: i32 = 44;
const KEY_I: i32 = 12;
const KEY_J: i32 = 13;
const KEY_K: i32 = 14;
const KEY_L: i32 = 15;
const KEY_O: i32 = 18;
const KEY_U: i32 = 20;
const MOD_SHIFT: u16 = 0x0003; // SDL KMOD_LSHIFT | KMOD_RSHIFT

#[derive(Clone, Copy)]
#[repr(C)]
struct WindowEvent {
    kind: u32,
    timestamp: u32,
    window_id: u32,
    event: u8,
    padding: [u8; 3],
    data: [i32; 2],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct KeyboardEvent {
    kind: u32,
    timestamp: u32,
    window_id: u32,
    state: u8,
    repeat: u8,
    padding: [u8; 2],
    scancode: i32,
    _keycode: i32,
    modifiers: u16,
    unused: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct MouseMotionEvent {
    kind: u32,
    timestamp: u32,
    window_id: u32,
    which: u32,
    state: u32,
    x: i32,
    y: i32,
    xrel: i32,
    yrel: i32,
}

impl MouseMotionEvent {
    fn apply_drag(self, controls: &mut Controls) {
        if self.state & MOUSE_LEFT_MASK == 0 {
            return;
        }
        controls.roll = (controls.roll + self.xrel as f32 * RADIANS_PER_PIXEL)
            .rem_euclid(std::f32::consts::TAU);
        controls.tilt =
            (controls.tilt + self.yrel as f32 * RADIANS_PER_PIXEL).clamp(-TILT_LIMIT, TILT_LIMIT);
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct MouseWheelEvent {
    kind: u32,
    timestamp: u32,
    window_id: u32,
    which: u32,
    x: i32,
    y: i32,
    direction: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct PreciseMouseWheelEvent {
    wheel: MouseWheelEvent,
    precise_x: f32,
    precise_y: f32,
}

#[repr(C)]
union Event {
    kind: u32,
    window: WindowEvent,
    key: KeyboardEvent,
    mouse: MouseMotionEvent,
    wheel: MouseWheelEvent,
    precise_wheel: PreciseMouseWheelEvent,
    // SDL2's public event union occupies 56 bytes on 32/64-bit targets.
    storage: [u64; 7],
}

type Handle = *mut c_void;

struct Sdl {
    _library: Library,
    precise_wheel: bool,
    init: unsafe extern "C" fn(u32) -> c_int,
    quit: unsafe extern "C" fn(),
    get_error: unsafe extern "C" fn() -> *const c_char,
    get_driver: unsafe extern "C" fn() -> *const c_char,
    create_window: unsafe extern "C" fn(*const c_char, c_int, c_int, c_int, c_int, u32) -> Handle,
    destroy_window: unsafe extern "C" fn(Handle),
    set_title: unsafe extern "C" fn(Handle, *const c_char),
    create_renderer: unsafe extern "C" fn(Handle, c_int, u32) -> Handle,
    destroy_renderer: unsafe extern "C" fn(Handle),
    set_logical_size: unsafe extern "C" fn(Handle, c_int, c_int) -> c_int,
    create_texture: unsafe extern "C" fn(Handle, u32, c_int, c_int, c_int) -> Handle,
    destroy_texture: unsafe extern "C" fn(Handle),
    update_texture: unsafe extern "C" fn(Handle, *const c_void, *const c_void, c_int) -> c_int,
    render_clear: unsafe extern "C" fn(Handle) -> c_int,
    render_copy: unsafe extern "C" fn(Handle, Handle, *const c_void, *const c_void) -> c_int,
    render_present: unsafe extern "C" fn(Handle),
    poll_event: unsafe extern "C" fn(*mut Event) -> c_int,
}

impl Sdl {
    fn load() -> Result<Self> {
        // Resolve the SDL2 runtime soname shipped by Linux distributions. This keeps
        // snapshot generation usable on machines with no SDL development package.
        let library = unsafe { Library::new("libSDL2-2.0.so.0") }
            .context("load SDL2 (the libSDL2-2.0.so.0 runtime library)")?;
        macro_rules! symbol {
            ($name:literal) => {{
                // Each inferred pointer type matches the corresponding SDL2 C ABI.
                *unsafe { library.get(concat!($name, "\0").as_bytes()) }.context($name)?
            }};
        }
        let get_version: unsafe extern "C" fn(*mut u8) = symbol!("SDL_GetVersion");
        let mut version = [0u8; 3];
        unsafe { get_version(version.as_mut_ptr()) };
        Ok(Self {
            precise_wheel: version >= [2, 0, 18],
            init: symbol!("SDL_Init"),
            quit: symbol!("SDL_Quit"),
            get_error: symbol!("SDL_GetError"),
            get_driver: symbol!("SDL_GetCurrentVideoDriver"),
            create_window: symbol!("SDL_CreateWindow"),
            destroy_window: symbol!("SDL_DestroyWindow"),
            set_title: symbol!("SDL_SetWindowTitle"),
            create_renderer: symbol!("SDL_CreateRenderer"),
            destroy_renderer: symbol!("SDL_DestroyRenderer"),
            set_logical_size: symbol!("SDL_RenderSetLogicalSize"),
            create_texture: symbol!("SDL_CreateTexture"),
            destroy_texture: symbol!("SDL_DestroyTexture"),
            update_texture: symbol!("SDL_UpdateTexture"),
            render_clear: symbol!("SDL_RenderClear"),
            render_copy: symbol!("SDL_RenderCopy"),
            render_present: symbol!("SDL_RenderPresent"),
            poll_event: symbol!("SDL_PollEvent"),
            _library: library,
        })
    }

    fn error(&self, what: &str) -> anyhow::Error {
        let message = unsafe { CStr::from_ptr((self.get_error)()) }.to_string_lossy();
        anyhow::anyhow!("{what}: {message}")
    }

    fn check(&self, status: c_int, what: &str) -> Result<()> {
        if status < 0 {
            return Err(self.error(what));
        }
        Ok(())
    }
}

struct Video {
    sdl: Sdl,
    window: Handle,
    renderer: Handle,
    texture: Handle,
}

impl Video {
    fn open(width: c_int, height: c_int) -> Result<Self> {
        let sdl = Sdl::load()?;
        sdl.check(unsafe { (sdl.init)(INIT_VIDEO) }, "initialize SDL2 video")?;
        let mut video = Self {
            sdl,
            window: ptr::null_mut(),
            renderer: ptr::null_mut(),
            texture: ptr::null_mut(),
        };
        video.window = unsafe {
            (video.sdl.create_window)(
                c"Hair".as_ptr(),
                WINDOW_CENTERED,
                WINDOW_CENTERED,
                width,
                height,
                WINDOW_RESIZABLE | WINDOW_HIGH_DPI,
            )
        };
        if video.window.is_null() {
            return Err(video.sdl.error("create the Hair window"));
        }
        video.renderer = unsafe { (video.sdl.create_renderer)(video.window, -1, 0) };
        if video.renderer.is_null() {
            return Err(video.sdl.error("create the SDL2 renderer"));
        }
        video.sdl.check(
            unsafe { (video.sdl.set_logical_size)(video.renderer, width, height) },
            "set the render extent",
        )?;
        video.texture = unsafe {
            (video.sdl.create_texture)(video.renderer, RGBA32, TEXTURE_STREAMING, width, height)
        };
        if video.texture.is_null() {
            return Err(video.sdl.error("allocate the RGBA frame texture"));
        }
        Ok(video)
    }

    fn driver(&self) -> Option<&[u8]> {
        let driver = unsafe { (self.sdl.get_driver)() };
        (!driver.is_null()).then(|| unsafe { CStr::from_ptr(driver) }.to_bytes())
    }

    fn poll(&self, controls: &mut Controls, turns: &mut TurnKeys) -> bool {
        let mut event = Event { storage: [0; 7] };
        while unsafe { (self.sdl.poll_event)(&mut event) } == 1 {
            match unsafe { event.kind } {
                QUIT => return false,
                WINDOW_EVENT => match unsafe { event.window.event } {
                    WINDOW_CLOSE => return false,
                    WINDOW_FOCUS_LOST => *turns = TurnKeys::default(),
                    _ => (),
                },
                MOUSE_MOTION => unsafe { event.mouse }.apply_drag(controls),
                MOUSE_WHEEL => {
                    // SDL 2.0.18 added the fractional deltas after the stable wheel fields.
                    let precise_y = self
                        .sdl
                        .precise_wheel
                        .then(|| unsafe { event.precise_wheel.precise_y });
                    controls.zoom = wheel_zoom(controls.zoom, unsafe { event.wheel }, precise_y);
                }
                kind @ (KEY_DOWN | KEY_UP) => {
                    let key = unsafe { event.key };
                    let pressed = kind == KEY_DOWN;
                    if pressed && key.repeat == 0 {
                        match key.scancode {
                            KEY_SPACE => turns.replay_clip = true,
                            KEY_8 if controls.head_motion.is_some() => {
                                controls.stabilize_head_motion = !controls.stabilize_head_motion;
                            }
                            KEY_9 if controls.curl_demo => {
                                controls.flex_curls = !controls.flex_curls
                            }
                            _ => {}
                        }
                    }
                    if turns.set(key.scancode, pressed, key.repeat != 0, controls.water) || !pressed
                    {
                        continue;
                    }
                    if controls.water {
                        match key.scancode {
                            KEY_I => controls.water_volume = (controls.water_volume + 0.1).min(2.5),
                            KEY_K => {
                                controls.water_volume = (controls.water_volume - 0.1).max(0.15)
                            }
                            KEY_J => controls.flow.speed = (controls.flow.speed - 0.1).max(0.4),
                            KEY_L => controls.flow.speed = (controls.flow.speed + 0.1).min(1.5),
                            KEY_U => {
                                controls.flow.viscosity =
                                    (controls.flow.viscosity - 0.006).max(0.022)
                            }
                            KEY_O => {
                                controls.flow.viscosity =
                                    (controls.flow.viscosity + 0.006).min(0.12)
                            }
                            _ => (),
                        }
                    } else {
                        rod_key(controls, key.scancode, key.repeat != 0, key.modifiers);
                    }
                }
                _ => (),
            }
        }
        true
    }

    fn present(&self, pixels: &[u8], pitch: c_int) -> Result<()> {
        self.sdl.check(
            unsafe {
                (self.sdl.update_texture)(self.texture, ptr::null(), pixels.as_ptr().cast(), pitch)
            },
            "upload the RGBA frame",
        )?;
        self.sdl.check(
            unsafe { (self.sdl.render_clear)(self.renderer) },
            "clear the window",
        )?;
        self.sdl.check(
            unsafe {
                (self.sdl.render_copy)(self.renderer, self.texture, ptr::null(), ptr::null())
            },
            "draw the RGBA frame",
        )?;
        unsafe { (self.sdl.render_present)(self.renderer) };
        Ok(())
    }

    fn set_title(&self, title: &str) {
        if let Ok(title) = CString::new(title) {
            unsafe { (self.sdl.set_title)(self.window, title.as_ptr()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_orbit_keys_turn_at_elapsed_rate_and_cancel_each_other() {
        let mut turns = TurnKeys::default();
        let mut controls = Controls::default();
        let frame = Duration::from_millis(25);
        turns.advance(&mut controls, frame);
        assert_eq!(controls.view_orbit, 0.0);

        turns.set(KEY_D, true, false, false);
        for _ in 0..80 {
            turns.advance(&mut controls, frame);
        }
        assert!((controls.view_orbit - std::f32::consts::FRAC_PI_2).abs() < 1e-5);
        assert_eq!(controls.body_yaw, 0.0);

        turns.set(KEY_A, true, false, false);
        let side = controls.view_orbit;
        turns.advance(&mut controls, frame);
        assert_eq!(controls.view_orbit, side);

        turns.set(KEY_D, false, false, false);
        turns.advance(&mut controls, frame);
        assert!((controls.view_orbit - (side - 0.025 * TURN_RADIANS_PER_SECOND)).abs() < 1e-6);
        turns.set(KEY_A, false, false, false);
        let stopped = controls.view_orbit;
        turns.advance(&mut controls, frame);
        assert_eq!(controls.view_orbit, stopped);

        controls.view_orbit = 0.0;
        turns.set(KEY_A, true, false, false);
        turns.advance(&mut controls, frame);
        assert!(
            (controls.view_orbit - (std::f32::consts::TAU - 0.025 * TURN_RADIANS_PER_SECOND)).abs()
                < 1e-6
        );
    }

    #[test]
    fn held_spin_keys_turn_the_body_and_leave_water_bindings_available() {
        let frame = Duration::from_millis(25);
        let mut turns = TurnKeys::default();
        let mut controls = Controls::default();
        assert!(!turns.set(KEY_J, true, false, true));
        assert!(!turns.set(KEY_K, true, false, true));
        assert!(turns.set(KEY_K, true, true, false));
        turns.advance(&mut controls, frame);
        assert_eq!(controls.body_yaw, 0.0);

        assert!(turns.set(KEY_K, true, false, false));
        turns.advance(&mut controls, frame);
        let first_step = controls.body_yaw;
        assert!(first_step > TURN_RADIANS_PER_SECOND * frame.as_secs_f32());
        assert!(first_step < MAX_SPIN_RADIANS_PER_SECOND * frame.as_secs_f32());
        for _ in 1..40 {
            turns.advance(&mut controls, frame);
        }
        let expected = MAX_SPIN_RADIANS_PER_SECOND
            - SPIN_RAMP_SECONDS * (MAX_SPIN_RADIANS_PER_SECOND - TURN_RADIANS_PER_SECOND) * 0.5;
        assert!((controls.body_yaw - expected).abs() < 1e-5);
        assert_eq!(controls.view_orbit, 0.0);

        assert!(turns.set(KEY_J, true, false, false));
        let turned = controls.body_yaw;
        turns.advance(&mut controls, frame);
        assert_eq!(controls.body_yaw, turned);

        assert!(turns.set(KEY_K, false, false, false));
        turns.advance(&mut controls, frame);
        assert!((controls.body_yaw - (turned - first_step)).abs() < 1e-6);
        assert!(turns.set(KEY_J, false, false, false));
        let released = controls.body_yaw;
        turns.advance(&mut controls, frame);
        assert_eq!(controls.body_yaw, released);
    }

    #[test]
    fn mouse_motion_rolls_and_tilts_only_during_a_left_drag() {
        let mut controls = Controls::default();
        let mut motion = MouseMotionEvent {
            kind: MOUSE_MOTION,
            timestamp: 0,
            window_id: 0,
            which: 0,
            state: 0,
            x: 100,
            y: 100,
            xrel: 20,
            yrel: -30,
        };
        motion.apply_drag(&mut controls);
        assert_eq!((controls.roll, controls.tilt), (0.0, 0.0));

        motion.state = MOUSE_LEFT_MASK;
        motion.apply_drag(&mut controls);
        let drag_pose = (20.0 * RADIANS_PER_PIXEL, -30.0 * RADIANS_PER_PIXEL);
        assert_eq!((controls.roll, controls.tilt), drag_pose);

        motion.state = 0;
        motion.apply_drag(&mut controls);
        assert_eq!((controls.roll, controls.tilt), drag_pose);
    }

    #[test]
    fn wheel_zoom_honors_the_close_limit_and_fractional_direction() {
        let mut wheel = MouseWheelEvent {
            kind: MOUSE_WHEEL,
            timestamp: 0,
            window_id: 0,
            which: 0,
            x: 1,
            y: 1,
            direction: 0,
        };
        assert_eq!(wheel_zoom(1.0, wheel, None), 1.0);
        let farther = wheel_zoom(1.0, wheel, Some(-0.5));
        assert!((1.0 / ZOOM_PER_NOTCH..1.0).contains(&farther));
        assert!((wheel_zoom(farther, wheel, Some(0.5)) - 1.0).abs() < 1e-6);

        wheel.direction = MOUSE_WHEEL_FLIPPED;
        assert_eq!(wheel_zoom(1.0, wheel, Some(100.0)), FARTHEST_ZOOM);
        assert_eq!(
            wheel_zoom(1.0, wheel, None),
            wheel_zoom(1.0, wheel, Some(0.0))
        );
        wheel.direction = 0;
        wheel.y = 0;
        assert_eq!(wheel_zoom(farther, wheel, None), farther);
    }

    #[test]
    fn one_cycles_strength_and_two_cycles_heading_independently() {
        let mut controls = Controls {
            hair_motion: Some(HairMotion::Rod),
            water: false,
            ..Controls::default()
        };
        assert_eq!(controls.rod_tuning.wind_strength_percent, 0);
        assert_eq!(controls.rod_tuning.wind_heading, 1);
        for strength in (10..=100).step_by(10) {
            rod_key(&mut controls, KEY_1, false, 0);
            assert_eq!(controls.rod_tuning.wind_strength_percent, strength);
            rod_key(&mut controls, KEY_1, true, 0);
            assert_eq!(controls.rod_tuning.wind_strength_percent, strength);
        }
        rod_key(&mut controls, KEY_1, false, 0);
        assert_eq!(controls.rod_tuning.wind_strength_percent, 0);
        rod_key(&mut controls, KEY_1, false, MOD_SHIFT);
        assert_eq!(controls.rod_tuning.wind_strength_percent, 100);
        rod_key(&mut controls, KEY_1, false, MOD_SHIFT);
        assert_eq!(controls.rod_tuning.wind_strength_percent, 90);
        assert_eq!(controls.rod_tuning.wind_heading, 1);

        for step in 1..=WIND_HEADING_COUNT {
            let heading = (1 + step) % WIND_HEADING_COUNT;
            rod_key(&mut controls, KEY_2, false, 0);
            assert_eq!(controls.rod_tuning.wind_heading, heading);
            rod_key(&mut controls, KEY_2, true, 0);
            assert_eq!(controls.rod_tuning.wind_heading, heading);
        }
        rod_key(&mut controls, KEY_2, false, MOD_SHIFT);
        assert_eq!(controls.rod_tuning.wind_heading, 0);
        rod_key(&mut controls, KEY_2, false, MOD_SHIFT);
        assert_eq!(controls.rod_tuning.wind_heading, WIND_HEADING_COUNT - 1);
        assert_eq!(controls.rod_tuning.wind_strength_percent, 90);
    }

    #[test]
    fn guide_title_reports_fixed_line_style_wind_and_orbit() {
        let mut controls = Controls {
            hair_motion: Some(HairMotion::Rod),
            water: false,
            ..Controls::default()
        };
        assert_eq!(
            window_title(&controls, None, None),
            "Hair guides · J/K spin · White · Sheen 5/9 (4) · Sun Centered (7) · A/D orbit · Root 3px · Taper from 50% · Wind 0% toward +X/+Z (1/2)"
        );
        rod_key(&mut controls, KEY_1, false, 0);
        assert_eq!(
            window_title(&controls, Some(45.0), None),
            "Hair guides · 45.0 FPS · J/K spin · White · Sheen 5/9 (4) · Sun Centered (7) · A/D orbit · Root 3px · Taper from 50% · Wind 10% toward +X/+Z (1/2)"
        );
    }

    #[test]
    fn kelvin_and_sheen_keys_step_without_repeats() {
        let mut controls = Controls {
            hair_motion: Some(HairMotion::Rod),
            water: false,
            light_kelvin: MAX_KELVIN - KELVIN_STEP,
            ..Controls::default()
        };
        rod_key(&mut controls, KEY_6, true, 0);
        assert_eq!(controls.light_levels.key, Key::Neutral);
        rod_key(&mut controls, KEY_6, false, 0);
        rod_key(&mut controls, KEY_6, false, 0);
        assert_eq!(controls.light_levels.key, Key::Kelvin(MAX_KELVIN));
        assert!(window_title(&controls, None, None).contains("Kelvin 9000 K (6)"));
        rod_key(&mut controls, KEY_6, false, MOD_SHIFT);
        assert_eq!(
            controls.light_levels.key,
            Key::Kelvin(MAX_KELVIN - KELVIN_STEP)
        );

        controls.light_levels.sheen = MAX_SHEEN;
        rod_key(&mut controls, KEY_4, false, 0);
        rod_key(&mut controls, KEY_4, true, 0);
        assert_eq!(controls.light_levels.sheen, 0);
        rod_key(&mut controls, KEY_4, false, MOD_SHIFT);
        assert_eq!(controls.light_levels.sheen, MAX_SHEEN);
    }

    #[test]
    fn top_row_seven_cycles_sun_angle_without_key_repeats() {
        let mut controls = Controls {
            hair_motion: Some(HairMotion::Rod),
            water: false,
            ..Controls::default()
        };
        assert_eq!(controls.sun_angle, SunAngle::Preset(0));
        for (angle, label) in [
            (SunAngle::Preset(1), "High"),
            (SunAngle::Preset(2), "Clockwise"),
            (SunAngle::Preset(3), "Low"),
            (SunAngle::Preset(4), "Counterclockwise"),
            (SUN_SWEEP_START, "Sweep"),
            (SunAngle::Preset(0), "Centered"),
        ] {
            rod_key(&mut controls, KEY_7, false, 0);
            rod_key(&mut controls, KEY_7, true, 0);
            assert_eq!(controls.sun_angle, angle);
            assert!(window_title(&controls, None, None).contains(&format!("Sun {label} (7)")));
        }
        rod_key(&mut controls, KEY_7, false, MOD_SHIFT);
        assert_eq!(controls.sun_angle, SUN_SWEEP_START);
        rod_key(&mut controls, KEY_7, false, MOD_SHIFT);
        assert_eq!(controls.sun_angle, SunAngle::Preset(4));
    }

    #[test]
    fn sun_sweep_reverses_at_each_end_and_loops_at_constant_speed() {
        for (seconds, position) in [
            (0.0, -1.0),
            (1.0, -0.5),
            (2.0, 0.0),
            (3.0, 0.5),
            (4.0, 1.0),
            (4.5, 0.75),
            (6.0, 0.0),
            (8.0, -1.0),
            (9.0, -0.5),
        ] {
            assert_eq!(
                sun_sweep_position(Duration::from_secs_f64(seconds)),
                position
            );
        }
    }

    #[test]
    fn rod_tuning_ignores_other_keys_and_modes() {
        let mut controls = Controls {
            hair_motion: Some(HairMotion::Rod),
            water: false,
            ..Controls::default()
        };
        let initial_tuning = controls.rod_tuning;
        let initial_lights = controls.light_levels;
        const RETIRED_STYLE_KEYS: [i32; 11] = [
            11, 12, 13, 14, 20, 29, // H/I/J/K/U/Z
            32, 34, 37, 38, 39, // 3/5/8/9/0
        ];
        const KEYPAD_FIVE: i32 = 93;
        const KEYPAD_SIX: i32 = 94;
        const KEYPAD_SEVEN: i32 = 95;
        const KEYPAD_EIGHT: i32 = 96;
        const KEYPAD_ZERO: i32 = 98;
        for scancode in [
            KEY_A,
            KEY_D,
            KEY_L,
            KEYPAD_FIVE,
            KEYPAD_SIX,
            KEYPAD_SEVEN,
            KEYPAD_EIGHT,
            KEYPAD_ZERO,
            43,
        ]
        .into_iter()
        .chain(RETIRED_STYLE_KEYS)
        {
            rod_key(&mut controls, scancode, false, 0);
        }
        assert!(controls.rod_tuning == initial_tuning);
        assert_eq!(controls.light_levels, initial_lights);
        assert_eq!(controls.sun_angle, SunAngle::Preset(0));

        controls.water = true;
        for scancode in [KEY_1, KEY_2, KEY_4, KEY_6, KEY_7] {
            rod_key(&mut controls, scancode, false, 0);
        }
        assert!(controls.rod_tuning == initial_tuning);
        assert_eq!(controls.light_levels, initial_lights);
        assert_eq!(controls.sun_angle, SunAngle::Preset(0));
        controls.water = false;
        for motion in [Some(HairMotion::Spring), Some(HairMotion::Rope), None] {
            controls.hair_motion = motion;
            for scancode in [KEY_1, KEY_2, KEY_4, KEY_6, KEY_7] {
                rod_key(&mut controls, scancode, false, 0);
            }
            assert!(controls.rod_tuning == initial_tuning);
            assert_eq!(controls.light_levels, initial_lights);
            assert_eq!(controls.sun_angle, SunAngle::Preset(0));
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        unsafe {
            if !self.texture.is_null() {
                (self.sdl.destroy_texture)(self.texture);
            }
            if !self.renderer.is_null() {
                (self.sdl.destroy_renderer)(self.renderer);
            }
            if !self.window.is_null() {
                (self.sdl.destroy_window)(self.window);
            }
            (self.sdl.quit)();
        }
    }
}
