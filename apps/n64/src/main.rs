use std::io;

use n64_headless_core::Machine;
use trueos::{
    clock, env, input, logl,
    ui4_scene::{self, Error as UiError, Frame},
    vgpu::{Capabilities, Device},
    vshell, vsys,
};

mod app_shader_packages;
mod renderer;

const BOOT_INSTRUCTION_BUDGET: u64 = 50_000_000;
const FRAME_INSTRUCTION_BUDGET: u64 = 10_000_000;
const FRAME_NS: u64 = 1_000_000_000 / 60;
/// Loops an unchanged textured frame goes undrawn before it is drawn again.
const IDLE_REFRESH_LOOPS: u32 = 6;
const F3D_CONFIG: n64_headless_core::f3d::Config = n64_headless_core::f3d::Config {
    front_positive: Some(false),
    clip_to_scissor: true,
    clip_ratio: 1.0,
    textures: false,
    fills: false,
    count_opcodes: false,
};
const F3D_TEXTURED_CONFIG: n64_headless_core::f3d::Config = n64_headless_core::f3d::Config {
    textures: true,
    fills: true,
    ..F3D_CONFIG
};

enum Outcome {
    Unchanged,
    Loaded,
    Triangles(bool),
    Textured,
}

#[derive(Debug)]
enum Error {
    Core(io::Error),
    Ui(UiError),
    Gpu(i32),
    Render(renderer::RenderError),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Core(error)
    }
}

impl From<UiError> for Error {
    fn from(error: UiError) -> Self {
        Self::Ui(error)
    }
}

impl From<renderer::RenderError> for Error {
    fn from(error: renderer::RenderError) -> Self {
        Self::Render(error)
    }
}

fn main() {
    // A panic aborts the guest and its console disappears, so record it first.
    std::panic::set_hook(Box::new(|info| {
        let _ = logl::log_record(logl::level::ERROR, "n64", format_args!("panic: {info}"));
    }));
    if let Err(error) = run() {
        // The console disappears with the app, so the host log gets the cause too.
        let status = logl::log_record(
            logl::level::ERROR,
            "n64",
            format_args!("app ended with an error: {error:?}"),
        );
        if status != 0 {
            logl::log(
                logl::level::ERROR,
                format_args!("n64: host log failed ({status})"),
            );
        }
        match error {
            Error::Core(error) => logl::log(logl::level::ERROR, format_args!("n64: {error}")),
            Error::Ui(error) => logl::log(logl::level::ERROR, format_args!("n64: UI4: {error:?}")),
            Error::Gpu(code) => logl::log(logl::level::ERROR, format_args!("n64: GPU: {code}")),
            Error::Render(error) => {
                logl::log(logl::level::ERROR, format_args!("n64: renderer: {error:?}"))
            }
        }
    }
}

fn log_important(tag: &str, args: std::fmt::Arguments<'_>) {
    logl::log(logl::level::IMPORTANT, args);
    logl::log_record(logl::level::IMPORTANT, tag, args);
}

fn log_cpu_probe() {
    let tsc_khz = n64::probe::calibrate_tsc(clock::monotonic_nanos);
    let clock = n64::probe::clock(n64::probe::tsc_ns, 1_000_000, 3);
    let kernel = n64::probe::placement();
    let latency =
        |bytes, steps| n64::probe::load_latency_ps(n64::probe::tsc_ns, bytes, steps).unwrap_or(0);
    let [base, max, bus] = n64::probe::cpuid_frequency_mhz().unwrap_or_default();
    log_important(
        "n64-probe",
        format_args!(
            "n64: cpu-probe tsc_khz={tsc_khz} kernel_slot={} kernel_kind={} cpuid_kind={} cpuid_mhz=base:{base},max:{max},bus:{bus} imul_mhz={} add_mhz={} load_ps=l1:{},l2:{},8mib:{},64mib:{}",
            kernel.map_or(-1, |(slot, _)| i64::from(slot)),
            kernel.map_or("?", |(_, kind)| kind),
            n64::probe::core_type_name(n64::probe::cpuid_core_type()),
            clock.imul_mhz,
            clock.add_mhz,
            latency(16 * 1024, 4_000_000),
            latency(1024 * 1024, 2_000_000),
            latency(8 * 1024 * 1024, 1_000_000),
            latency(64 * 1024 * 1024, 500_000),
        ),
    );
}

fn boot_rom(rom: &[u8], app_root: &str) -> io::Result<(Machine, u64)> {
    let storage = n64::storage::EepromFile::new(app_root, rom);
    let mut machine = Machine::with_eeprom_storage(rom, Box::new(storage))?;
    let instructions = machine.boot_to_entry(BOOT_INSTRUCTION_BUDGET)?;
    machine.enable_audio_capture();
    Ok((machine, instructions))
}

/// The first ROM `list` would show, booted; `None` leaves the embedded one.
fn boot_first_listed(app_root: &str) -> Option<(Machine, u64, String)> {
    let found = n64::roms::discover(app_root).ok()?;
    let path = found.paths.into_iter().next()?;
    let loaded = n64::roms::read(app_root, &path)
        .and_then(|rom| boot_rom(&rom, app_root))
        .map_err(|error| {
            vshell::linef(format_args!("n64: cannot load {path}: {error}"));
        })
        .ok()?;
    Some((loaded.0, loaded.1, path))
}

fn run() -> Result<(), Error> {
    log_cpu_probe();
    let embedded = n64::embedded_rom()?;
    let app_root = env::var("TRUEOS_APP_FS_ROOT").unwrap_or_else(|_| "apps/n64".to_owned());
    let boot_started = clock::monotonic_nanos();
    let (mut machine, instructions, source) = match boot_first_listed(&app_root) {
        Some((machine, instructions, path)) => (machine, instructions, path),
        None => {
            let (machine, instructions) = boot_rom(embedded, &app_root)?;
            (machine, instructions, "embedded ROM".to_owned())
        }
    };
    let boot_ns = clock::monotonic_nanos().saturating_sub(boot_started);
    log_important(
        "n64-probe",
        format_args!(
            "n64: {source} reached game entry after {instructions} CPU instructions in {}ms ({} ps per instruction)",
            boot_ns / 1_000_000,
            boot_ns.saturating_mul(1_000) / instructions.max(1),
        ),
    );
    vshell::line("n64: commands: list, 1-9, tex, tris, lines, help");

    let (screen_width, screen_height) = ui4_scene::output_dimensions()?;
    let (width, height) =
        ui4_scene::fit_frame_extent(640.min(screen_width), 480.min(screen_height))?;
    let x = ((screen_width - width) / 2) as i32;
    let y = ((screen_height - height) / 2) as i32;
    let mut frame = Frame::open_streaming(x, y, width, height)?;
    frame.set_title("N64 - live wireframe")?;
    let device =
        Device::open(Capabilities::DEFAULT.union(Capabilities::PRESENT)).map_err(Error::Gpu)?;
    let result = (|| {
        let mut renderer = renderer::Renderer::new(device)?;
        if renderer.colored_lines() {
            logl::log(
                logl::level::IMPORTANT,
                "n64: native colored line stream enabled",
            );
        } else {
            logl::log(
                logl::level::IMPORTANT,
                "n64: colored line streaming unavailable; using ordered color batches",
            );
        }
        logl::log(
            logl::level::IMPORTANT,
            "n64: live RDP triangle outlines; framebuffer, textures and other raster effects are not emulated",
        );
        present(&mut machine, &app_root, &mut frame, &mut renderer)
    })();
    let close = device.close().map_err(Error::Gpu);
    match result {
        Ok(())
        | Err(Error::Ui(UiError::NotFound))
        | Err(Error::Render(renderer::RenderError::Ui(UiError::NotFound))) => close,
        Err(error) => {
            if let Err(Error::Gpu(code)) = close {
                logl::log(
                    logl::level::ERROR,
                    format_args!("n64: device close failed: {code}"),
                );
            }
            Err(error)
        }
    }
}

fn present(
    machine: &mut Machine,
    app_root: &str,
    frame: &mut Frame,
    renderer: &mut renderer::Renderer,
) -> Result<(), Error> {
    let mut pending_resize = None;
    let mut commands = Vec::new();
    let mut compositor = n64::compositor::Compositor::default();
    let mut ranges = Vec::new();
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let mut shell = n64::roms::LineInput::new();
    let mut catalog = None;
    let mut last_slow_report = None;
    let mut audio = n64::audio::Output::default();
    let mut audio_chunks = Vec::new();
    let mut last_audio_error = None;
    let mut budget = n64::perf::Budget::new(clock::monotonic_nanos());
    let mut triangles = false;
    let mut textured = false;
    let mut atlas: Option<n64::atlas::Atlas> = None;
    let mut held: Option<n64_headless_core::f3d::Frame> = None;
    // Window sums of the textured packer: flat, textured, cutouts dropped.
    let mut tex_window = [0u32; 3];
    // Textured packer, per report window: triangles emitted, packs run, draws
    // submitted, and nanoseconds spent packing.
    let mut pack_window = [0u64; 4];
    // What the packed stream was built for; any change repacks it.
    let mut packed_for: Option<(Option<[f32; 2]>, [u32; 2])> = None;
    let mut idle_loops = 0u32;
    // Share of full geometry detail the textured packer may spend, steered by
    // how long the GPU keeps a draw.
    let mut detail = 1.0f32;
    let mut mesh = Vec::new();
    let mut silent_frames = 0u32;
    // Fast3D observations summed over the report window: culled, rejected,
    // unknown opcodes, unresolved addresses, truncated frames.
    let mut hle_window = [0u32; 5];
    // Textured triangles are the default renderer; `tris` and `lines` leave it.
    if renderer.colored_lines() {
        match renderer.enable_textured() {
            Ok(()) => {
                triangles = true;
                textured = true;
                atlas = Some(n64::atlas::Atlas::default());
                machine.observe_f3d(true);
                machine.set_f3d_config(F3D_TEXTURED_CONFIG);
                vshell::line("n64: textured triangles by default; tris or lines to change");
            }
            Err(error) => {
                vshell::linef(format_args!(
                    "n64: textured mode unavailable, using outlines: {error:?}"
                ));
            }
        }
    }
    loop {
        let started = clock::monotonic_nanos();
        for _ in 0..256 {
            let Some(byte) = vshell::attached_read_byte() else {
                break;
            };
            if let Some(line) = shell.push(byte) {
                match line {
                    Ok(line) => match handle_command(&line, app_root, &mut catalog, machine) {
                        Outcome::Unchanged => {}
                        Outcome::Loaded => {
                            compositor = n64::compositor::Compositor::default();
                            mesh.clear();
                            held = None;
                            silent_frames = 0;
                            machine.observe_f3d(triangles);
                            if triangles {
                                machine.set_f3d_config(if textured {
                                    F3D_TEXTURED_CONFIG
                                } else {
                                    F3D_CONFIG
                                });
                            }
                            if let Err(error) = audio.reset() {
                                logl::log(logl::level::ERROR, format_args!("n64: {error}"));
                            }
                        }
                        Outcome::Triangles(true) | Outcome::Textured
                            if !renderer.colored_lines() =>
                        {
                            vshell::line("n64: filled triangles need the colored vertex stream");
                        }
                        Outcome::Textured => match renderer.enable_textured() {
                            Ok(()) => {
                                triangles = true;
                                textured = true;
                                mesh.clear();
                                held = None;
                                silent_frames = 0;
                                atlas = Some(n64::atlas::Atlas::default());
                                machine.observe_f3d(true);
                                machine.set_f3d_config(F3D_TEXTURED_CONFIG);
                                vshell::line(
                                    "n64: textured triangles; opaque textures only, no lighting on them, flat color elsewhere",
                                );
                            }
                            Err(error) => {
                                vshell::linef(format_args!(
                                    "n64: textured mode unavailable: {error:?}"
                                ));
                            }
                        },
                        Outcome::Triangles(enabled) => {
                            triangles = enabled;
                            textured = false;
                            held = None;
                            mesh.clear();
                            silent_frames = 0;
                            machine.observe_f3d(enabled);
                            if enabled {
                                machine.set_f3d_config(F3D_CONFIG);
                                vshell::line(
                                    "n64: filled triangles from the Fast3D display list; untextured, Fast3D games only",
                                );
                            } else {
                                vshell::line("n64: outlines from the RDP triangle stream");
                            }
                        }
                    },
                    Err(error) => {
                        vshell::linef(format_args!("n64: {error}"));
                    }
                }
            }
        }
        while let Some(event) = frame.take_resize_event()? {
            pending_resize = Some((event.width, event.height));
        }

        fn handle_command(
            line: &str,
            app_root: &str,
            catalog: &mut Option<n64::roms::Catalog>,
            machine: &mut Machine,
        ) -> Outcome {
            use n64::roms::Command;
            match n64::roms::parse_command(line) {
                Command::Empty => {}
                Command::Help => {
                    vshell::line(
                        "n64: list, then enter a ROM number from 1 to 9; tex (default), tris or lines picks the renderer",
                    );
                }
                Command::Triangles => return Outcome::Triangles(true),
                Command::Textured => return Outcome::Textured,
                Command::Lines => return Outcome::Triangles(false),
                Command::Invalid => {
                    vshell::line("n64: commands: list, 1-9, tex, tris, lines, help");
                }
                Command::List => {
                    *catalog = None;
                    match n64::roms::discover(app_root) {
                        Ok(found) => {
                            if found.paths.is_empty() {
                                vshell::line("n64: no visible .z64 ROMs in the app directory");
                            }
                            for (index, path) in found.paths.iter().enumerate() {
                                vshell::linef(format_args!("{}: {}", index + 1, path));
                            }
                            if found.truncated {
                                vshell::line("n64: showing the first 9 ROMs");
                            }
                            *catalog = Some(found);
                        }
                        Err(error) => {
                            vshell::linef(format_args!("n64: {error}"));
                        }
                    }
                }
                Command::Select(index) => {
                    let Some(path) = catalog.as_ref().and_then(|found| found.paths.get(index))
                    else {
                        vshell::line("n64: number not in the current list; run list first");
                        return Outcome::Unchanged;
                    };
                    let result = (|| -> io::Result<Machine> {
                        let rom = n64::roms::read(app_root, path)?;
                        let storage = n64::storage::EepromFile::new(app_root, &rom);
                        let mut candidate = Machine::with_eeprom_storage(&rom, Box::new(storage))?;
                        let instructions = candidate.boot_to_entry(BOOT_INSTRUCTION_BUDGET)?;
                        candidate.enable_audio_capture();
                        vshell::linef(format_args!(
                            "n64: loaded {path}; game entry after {instructions} CPU instructions"
                        ));
                        Ok(candidate)
                    })();
                    match result {
                        Ok(candidate) => {
                            *machine = candidate;
                            return Outcome::Loaded;
                        }
                        Err(error) => {
                            vshell::linef(format_args!("n64: cannot load {path}: {error}"));
                        }
                    }
                }
            }
            Outcome::Unchanged
        }
        if let Some((width, height)) = pending_resize {
            match frame.resize(width, height) {
                Ok(()) => pending_resize = None,
                Err(UiError::Busy) => (),
                Err(error) => return Err(error.into()),
            }
        }
        let mut keyboard = n64::controls::KeyboardSample::new(frame.keyboard_state()?);
        while let Some(event) = frame.take_keyboard_event()? {
            if event.kind == input::KEYBOARD_OUTPUT_KIND_KEY
                && event.flags & input::KEYBOARD_OUTPUT_FLAG_PRESS != 0
                && event.key_code == input::KEYBOARD_KEY_ESCAPE
            {
                return Ok(());
            }
            keyboard.event(&event);
        }
        machine.set_player_one(keyboard.controller(&n64::controls::PLAYER_ONE_BINDINGS));
        let emulation_started = clock::monotonic_nanos();
        let (instructions, scanout) = machine.run_frame(FRAME_INSTRUCTION_BUDGET, &mut commands)?;
        let emulated = clock::monotonic_nanos();
        machine.take_audio(&mut audio_chunks);
        if let Err(error) = audio.submit(&audio_chunks, clock::monotonic_nanos()) {
            let now = clock::monotonic_nanos();
            if last_audio_error.is_none_or(|last: u64| now.saturating_sub(last) >= 5_000_000_000) {
                logl::log(logl::level::ERROR, format_args!("n64: audio: {error}"));
                last_audio_error = Some(now);
            }
            if let Err(error) = audio.reset() {
                logl::log(logl::level::ERROR, format_args!("n64: {error}"));
            }
        }
        let audio_done = clock::monotonic_nanos();
        let (line_count, composition_done);
        let mut repacked = false;
        if triangles {
            composition_done = audio_done;
            let observed = machine.take_f3d_frame();
            hle_window[0] += observed.culled;
            hle_window[1] += observed.rejected;
            hle_window[2] += observed.unknown_opcodes;
            hle_window[3] += observed.unresolved;
            hle_window[4] += u32::from(observed.truncated);
            let new_task = observed.tasks > 0;
            if observed.tasks > 0 {
                silent_frames = 0;
                if textured {
                    held = Some(observed);
                } else {
                    mesh = observed.mesh;
                }
            } else {
                silent_frames = silent_frames.saturating_add(1);
                if silent_frames == 180 {
                    vshell::line(
                        "n64: no Fast3D graphics tasks seen; this game may need the lines renderer",
                    );
                }
            }
            if textured {
                match (held.as_ref(), atlas.as_mut()) {
                    (Some(held), Some(atlas)) => {
                        line_count = held.mesh.len();
                        let key = (scanout.source_extent, [frame.width(), frame.height()]);
                        // The game builds a new frame about every other
                        // refresh; between them the packed stream is current.
                        if new_task || packed_for != Some(key) {
                            let pack_started = clock::monotonic_nanos();
                            let stats = n64::atlas::build_textured(
                                held,
                                atlas,
                                scanout.source_extent,
                                [frame.width(), frame.height()],
                                detail,
                                &mut vertices,
                                &mut indices,
                            )?;
                            pack_window[0] += u64::from(stats.triangles);
                            pack_window[1] += 1;
                            pack_window[3] += clock::monotonic_nanos().saturating_sub(pack_started);
                            tex_window[0] += stats.flat;
                            tex_window[1] += stats.textured;
                            tex_window[2] += stats.cutouts_dropped;
                            packed_for = Some(key);
                            repacked = true;
                        }
                    }
                    _ => {
                        line_count = 0;
                        vertices.clear();
                        indices.clear();
                    }
                }
            } else {
                line_count = mesh.len();
                n64::compositor::build_triangles(
                    &mesh,
                    scanout.source_extent,
                    [frame.width(), frame.height()],
                    &mut vertices,
                    &mut indices,
                )?;
            }
        } else {
            compositor.apply(&commands)?;
            composition_done = clock::monotonic_nanos();
            let lines = compositor.scanout(scanout);
            line_count = lines.len();
            if renderer.colored_lines() {
                n64::compositor::build_colored(
                    lines,
                    scanout.source_extent,
                    [frame.width(), frame.height()],
                    &mut vertices,
                    &mut indices,
                )?;
            } else {
                n64::compositor::build(
                    lines,
                    scanout.source_extent,
                    [frame.width(), frame.height()],
                    &mut vertices,
                    &mut indices,
                    &mut ranges,
                )?;
            }
        }
        let composed = clock::monotonic_nanos();
        // An unchanged textured frame is not drawn again: the window keeps its
        // last image. A refresh every few loops covers a lost surface.
        idle_loops = if repacked { 0 } else { idle_loops + 1 };
        let draw = if let (true, Some(atlas)) = (textured, atlas.as_mut()) {
            if repacked || idle_loops >= IDLE_REFRESH_LOOPS || vertices.is_empty() {
                idle_loops = 0;
                pack_window[2] += 1;
                let timing = renderer.draw_textured(frame, &vertices, &indices, atlas)?;
                // Over 14 ms of waiting means the scene is too heavy for the
                // GPU at this detail; under 6 ms there is room to return.
                detail = if timing.submit > 14_000_000 {
                    (detail * 0.85).max(0.25)
                } else if timing.submit < 6_000_000 {
                    (detail * 1.03).min(1.0)
                } else {
                    detail
                };
                timing
            } else {
                renderer::DrawTiming::default()
            }
        } else if triangles {
            renderer.draw_triangles(frame, &vertices, &indices)?
        } else {
            renderer.draw(frame, &vertices, &indices, &ranges)?
        };
        let rendered = clock::monotonic_nanos();
        let elapsed = rendered.saturating_sub(started);
        if elapsed >= 50_000_000
            && last_slow_report
                .is_none_or(|last: u64| rendered.saturating_sub(last) >= 5_000_000_000)
        {
            logl::log(
                logl::level::IMPORTANT,
                format_args!(
                    "n64: slow frame total={}ms emulation={}ms audio={}ms composition={}ms gpu={}ms lines={} color_draws={}",
                    elapsed / 1_000_000,
                    emulated.saturating_sub(started) / 1_000_000,
                    audio_done.saturating_sub(emulated) / 1_000_000,
                    composed.saturating_sub(audio_done) / 1_000_000,
                    rendered.saturating_sub(composed) / 1_000_000,
                    line_count,
                    if renderer.colored_lines() {
                        usize::from(line_count != 0)
                    } else {
                        ranges.len()
                    },
                ),
            );
            last_slow_report = Some(rendered);
        }
        let remaining = FRAME_NS.saturating_sub(elapsed);
        let sleep_started = clock::monotonic_nanos();
        if remaining > 0 {
            vsys::sleep_ms(remaining.div_ceil(1_000_000));
        }
        let now = clock::monotonic_nanos();
        budget.record(
            n64::perf::Times {
                input: emulation_started.saturating_sub(started),
                emulation: emulated.saturating_sub(emulation_started),
                audio: audio_done.saturating_sub(emulated),
                composition: composition_done.saturating_sub(audio_done),
                geometry: composed.saturating_sub(composition_done),
                upload: draw.upload,
                submit: draw.submit,
                publish: draw.publish,
                active: elapsed,
                sleep: now.saturating_sub(sleep_started),
            },
            line_count,
            instructions,
        );
        if let Some(report) = budget.report(now) {
            let avg = report.avg_us;
            let cpu = n64::probe::clock(n64::probe::tsc_ns, 60_000, 2);
            let placement = n64::probe::placement();
            let status = logl::log_record(
                logl::level::IMPORTANT,
                "n64-perf",
                format_args!(
                    "mode={} frames={} window_ms={} fps={}.{} avg_us input={} emulation={} audio={} composition={} geometry={} upload={} submit_wait={} publish={} active={} sleep={} max_active_ms={} lines_avg={} lines_max={} instructions_avg={} colored={} realtime_pct={} imul_mhz={} add_mhz={} cpu_slot={} cpu_kind={} hle_culled={} hle_rejected={} hle_unknown={} hle_unresolved={} hle_truncated={} tex_flat={} tex_textured={} tex_cutouts={} tex_tris={} tex_packs={} tex_draws={} pack_us={} detail_pct={}",
                    if textured {
                        "tex"
                    } else if triangles {
                        "tris"
                    } else {
                        "lines"
                    },
                    report.frames,
                    report.window_ms,
                    report.fps_tenths / 10,
                    report.fps_tenths % 10,
                    avg.input,
                    avg.emulation,
                    avg.audio,
                    avg.composition,
                    avg.geometry,
                    avg.upload,
                    avg.submit,
                    avg.publish,
                    avg.active,
                    avg.sleep,
                    report.max_active_ms,
                    report.avg_lines,
                    report.max_lines,
                    report.avg_instructions,
                    renderer.colored_lines(),
                    report.fps_tenths / 6,
                    cpu.imul_mhz,
                    cpu.add_mhz,
                    placement.map_or(-1, |(slot, _)| i64::from(slot)),
                    placement.map_or("?", |(_, kind)| kind),
                    hle_window[0],
                    hle_window[1],
                    hle_window[2],
                    hle_window[3],
                    hle_window[4],
                    tex_window[0],
                    tex_window[1],
                    tex_window[2],
                    pack_window[0],
                    pack_window[1],
                    pack_window[2],
                    pack_window[3] / pack_window[1].max(1) / 1000,
                    (detail * 100.0) as u32,
                ),
            );
            hle_window = [0; 5];
            tex_window = [0; 3];
            pack_window = [0; 4];
            if status != 0 {
                logl::log(
                    logl::level::ERROR,
                    format_args!("n64: budget log failed ({status})"),
                );
            }
            budget = n64::perf::Budget::new(now);
        }
    }
}
