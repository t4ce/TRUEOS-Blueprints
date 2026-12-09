use trueos::{
    clock,
    ui4_scene::{Damage, Error as UiError, Frame},
    vgpu::{
        self, Buffer, Device, IndexedBatchDrawV2, IndexedDrawBatchV2, Queue, QueueClass,
        RenderPipeline,
    },
    vsys,
};

const RETRY_NS: u64 = 2_000_000_000;
const UI4_IMPORT_BUSY: i32 = -7;

#[derive(Debug)]
pub(crate) enum RenderError {
    Ui(UiError),
    Gpu(i32),
}

impl From<UiError> for RenderError {
    fn from(error: UiError) -> Self {
        Self::Ui(error)
    }
}

pub(crate) struct Renderer {
    device: Device,
    queue: Queue,
    pipeline: RenderPipeline,
    vertices: Option<(Buffer, usize)>,
    indices: Option<(Buffer, usize)>,
}

impl Renderer {
    pub(crate) fn new(device: Device) -> Result<Self, RenderError> {
        let queue = device
            .create_queue(QueueClass::Render)
            .map_err(RenderError::Gpu)?;
        let shader = device
            .create_shader_module(vgpu::SHADER_PACKAGE_CLIP_POSITION3_IMMEDIATE_RGBA_FNV1A64)
            .map_err(RenderError::Gpu)?;
        let pipeline = device
            .create_render_pipeline(shader, 12, 0)
            .map_err(RenderError::Gpu);
        device
            .destroy_shader_module(shader)
            .map_err(RenderError::Gpu)?;
        Ok(Self {
            device,
            queue,
            pipeline: pipeline?,
            vertices: None,
            indices: None,
        })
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
        if device
            .write_buffer(buffer, 0, bytes)
            .map_err(RenderError::Gpu)?
            != bytes.len()
        {
            return Err(RenderError::Gpu(vgpu::ERR_IO));
        }
        Ok(buffer)
    }

    pub(crate) fn draw(
        &mut self,
        frame: &mut Frame,
        vertices: &[u8],
        indices: &[u8],
        line_indices: u32,
    ) -> Result<(), RenderError> {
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
        let mut batch = IndexedDrawBatchV2 {
            clear_rgba8_srgb: u32::from_le_bytes([0, 0, 0, 255]),
            draw_count: if line_indices == 0 { 1 } else { 2 },
            ..Default::default()
        };
        batch.draws[0] = IndexedBatchDrawV2 {
            index_count: 3,
            rgba8_srgb: u32::from_le_bytes([0, 0, 0, 255]),
            topology: vgpu::PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
            ..Default::default()
        };
        if line_indices != 0 {
            batch.draws[1] = IndexedBatchDrawV2 {
                first_index: 3,
                index_count: line_indices,
                rgba8_srgb: u32::from_le_bytes([215, 215, 215, 255]),
                topology: vgpu::PRIMITIVE_TOPOLOGY_LINE_LIST,
                ..Default::default()
            };
        }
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
                Ok(_) => break,
                Err(vgpu::ERR_BUSY) if clock::monotonic_nanos() < deadline => vsys::sleep_ms(1),
                Err(code) => return Err(RenderError::Gpu(code)),
            }
        }
        let damage = Damage::full(frame.width(), frame.height());
        loop {
            match frame.publish(damage) {
                Ok(()) => return Ok(()),
                Err(UiError::Busy) if clock::monotonic_nanos() < deadline => vsys::sleep_ms(1),
                Err(error) => return Err(error.into()),
            }
        }
    }
}
