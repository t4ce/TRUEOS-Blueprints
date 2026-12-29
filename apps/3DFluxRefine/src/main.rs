#![no_std]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use flux_refine::{
    AnimalMesh, BACKDROPS, CAPTURE_RGBA_BYTES, CAPTURE_SIZE, COMMON_3DRF_DIR, FrameGeometry,
    MAX_CLIPPED_TRIANGLES, MoveInput, PALETTE_BYTES, PALETTE_DIM, PALETTE_PITCH, RigCam,
    ShaderMode, VERTEX_STRIDE_BYTES, ZOO_MESHES_BIN, build_draw_buffers, encode_opaque_rgba8_png,
};
use trueos::{
    async_fs, clock, input,
    logl::{self, level},
    ui4_scene::{self, CloseRequest, Damage, Error as UiError, Frame, InputRoute, KeyboardState},
    ui4_solara_text::FrameEscapeKeyAction,
    vgpu::{
        self, Buffer, Capabilities, Device, IndexedDraw, Queue, QueueClass, RenderPipeline,
    },
    vsys,
};

#[global_allocator]
static ALLOCATOR: trueos::TrueosAllocator = trueos::TrueosAllocator;

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    trueos::panic_abort("3DFluxRefine panic\n")
}

// USB HID Keyboard/Keypad usages for continuous camera movement.
const HID_KEY_A: u8 = 0x04;
const HID_KEY_C: u8 = 0x06;
const HID_KEY_D: u8 = 0x07;
const HID_KEY_E: u8 = 0x08;
const HID_KEY_Q: u8 = 0x14;
const HID_KEY_S: u8 = 0x16;
const HID_KEY_W: u8 = 0x1a;
const HID_KEY_Z: u8 = 0x1d;

const MAX_VERTEX_BYTES: usize = MAX_CLIPPED_TRIANGLES * 3 * VERTEX_STRIDE_BYTES;
const MAX_INDEX_BYTES: usize = MAX_CLIPPED_TRIANGLES * 3 * 4;
const RETRY_NS: u64 = 2_000_000_000;
const UI4_IMPORT_BUSY: i32 = -7;

enum AppError {
    Ui(UiError),
    Gpu(i32),
    Msg(&'static str),
}

impl From<UiError> for AppError {
    fn from(e: UiError) -> Self {
        Self::Ui(e)
    }
}

struct Renderer {
    device: Device,
    queue: Queue,
    pipeline: RenderPipeline,
    vertex_buffer: Buffer,
    index_buffer: Buffer,
    palette_buffer: Buffer,
    capture_output: Buffer,
    supports_msaa4: bool,
    geom: FrameGeometry,
    capture_rgba: Vec<u8>,
}

impl Renderer {
    fn new(device: Device) -> Result<Self, i32> {
        let queue = device.create_queue(QueueClass::Render)?;
        let shader =
            device.create_shader_module(vgpu::SHADER_PACKAGE_CLIP_POSITION3_UV_TEXTURE_FNV1A64)?;
        let pipeline = device.create_render_pipeline(shader, VERTEX_STRIDE_BYTES as u32, 0);
        let _ = device.destroy_shader_module(shader);
        let pipeline = pipeline?;

        let vertex_buffer = device.create_buffer(
            MAX_VERTEX_BYTES,
            vgpu::BUFFER_USAGE_VERTEX | vgpu::BUFFER_USAGE_MAP_WRITE,
        )?;
        let index_buffer = device.create_buffer(
            MAX_INDEX_BYTES,
            vgpu::BUFFER_USAGE_INDEX | vgpu::BUFFER_USAGE_MAP_WRITE,
        )?;
        // Kernel contract: sampled textures with retained/nearest paths require MAP_WRITE-only.
        let palette_buffer = device.create_buffer(PALETTE_BYTES, vgpu::BUFFER_USAGE_MAP_WRITE)?;
        let capture_output = device.create_buffer(
            CAPTURE_RGBA_BYTES,
            vgpu::BUFFER_USAGE_MAP_READ | vgpu::BUFFER_USAGE_MAP_WRITE,
        )?;
        let supports_msaa4 = device
            .info()
            .ok()
            .is_some_and(|info| info.supports_indexed_msaa4());

        Ok(Self {
            device,
            queue,
            pipeline,
            vertex_buffer,
            index_buffer,
            palette_buffer,
            capture_output,
            supports_msaa4,
            geom: FrameGeometry::new(),
            capture_rgba: vec![0u8; CAPTURE_RGBA_BYTES],
        })
    }

    fn upload_geometry(&self) -> Result<(), i32> {
        if self.device.write_buffer(self.vertex_buffer, 0, &self.geom.vertices)?
            != self.geom.vertices.len()
        {
            return Err(vgpu::ERR_IO);
        }
        if self.device.write_buffer(self.index_buffer, 0, &self.geom.indices)?
            != self.geom.indices.len()
        {
            return Err(vgpu::ERR_IO);
        }
        if self.device.write_buffer(self.palette_buffer, 0, &self.geom.palette)?
            != self.geom.palette.len()
        {
            return Err(vgpu::ERR_IO);
        }
        Ok(())
    }

    fn draw_descriptor(&self, clear_rgba: [u8; 4], texture_reserved: u32) -> IndexedDraw {
        IndexedDraw {
            index_count: self.geom.triangle_count * 3,
            clear_rgba8_srgb: u32::from_le_bytes(clear_rgba),
            topology: vgpu::PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
            sampled_texture: self.palette_buffer.raw(),
            texture_width: PALETTE_DIM,
            texture_height: PALETTE_DIM,
            texture_pitch: PALETTE_PITCH,
            // Kernel requires exact REPEAT_U | REPEAT_V for CLIP_POSITION3_UV_TEXTURE.
            sampler_flags: vgpu::SAMPLER_ADDRESS_U_REPEAT | vgpu::SAMPLER_ADDRESS_V_REPEAT,
            texture_reserved,
            ..IndexedDraw::default()
        }
    }

    fn render_frame(
        &mut self,
        frame: &mut Frame,
        mesh: &AnimalMesh,
        rig: &RigCam,
        shader: ShaderMode,
        clear_rgba: [u8; 4],
    ) -> Result<(), AppError> {
        let w = frame.width().max(1);
        let h = frame.height().max(1);
        build_draw_buffers(mesh, rig.active_camera(), w as f32 / h as f32, shader, &mut self.geom);
        if self.geom.triangle_count == 0 {
            return Ok(());
        }
        self.upload_geometry().map_err(AppError::Gpu)?;
        let use_msaa4 = self.supports_msaa4 && vgpu::indexed_msaa4_extent_supported(w, h);
        let draw = self.draw_descriptor(
            clear_rgba,
            if use_msaa4 {
                vgpu::INDEXED_DRAW_MSAA4
            } else {
                0
            },
        );
        let deadline = clock::monotonic_nanos().saturating_add(RETRY_NS);
        loop {
            match frame.begin_gpu_frame() {
                Ok(()) => (),
                Err(UiError::Busy) if clock::monotonic_nanos() < deadline => {
                    vsys::sleep_ms(1);
                    continue;
                }
                Err(e) => return Err(AppError::Ui(e)),
            }
            let surface = loop {
                match self.device.acquire_ui4_surface(frame.window_id()) {
                    Ok(s) => break s,
                    Err(vgpu::ERR_BUSY | UI4_IMPORT_BUSY)
                        if clock::monotonic_nanos() < deadline =>
                    {
                        vsys::sleep_ms(1);
                    }
                    Err(code) => return Err(AppError::Gpu(code)),
                }
            };
            match self.device.submit_ui4_indexed(
                self.queue,
                surface,
                self.pipeline,
                self.vertex_buffer,
                self.index_buffer,
                draw,
            ) {
                Ok(_) => break,
                Err(vgpu::ERR_BUSY) if clock::monotonic_nanos() < deadline => {
                    vsys::sleep_ms(1);
                }
                Err(code) => return Err(AppError::Gpu(code)),
            }
        }
        let damage = Damage::full(w, h);
        let deadline = clock::monotonic_nanos().saturating_add(RETRY_NS);
        loop {
            match frame.publish(damage) {
                Ok(()) => return Ok(()),
                Err(UiError::Busy) if clock::monotonic_nanos() < deadline => {
                    vsys::sleep_ms(1);
                }
                Err(e) => return Err(AppError::Ui(e)),
            }
        }
    }

    fn capture_256_png(
        &mut self,
        mesh: &AnimalMesh,
        rig: &RigCam,
        shader: ShaderMode,
        clear_rgba: [u8; 4],
    ) -> Result<Vec<u8>, i32> {
        // Always capture with exact 1:1 square aspect ratio for 256x256 output.
        build_draw_buffers(mesh, rig.active_camera(), 1.0, shader, &mut self.geom);
        self.upload_geometry()?;
        // Kernel requires texture_reserved == 0 for submit_offscreen_indexed_draw_v1.
        let draw = self.draw_descriptor(clear_rgba, 0);
        let deadline = clock::monotonic_nanos().saturating_add(RETRY_NS);
        let point = loop {
            match self.device.submit_offscreen_indexed_draw_v1(
                self.queue,
                self.capture_output,
                [CAPTURE_SIZE, CAPTURE_SIZE],
                self.pipeline,
                self.vertex_buffer,
                self.index_buffer,
                draw,
            ) {
                Ok(pt) => break pt,
                Err(vgpu::ERR_BUSY) if clock::monotonic_nanos() < deadline => {
                    vsys::poll_once();
                    vsys::sleep_ms(8);
                }
                Err(code) => return Err(code),
            }
        };
        self.device.wait(self.queue, point.value)?;
        let read = self
            .device
            .read_buffer(self.capture_output, 0, &mut self.capture_rgba)?;
        if read != self.capture_rgba.len() {
            return Err(vgpu::ERR_IO);
        }
        Ok(encode_opaque_rgba8_png(
            CAPTURE_SIZE,
            CAPTURE_SIZE,
            &self.capture_rgba,
        ))
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        let _ = self.device.destroy_buffer(self.capture_output);
        let _ = self.device.destroy_buffer(self.palette_buffer);
        let _ = self.device.destroy_buffer(self.index_buffer);
        let _ = self.device.destroy_buffer(self.vertex_buffer);
        let _ = self.device.destroy_render_pipeline(self.pipeline);
        let _ = self.device.destroy_queue(self.queue);
    }
}

fn next_shot_counter() -> u32 {
    let _ = async_fs::block_on(async_fs::create_dir_all(COMMON_3DRF_DIR.as_bytes()));
    let Ok(listing) = async_fs::block_on(async_fs::list_dir(COMMON_3DRF_DIR.as_bytes())) else {
        return 1;
    };
    let mut max_id = 0u32;
    for entry in &listing.entries {
        let name = entry.name.as_str();
        if let Some(rest) = name.strip_prefix("shot-")
            && rest.len() >= 4
            && let Ok(num) = rest[..4].parse::<u32>()
        {
            max_id = max_id.max(num);
        }
    }
    max_id.saturating_add(1)
}

fn save_snapshot(
    shot_id: u32,
    animal: &str,
    shader: ShaderMode,
    backdrop_name: &str,
    rig: &RigCam,
    png_bytes: &[u8],
) -> Result<String, i32> {
    async_fs::block_on(async_fs::create_dir_all(COMMON_3DRF_DIR.as_bytes()))?;
    let mut animal_slug = String::with_capacity(animal.len());
    for ch in animal.chars() {
        animal_slug.push(ch.to_ascii_lowercase());
    }
    let filename = format!("shot-{shot_id:04}-{animal_slug}-{}.png", shader.slug());
    let shot_path = format!("{COMMON_3DRF_DIR}/{filename}");
    let latest_path = format!("{COMMON_3DRF_DIR}/latest.png");
    let meta_path = format!("{COMMON_3DRF_DIR}/latest.txt");

    async_fs::block_on(async_fs::write_file_typed(
        shot_path.as_bytes(),
        png_bytes,
        async_fs::ContentTypeId::PNG,
    ))?;
    async_fs::block_on(async_fs::write_file_typed(
        latest_path.as_bytes(),
        png_bytes,
        async_fs::ContentTypeId::PNG,
    ))?;
    let meta = format!(
        "file={filename}\nanimal={animal}\nshader={}\nbackdrop={backdrop_name}\nres=256x256\ncam={}\nyaw={:.3}\nelev={:.3}\ndist={:.3}\n",
        shader.label(),
        rig.mode.label(),
        rig.yaw,
        rig.elevation,
        rig.distance,
    );
    let _ = async_fs::block_on(async_fs::write_file(meta_path.as_bytes(), meta.as_bytes()));
    Ok(filename)
}

fn read_move_input(frame: &Frame, routes: &[InputRoute]) -> MoveInput {
    let focused_kb = routes
        .iter()
        .any(|r| r.application_focus && r.selected_for_window)
        .then(|| frame.keyboard_state().ok().flatten())
        .flatten();
    let kb: Option<KeyboardState> = focused_kb.or_else(|| {
        routes
            .iter()
            .find(|r| r.application_focus && r.selected_for_window)
            .and_then(|r| r.keyboard)
    });
    let Some(kb) = kb else {
        return MoveInput::default();
    };
    MoveInput {
        w: kb.is_down(HID_KEY_W),
        a: kb.is_down(HID_KEY_A),
        s: kb.is_down(HID_KEY_S),
        d: kb.is_down(HID_KEY_D),
        q: kb.is_down(HID_KEY_Q),
        e: kb.is_down(HID_KEY_E),
        z: kb.is_down(HID_KEY_Z),
        c: kb.is_down(HID_KEY_C),
    }
}

fn update_title(
    frame: &mut Frame,
    animal: &AnimalMesh,
    idx: usize,
    total: usize,
    shader: ShaderMode,
    backdrop: &str,
    rig: &RigCam,
    status_note: Option<&str>,
) {
    let title = match status_note {
        Some(note) => format!(
            "3DRF [{}/{}] {} · {} · {} · {} · {note}",
            idx + 1,
            total,
            animal.name,
            shader.label(),
            backdrop,
            rig.mode.label(),
        ),
        None => format!(
            "3DRF [{}/{}] {} ({} tris) · {} · {} · {}  [P/Space:Snap Tab:Pet M:Shade B:Bg F:Cam R:Reset]",
            idx + 1,
            total,
            animal.name,
            animal.triangles.len(),
            shader.label(),
            backdrop,
            rig.mode.label(),
        ),
    };
    let _ = frame.set_title(&title);
}

fn main() {
    match run() {
        Ok(()) | Err(AppError::Ui(UiError::NotFound)) => (),
        Err(AppError::Ui(e)) => {
            logl::log_record(
                level::ERROR,
                "3DFluxRefine",
                format_args!("3DFluxRefine UI4 error: {e:?}"),
            );
        }
        Err(AppError::Gpu(code)) => {
            logl::log_record(
                level::ERROR,
                "3DFluxRefine",
                format_args!("3DFluxRefine vGPU error: {code}"),
            );
        }
        Err(AppError::Msg(msg)) => {
            logl::log_record(level::ERROR, "3DFluxRefine", msg);
        }
    }
}

fn run() -> Result<(), AppError> {
    let animals = AnimalMesh::decode_bundle(ZOO_MESHES_BIN).map_err(AppError::Msg)?;
    let output = ui4_scene::output_dimensions().ok();
    let (width, height) = ui4_scene::fit_frame_extent(512, 512)?;
    let (x, y) = output
        .map(|(sw, sh)| (((sw.saturating_sub(width)) / 2) as i32, ((sh.saturating_sub(height)) / 2) as i32))
        .unwrap_or((80, 64));

    let mut frame = Frame::open_streaming(x, y, width, height)?;
    frame.set_primary_activation(true)?;
    frame.set_escape_key_action(FrameEscapeKeyAction::DeliverToApplication)?;

    let device = Device::open(Capabilities::DEFAULT.union(Capabilities::PRESENT))
        .map_err(AppError::Gpu)?;
    let result = run_loop(&mut frame, device, &animals);
    let _ = frame.close(CloseRequest::default());
    let _ = device.close();
    result
}

fn run_loop(frame: &mut Frame, device: Device, animals: &[AnimalMesh]) -> Result<(), AppError> {
    let mut renderer = Renderer::new(device).map_err(AppError::Gpu)?;
    let mut rig = RigCam::new();
    let mut animal_idx = 0usize;
    let mut shader = ShaderMode::FluxClay;
    let mut backdrop_idx = 0usize;
    let mut shot_id = next_shot_counter();
    let mut dirty = true;
    let mut title_dirty = true;
    let mut status_note: Option<String> = None;
    let mut status_until_ms = 0u64;
    let mut pending_resize: Option<(u32, u32)> = None;
    let mut last_tick_ms = clock::monotonic_millis();

    logl::log_record(
        level::IMPORTANT,
        "3DFluxRefine",
        format_args!(
            "3DFluxRefine ready: animals={} out={COMMON_3DRF_DIR} res=256x256 next_shot={shot_id:04} cam={} msaa4={}",
            animals.len(),
            rig.mode.label(),
            renderer.supports_msaa4,
        ),
    );

    loop {
        let now_ms = clock::monotonic_millis();
        let dt = (now_ms.saturating_sub(last_tick_ms) as f32) * 0.001;
        last_tick_ms = now_ms;

        if status_note.is_some() && now_ms >= status_until_ms {
            status_note = None;
            title_dirty = true;
        }

        while let Some(ev) = frame.take_resize_event()? {
            pending_resize = Some((ev.width.max(1), ev.height.max(1)));
        }
        if let Some((rw, rh)) = pending_resize {
            match frame.resize(rw, rh) {
                Ok(()) => {
                    pending_resize = None;
                    dirty = true;
                }
                Err(UiError::Busy) => {
                    vsys::sleep_ms(4);
                    continue;
                }
                Err(e) => return Err(AppError::Ui(e)),
            }
        }

        while let Some(ev) = frame.take_pointer_event()? {
            if ev.buttons_down != 0 && (ev.dx != 0 || ev.dy != 0) {
                rig.drag(ev.dx as f32, ev.dy as f32);
                dirty = true;
            }
            if ev.wheel != 0 {
                rig.wheel(ev.wheel);
                dirty = true;
            }
        }

        let mut want_capture = false;
        while let Some(ev) = frame.take_keyboard_event()? {
            if ev.flags & input::KEYBOARD_OUTPUT_FLAG_PRESS == 0 {
                continue;
            }
            match ev.kind {
                input::KEYBOARD_OUTPUT_KIND_KEY => match ev.key_code {
                    input::KEYBOARD_KEY_ESCAPE => return Ok(()),
                    input::KEYBOARD_KEY_SPACE => want_capture = true,
                    input::KEYBOARD_KEY_TAB => {
                        animal_idx = (animal_idx + 1) % animals.len();
                        dirty = true;
                        title_dirty = true;
                    }
                    input::KEYBOARD_KEY_HOME => {
                        rig.reset();
                        dirty = true;
                        title_dirty = true;
                    }
                    _ => (),
                },
                input::KEYBOARD_OUTPUT_KIND_TEXT => {
                    let ch = char::from_u32(ev.codepoint).unwrap_or('\0');
                    match ch {
                        'p' | 'P' => want_capture = true,
                        'm' | 'M' => {
                            shader = shader.next();
                            dirty = true;
                            title_dirty = true;
                        }
                        'b' | 'B' => {
                            backdrop_idx = (backdrop_idx + 1) % BACKDROPS.len();
                            dirty = true;
                            title_dirty = true;
                        }
                        'f' | 'F' => {
                            rig.toggle_mode();
                            dirty = true;
                            title_dirty = true;
                        }
                        'r' | 'R' => {
                            rig.reset();
                            dirty = true;
                            title_dirty = true;
                        }
                        ']' => {
                            animal_idx = (animal_idx + 1) % animals.len();
                            dirty = true;
                            title_dirty = true;
                        }
                        '[' => {
                            animal_idx = (animal_idx + animals.len() - 1) % animals.len();
                            dirty = true;
                            title_dirty = true;
                        }
                        '1'..='8' => {
                            let idx = (ch as u8 - b'1') as usize;
                            if idx < animals.len() {
                                animal_idx = idx;
                                dirty = true;
                                title_dirty = true;
                            }
                        }
                        _ => (),
                    }
                }
                _ => (),
            }
        }

        if let Ok(routes) = frame.input_routes() {
            let keys = read_move_input(frame, &routes);
            if rig.step_keys(keys, dt) {
                dirty = true;
            }
        }

        if want_capture {
            let animal = &animals[animal_idx];
            let bg = BACKDROPS[backdrop_idx];
            match renderer.capture_256_png(animal, &rig, shader, bg.rgba) {
                Ok(png) => match save_snapshot(shot_id, &animal.name, shader, bg.name, &rig, &png) {
                    Ok(fname) => {
                        logl::log_record(
                            level::IMPORTANT,
                            "3DFluxRefine",
                            format_args!(
                                "captured {COMMON_3DRF_DIR}/{fname} ({} bytes, 256x256 opaque RGBA8)",
                                png.len()
                            ),
                        );
                        status_note = Some(format!("Saved {fname}"));
                        shot_id = shot_id.saturating_add(1);
                    }
                    Err(rc) => {
                        logl::log_record(
                            level::ERROR,
                            "3DFluxRefine",
                            format_args!("save_snapshot failed rc={rc}"),
                        );
                        status_note = Some(format!("Save err {rc}"));
                    }
                },
                Err(code) => {
                    logl::log_record(
                        level::ERROR,
                        "3DFluxRefine",
                        format_args!("capture_256_png failed code={code}"),
                    );
                    status_note = Some(format!("GPU cap err {code}"));
                }
            }
            status_until_ms = clock::monotonic_millis().saturating_add(3500);
            title_dirty = true;
            dirty = true;
        }

        if title_dirty {
            update_title(
                frame,
                &animals[animal_idx],
                animal_idx,
                animals.len(),
                shader,
                BACKDROPS[backdrop_idx].name,
                &rig,
                status_note.as_deref(),
            );
            title_dirty = false;
        }

        if dirty {
            renderer.render_frame(
                frame,
                &animals[animal_idx],
                &rig,
                shader,
                BACKDROPS[backdrop_idx].rgba,
            )?;
            dirty = false;
        }

        vsys::sleep_ms(16);
    }
}
