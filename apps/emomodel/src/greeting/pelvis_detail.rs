use anyhow::{Context, Result, ensure};
use glam::{Vec2, Vec3};
use serde::Deserialize;
use trueos::vmedia::{self, ImageFormat};

use super::{
    gpu_error,
    normal_detail::{sample_normal, sample_normal_rect},
};

const PNG: &[u8] = include_bytes!("../../assets/AvatarSample_B-pelvis-normal.png");
const CREASE_PNG: &[u8] = include_bytes!("../../assets/AvatarSample_B-pelvis-crease-normal.png");
const CREASE_PLACEMENT: &str = include_str!("../../assets/pelvis-crease-placement.json");
const SIZE: usize = 24;
const CREASE_EXTENT: [usize; 2] = [155, 150];
const CREASE_REFERENCE_SPAN: Vec2 = Vec2::new(31.0, 30.0);
const ATLAS_SIZE: f32 = 1024.0;
const ORIGIN: Vec2 = Vec2::new(244.0, 781.0);

// Each group is one bind position with identical skin weights. The first
// two indices are the distinct shading normals, followed by any UV copy.
const FRONT_SEAM: &[&[usize]] = &[
    &[2, 103, 2262],
    &[1175, 1395, 3057],
    &[988, 2239],
    &[1146, 3060],
    &[61, 1009, 2234],
    &[1128, 2377, 3068],
    &[55, 1016, 401],
    &[1114, 1615, 2380],
];

pub(super) fn smooth_front_seam(normals: &mut [[f32; 3]]) {
    for group in FRONT_SEAM {
        let a = Vec3::from_array(normals[group[0]]);
        let b = Vec3::from_array(normals[group[1]]);
        let blended = (a + b).normalize().to_array();
        for &index in *group {
            normals[index] = blended;
        }
    }
}

#[derive(Deserialize)]
struct CreasePlacement {
    origin: [f32; 2],
    span: [f32; 2],
}

pub(super) struct PelvisDetail {
    authored: Vec<u8>,
    crease: Vec<u8>,
    crease_origin: Vec2,
    crease_span: Vec2,
}

impl PelvisDetail {
    pub(super) async fn load() -> Result<Self> {
        let placement: CreasePlacement =
            serde_json::from_str(CREASE_PLACEMENT).context("parse pelvis crease placement")?;
        let origin = Vec2::from_array(placement.origin);
        let span = Vec2::from_array(placement.span);
        ensure!(
            origin.is_finite()
                && span.is_finite()
                && origin.min_element() >= 0.0
                && span.min_element() >= 1.0
                && (origin + span).max_element() <= ATLAS_SIZE,
            "pelvis crease placement exceeds the body UV atlas"
        );
        Ok(Self {
            authored: load_normal(PNG, [SIZE; 2])
                .await
                .context("load authored pelvis relief")?,
            crease: load_normal(CREASE_PNG, CREASE_EXTENT)
                .await
                .context("load pelvis crease")?,
            crease_origin: origin,
            crease_span: span,
        })
    }

    pub(super) fn tangent_offset(&self, uv: Vec2) -> Vec2 {
        let atlas_pixel = uv * ATLAS_SIZE;
        self.authored_offset(atlas_pixel) + self.crease_offset(atlas_pixel)
    }

    fn authored_offset(&self, atlas_pixel: Vec2) -> Vec2 {
        let local = atlas_pixel - ORIGIN;
        let edge = local.min(Vec2::splat(SIZE as f32) - local).min_element();
        // Keep the authored detail inside the continuous midline island.
        let t = ((edge - 2.0) / 4.0).clamp(0.0, 1.0);
        if t == 0.0 {
            return Vec2::ZERO;
        }
        let normal = sample_normal(&self.authored, SIZE, local / SIZE as f32);
        let fade = t * t * (3.0 - 2.0 * t);
        normal.truncate() * (fade / normal.z.max(0.25))
    }

    fn crease_offset(&self, atlas_pixel: Vec2) -> Vec2 {
        let local = (atlas_pixel - self.crease_origin) / self.crease_span;
        if local.min_element() <= 0.0 || local.max_element() >= 1.0 {
            return Vec2::ZERO;
        }
        let normal = sample_normal_rect(&self.crease, CREASE_EXTENT, local);
        // Account for independent U/V scaling and the neutral value of 128.
        let slope = (normal.truncate() - Vec2::splat(1.0 / 255.0)) / normal.z.max(0.25);
        (slope * CREASE_REFERENCE_SPAN / self.crease_span).clamp_length_max(0.32)
    }
}

async fn load_normal(png: &[u8], [width, height]: [usize; 2]) -> Result<Vec<u8>> {
    let image = vmedia::decode(ImageFormat::Png, png)
        .await
        .map_err(gpu_error)?;
    ensure!(
        image.info.width as usize == width
            && image.info.height as usize == height
            && image.info.stride_bytes as usize == width * 4
            && image.rgba.len() == width * height * 4,
        "unexpected pelvis normal map extent"
    );
    Ok(image.rgba)
}
