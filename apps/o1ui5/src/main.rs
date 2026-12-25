#![no_std]

#[global_allocator]
static ALLOCATOR: trueos::TrueosAllocator = trueos::TrueosAllocator;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    trueos::panic_abort("o1ui5 blueprints panic\n")
}

use core::mem::size_of;
use o1ui5::{DemoMode, FrameTelemetry, FrameTimings, OwnedDemo, Shingle};
use trueos::{
    clock,
    input::{
        KEYBOARD_KEY_SPACE, KEYBOARD_OUTPUT_FLAG_PRESS, KEYBOARD_OUTPUT_KIND_DEVICE_LOST,
        KEYBOARD_OUTPUT_KIND_KEY,
    },
    logl::{self, level},
    ui4_scene::{Damage, Error as Ui4Error, Frame, output_dimensions},
    vgpu::{
        self, BUFFER_USAGE_MAP_READ, BUFFER_USAGE_MAP_WRITE, BUFFER_USAGE_STORAGE, Capabilities,
        Device, QueueClass,
    },
    vsys,
};

const INITIAL_WIDTH: u32 = 960;
const INITIAL_HEIGHT: u32 = 540;
const TARGET_HZ: u32 = 60;
const STATIC_SLAB_CAPACITY: usize = o1ui5::STATIC_SLAB_CAPACITY;
const TREE_SLAB_CAPACITY: usize = o1ui5::TREE_SLAB_CAPACITY;
const STATIC_GENERATION_BYTES: usize = STATIC_SLAB_CAPACITY * size_of::<Shingle>();
const TREE_GENERATION_BYTES: usize = TREE_SLAB_CAPACITY * size_of::<Shingle>();
const FRAME_BYTES: usize = size_of::<o1ui5::FramePush>();
const STATIC_BUFFER_BYTES: usize = STATIC_GENERATION_BYTES * 2 + FRAME_BYTES;
const TREE_BUFFER_BYTES: usize = TREE_GENERATION_BYTES * 2 + FRAME_BYTES;
const UI4_IMPORT_BUSY: i32 = -7;
const RETRY_TIMEOUT_NS: u64 = 2_000_000_000;

fn main() {
    if let Err(code) = run() {
        logl::log(
            level::ERROR,
            format_args!("ui5-bp: stopped with error={code}"),
        );
    }
}

fn run() -> Result<(), i32> {
    let mut width = INITIAL_WIDTH;
    let mut height = INITIAL_HEIGHT;
    let mut pending_resize: Option<(u32, u32)> = None;
    let (output_width, output_height) = output_dimensions().map_err(|_| -22)?;
    let x = ((output_width.saturating_sub(width)) / 2) as i32;
    let y = ((output_height.saturating_sub(height)) / 2) as i32;
    let mut frame = Frame::open_visual(x, y, width, height, TARGET_HZ).map_err(|_| -5)?;
    let _ = frame.set_title(DemoMode::DefaultUi.title());
    let device = Device::open(Capabilities::DEFAULT.union(Capabilities::PRESENT))?;
    let queue = device.create_queue(QueueClass::Render)?;
    let static_slab = device.create_buffer(
        STATIC_BUFFER_BYTES,
        BUFFER_USAGE_MAP_READ | BUFFER_USAGE_MAP_WRITE | BUFFER_USAGE_STORAGE,
    )?;
    let tree_slab = device.create_buffer(
        TREE_BUFFER_BYTES,
        BUFFER_USAGE_MAP_READ | BUFFER_USAGE_MAP_WRITE | BUFFER_USAGE_STORAGE,
    )?;
    let mut demo = OwnedDemo::init(width as f32, height as f32);
    let mut telemetry = FrameTelemetry::new();
    let mut last_frame_ns = clock::monotonic_nanos();
    let mut last_log_ns = last_frame_ns;
    let mut failures = 0u64;
    let mut space_down = false;

    logl::log(
        level::IMPORTANT,
        format_args!(
            "ui5-bp: online owner=Blueprint window={} extent={}x{} target_hz={} slab_bytes={} generation_bytes={} frame_offset={} bindings=2 source_digest=fnv1a64:{:016X} path=blueprint-slab->dedicated-grant->render0->ui4 mode=default-ui modes=default-ui,shingle-tree tree_slab_bytes={} hotkey=space:switch",
            frame.window_id(),
            width,
            height,
            TARGET_HZ,
            STATIC_BUFFER_BYTES,
            STATIC_GENERATION_BYTES,
            STATIC_GENERATION_BYTES * 2,
            o1ui5::SHINGLE_WGSL_FNV1A64,
            TREE_BUFFER_BYTES,
        ),
    );

    loop {
        loop {
            match frame.take_keyboard_event() {
                Ok(Some(event)) => {
                    if event.kind == KEYBOARD_OUTPUT_KIND_DEVICE_LOST {
                        space_down = false;
                        continue;
                    }
                    if event.kind != KEYBOARD_OUTPUT_KIND_KEY
                        || event.key_code != KEYBOARD_KEY_SPACE
                    {
                        continue;
                    }
                    if event.flags & KEYBOARD_OUTPUT_FLAG_PRESS == 0 {
                        space_down = false;
                        continue;
                    }
                    if space_down {
                        continue;
                    }
                    space_down = true;
                    let mode = demo.toggle_mode();
                    let _ = frame.set_title(mode.title());
                    logl::log(
                        level::IMPORTANT,
                        format_args!(
                            "ui5-bp: hotkey key=space action=switch-view mode={} live={} active={}/{} window={}",
                            mode.label(),
                            demo.live_count(),
                            demo.active_count(),
                            demo.capacity(),
                            frame.window_id(),
                        ),
                    );
                }
                Ok(None) => break,
                Err(error) => {
                    logl::log(
                        level::WARN,
                        format_args!("ui5-bp: keyboard event read failed error={error:?}"),
                    );
                    break;
                }
            }
        }

        loop {
            match frame.take_resize_event() {
                Ok(Some(event)) => {
                    pending_resize = Some((event.width.max(1), event.height.max(1)));
                }
                Ok(None) => break,
                Err(error) => {
                    logl::log(
                        level::WARN,
                        format_args!("ui5-bp: resize event read failed error={error:?}"),
                    );
                    break;
                }
            }
        }
        if let Some((new_w, new_h)) = pending_resize {
            if (new_w, new_h) == (width, height) {
                pending_resize = None;
            } else {
                match frame.resize(new_w, new_h) {
                    Ok(()) => {
                        width = new_w;
                        height = new_h;
                        pending_resize = None;
                        demo.set_viewport(width as f32, height as f32);
                        logl::log(
                            level::INFO,
                            format_args!(
                                "ui5-bp: resized window={} extent={}x{} layout=rescaled",
                                frame.window_id(),
                                width,
                                height,
                            ),
                        );
                    }
                    Err(Ui4Error::Busy) => {
                        telemetry.record_busy();
                        vsys::sleep_ms(1);
                        continue;
                    }
                    Err(error) => {
                        logl::log(
                            level::ERROR,
                            format_args!(
                                "ui5-bp: resize rejected window={} target={}x{} error={error:?}",
                                frame.window_id(),
                                new_w,
                                new_h,
                            ),
                        );
                        pending_resize = None;
                    }
                }
            }
        }

        // The visual-frame call waits for the UI4 cadence deadline and imports
        // the exact GPU-only back buffer into this Blueprint's vGPU device.
        if let Err(error) = frame.begin_visual_gpu_frame() {
            if error == Ui4Error::Busy {
                telemetry.record_busy();
                vsys::sleep_ms(1);
                continue;
            }
            failures += 1;
            telemetry.record_failed();
            logl::log(
                level::ERROR,
                format_args!(
                    "ui5-bp: visual frame begin failed error={error:?} failures={failures}"
                ),
            );
            return Err(-5);
        }
        let acquire_ns = clock::monotonic_nanos();
        let acquire_deadline = acquire_ns.saturating_add(RETRY_TIMEOUT_NS);
        let surface = loop {
            match device.acquire_ui4_surface(frame.window_id()) {
                Ok(surface) => break surface,
                Err(vgpu::ERR_BUSY | UI4_IMPORT_BUSY)
                    if clock::monotonic_nanos() < acquire_deadline =>
                {
                    vsys::sleep_ms(1);
                }
                Err(error) => {
                    failures += 1;
                    telemetry.record_failed();
                    logl::log(
                        level::ERROR,
                        format_args!(
                            "ui5-bp: surface import denied error={error} failures={failures}"
                        ),
                    );
                    return Err(error);
                }
            }
        };
        let acquire_done_ns = clock::monotonic_nanos();
        let now = acquire_done_ns;
        let dt_ns = now.saturating_sub(last_frame_ns);
        let dt_sec = (dt_ns as f32 / 1_000_000_000.0).min(0.1);
        let retired = device.timeline(queue).map_err(|_| -22)?.completed;
        let step_started = clock::monotonic_nanos();
        if demo.step_gated(dt_sec, retired).is_err() {
            // Both generations still have GPU references. Discarding the
            // imported surface is fail-closed; the frame can be acquired again
            // after the returned timeline point retires.
            let _ = surface.discard();
            telemetry.record_busy();
            vsys::sleep_ms(1);
            continue;
        }
        let step_done = clock::monotonic_nanos();

        let generation = demo.generation_index();
        let generation_bytes = demo.generation_byte_len();
        let generation_base = generation * generation_bytes;
        let frame_offset = generation_bytes * 2;
        let slab = match demo.mode() {
            DemoMode::DefaultUi => static_slab,
            DemoMode::ShingleTree => tree_slab,
        };
        if let Some((offset, bytes)) = demo.take_dirty_span() {
            let source = demo.generation_bytes(generation);
            let end = offset.saturating_add(bytes);
            if end > source.len() {
                let _ = surface.discard();
                telemetry.record_failed();
                return Err(-22);
            }
            match device.write_buffer(slab, generation_base + offset, &source[offset..end]) {
                Ok(written) if written == bytes => {}
                Ok(_) => {
                    let _ = surface.discard();
                    telemetry.record_failed();
                    return Err(-5);
                }
                Err(error) => {
                    let _ = surface.discard();
                    telemetry.record_failed();
                    return Err(error);
                }
            }
        }
        let submit = demo.build_submit_v1();
        match device.write_buffer(slab, frame_offset, submit.push.as_bytes()) {
            Ok(written) if written == FRAME_BYTES => {}
            Ok(_) => {
                let _ = surface.discard();
                telemetry.record_failed();
                return Err(-5);
            }
            Err(error) => {
                let _ = surface.discard();
                telemetry.record_failed();
                return Err(error);
            }
        }
        let flush_done = clock::monotonic_nanos();

        let submit_started = clock::monotonic_nanos();
        let point = match device.submit_ui4_shingle_floor_v1(queue, surface, slab, &submit) {
            Ok(point) => point,
            Err(vgpu::ERR_BUSY) => {
                telemetry.record_busy();
                vsys::sleep_ms(1);
                continue;
            }
            Err(error) => {
                failures += 1;
                telemetry.record_failed();
                logl::log(
                    level::ERROR,
                    format_args!(
                        "ui5-bp: shingle grant failed error={error} failures={failures} generation={generation}"
                    ),
                );
                return Err(error);
            }
        };
        let submit_done = clock::monotonic_nanos();
        demo.commit_submitted(point.value);
        let publish_started = submit_done;
        let publish_deadline = publish_started.saturating_add(RETRY_TIMEOUT_NS);
        let publish_done = loop {
            match frame.publish(Damage::full(width, height)) {
                Ok(()) => break clock::monotonic_nanos(),
                Err(Ui4Error::Busy) if clock::monotonic_nanos() < publish_deadline => {
                    vsys::sleep_ms(1);
                }
                Err(error) => {
                    failures += 1;
                    telemetry.record_failed();
                    logl::log(
                        level::ERROR,
                        format_args!("ui5-bp: UI4 publish failed error={error:?}"),
                    );
                    return Err(-5);
                }
            }
        };

        telemetry.record_presented(FrameTimings {
            acquire_us: ((acquire_done_ns - acquire_ns) / 1000).min(u32::MAX as u64) as u32,
            slab_step_ns: (step_done - step_started).min(u32::MAX as u64) as u32,
            upload_us: ((flush_done - step_done) / 1000).min(u32::MAX as u64) as u32,
            submit_us: ((submit_done - submit_started) / 1000).min(u32::MAX as u64) as u32,
            publish_us: ((publish_done - publish_started) / 1000).min(u32::MAX as u64) as u32,
            interval_us: (dt_ns / 1000).min(u32::MAX as u64) as u32,
            buffer_index: generation as u8,
            gpu_authored: true,
        });
        last_frame_ns = now;

        if publish_done.saturating_sub(last_log_ns) >= 1_000_000_000 {
            let snapshot = telemetry.take_window_snapshot();
            let active = demo.active_count();
            let live = demo.live_count();
            logl::log(
                level::INFO,
                format_args!(
                    "ui5-bp/frame: req={} present={} busy={} fail={} gpu={} cpu={} win={} acquire_us={} slab_step_ns={} upload_us={} grant_us={} publish_us={} max_total_us={} buffer={} interval_us={} timeline={} extent={}x{} mode={} active={}/{} live={} verts={} inst=1",
                    snapshot.requested,
                    snapshot.presented,
                    snapshot.skipped_busy,
                    snapshot.failed,
                    snapshot.gpu_frames,
                    snapshot.cpu_frames,
                    snapshot.window_frames,
                    snapshot.avg_acquire_us,
                    snapshot.avg_slab_step_ns,
                    snapshot.avg_upload_us,
                    snapshot.avg_submit_us,
                    snapshot.avg_publish_us,
                    snapshot.max_total_us,
                    snapshot.last_buffer_index,
                    snapshot.last_interval_us,
                    point.value,
                    width,
                    height,
                    demo.mode().label(),
                    active,
                    demo.capacity(),
                    live,
                    active.saturating_mul(6),
                ),
            );
            last_log_ns = publish_done;
        }
    }
}
