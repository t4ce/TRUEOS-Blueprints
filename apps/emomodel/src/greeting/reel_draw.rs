use anyhow::{Context, Result, ensure};
use std::ops::Range;
use trueos::{
    clock,
    vgpu::{self, Buffer, Device, IndexedDraw, Queue, QueueClass, RenderPipeline, Ui4Surface},
};

use crate::preview::gpu_error;

use super::floor_material::CLEAR_RGBA;

pub(super) const VERTEX_BYTES: usize = 5 * size_of::<f32>();
const INDEX_COMPARE_BYTES: usize = 4 * 1024;
const ATLAS_COMPARE_BYTES: usize = 128 * 1024;

pub(super) struct ReelDraw {
    device: Device,
    queue: Queue,
    pipeline: RenderPipeline,
    vertices: Buffer,
    indices: Buffer,
    texture: Buffer,
    vertex_capacity: usize,
    index_capacity: usize,
    texture_capacity: usize,
    dynamic_texture_capacity: usize,
    uploaded_indices: Vec<u8>,
    uploaded_atlas: Vec<u8>,
    required_vertex_bytes: usize,
    stream_resources_flag: u32,
    draw: IndexedDraw,
}

impl ReelDraw {
    pub(super) fn new(
        device: Device,
        vertex_capacity: usize,
        index_capacity: usize,
        dynamic_texture_capacity: usize,
        static_texture: &[u8],
    ) -> Result<Self> {
        ensure!(
            vertex_capacity >= VERTEX_BYTES
                && vertex_capacity.is_multiple_of(VERTEX_BYTES)
                && index_capacity >= 3 * size_of::<u32>()
                && index_capacity.is_multiple_of(size_of::<u32>())
                && dynamic_texture_capacity >= 4
                && dynamic_texture_capacity.is_multiple_of(4)
                && static_texture.len().is_multiple_of(4),
            "invalid reel staging capacity"
        );
        let queue = device.create_queue(QueueClass::Render).map_err(gpu_error)?;
        let shader = device
            .create_shader_module(vgpu::SHADER_PACKAGE_CLIP_POSITION3_UV_TEXTURE_FNV1A64)
            .map_err(gpu_error)
            .context("select the native textured indexed shader")?;
        let pipeline = device.create_render_pipeline(shader, VERTEX_BYTES as u32, 0);
        // The pipeline keeps its admitted shader digest. The module handle is
        // only needed to create it.
        let released = device.destroy_shader_module(shader).map_err(gpu_error);
        let pipeline = pipeline
            .map_err(gpu_error)
            .context("create reel pipeline")?;
        released?;
        let staging = |capacity, usage| {
            device
                .create_buffer(capacity, usage | vgpu::BUFFER_USAGE_MAP_WRITE)
                .map_err(gpu_error)
        };
        let vertices = staging(vertex_capacity, vgpu::BUFFER_USAGE_VERTEX)
            .context("allocate reel vertex staging")?;
        let indices = staging(index_capacity, vgpu::BUFFER_USAGE_INDEX)
            .context("allocate reel index staging")?;
        let texture_capacity = dynamic_texture_capacity + static_texture.len();
        let texture = staging(texture_capacity, 0).context("allocate reel texture staging")?;
        let stream_resources_flag = if device
            .info()
            .is_ok_and(|info| info.supports_indexed_stream_resources())
        {
            vgpu::INDEXED_DRAW_STREAM_RESOURCES
        } else {
            0
        };
        let draw = IndexedDraw {
            topology: vgpu::PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
            sampled_texture: texture.raw(),
            sampler_flags: vgpu::SAMPLER_ADDRESS_U_REPEAT | vgpu::SAMPLER_ADDRESS_V_REPEAT,
            // The native default clears color and depth and uses an opaque
            // depth-tested draw. Both the contact patches and the avatar use it.
            ..Default::default()
        };
        let reel = Self {
            device,
            queue,
            pipeline,
            vertices,
            indices,
            texture,
            vertex_capacity,
            index_capacity,
            texture_capacity,
            dynamic_texture_capacity,
            uploaded_indices: Vec::new(),
            uploaded_atlas: Vec::new(),
            required_vertex_bytes: 0,
            stream_resources_flag,
            draw,
        };
        // The hair lives past the largest per-frame palette, so its texels
        // can stay in the same buffer when the animated rows change size.
        reel.write(
            texture,
            texture_capacity,
            dynamic_texture_capacity,
            static_texture,
        )
        .map_err(gpu_error)
        .context("upload the static reel texture rows")?;
        Ok(reel)
    }

    pub(super) fn set_indices(&mut self, indices: &[u8]) -> std::result::Result<(), i32> {
        let count = indices.len() / size_of::<u32>();
        if count == 0
            || indices.len() > self.index_capacity
            || !indices.len().is_multiple_of(3 * size_of::<u32>())
        {
            return Err(vgpu::ERR_UNSUPPORTED);
        }
        let count = u32::try_from(count).map_err(|_| vgpu::ERR_UNSUPPORTED)?;
        let mut first_changed = indices.len();
        let mut changed_end = 0;
        for (block, bytes) in indices.chunks(INDEX_COMPARE_BYTES).enumerate() {
            let start = block * INDEX_COMPARE_BYTES;
            let end = start + bytes.len();
            if self.uploaded_indices.get(start..end) != Some(bytes) {
                first_changed = first_changed.min(start);
                changed_end = end;
            }
        }
        if changed_end == 0 && self.uploaded_indices.len() == indices.len() {
            return Ok(());
        }

        let (words, _) = indices.as_chunks::<{ size_of::<u32>() }>();
        let required_vertices =
            words.iter().copied().map(u32::from_le_bytes).max().unwrap() as usize;
        let required_vertex_bytes = required_vertices
            .checked_add(1)
            .and_then(|vertices| vertices.checked_mul(VERTEX_BYTES))
            .filter(|&bytes| bytes <= self.vertex_capacity)
            .ok_or(vgpu::ERR_UNSUPPORTED)?;
        // Most of the index buffer is stable. A single write covers the
        // changed blocks, even when the animated part grows or shrinks.
        if first_changed < changed_end {
            let range = first_changed..changed_end;
            if let Err(error) = self.write(
                self.indices,
                self.index_capacity,
                first_changed,
                &indices[range.clone()],
            ) {
                // The guest upload can complete some chunks before failing.
                self.uploaded_indices.clear();
                return Err(error);
            }
            self.uploaded_indices.resize(indices.len(), 0);
            self.uploaded_indices[range.clone()].copy_from_slice(&indices[range]);
        } else {
            self.uploaded_indices.truncate(indices.len());
        }
        self.required_vertex_bytes = required_vertex_bytes;
        self.draw.index_count = count;
        Ok(())
    }

    pub(super) fn set_texture(
        &mut self,
        rgba: &[u8],
        [width, height]: [u32; 2],
    ) -> std::result::Result<(), i32> {
        let pitch = width.checked_mul(4).ok_or(vgpu::ERR_UNSUPPORTED)?;
        let expected = (pitch as usize)
            .checked_mul(height as usize)
            .ok_or(vgpu::ERR_UNSUPPORTED)?;
        if rgba.is_empty()
            || rgba.len() > self.dynamic_texture_capacity
            || (expected != rgba.len() && expected != self.texture_capacity)
        {
            return Err(vgpu::ERR_UNSUPPORTED);
        }

        // Coalesce adjacent changes so a fresh or fully changing atlas
        // still uses one write, and leave stable regions in the device buffer.
        let mut dirty_start = None;
        for (block, pixels) in rgba.chunks(ATLAS_COMPARE_BYTES).enumerate() {
            let start = block * ATLAS_COMPARE_BYTES;
            let end = start + pixels.len();
            if self.uploaded_atlas.get(start..end) != Some(pixels) {
                dirty_start.get_or_insert(start);
            } else if let Some(dirty_start) = dirty_start.take() {
                self.upload_atlas_range(rgba, dirty_start..start)?;
            }
        }
        if let Some(dirty_start) = dirty_start {
            self.upload_atlas_range(rgba, dirty_start..rgba.len())?;
        }
        self.uploaded_atlas.truncate(rgba.len());
        self.draw.texture_width = width;
        self.draw.texture_height = height;
        self.draw.texture_pitch = pitch;
        Ok(())
    }

    fn upload_atlas_range(
        &mut self,
        rgba: &[u8],
        range: Range<usize>,
    ) -> std::result::Result<(), i32> {
        let pixels = &rgba[range.clone()];
        if let Err(error) = self.write(
            self.texture,
            self.dynamic_texture_capacity,
            range.start,
            pixels,
        ) {
            // An earlier range or part of this range may already be on the device.
            self.uploaded_atlas.clear();
            return Err(error);
        }
        if self.uploaded_atlas.len() < range.end {
            self.uploaded_atlas.resize(range.end, 0);
        }
        self.uploaded_atlas[range].copy_from_slice(pixels);
        Ok(())
    }

    pub(super) fn submit(
        &mut self,
        surface: Ui4Surface,
        vertices: &[u8],
        indices: &[u8],
        rgba: &[u8],
        extent: [u32; 2],
        samples: u8,
    ) -> std::result::Result<u64, i32> {
        self.set_indices(indices)?;
        self.set_texture(rgba, extent)?;
        self.submit_prepared(surface, vertices, samples)
    }

    fn submit_prepared(
        &self,
        surface: Ui4Surface,
        vertices: &[u8],
        samples: u8,
    ) -> std::result::Result<u64, i32> {
        if vertices.len() < self.required_vertex_bytes
            || !vertices.len().is_multiple_of(VERTEX_BYTES)
            || self.draw.index_count == 0
            || self.draw.texture_width == 0
        {
            return Err(vgpu::ERR_UNSUPPORTED);
        }
        let sample_flag = match samples {
            1 => 0,
            2 => vgpu::INDEXED_DRAW_MSAA2,
            4 => vgpu::INDEXED_DRAW_MSAA4,
            _ => return Err(vgpu::ERR_UNSUPPORTED),
        };
        self.write(self.vertices, self.vertex_capacity, 0, vertices)?;
        let draw = IndexedDraw {
            clear_rgba8_srgb: CLEAR_RGBA,
            texture_reserved: sample_flag | self.stream_resources_flag,
            ..self.draw
        };
        let started = clock::monotonic_nanos();
        self.device.submit_ui4_indexed(
            self.queue,
            surface,
            self.pipeline,
            self.vertices,
            self.indices,
            draw,
        )?;
        Ok(clock::monotonic_nanos() - started)
    }

    fn write(
        &self,
        buffer: Buffer,
        capacity: usize,
        offset: usize,
        data: &[u8],
    ) -> std::result::Result<(), i32> {
        if !offset
            .checked_add(data.len())
            .is_some_and(|end| end <= capacity)
        {
            return Err(vgpu::ERR_UNSUPPORTED);
        }
        if self.device.write_buffer(buffer, offset, data)? != data.len() {
            return Err(vgpu::ERR_IO);
        }
        Ok(())
    }
}
