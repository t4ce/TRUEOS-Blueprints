use std::ops::Range;

use anyhow::{Context, Result, ensure};
use glam::Vec3;

use crate::{
    cutout::Cutout,
    mesh::{HAIR_ACCESSORY_TRIANGLES, HAIR_MATERIAL},
};

#[cfg(target_os = "trueos")]
use crate::mesh::Mesh;
#[cfg(target_os = "trueos")]
use trueos::vmedia::{self, ImageFormat};

use super::sky_light::{SkyLight, encode_rgb, linear_rgb};

pub(super) const WIDTH: usize = 215;
pub(super) const HEIGHT: usize = 268;
// Dominant opaque fabric color in the authored band image.
pub(super) const FABRIC_SRGB: [u8; 3] = [21, 17, 18];
const PNG: &[u8] = include_bytes!("../../assets/AvatarSample_B-hairband.png");
const CUTOUT: &[u8] = include_bytes!("../../assets/AvatarSample_B-hairband-cutout.bin");
const BAND_TRIANGLES: Range<usize> = 34..HAIR_ACCESSORY_TRIANGLES;
const CLASP_VERTICES: [usize; 5] = [249, 251, 258, 263, 270];

fn clasp_lighting(normal: Vec3, view: Vec3, sky: &SkyLight) -> (Vec3, Vec3) {
    let key = sky.key_direction();
    let direct = normal.dot(key).clamp(0.0, 1.0);
    let half = (key + view).normalize_or_zero();
    let exponent = 2.0 / 0.24_f32.powi(2);
    let highlight = normal.dot(half).clamp(0.0, 1.0).powf(exponent) * direct;
    let metallic = 0.9;
    let dielectric = 1.0 - metallic;
    let tint = sky.key.color();
    let base =
        Vec3::splat(0.68) + tint * (0.48 * direct * dielectric + 0.84 * highlight * metallic);
    (base, tint * (0.08 * highlight * dielectric))
}

struct Texel {
    xy: [usize; 2],
    base: Vec3,
    coverage: f32,
}

pub(super) struct Hairband {
    cutout: Cutout,
    first_vertex: usize,
    rgba: Vec<u8>,
    clasp_texels: Vec<Texel>,
}

impl Hairband {
    #[cfg(target_os = "trueos")]
    pub(super) async fn load(glb: &[u8], mesh: &Mesh) -> Result<Self> {
        let hair = mesh.material_vertices[2].clone();
        let cutout = cutout(glb, hair.clone())?;
        let image = vmedia::decode(ImageFormat::Png, PNG)
            .await
            .map_err(super::gpu_error)
            .context("decode the hairband texture")?;
        ensure!(
            image.info.width as usize == WIDTH
                && image.info.height as usize == HEIGHT
                && image.info.stride_bytes as usize == WIDTH * 4
                && image.rgba.len() == WIDTH * HEIGHT * 4,
            "unexpected hairband texture extent"
        );
        Ok(Self::from_rgba(cutout, hair.start, image.rgba))
    }

    fn from_rgba(cutout: Cutout, first_vertex: usize, mut rgba: Vec<u8>) -> Self {
        let mut clasp_texels = Vec::new();
        // The clasp shares the ribbon's mesh. Its isolated bright texels give
        // it a material boundary while retaining the dark fabric around it.
        for y in 191..=214 {
            for x in 82..=105 {
                let i = 4 * (y * WIDTH + x);
                let [r, g, b, a] = rgba[i..i + 4].try_into().unwrap();
                let coverage = ((f32::from(r.min(g).min(b)) - 65.0) / 25.0).clamp(0.0, 1.0);
                if a >= 128 && coverage > 0.0 {
                    clasp_texels.push(Texel {
                        xy: [x, y],
                        base: linear_rgb([r, g, b]),
                        coverage,
                    });
                }
            }
        }
        // The cutout mesh supplies coverage for both depth-writing renderers.
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        Self {
            cutout,
            first_vertex,
            rgba,
            clasp_texels,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.cutout.len()
    }

    pub(super) fn indices(&self) -> &[u32] {
        self.cutout.indices()
    }

    pub(super) fn vertices<'a>(
        &'a self,
        positions: &'a [[f32; 3]],
    ) -> impl Iterator<Item = ([f32; 3], [f32; 2])> + 'a {
        self.vertices_at(move |index| positions[index])
    }

    pub(super) fn vertices_at(
        &self,
        position_at: impl Fn(usize) -> [f32; 3],
    ) -> impl Iterator<Item = ([f32; 3], [f32; 2])> {
        self.cutout.vertices_at(position_at)
    }

    pub(super) fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    pub(super) fn normals_at(
        &self,
        normal_at: impl Fn(usize) -> [f32; 3],
    ) -> impl Iterator<Item = Vec3> {
        self.cutout
            .interpolate(move |index| Vec3::from_array(normal_at(index)))
            .map(Vec3::normalize_or_zero)
    }

    pub(super) fn shade(
        &self,
        rgba: &mut [u8],
        stride: usize,
        [left, top]: [usize; 2],
        normal_at: impl Fn(usize) -> [f32; 3],
        view: Vec3,
        sky: &SkyLight,
    ) {
        let normal = CLASP_VERTICES
            .iter()
            .map(|&index| Vec3::from_array(normal_at(self.first_vertex + index)))
            .sum::<Vec3>()
            .normalize_or_zero();
        let (base, highlight) = clasp_lighting(normal, view, sky);
        for &Texel {
            xy: [x, y],
            base: albedo,
            coverage,
        } in &self.clasp_texels
        {
            let i = (top + y) * stride + (left + x) * 4;
            let lit = albedo.lerp(albedo * base + highlight, coverage);
            rgba[i..i + 3].copy_from_slice(&encode_rgb(lit));
        }
    }
}

fn cutout(glb: &[u8], vertices: Range<usize>) -> Result<Cutout> {
    let asset = gltf::Gltf::from_slice(glb).context("parse the hair accessory mesh")?;
    let blob = asset
        .blob
        .as_deref()
        .context("hair mesh has no BIN chunk")?;
    let primitive = asset
        .meshes()
        .flat_map(|mesh| mesh.primitives())
        .find(|primitive| primitive.material().name() == Some(HAIR_MATERIAL))
        .context("missing hair material for the accessories")?;
    ensure!(
        primitive
            .get(&gltf::Semantic::Positions)
            .is_some_and(|positions| positions.count() == vertices.len()),
        "accessory vertex range differs from the hair mesh"
    );
    let reader = primitive
        .reader(|buffer| matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob));
    let indices: Vec<_> = reader
        .read_indices()
        .context("missing hair mesh indices")?
        .into_u32()
        .collect();
    let (triangles, extra) = indices.as_chunks::<3>();
    ensure!(extra.is_empty(), "invalid hair mesh triangle indices");
    let selected = triangles
        .get(BAND_TRIANGLES)
        .context("missing hairband triangles")?;
    Cutout::read(CUTOUT, selected.iter().copied(), vertices.start)
        .context("read the hairband cutout")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HUMANOID_GLB, animation::Animation, mesh::PREVIEW_MATERIALS};

    #[test]
    fn clasp_has_a_directional_metal_highlight() {
        let view = Vec3::NEG_Z;
        let sky = SkyLight::new(view, Default::default());
        let key = sky.key_direction();
        let facing = (key + view).normalize();
        let tilted = (facing + 0.55 * facing.cross(key).normalize()).normalize();
        let (base_on, highlight_on) = clasp_lighting(facing, view, &sky);
        let (base_off, highlight_off) = clasp_lighting(tilted, view, &sky);
        assert!(base_on.x - base_off.x > 0.4);
        assert!(highlight_on.x > highlight_off.x);
    }

    #[test]
    fn authored_hairband_cutout_follows_the_skinned_hair() {
        let mut avatar = Animation::nod(HUMANOID_GLB, &PREVIEW_MATERIALS, None).unwrap();
        let first_hair = avatar.bind_positions(0).len() + avatar.bind_positions(1).len();
        let hair_vertices = first_hair..first_hair + avatar.bind_positions(2).len();
        let cutout = cutout(HUMANOID_GLB, hair_vertices).unwrap();
        let size = |offset| u32::from_be_bytes(PNG[offset..offset + 4].try_into().unwrap());
        assert_eq!([size(16) as usize, size(20) as usize], [WIDTH, HEIGHT]);
        let pixels = [170, 140, 120, 255].repeat(WIDTH * HEIGHT);
        let band = Hairband::from_rgba(cutout, first_hair, pixels);
        let mut shaded = band.rgba().to_vec();
        let view = Vec3::NEG_Z;
        let sky = SkyLight::new(view, Default::default());
        let normals = avatar.skin().normals;
        band.shade(
            &mut shaded,
            WIDTH * 4,
            [0, 0],
            |index| normals[index],
            view,
            &sky,
        );
        assert!(band.clasp_texels.iter().any(|texel| {
            let [x, y] = texel.xy;
            let start = (y * WIDTH + x) * 4;
            shaded[start..start + 3] != band.rgba()[start..start + 3]
        }));
        let cloth = (30 * WIDTH + 50) * 4;
        assert_eq!(shaded[cloth..cloth + 4], band.rgba()[cloth..cloth + 4]);
        let before: Vec<_> = band.vertices(avatar.skin().positions).collect();
        avatar.apply(1.5);
        let after: Vec<_> = band.vertices(avatar.skin().positions).collect();

        assert_eq!(before.len(), band.len());
        assert!(band.indices().len() > BAND_TRIANGLES.len() * 3);
        assert!(
            before
                .iter()
                .zip(&after)
                .all(|(&(_, original_uv), &(_, posed_uv))| original_uv == posed_uv)
        );
        assert!(
            before
                .iter()
                .zip(after)
                .any(|(&(original, _), (posed, _))| {
                    Vec3::from_array(posed).distance(Vec3::from_array(original)) > 0.005
                })
        );
    }
}
