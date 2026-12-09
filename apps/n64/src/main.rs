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
    if let Err(error) = run() {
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

fn run() -> Result<(), Error> {
    let rom = n64::embedded_rom()?;
    let app_root = env::var("TRUEOS_APP_FS_ROOT").unwrap_or_else(|_| "apps/n64".to_owned());
    let storage = n64::storage::EepromFile::new(&app_root, rom);
    let mut machine = Machine::with_eeprom_storage(rom, Box::new(storage))?;
    let instructions = machine.boot_to_entry(BOOT_INSTRUCTION_BUDGET)?;
    machine.enable_audio_capture();
    logl::log(
        logl::level::IMPORTANT,
        format_args!("n64: ROM reached game entry after {instructions} CPU instructions"),
    );
    vshell::line("n64: commands: list, 1-9, help");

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
    loop {
        let started = clock::monotonic_nanos();
        for _ in 0..256 {
            let Some(byte) = vshell::attached_read_byte() else {
                break;
            };
            if let Some(line) = shell.push(byte) {
                match line {
                    Ok(line) => {
                        if handle_command(&line, app_root, &mut catalog, machine) {
                            compositor = n64::compositor::Compositor::default();
                            if let Err(error) = audio.reset() {
                                logl::log(logl::level::ERROR, format_args!("n64: {error}"));
                            }
                        }
                    }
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
        ) -> bool {
            use n64::roms::Command;
            match n64::roms::parse_command(line) {
                Command::Empty => {}
                Command::Help => {
                    vshell::line("n64: list, then enter a ROM number from 1 to 9");
                }
                Command::Invalid => {
                    vshell::line("n64: commands: list, 1-9, help");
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
                        return false;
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
                            return true;
                        }
                        Err(error) => {
                            vshell::linef(format_args!("n64: cannot load {path}: {error}"));
                        }
                    }
                }
            }
            false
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
        compositor.apply(&commands)?;
        let composition_done = clock::monotonic_nanos();
        let lines = compositor.scanout(scanout);
        let line_count = lines.len();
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
        let composed = clock::monotonic_nanos();
        let draw = renderer.draw(frame, &vertices, &indices, &ranges)?;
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
            let status = logl::log_record(
                logl::level::IMPORTANT,
                "n64-perf",
                format_args!(
                    "frames={} window_ms={} fps={}.{} avg_us input={} emulation={} audio={} composition={} geometry={} upload={} submit_wait={} publish={} active={} sleep={} max_active_ms={} lines_avg={} lines_max={} instructions_avg={} colored={}",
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
                ),
            );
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
