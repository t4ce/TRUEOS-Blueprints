use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};

const CURVE_COUNT: usize = 2;
const SAMPLES: usize = 13;
const POINT_BYTES: usize = 3 * size_of::<f32>();
const CURVES: &[u8; CURVE_COUNT * SAMPLES * POINT_BYTES] =
    include_bytes!("../../assets/eye-highlight-curves.bin");
const WIDTH: f32 = 0.0013;
const END_WIDTH: f32 = 0.00055;
const END_TAPER: f32 = 0.005;
pub(super) const VERTEX_COUNT: u32 = (CURVE_COUNT * SAMPLES * 2) as u32;
pub(super) const INDEX_COUNT: usize = CURVE_COUNT * (SAMPLES - 1) * 6;

pub(super) struct EyeHighlightCurves {
    strips: [[[Vec3; 2]; SAMPLES]; CURVE_COUNT],
}

impl EyeHighlightCurves {
    pub(super) fn new() -> Result<Self> {
        let mut strips = [[[Vec3::ZERO; 2]; SAMPLES]; CURVE_COUNT];
        let (paths, _) = CURVES.as_chunks::<{ SAMPLES * POINT_BYTES }>();
        for (path, strip) in paths.iter().zip(&mut strips) {
            let (records, _) = path.as_chunks::<POINT_BYTES>();
            let points: [Vec3; SAMPLES] = std::array::from_fn(|index| {
                let (coordinates, _) = records[index].as_chunks::<4>();
                Vec3::from_array(std::array::from_fn(|axis| {
                    f32::from_le_bytes(coordinates[axis])
                }))
            });
            ensure!(
                points.iter().all(|point| point.is_finite()),
                "nonfinite eye curve"
            );

            let mut distance = [0.0; SAMPLES];
            for index in 1..SAMPLES {
                distance[index] = distance[index - 1] + points[index].distance(points[index - 1]);
            }
            let total = distance[SAMPLES - 1];
            for (index, pair) in strip.iter_mut().enumerate() {
                let before = points[index.saturating_sub(1)];
                let after = points[(index + 1).min(SAMPLES - 1)];
                let side = (after - before)
                    .cross(Vec3::NEG_Z)
                    .try_normalize()
                    .context("collapsed eye curve tangent")?;
                let tip_distance = distance[index].min(total - distance[index]);
                let t = (tip_distance / END_TAPER).min(1.0);
                let width = END_WIDTH + (WIDTH - END_WIDTH) * t * t * (3.0 - 2.0 * t);
                let offset = side * (width * 0.5);
                *pair = [points[index] - offset, points[index] + offset];
            }
        }
        Ok(Self { strips })
    }

    pub(super) fn vertices(&self, head_from_bind: Mat4) -> impl Iterator<Item = Vec3> + '_ {
        self.strips
            .iter()
            .flatten()
            .flatten()
            .map(move |&point| head_from_bind.transform_point3(point))
    }

    pub(super) fn triangles(base: u32) -> impl Iterator<Item = [u32; 3]> {
        (0..CURVE_COUNT as u32).flat_map(move |curve| {
            let first = base + curve * (SAMPLES * 2) as u32;
            (0..(SAMPLES - 1) as u32).flat_map(move |span| {
                let a = first + span * 2;
                [[a, a + 1, a + 2], [a + 2, a + 1, a + 3]]
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_eye_curves_build_tapered_head_mounted_strips() {
        let curves = EyeHighlightCurves::new().unwrap();
        let vertices: Vec<_> = curves.vertices(Mat4::IDENTITY).collect();
        assert_eq!(vertices.len(), VERTEX_COUNT as usize);
        assert!(vertices[..SAMPLES * 2].iter().all(|point| point.x < 0.0));
        assert!(vertices[SAMPLES * 2..].iter().all(|point| point.x > 0.0));

        for strip in &curves.strips {
            let width = |index: usize| strip[index][0].distance(strip[index][1]);
            assert!((width(0) - END_WIDTH).abs() < 1e-6);
            assert!((width(SAMPLES / 2) - WIDTH).abs() < 1e-6);
            assert!((width(SAMPLES - 1) - END_WIDTH).abs() < 1e-6);
        }
        let triangles: Vec<_> = EyeHighlightCurves::triangles(0).collect();
        assert_eq!(triangles.len() * 3, INDEX_COUNT);
        for triangle in triangles {
            let [a, b, c] = triangle.map(|index| vertices[index as usize]);
            assert!((b - a).cross(c - a).dot(Vec3::NEG_Z) > 0.0);
        }
        let head = Mat4::from_translation(Vec3::new(0.1, 0.2, -0.3)) * Mat4::from_rotation_y(0.5);
        for (posed, bind) in curves.vertices(head).zip(vertices) {
            assert!(posed.abs_diff_eq(head.transform_point3(bind), 1e-6));
        }
    }
}
