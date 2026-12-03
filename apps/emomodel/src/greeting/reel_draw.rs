use anyhow::{Context, Result, ensure};
use std::ops::Range;
use trueos::{
    clock,
    vgpu::{self, Buffer, Device, IndexedDraw, Queue, QueueClass, RenderPipeline, Ui4Surface},
};

use crate::preview::gpu_error;

use super::{floor_material::CLEAR_RGBA, hybrid_skin::SkinVertexLayout};

pub(super) use super::hybrid_skin::VERTEX_BYTES;
const INDEX_COMPARE_BYTES: usize = 4 * 1024;
const ATLAS_COMPARE_BYTES: usize = 128 * 1024;

pub(super) struct PackedSkinDraw<'a> {
    pub(super) palette: &'a [u8],
    pub(super) view_projection: &'a [f32; 16],
    pub(super) layout: SkinVertexLayout<'a>,
}

struct ReelAtlas {
    buffer: Buffer,
    capacity: usize,
    dynamic_capacity: usize,
    uploaded: Vec<u8>,
}

impl ReelAtlas {
    fn new(device: Device, dynamic_capacity: usize, static_rows: &[u8]) -> Result<Self> {
        ensure!(
            dynamic_capacity >= 4
                && dynamic_capacity.is_multiple_of(4)
                && static_rows.len().is_multiple_of(4),
            "invalid reel atlas capacity"
        );
        let capacity = dynamic_capacity
            .checked_add(static_rows.len())
            .context("reel atlas capacity overflow")?;
        let buffer = device
            .create_buffer(capacity, vgpu::BUFFER_USAGE_MAP_WRITE)
            .map_err(gpu_error)
            .context("allocate reel texture staging")?;
        // Keep the static texels resident past the largest per-frame palette.
        if let Err(error) = write(device, buffer, capacity, dynamic_capacity, static_rows) {
            let _ = device.destroy_buffer(buffer);
            return Err(gpu_error(error)).context("upload the static reel texture rows");
        }
        Ok(Self {
            buffer,
            capacity,
            dynamic_capacity,
            uploaded: Vec::new(),
        })
    }

    fn update(
        &mut self,
        device: Device,
        rgba: &[u8],
        [width, height]: [u32; 2],
    ) -> std::result::Result<u32, i32> {
        let pitch = width.checked_mul(4).ok_or(vgpu::ERR_UNSUPPORTED)?;
        let expected = (pitch as usize)
            .checked_mul(height as usize)
            .ok_or(vgpu::ERR_UNSUPPORTED)?;
        if rgba.is_empty()
            || rgba.len() > self.dynamic_capacity
            || (expected != rgba.len() && expected != self.capacity)
        {
            return Err(vgpu::ERR_UNSUPPORTED);
        }

        // Coalesce adjacent changes into one upload and keep unchanged rows resident.
        let mut dirty_start = None;
        for (block, pixels) in rgba.chunks(ATLAS_COMPARE_BYTES).enumerate() {
            let start = block * ATLAS_COMPARE_BYTES;
            let end = start + pixels.len();
            if self.uploaded.get(start..end) != Some(pixels) {
                dirty_start.get_or_insert(start);
            } else if let Some(dirty_start) = dirty_start.take() {
                self.upload_range(device, rgba, dirty_start..start)?;
            }
        }
        if let Some(dirty_start) = dirty_start {
            self.upload_range(device, rgba, dirty_start..rgba.len())?;
        }
        self.uploaded.truncate(rgba.len());
        Ok(pitch)
    }

    fn upload_range(
        &mut self,
        device: Device,
        rgba: &[u8],
        range: Range<usize>,
    ) -> std::result::Result<(), i32> {
        let pixels = &rgba[range.clone()];
        if let Err(error) = write(
            device,
            self.buffer,
            self.dynamic_capacity,
            range.start,
            pixels,
        ) {
            // An earlier range or part of this range may already be on the device.
            self.uploaded.clear();
            return Err(error);
        }
        if self.uploaded.len() < range.end {
            self.uploaded.resize(range.end, 0);
        }
        self.uploaded[range].copy_from_slice(pixels);
        Ok(())
    }
}

pub(super) struct ReelDraw {
    device: Device,
    queue: Queue,
    pipeline: RenderPipeline,
    vertices: Buffer,
    indices: Buffer,
    atlas: ReelAtlas,
    face_atlas: Option<ReelAtlas>,
    vertex_capacity: usize,
    index_capacity: usize,
    uploaded_indices: Vec<u8>,
    required_vertex_bytes: usize,
    stream_resources_flag: u32,
    supports_packed_skin: bool,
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
                && index_capacity.is_multiple_of(size_of::<u32>()),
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
        let atlas = ReelAtlas::new(device, dynamic_texture_capacity, static_texture)?;
        let info = device.info().ok();
        let stream_resources_flag =
            if info.is_some_and(|info| info.supports_indexed_stream_resources()) {
                vgpu::INDEXED_DRAW_STREAM_RESOURCES
            } else {
                0
            };
        let draw = IndexedDraw {
            topology: vgpu::PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
            sampler_flags: vgpu::SAMPLER_ADDRESS_U_REPEAT | vgpu::SAMPLER_ADDRESS_V_REPEAT,
            // The native default clears color and depth and uses an opaque
            // depth-tested draw. Both the contact patches and the avatar use it.
            ..Default::default()
        };
        Ok(Self {
            device,
            queue,
            pipeline,
            vertices,
            indices,
            atlas,
            face_atlas: None,
            vertex_capacity,
            index_capacity,
            uploaded_indices: Vec::new(),
            required_vertex_bytes: 0,
            stream_resources_flag,
            supports_packed_skin: stream_resources_flag != 0
                && info.is_some_and(|info| info.supports_emomodel_packed_skin()),
            draw,
        })
    }

    pub(super) fn supports_packed_skin(&self) -> bool {
        self.supports_packed_skin
    }

    pub(super) fn create_live_skin(
        &self,
        window: u32,
        bind: &[u8],
        joint_count: u32,
    ) -> std::result::Result<(), i32> {
        self.device.create_emomodel_live_skin(
            window,
            bind,
            joint_count,
            self.vertex_capacity / VERTEX_BYTES,
            self.index_capacity / size_of::<u32>(),
        )
    }

    pub(super) fn stage_face_atlas(
        &mut self,
        dynamic_bytes: usize,
        static_rows: &[u8],
    ) -> Result<()> {
        ensure!(
            self.stream_resources_flag != 0,
            "the face texture requires resident atlas streaming"
        );
        if self.face_atlas.is_none() {
            self.face_atlas = Some(
                ReelAtlas::new(self.device, dynamic_bytes, static_rows)
                    .context("prepare the face texture atlas")?,
            );
        }
        Ok(())
    }

    pub(super) fn has_face_atlas(&self) -> bool {
        self.face_atlas.is_some()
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
            if let Err(error) = write(
                self.device,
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

    pub(super) fn submit(
        &mut self,
        surface: Ui4Surface,
        vertices: &[u8],
        indices: &[u8],
        rgba: &[u8],
        [width, height]: [u32; 2],
        samples: u8,
        face_texture: bool,
        live_skin: Option<PackedSkinDraw<'_>>,
    ) -> std::result::Result<u64, i32> {
        self.set_indices(indices)?;
        let atlas = if face_texture {
            self.face_atlas.as_mut().ok_or(vgpu::ERR_UNSUPPORTED)?
        } else {
            &mut self.atlas
        };
        let pitch = atlas.update(self.device, rgba, [width, height])?;
        let omitted_bytes = live_skin
            .as_ref()
            .map_or(0, |skin| skin.layout.omitted_bytes());
        let logical_bytes = vertices.len() + omitted_bytes;
        if logical_bytes < self.required_vertex_bytes
            || !logical_bytes.is_multiple_of(VERTEX_BYTES)
            || self.draw.index_count == 0
            || width == 0
        {
            return Err(vgpu::ERR_UNSUPPORTED);
        }
        let sample_flag = match samples {
            1 => 0,
            2 => vgpu::INDEXED_DRAW_MSAA2,
            4 => vgpu::INDEXED_DRAW_MSAA4,
            _ => return Err(vgpu::ERR_UNSUPPORTED),
        };
        // The packed ABI stages at byte offset zero and uses vertex_offset
        // to carry the exact packed length implied by the submitted indices.
        let (vertices, vertex_offset, skin_flag) = if let Some(skin) = &live_skin {
            let packed_bytes = skin
                .layout
                .byte_offset(self.required_vertex_bytes / VERTEX_BYTES);
            if packed_bytes + omitted_bytes != self.required_vertex_bytes {
                return Err(vgpu::ERR_UNSUPPORTED);
            }
            (
                &vertices[..packed_bytes],
                packed_bytes as u64,
                vgpu::INDEXED_DRAW_EMOMODEL_PACKED_SKIN,
            )
        } else {
            (vertices, 0, 0)
        };
        write(
            self.device,
            self.vertices,
            self.vertex_capacity,
            0,
            vertices,
        )?;
        let draw = IndexedDraw {
            sampled_texture: atlas.buffer.raw(),
            texture_width: width,
            texture_height: height,
            texture_pitch: pitch,
            clear_rgba8_srgb: CLEAR_RGBA,
            vertex_offset,
            texture_reserved: sample_flag | self.stream_resources_flag | skin_flag,
            ..self.draw
        };
        let started = clock::monotonic_nanos();
        if let Some(skin) = live_skin {
            self.device.submit_ui4_emomodel_live_skin(
                self.queue,
                surface,
                self.pipeline,
                self.vertices,
                self.indices,
                draw,
                skin.palette,
                skin.view_projection,
            )?;
        } else {
            self.device.submit_ui4_indexed(
                self.queue,
                surface,
                self.pipeline,
                self.vertices,
                self.indices,
                draw,
            )?;
        }
        Ok(clock::monotonic_nanos() - started)
    }
}

fn write(
    device: Device,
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
    if device.write_buffer(buffer, offset, data)? != data.len() {
        return Err(vgpu::ERR_IO);
    }
    Ok(())
}
