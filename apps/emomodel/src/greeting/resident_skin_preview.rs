use anyhow::{Context, Result};
use trueos::{
    clock,
    ui4_scene::{Damage, Error, Frame},
    vgpu::{self, Capabilities, Device, Queue, QueueClass},
    vsys,
};

use super::{
    FRAME_BUDGET_NS, HZ, MATERIALS, MotionSource, SECOND_NS, UI4_SURFACE_GONE, WAIT_NS,
    import_surface,
    reel::Reel,
    report,
    resident_skin::ResidentSkin,
    sky_controls::SkyControls,
    sky_light::{Levels, SkyLight},
};
use crate::{
    autobs::{Autobs, BASE_YAW, CameraPreset, view_back},
    light::{DIFFUSE_WIDTH, SKIN_SRGB, diffuse_column, diffuse_lookup_with_peak},
    mesh::{self, Mesh},
    preview::{gpu_error, ui_error, window_placement},
};

pub(crate) async fn show(glb: &[u8], source: MotionSource<'_>) -> Result<()> {
    let (x, y, width, height) = window_placement()?;
    let mesh = prepare_mesh(glb, width, height)?;
    let reel = source
        .load(glb, mesh.material_vertices[1].start)?
        .context("no installed motion for GPU playback")?;
    let mut frame = Frame::open_streaming(x, y, width, height).map_err(ui_error)?;
    show_prepared(&mut frame, glb, &mesh, reel, &mut None).await
}

pub(super) async fn show_on(
    frame: &mut Frame,
    glb: &[u8],
    reel: Reel,
    controls: &mut Option<SkyControls>,
) -> Result<()> {
    let mesh = prepare_mesh(glb, frame.width(), frame.height())?;
    show_prepared(frame, glb, &mesh, reel, controls).await
}

fn prepare_mesh(glb: &[u8], width: u32, height: u32) -> Result<Mesh> {
    mesh::prepare_materials(glb, width, height, &MATERIALS, false, &[])
}

async fn show_prepared(
    frame: &mut Frame,
    glb: &[u8],
    mesh: &Mesh,
    mut reel: Reel,
    controls: &mut Option<SkyControls>,
) -> Result<()> {
    update_terminal(controls, |terminal| {
        terminal.set_gpu_playback_phase("Preparing joint palettes")
    });
    let started = clock::monotonic_nanos();
    let skin = ResidentSkin::bake(glb, mesh, &mut reel)?;
    let bake_ms = clock::monotonic_nanos().saturating_sub(started) as f64 / 1.0e6;
    drop(reel);
    let indices: Vec<_> = skin
        .indices
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect();
    let ramp = diffuse_lookup_with_peak(SKIN_SRGB, 1.0);

    let name = if skin.is_opening() {
        "Greeting"
    } else {
        "Reel"
    };
    frame
        .set_title(&format!("EmoModel · GPU {name}"))
        .map_err(ui_error)?;
    let window = frame.window_id();
    let device =
        Device::open(Capabilities::DEFAULT.union(Capabilities::PRESENT)).map_err(gpu_error)?;
    let shown = async {
        let queue = device.create_queue(QueueClass::Render).map_err(gpu_error)?;
        device
            .create_emomodel_skin(
                window,
                &skin.vertices,
                &indices,
                &ramp,
                DIFFUSE_WIDTH as u32,
                skin.joint_count,
            )
            .map_err(gpu_error)
            .context("create the resident GPU playback mesh")?;
        report(format_args!(
            "avatar GPU {name}: window={window} vertices={} indices={} poses={} joints={} frame_input_bytes={} bake_ms={bake_ms:.3}",
            skin.vertex_count,
            skin.index_count,
            skin.frame_count,
            skin.joint_count,
            skin.frame_palette(0).len() + size_of::<[f32; 24]>(),
        ));
        let shown = play(frame, device, queue, &skin, mesh.pixels_per_unit, name, controls).await;
        let release = device.destroy_emomodel_skin(window).map_err(gpu_error);
        shown.and(release)
    }.await;
    let closed = device.close().map_err(gpu_error);
    shown.and(closed)
}

fn update_terminal(
    controls: &mut Option<SkyControls>,
    update: impl FnOnce(&mut SkyControls) -> std::io::Result<()>,
) {
    if let Some(terminal) = controls.as_mut()
        && let Err(error) = update(terminal)
    {
        report(format_args!("GPU playback terminal closed: {error}"));
        *controls = None;
    }
}

#[derive(Default)]
struct PlaybackRun {
    epoch: Option<u64>,
    last_counted_pose: Option<usize>,
    published_poses: u32,
    submit_total_ns: u64,
    submit_max_ns: u64,
    submit_busy: u32,
    completed: bool,
    receipts: [Option<(usize, u64, u64)>; 2],
}

impl PlaybackRun {
    fn report_completion(&mut self, name: &str, frames: u32, elapsed_ns: u64) {
        self.completed = true;
        let poses = self.published_poses;
        let skipped = frames - poses;
        let wall_seconds = elapsed_ns as f64 / SECOND_NS as f64;
        let average_ms = self.submit_total_ns as f64 / f64::from(poses) * 1.0e-6;
        let max_ms = self.submit_max_ns as f64 * 1.0e-6;
        report(format_args!(
            "avatar GPU {name} completed poses_published={poses} poses_skipped={skipped} wall_s={wall_seconds:.3} submit_ms_avg={average_ms:.3} submit_ms_max={max_ms:.3} submit_busy={}",
            self.submit_busy,
        ));
    }
}

async fn play(
    frame: &mut Frame,
    device: Device,
    queue: Queue,
    skin: &ResidentSkin,
    pixels_per_unit: f32,
    name: &str,
    controls: &mut Option<SkyControls>,
) -> Result<()> {
    let mut extent = (frame.width(), frame.height());
    let observer = |extent| {
        Autobs::new(
            extent,
            skin.framing,
            pixels_per_unit,
            CameraPreset::FullPose,
        )
    };
    let mut camera = observer(extent);
    let view_back = view_back(BASE_YAW);
    let light = SkyLight::new(view_back, Levels::default()).key_direction();
    let mut params = [0.0; 24];
    params[16..19].copy_from_slice(&light.to_array());
    for (coordinate, energy) in params[20..22].iter_mut().zip([0.0, 1.0]) {
        *coordinate = diffuse_column(energy, 1.0) / DIFFUSE_WIDTH as f32;
    }
    let mut run = PlaybackRun::default();
    let mut last_pose = None;
    let mut pending_resize = None;
    let mut resizing = false;
    let mut published_phase = None;
    let window = frame.window_id();
    let held_pose = skin.frame_count as usize - 1;
    'render: loop {
        if controls.is_some() {
            tokio::task::yield_now().await;
            let mut replay = false;
            update_terminal(controls, |terminal| {
                terminal.poll()?;
                replay = terminal.take_gpu_playback_request();
                Ok(())
            });
            if replay {
                run = PlaybackRun::default();
                last_pose = None;
                published_phase = None;
            }
        }
        let now = clock::monotonic_nanos();
        for receipt in &mut run.receipts {
            if let Some((pose, serial, published)) = *receipt {
                if frame.was_presented(serial).unwrap_or(false) {
                    report(format_args!(
                        "avatar GPU {name} presented window={window} pose={pose} present_serial={serial}"
                    ));
                    *receipt = None;
                } else if now.saturating_sub(published) >= SECOND_NS {
                    *receipt = None;
                }
            }
        }
        match frame.take_resize_event() {
            Ok(Some(event)) => pending_resize = Some((event.width, event.height)),
            Ok(None) | Err(Error::Busy) => {}
            Err(Error::NotFound) => return Ok(()),
            Err(error) => return Err(ui_error(error)),
        }
        if let Some(size) = pending_resize {
            match frame.resize(size.0, size.1) {
                Ok(()) => {
                    pending_resize = None;
                    extent = size;
                    camera = observer(extent);
                    last_pose = None;
                    resizing = true;
                }
                Err(Error::Busy) => {}
                Err(Error::NotFound) => return Ok(()),
                Err(error) => return Err(ui_error(error)),
            }
        }
        let now = clock::monotonic_nanos();
        let elapsed = now.saturating_sub(run.epoch.unwrap_or(now));
        let tick = (elapsed.saturating_mul(u64::from(HZ)) / SECOND_NS) as usize;
        let pose = skin.frame(tick);
        if !skin.is_opening() && tick >= skin.frame_count as usize && !run.completed {
            run.report_completion(name, skin.frame_count, elapsed);
        }
        if last_pose == Some(pose) {
            vsys::sleep_ms(4);
            continue;
        }
        match frame.begin_gpu_frame() {
            Ok(()) => {}
            Err(Error::Busy) => {
                vsys::sleep_ms(1);
                continue;
            }
            Err(Error::NotFound) => return Ok(()),
            Err(error) => return Err(ui_error(error)),
        }
        let surface = match import_surface(device, frame.window_id(), now + WAIT_NS) {
            Ok(surface) => surface,
            Err(UI4_SURFACE_GONE) => return Ok(()),
            Err(code) => {
                return Err(gpu_error(code)).context("acquire the GPU playback back buffer");
            }
        };
        params[..16].copy_from_slice(&camera.camera(camera.pose(now), extent).view_projection);
        let submit_started = clock::monotonic_nanos();
        let point =
            match device.submit_emomodel_skin(queue, surface, skin.frame_palette(tick), &params) {
                Ok(point) => point,
                Err(vgpu::ERR_BUSY) => {
                    run.submit_busy += u32::from(!run.completed);
                    vsys::sleep_ms(1);
                    continue;
                }
                Err(UI4_SURFACE_GONE) => return Ok(()),
                Err(code) => {
                    return Err(gpu_error(code)).context("skin and draw the GPU playback pose");
                }
            };
        let submitted = clock::monotonic_nanos();
        let publish_deadline = submitted + WAIT_NS;
        let serial = loop {
            match frame.publish_tracked(Damage::full(extent.0, extent.1)) {
                Ok(serial) => break serial,
                Err(Error::Busy) if clock::monotonic_nanos() < publish_deadline => {
                    vsys::sleep_ms(1)
                }
                Err(Error::NotFound) => return Ok(()),
                Err(Error::InvalidState) if resizing => continue 'render,
                Err(error) => return Err(ui_error(error)),
            }
        };
        let published = clock::monotonic_nanos();
        resizing = false;
        if run.epoch.is_none() {
            report(format_args!(
                "avatar GPU {name} first publish window={window} pose={pose} present_serial={serial} timeline={} physical_serial={} extent={}x{}",
                point.value, point.physical_serial, extent.0, extent.1,
            ));
            run.receipts[0] = Some((pose, serial, published));
        }
        let epoch = *run.epoch.get_or_insert(published);
        if !run.completed && run.last_counted_pose != Some(pose) {
            run.last_counted_pose = Some(pose);
            run.published_poses += 1;
            let submit_ns = submitted - submit_started;
            run.submit_total_ns += submit_ns;
            run.submit_max_ns = run.submit_max_ns.max(submit_ns);
            if skin.is_opening() && pose == held_pose {
                report(format_args!(
                    "avatar GPU {name} hold window={window} pose={pose} present_serial={serial} timeline={} physical_serial={}",
                    point.value, point.physical_serial,
                ));
                run.receipts[1] = Some((pose, serial, published));
                run.report_completion(name, skin.frame_count, published - epoch);
            }
        }
        let phase = skin.phase(tick);
        if published_phase != Some(phase) {
            published_phase = Some(phase);
            report(format_args!(
                "avatar GPU {name} phase={phase} pose={pose} present_serial={serial}"
            ));
            update_terminal(controls, |terminal| terminal.set_gpu_playback_phase(phase));
        }
        last_pose = Some(pose);
        let until_next = (epoch + ((tick as u64 + 1) * SECOND_NS).div_ceil(u64::from(HZ)))
            .saturating_sub(published);
        vsys::sleep_ms((until_next.min(FRAME_BUDGET_NS) / 1_000_000).max(1));
    }
}
