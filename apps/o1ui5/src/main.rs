#![no_std]

#[global_allocator]
static ALLOCATOR: trueos::TrueosAllocator = trueos::TrueosAllocator;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    trueos::panic_abort("o1ui5 blueprints panic\n")
}

use core::mem::size_of;
use o1ui5::{FrameTelemetry, FrameTimings, OwnedDemo, Shingle};
use trueos::{
    clock,
    logl::{self, level},
    ui4_scene::{Damage, Error as Ui4Error, Frame, output_dimensions},
    vgpu::{
        self, BUFFER_USAGE_MAP_READ, BUFFER_USAGE_MAP_WRITE, BUFFER_USAGE_STORAGE, Capabilities,
        Device, QueueClass,
    },
    vsys,
};

const WIDTH: u32 = 960;
const HEIGHT: u32 = 540;
const TARGET_HZ: u32 = 60;
const SLAB_CAPACITY: usize = 64;
const GENERATION_BYTES: usize = SLAB_CAPACITY * size_of::<Shingle>();
const FRAME_BYTES: usize = size_of::<o1ui5::FramePush>();
const FRAME_OFFSET: usize = GENERATION_BYTES * 2;
const BUFFER_BYTES: usize = FRAME_OFFSET + FRAME_BYTES;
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
    let (output_width, output_height) = output_dimensions().map_err(|_| -22)?;
    let x = ((output_width.saturating_sub(WIDTH)) / 2) as i32;
    let y = ((output_height.saturating_sub(HEIGHT)) / 2) as i32;
    let mut frame = Frame::open_visual(x, y, WIDTH, HEIGHT, TARGET_HZ).map_err(|_| -5)?;
    let device = Device::open(Capabilities::DEFAULT.union(Capabilities::PRESENT))?;
    let queue = device.create_queue(QueueClass::Render)?;
    let slab = device.create_buffer(
        BUFFER_BYTES,
        BUFFER_USAGE_MAP_READ | BUFFER_USAGE_MAP_WRITE | BUFFER_USAGE_STORAGE,
    )?;
    let mut demo = OwnedDemo::init(WIDTH as f32, HEIGHT as f32);
    let mut telemetry = FrameTelemetry::new();
    let mut last_frame_ns = clock::monotonic_nanos();
    let mut last_log_ns = last_frame_ns;
    let mut failures = 0u64;

    logl::log(
        level::IMPORTANT,
        format_args!(
            "ui5-bp: online owner=Blueprint window={} extent={}x{} target_hz={} slab_bytes={} generation_bytes={} frame_offset={} bindings=2 source_digest=fnv1a64:{:016X} path=blueprint-slab->dedicated-grant->render0->ui4",
            frame.window_id(),
            WIDTH,
            HEIGHT,
            TARGET_HZ,
            BUFFER_BYTES,
            GENERATION_BYTES,
            FRAME_OFFSET,
            o1ui5::SHINGLE_WGSL_FNV1A64,
        ),
    );

    loop {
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

        let generation = demo.ring.generation_index();
        let generation_base = generation * GENERATION_BYTES;
        if let Some((offset, bytes)) = demo.take_dirty_span() {
            let source = demo.ring.generation_bytes(generation);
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
        match device.write_buffer(slab, FRAME_OFFSET, submit.push.as_bytes()) {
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
            match frame.publish(Damage::full(WIDTH, HEIGHT)) {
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
            logl::log(
                level::INFO,
                format_args!(
                    "ui5-bp/frame: req={} present={} busy={} fail={} gpu={} cpu={} win={} acquire_us={} slab_step_ns={} upload_us={} grant_us={} publish_us={} max_total_us={} buffer={} interval_us={} timeline={} active=20/64 verts=120 inst=1",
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
                ),
            );
            last_log_ns = publish_done;
        }
    }
}
