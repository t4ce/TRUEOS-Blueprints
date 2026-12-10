use n64::atlas;
use n64::compositor::{self, ColorRange};
use trueos::{
    clock,
    ui4_scene::{Damage, Error as UiError, Frame},
    vgpu::{
        self, Buffer, Device, IndexedBatchDrawV2, IndexedDraw, IndexedDrawBatchV2, Queue,
        QueueClass, RenderPipeline,
    },
    vsys,
};

const RETRY_NS: u64 = 2_000_000_000;
const UI4_IMPORT_BUSY: i32 = -7;
// This V2 ABI flag is present in the kernel; the Blueprint API predates its name.
const INDEXED_BATCH_V2_LOAD_COLOR: u32 = 1 << 31;

#[derive(Debug)]
pub(crate) enum RenderError {
    Ui(UiError),
    Gpu(i32),
}

#[derive(Default)]
pub(crate) struct DrawTiming {
    pub upload: u64,
    pub submit: u64,
    pub publish: u64,
}

impl From<UiError> for RenderError {
    fn from(error: UiError) -> Self {
        Self::Ui(error)
    }
}

/// The textured colored-vertex package with its own stream buffers and the atlas.
struct Textured {
    pipeline: RenderPipeline,
    buffers: (Buffer, Buffer),
    atlas: Buffer,
}

pub(crate) struct Renderer {
    device: Device,
    queue: Queue,
    pipeline: RenderPipeline,
    colored_buffers: Option<(Buffer, Buffer)>,
    triangle_stream_primed: bool,
    textured: Option<Textured>,
    vertices: Option<(Buffer, usize)>,
    indices: Option<(Buffer, usize)>,
}

impl Renderer {
    pub(crate) fn new(device: Device) -> Result<Self, RenderError> {
        let queue = device
            .create_queue(QueueClass::Render)
            .map_err(RenderError::Gpu)?;
        let colored_lines = device
            .info()
            .map_err(RenderError::Gpu)?
            .supports_colored_line_stream();
        let (package, stride) = if colored_lines {
            (vgpu::SHADER_PACKAGE_VOXY_HEADLESS_FNV1A64, 32)
        } else {
            (
                vgpu::SHADER_PACKAGE_CLIP_POSITION3_IMMEDIATE_RGBA_FNV1A64,
                12,
            )
        };
        let shader = device
            .create_shader_module(package)
            .map_err(RenderError::Gpu)?;
        let pipeline = device
            .create_render_pipeline(shader, stride, 0)
            .map_err(RenderError::Gpu);
        device
            .destroy_shader_module(shader)
            .map_err(RenderError::Gpu)?;
        let pipeline = pipeline?;
        let colored_buffers = if colored_lines {
            Some((
                device
                    .create_buffer(
                        compositor::COLORED_VERTEX_BUDGET,
                        vgpu::BUFFER_USAGE_VERTEX | vgpu::BUFFER_USAGE_MAP_WRITE,
                    )
                    .map_err(RenderError::Gpu)?,
                device
                    .create_buffer(
                        compositor::COLORED_INDEX_BUDGET,
                        vgpu::BUFFER_USAGE_INDEX | vgpu::BUFFER_USAGE_MAP_WRITE,
                    )
                    .map_err(RenderError::Gpu)?,
            ))
        } else {
            None
        };
        Ok(Self {
            device,
            queue,
            pipeline,
            colored_buffers,
            triangle_stream_primed: false,
            textured: None,
            vertices: None,
            indices: None,
        })
    }

    pub(crate) fn colored_lines(&self) -> bool {
        self.colored_buffers.is_some()
    }

    fn upload(
        device: Device,
        slot: &mut Option<(Buffer, usize)>,
        usage: u32,
        bytes: &[u8],
    ) -> Result<Buffer, RenderError> {
        if slot.is_none_or(|(_, capacity)| capacity < bytes.len()) {
            let capacity = bytes.len().next_power_of_two();
            let replacement = device
                .create_buffer(capacity, usage | vgpu::BUFFER_USAGE_MAP_WRITE)
                .map_err(RenderError::Gpu)?;
            if let Some((old, _)) = slot.replace((replacement, capacity)) {
                device.destroy_buffer(old).map_err(RenderError::Gpu)?;
            }
        }
        let buffer = slot.expect("buffer allocated").0;
        Self::write(device, buffer, bytes)?;
        Ok(buffer)
    }

    fn write(device: Device, buffer: Buffer, bytes: &[u8]) -> Result<(), RenderError> {
        if device
            .write_buffer(buffer, 0, bytes)
            .map_err(RenderError::Gpu)?
            != bytes.len()
        {
            return Err(RenderError::Gpu(vgpu::ERR_IO));
        }
        Ok(())
    }

    pub(crate) fn draw(
        &mut self,
        frame: &mut Frame,
        vertices: &[u8],
        indices: &[u8],
        ranges: &[ColorRange],
    ) -> Result<DrawTiming, RenderError> {
        if let Some(buffers) = self.colored_buffers {
            return self.draw_colored(
                frame,
                buffers,
                vertices,
                indices,
                vgpu::PRIMITIVE_TOPOLOGY_LINE_LIST,
                self.pipeline,
                None,
            );
        }
        let started = clock::monotonic_nanos();
        let vertex_buffer = Self::upload(
            self.device,
            &mut self.vertices,
            vgpu::BUFFER_USAGE_VERTEX,
            vertices,
        )?;
        let index_buffer = Self::upload(
            self.device,
            &mut self.indices,
            vgpu::BUFFER_USAGE_INDEX,
            indices,
        )?;
        let uploaded = clock::monotonic_nanos();
        let deadline = clock::monotonic_nanos().saturating_add(RETRY_NS);
        'frame: loop {
            match frame.begin_gpu_frame() {
                Ok(()) => (),
                Err(UiError::Busy) if clock::monotonic_nanos() < deadline => {
                    vsys::sleep_ms(1);
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
            let mut start = 0;
            loop {
                let first = start == 0;
                let end = compositor::batch_end(start, ranges.len());
                let mut batch = IndexedDrawBatchV2 {
                    clear_rgba8_srgb: u32::from_le_bytes([0, 0, 0, 255]),
                    draw_count: (end - start + usize::from(first)) as u32,
                    ..Default::default()
                };
                if first {
                    batch.draws[0] = IndexedBatchDrawV2 {
                        index_count: 3,
                        rgba8_srgb: u32::from_le_bytes([0, 0, 0, 255]),
                        topology: vgpu::PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
                        ..Default::default()
                    };
                }
                for (draw, range) in batch.draws[usize::from(first)..]
                    .iter_mut()
                    .zip(&ranges[start..end])
                {
                    *draw = IndexedBatchDrawV2 {
                        first_index: range.first_index,
                        index_count: range.index_count,
                        base_vertex: range.base_vertex,
                        rgba8_srgb: range.color,
                        topology: vgpu::PRIMITIVE_TOPOLOGY_LINE_LIST,
                        ..Default::default()
                    };
                }
                if !first {
                    batch.draws[0].reserved = INDEXED_BATCH_V2_LOAD_COLOR;
                }
                let surface = loop {
                    match self.device.acquire_ui4_surface(frame.window_id()) {
                        Ok(surface) => break surface,
                        Err(vgpu::ERR_BUSY | UI4_IMPORT_BUSY)
                            if clock::monotonic_nanos() < deadline =>
                        {
                            vsys::sleep_ms(1)
                        }
                        Err(code) => return Err(RenderError::Gpu(code)),
                    }
                };
                match self.device.submit_ui4_indexed_batch_v2(
                    self.queue,
                    surface,
                    self.pipeline,
                    vertex_buffer,
                    index_buffer,
                    batch,
                ) {
                    Ok(_) => (),
                    Err(vgpu::ERR_BUSY) if clock::monotonic_nanos() < deadline => {
                        vsys::sleep_ms(1);
                        continue 'frame;
                    }
                    Err(code) => return Err(RenderError::Gpu(code)),
                }
                if end == ranges.len() {
                    break 'frame;
                }
                start = end;
            }
        }
        let submitted = clock::monotonic_nanos();
        let damage = Damage::full(frame.width(), frame.height());
        loop {
            match frame.publish(damage) {
                Ok(()) => {
                    return Ok(DrawTiming {
                        upload: uploaded.saturating_sub(started),
                        submit: submitted.saturating_sub(uploaded),
                        publish: clock::monotonic_nanos().saturating_sub(submitted),
                    });
                }
                Err(UiError::Busy) if clock::monotonic_nanos() < deadline => vsys::sleep_ms(1),
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Filled, depth-tested triangles through the colored-vertex package.
    pub(crate) fn draw_triangles(
        &mut self,
        frame: &mut Frame,
        vertices: &[u8],
        indices: &[u8],
    ) -> Result<DrawTiming, RenderError> {
        let buffers = self
            .colored_buffers
            .ok_or(RenderError::Gpu(vgpu::ERR_UNSUPPORTED))?;
        if !self.triangle_stream_primed {
            let (mut prime_vertices, mut prime_indices) = (Vec::new(), Vec::new());
            compositor::prime_triangle_stream(&mut prime_vertices, &mut prime_indices);
            self.draw_colored(
                frame,
                buffers,
                &prime_vertices,
                &prime_indices,
                vgpu::PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
                self.pipeline,
                None,
            )?;
            self.triangle_stream_primed = true;
        }
        self.draw_colored(
            frame,
            buffers,
            vertices,
            indices,
            vgpu::PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
            self.pipeline,
            None,
        )
    }

    pub(crate) fn textured_ready(&self) -> bool {
        self.textured.is_some()
    }

    /// Creates the textured pipeline, its stream buffers and the atlas buffer.
    /// The atlas buffer must have only the map-write usage.
    pub(crate) fn enable_textured(&mut self) -> Result<(), RenderError> {
        if self.textured.is_some() {
            return Ok(());
        }
        let shader = self
            .device
            .create_shader_module(vgpu::SHADER_PACKAGE_VOXY_HEADLESS_TEXTURE_FNV1A64)
            .map_err(RenderError::Gpu)?;
        let pipeline = self
            .device
            .create_render_pipeline(shader, 32, 0)
            .map_err(RenderError::Gpu);
        self.device
            .destroy_shader_module(shader)
            .map_err(RenderError::Gpu)?;
        let pipeline = pipeline?;
        let atlas_bytes = (atlas::ATLAS_SIZE * atlas::ATLAS_SIZE * 4) as usize;
        self.textured = Some(Textured {
            pipeline,
            buffers: (
                self.device
                    .create_buffer(
                        compositor::COLORED_VERTEX_BUDGET,
                        vgpu::BUFFER_USAGE_VERTEX | vgpu::BUFFER_USAGE_MAP_WRITE,
                    )
                    .map_err(RenderError::Gpu)?,
                self.device
                    .create_buffer(
                        compositor::COLORED_INDEX_BUDGET,
                        vgpu::BUFFER_USAGE_INDEX | vgpu::BUFFER_USAGE_MAP_WRITE,
                    )
                    .map_err(RenderError::Gpu)?,
            ),
            atlas: self
                .device
                .create_buffer(atlas_bytes, vgpu::BUFFER_USAGE_MAP_WRITE)
                .map_err(RenderError::Gpu)?,
        });
        Ok(())
    }

    /// One depth-tested triangle draw sampling the atlas. New atlas texels are
    /// written first: the whole atlas before its first draw, then dirty rows.
    pub(crate) fn draw_textured(
        &mut self,
        frame: &mut Frame,
        vertices: &[u8],
        indices: &[u8],
        atlas: &mut atlas::Atlas,
    ) -> Result<DrawTiming, RenderError> {
        let textured = self
            .textured
            .as_ref()
            .ok_or(RenderError::Gpu(vgpu::ERR_UNSUPPORTED))?;
        let (pipeline, buffers, atlas_buffer) =
            (textured.pipeline, textured.buffers, textured.atlas);
        if let Some(range) = atlas.take_upload() {
            let written = self
                .device
                .write_buffer(atlas_buffer, range.start, &atlas.pixels[range.clone()])
                .map_err(RenderError::Gpu)?;
            if written != range.len() {
                return Err(RenderError::Gpu(vgpu::ERR_IO));
            }
        }
        self.draw_colored(
            frame,
            buffers,
            vertices,
            indices,
            vgpu::PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
            pipeline,
            Some((atlas_buffer, atlas::ATLAS_SIZE)),
        )
    }

    fn draw_colored(
        &self,
        frame: &mut Frame,
        (vertex_buffer, index_buffer): (Buffer, Buffer),
        vertices: &[u8],
        indices: &[u8],
        topology: u32,
        pipeline: RenderPipeline,
        sampled: Option<(Buffer, u32)>,
    ) -> Result<DrawTiming, RenderError> {
        let started = clock::monotonic_nanos();
        if !indices.is_empty() {
            Self::write(self.device, vertex_buffer, vertices)?;
            Self::write(self.device, index_buffer, indices)?;
        }
        let index_count = u32::try_from(indices.len() / 4)
            .map_err(|_| RenderError::Gpu(vgpu::ERR_UNSUPPORTED))?;
        let uploaded = clock::monotonic_nanos();
        let deadline = clock::monotonic_nanos().saturating_add(RETRY_NS);
        loop {
            match frame.begin_gpu_frame() {
                Ok(()) => (),
                Err(UiError::Busy) if clock::monotonic_nanos() < deadline => {
                    vsys::sleep_ms(1);
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
            let surface = loop {
                match self.device.acquire_ui4_surface(frame.window_id()) {
                    Ok(surface) => break surface,
                    Err(vgpu::ERR_BUSY | UI4_IMPORT_BUSY)
                        if clock::monotonic_nanos() < deadline =>
                    {
                        vsys::sleep_ms(1);
                    }
                    Err(code) => return Err(RenderError::Gpu(code)),
                }
            };
            let clear = u32::from_le_bytes([0, 0, 0, 255]);
            let submitted = if index_count != 0 {
                self.device.submit_ui4_indexed(
                    self.queue,
                    surface,
                    pipeline,
                    vertex_buffer,
                    index_buffer,
                    IndexedDraw {
                        vertex_offset: compositor::COLORED_CAMERA_BYTES as u64,
                        index_count,
                        clear_rgba8_srgb: clear,
                        topology,
                        sampled_texture: sampled.map_or(0, |(buffer, _)| buffer.raw()),
                        texture_width: sampled.map_or(0, |(_, size)| size),
                        texture_height: sampled.map_or(0, |(_, size)| size),
                        texture_pitch: sampled.map_or(0, |(_, size)| size * 4),
                        ..Default::default()
                    },
                )
            } else {
                self.device.submit_ui4_clear(self.queue, surface, clear)
            };
            match submitted {
                Ok(_) => break,
                Err(vgpu::ERR_BUSY) if clock::monotonic_nanos() < deadline => vsys::sleep_ms(1),
                Err(code) => return Err(RenderError::Gpu(code)),
            }
        }
        let submitted = clock::monotonic_nanos();
        let damage = Damage::full(frame.width(), frame.height());
        loop {
            match frame.publish(damage) {
                Ok(()) => {
                    return Ok(DrawTiming {
                        upload: uploaded.saturating_sub(started),
                        submit: submitted.saturating_sub(uploaded),
                        publish: clock::monotonic_nanos().saturating_sub(submitted),
                    });
                }
                Err(UiError::Busy) if clock::monotonic_nanos() < deadline => vsys::sleep_ms(1),
                Err(error) => return Err(error.into()),
            }
        }
    }
}
