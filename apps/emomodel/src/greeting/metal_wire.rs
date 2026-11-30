use anyhow::{Context, Result};
use glam::{Mat3, Vec3};

use super::sky_light::{encode_rgb, linear_rgb};

const ROUGHNESS: f32 = 0.18;
const PEAK: f32 = 1.8;
pub(super) const RAMP_WIDTH: usize = 96;

pub(super) struct Profile {
    pub(super) width: f32,
    pub(super) depth: f32,
    pub(super) stand_off: f32,
    pub(super) sides: usize,
}

pub(super) struct Mount {
    triangle: [usize; 3],
    weights: Vec3,
}

impl Mount {
    pub(super) const fn new(triangle: [usize; 3], weights: Vec3) -> Self {
        Self { triangle, weights }
    }

    pub(super) fn frame(&self, position_at: impl Fn(usize) -> Vec3) -> Result<(Vec3, Mat3)> {
        let [a, b, c] = self.triangle.map(position_at);
        let x = (b - a).try_normalize().context("collapsed wire mount")?;
        let z = x
            .cross(c - a)
            .try_normalize()
            .context("collapsed wire mount")?;
        let origin = a * self.weights.x + b * self.weights.y + c * self.weights.z;
        Ok((origin, Mat3::from_cols(x, z.cross(x), z)))
    }
}

pub(super) struct MetalWire {
    mount: Mount,
    vertices: Vec<(Vec3, Vec3)>,
    indices: Vec<u32>,
}

impl MetalWire {
    pub(super) fn new(
        centers: &[Vec3],
        front_axis: Vec3,
        profile: Profile,
        mount: Mount,
        position_at: impl Fn(usize) -> Vec3,
    ) -> Result<Self> {
        let rings = centers.len();
        let Profile {
            width,
            depth,
            stand_off,
            sides,
        } = profile;
        let (origin, basis) = mount.frame(position_at)?;
        let inverse = basis.transpose();
        let cross_section: Vec<_> = (0..sides)
            .map(|side| (std::f32::consts::TAU * side as f32 / sides as f32).sin_cos())
            .collect();
        let mut vertices = Vec::with_capacity(rings * sides);
        let mut indices = Vec::with_capacity(rings * sides * 6);
        for (ring, &center) in centers.iter().enumerate() {
            let next = (ring + 1) % rings;
            let previous = (ring + rings - 1) % rings;
            let tangent = (centers[next] - centers[previous])
                .try_normalize()
                .context("degenerate wire curve tangent")?;
            let side = tangent
                .cross(front_axis)
                .try_normalize()
                .context("invalid wire cross-section")?;
            let front = side.cross(tangent);
            for (corner, &(sin, cos)) in cross_section.iter().enumerate() {
                let normal = (front * cos + side * (sin * depth / width)).normalize();
                let profile = depth * cos * front + width * sin * side;
                let position = center + stand_off * front_axis + profile;
                vertices.push((inverse * (position - origin), inverse * normal));

                let right = (corner + 1) % sides;
                let [a, b, c, d] = [
                    ring * sides + corner,
                    ring * sides + right,
                    next * sides + corner,
                    next * sides + right,
                ]
                .map(|index| index as u32);
                indices.extend([a, b, c, c, b, d]);
            }
        }
        Ok(Self {
            mount,
            vertices,
            indices,
        })
    }

    pub(super) fn vertex_count(&self) -> usize {
        self.vertices.len()
    }

    pub(super) fn indices(&self) -> &[u32] {
        &self.indices
    }

    pub(super) fn vertices<'a>(
        &'a self,
        position_at: &dyn Fn(usize) -> Vec3,
    ) -> Result<impl ExactSizeIterator<Item = (Vec3, Vec3)> + use<'a>> {
        let (origin, basis) = self.mount.frame(position_at)?;
        Ok(self
            .vertices
            .iter()
            .map(move |&(position, normal)| (origin + basis * position, basis * normal)))
    }
}

pub(super) fn decode_vector(sample: &[u8; 12]) -> Vec3 {
    Vec3::from_array(std::array::from_fn(|axis| {
        f32::from_le_bytes(sample[axis * 4..axis * 4 + 4].try_into().unwrap())
    }))
}

pub(super) fn ramp(base: [u8; 3]) -> [[u8; 4]; RAMP_WIDTH] {
    linear_ramp(linear_rgb(base))
}

pub(super) fn linear_ramp(color: Vec3) -> [[u8; 4]; RAMP_WIDTH] {
    std::array::from_fn(|i| {
        let energy = PEAK * i as f32 / (RAMP_WIDTH - 1) as f32;
        let [r, g, b] = encode_rgb(color * energy);
        [r, g, b, 255]
    })
}

pub(super) fn column(normal: Vec3, key: Vec3, half: Vec3, view: Vec3) -> f32 {
    let facing = normal.dot(view).clamp(0.0, 1.0);
    let direct = normal.dot(key).max(0.0);
    let highlight = normal
        .dot(half)
        .clamp(0.0, 1.0)
        .powf(2.0 / (ROUGHNESS * ROUGHNESS));
    let rim = 0.23 * (1.0 - facing).powi(3);
    let energy = 0.35 + 0.40 * direct + rim + 1.40 * highlight * direct;
    0.5 + (RAMP_WIDTH - 1) as f32 * (energy / PEAK).clamp(0.0, 1.0)
}
