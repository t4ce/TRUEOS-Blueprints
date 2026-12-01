use std::ops::Range;

use anyhow::{Context, Result, ensure};
use glam::{Vec2, Vec3};
use trueos::vgpu::{self, Buffer, Device, IndexedDraw, Queue, QueueClass, RenderPipeline};

use crate::{cutout::Cutout, mesh::Mesh, preview::gpu_error};

const SIZE: usize = 192;
// A tight light volume covers the hair, face and upper neck of AvatarSample_B.
const HALF_EXTENT: f32 = 0.235;
const DEPTH_SPAN: f32 = 0.52;
const DEPTH_LEVELS: usize = 256;
const VERTEX_BYTES: usize = 5 * size_of::<f32>();

pub(super) struct Shadow {
    gpu: Resources,
    face: Range<usize>,
    hair_vertices: usize,
    vertices: Buffer,
    indices: Buffer,
    output: Buffer,
    draw: IndexedDraw,
    staging: Vec<u8>,
    pixels: Vec<u8>,
    light: Option<LightView>,
    reported: bool,
}

struct Resources {
    device: Device,
    queue: Queue,
    pipeline: Option<RenderPipeline>,
    buffers: Vec<Buffer>,
}

impl Resources {
    fn buffer(&mut self, bytes: usize, usage: u32) -> Result<Buffer> {
        let buffer = self
            .device
            .create_buffer(bytes, usage | vgpu::BUFFER_USAGE_MAP_WRITE)
            .map_err(gpu_error)?;
        self.buffers.push(buffer);
        Ok(buffer)
    }
}

impl Drop for Resources {
    fn drop(&mut self) {
        for &buffer in &self.buffers {
            let _ = self.device.destroy_buffer(buffer);
        }
        if let Some(pipeline) = self.pipeline {
            let _ = self.device.destroy_render_pipeline(pipeline);
        }
        let _ = self.device.destroy_queue(self.queue);
    }
}

#[derive(Clone, Copy)]
struct LightView {
    center: Vec3,
    direction: Vec3,
    right: Vec3,
    up: Vec3,
}

impl LightView {
    fn new(center: Vec3, direction: Vec3) -> Option<Self> {
        let direction = direction.try_normalize()?;
        let reference_up = if direction.y.abs() > 0.95 {
            Vec3::Z
        } else {
            Vec3::Y
        };
        let right = direction.cross(reference_up).try_normalize()?;
        let up = right.cross(direction);
        Some(Self {
            center,
            direction,
            right,
            up,
        })
    }

    fn project(self, point: Vec3) -> Vec3 {
        let relative = point - self.center;
        Vec3::new(
            relative.dot(self.right) / HALF_EXTENT,
            relative.dot(self.up) / HALF_EXTENT,
            0.5 - relative.dot(self.direction) / DEPTH_SPAN,
        )
    }

    fn append(self, bytes: &mut Vec<u8>, point: Vec3) {
        let p = self.project(point);
        // Sampling at texel centers maps normalized Z to normalized red.
        // Leave the UV unclamped so the rasterizer clips it with position.
        let u = (p.z * (DEPTH_LEVELS - 1) as f32 + 0.5) / DEPTH_LEVELS as f32;
        for value in [p.x, p.y, p.z, u, 0.5] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }

    fn visible(self, pixels: &[u8], position: Vec3, normal: Vec3) -> f32 {
        let projected = self.project(position);
        if projected.x.abs() >= 1.0
            || projected.y.abs() >= 1.0
            || !(0.0..1.0).contains(&projected.z)
        {
            return 1.0;
        }
        let facing = normal.dot(self.direction).clamp(0.0, 1.0);
        let bias = 0.006 + 0.013 * (1.0 - facing);
        let reference = projected.z - bias;
        let center = Vec2::new(projected.x, -projected.y) * (SIZE as f32 * 0.5)
            + Vec2::splat((SIZE - 1) as f32 * 0.5);
        let compare = |x: i32, y: i32| {
            if !(0..SIZE as i32).contains(&x) || !(0..SIZE as i32).contains(&y) {
                return 1.0;
            }
            let depth = pixels[(y as usize * SIZE + x as usize) * 4] as f32 / 255.0;
            if reference <= depth { 1.0 } else { 0.0 }
        };
        let mut visibility = 0.0;
        for offset in [
            Vec2::new(-1.25, -1.25),
            Vec2::new(1.25, -1.25),
            Vec2::new(-1.25, 1.25),
            Vec2::new(1.25, 1.25),
        ] {
            let point = center + offset;
            let grid = point.floor();
            let weights = point - grid;
            let x = grid.x as i32;
            let y = grid.y as i32;
            let top = compare(x, y) * (1.0 - weights.x) + compare(x + 1, y) * weights.x;
            let bottom = compare(x, y + 1) * (1.0 - weights.x) + compare(x + 1, y + 1) * weights.x;
            visibility += top * (1.0 - weights.y) + bottom * weights.y;
        }
        visibility * 0.25
    }
}

impl Shadow {
    pub(super) fn new(device: Device, mesh: &Mesh, hair_cutout: &Cutout) -> Result<Self> {
        let face = mesh.material_vertices[0].clone();
        let hair = &mesh.material_vertices[2];
        let hair_vertices = hair.len();
        let cutout_base = face.len() + hair_vertices;
        let vertex_count = cutout_base + hair_cutout.len();
        let mut caster_indices = Vec::new();
        for (section, range, base) in [(0, &face, 0), (2, hair, face.len())] {
            let triangles = &mesh.material_triangles[section];
            for &index in &mesh.indices[triangles.start * 3..triangles.end * 3] {
                ensure!(
                    range.contains(&(index as usize)),
                    "shadow caster outside its section"
                );
                caster_indices.push(u32::try_from(index as usize - range.start + base)?);
            }
        }
        for &index in hair_cutout.indices() {
            caster_indices.push(u32::try_from(cutout_base + index as usize)?);
        }
        let index_count = u32::try_from(caster_indices.len())?;
        let index_bytes: Vec<_> = caster_indices
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        let mut gpu = Resources {
            device,
            queue: device.create_queue(QueueClass::Render).map_err(gpu_error)?,
            pipeline: None,
            buffers: Vec::new(),
        };
        let shader = device
            .create_shader_module(vgpu::SHADER_PACKAGE_CLIP_POSITION3_UV_TEXTURE_FNV1A64)
            .map_err(gpu_error)
            .context("select the shadow-map shader")?;
        let pipeline = device.create_render_pipeline(shader, VERTEX_BYTES as u32, 0);
        let released = device.destroy_shader_module(shader);
        gpu.pipeline = Some(pipeline.map_err(gpu_error)?);
        released.map_err(gpu_error)?;

        let vertices = gpu.buffer(vertex_count * VERTEX_BYTES, vgpu::BUFFER_USAGE_VERTEX)?;
        let indices = gpu.buffer(index_bytes.len(), vgpu::BUFFER_USAGE_INDEX)?;
        let ramp = gpu.buffer(DEPTH_LEVELS * 4, 0)?;
        let bytes = SIZE * SIZE * 4;
        let output = gpu.buffer(bytes, vgpu::BUFFER_USAGE_MAP_READ)?;
        let ramp_bytes: Vec<_> = (u8::MIN..=u8::MAX)
            .flat_map(|depth| [depth, depth, depth, 255])
            .collect();
        write(device, indices, &index_bytes).map_err(gpu_error)?;
        write(device, ramp, &ramp_bytes).map_err(gpu_error)?;
        let draw = IndexedDraw {
            index_count,
            clear_rgba8_srgb: u32::MAX,
            topology: vgpu::PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
            sampled_texture: ramp.raw(),
            sampler_flags: vgpu::SAMPLER_ADDRESS_U_REPEAT | vgpu::SAMPLER_ADDRESS_V_REPEAT,
            texture_width: DEPTH_LEVELS as u32,
            texture_height: 1,
            texture_pitch: (DEPTH_LEVELS * 4) as u32,
            ..Default::default()
        };
        Ok(Self {
            gpu,
            face,
            hair_vertices,
            vertices,
            indices,
            output,
            draw,
            staging: Vec::with_capacity(vertex_count * VERTEX_BYTES),
            pixels: vec![255; bytes],
            light: None,
            reported: false,
        })
    }

    pub(super) fn prepare(
        &mut self,
        head_anchor: Vec3,
        light_direction: Vec3,
        position_at: impl Fn(usize) -> [f32; 3],
        hair_position_at: impl Fn(usize) -> [f32; 3],
        hair_cutout: &Cutout,
    ) -> std::result::Result<(), i32> {
        let light = LightView::new(head_anchor, light_direction).ok_or(vgpu::ERR_UNSUPPORTED)?;
        self.staging.clear();
        let face = self
            .face
            .clone()
            .map(|index| Vec3::from_array(position_at(index)));
        let hair = (0..self.hair_vertices).map(|index| Vec3::from_array(hair_position_at(index)));
        let cutouts = hair_cutout.interpolate(|index| Vec3::from_array(hair_position_at(index)));
        for position in face.chain(hair).chain(cutouts) {
            light.append(&mut self.staging, position);
        }
        let device = self.gpu.device;
        write(device, self.vertices, &self.staging)?;
        device.submit_offscreen_indexed_draw_v1(
            self.gpu.queue,
            self.output,
            [SIZE as u32; 2],
            self.gpu.pipeline.ok_or(vgpu::ERR_BAD_HANDLE)?,
            self.vertices,
            self.indices,
            self.draw,
        )?;
        self.light = None;
        if device.read_buffer(self.output, 0, &mut self.pixels)? != self.pixels.len() {
            return Err(vgpu::ERR_IO);
        }
        if !self.reported {
            let mut covered = 0;
            let mut nearest = u8::MAX;
            let mut farthest = u8::MIN;
            // Depth is duplicated across RGB, so either channel order works.
            for [depth, ..] in self.pixels.as_chunks::<4>().0 {
                if *depth < u8::MAX {
                    covered += 1;
                    nearest = nearest.min(*depth);
                    farthest = farthest.max(*depth);
                }
            }
            super::report(format_args!(
                "avatar hair shadow map={}x{} covered={} depth_bytes={}..{}",
                SIZE,
                SIZE,
                covered,
                if covered == 0 { 0 } else { nearest },
                farthest
            ));
            self.reported = true;
        }
        self.light = Some(light);
        Ok(())
    }

    pub(super) fn visibility(&self, position: Vec3, normal: Vec3) -> f32 {
        self.light
            .map_or(1.0, |light| light.visible(&self.pixels, position, normal))
    }
}

fn write(device: Device, buffer: Buffer, bytes: &[u8]) -> std::result::Result<(), i32> {
    if device.write_buffer(buffer, 0, bytes)? != bytes.len() {
        return Err(vgpu::ERR_IO);
    }
    Ok(())
}
