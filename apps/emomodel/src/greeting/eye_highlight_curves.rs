use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};

use super::face_expressions::{EMOTION_COUNT, ExpressionPose};

const STROKES: [Stroke; 4] = [Stroke::Hair, Stroke::Outline, Stroke::Pink, Stroke::Black];
const CURVE_COUNT: usize = STROKES.len() * 2;
const LID_CURVE_START: usize = 4;
const SAMPLES: usize = 13;
const POINT_BYTES: usize = 3 * size_of::<f32>();
const PATH_BYTES: usize = SAMPLES * POINT_BYTES;
const POSITION_BYTES: usize = CURVE_COUNT * PATH_BYTES;
const CURVES: &[u8; POSITION_BYTES + (CURVE_COUNT - LID_CURVE_START) * PATH_BYTES] =
    include_bytes!("../../assets/eye-highlight-curves.bin");
const BROW_BLINK: &[u8; LID_CURVE_START * PATH_BYTES] =
    include_bytes!("../../assets/eye-brow-blink.bin");
const BROW_FOLLOW: f32 = 0.75;
const EXPRESSION_CURVES: &[u8; EMOTION_COUNT * POSITION_BYTES] =
    include_bytes!("../../assets/AvatarSample_B-expression-curves.bin");
const WIDTH: f32 = 0.0013;
const END_WIDTH: f32 = 0.00055;
const END_TAPER: f32 = 0.005;
pub(super) const VERTEX_COUNT: u32 = (CURVE_COUNT * SAMPLES * 2) as u32;
pub(super) const INDEX_COUNT: usize = CURVE_COUNT * (SAMPLES - 1) * 6;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stroke {
    Hair,
    Outline,
    Pink,
    Black,
}

impl Stroke {
    fn width_scale(self) -> f32 {
        match self {
            Self::Hair => 1.0,
            Self::Outline => 0.5,
            Self::Pink | Self::Black => 2.5,
        }
    }
}

pub(super) struct EyeHighlightCurves {
    strips: [[[Vec3; 2]; SAMPLES]; CURVE_COUNT],
    blink_deltas: [[Vec3; SAMPLES]; CURVE_COUNT],
    expression_deltas: [[[Vec3; SAMPLES]; CURVE_COUNT]; EMOTION_COUNT],
}

impl EyeHighlightCurves {
    pub(super) fn new() -> Result<Self> {
        let mut strips = [[[Vec3::ZERO; 2]; SAMPLES]; CURVE_COUNT];
        let (paths, lid_deltas) = CURVES.split_at(POSITION_BYTES);
        let (paths, _) = paths.as_chunks::<PATH_BYTES>();
        let (lid_deltas, _) = lid_deltas.as_chunks::<PATH_BYTES>();
        let (brow_deltas, _) = BROW_BLINK.as_chunks::<PATH_BYTES>();
        let mut blink_deltas = [[Vec3::ZERO; SAMPLES]; CURVE_COUNT];
        for (path, deltas) in brow_deltas.iter().zip(&mut blink_deltas[..LID_CURVE_START]) {
            *deltas = read_path(path).map(|delta| delta * BROW_FOLLOW);
        }
        for (path, deltas) in lid_deltas.iter().zip(&mut blink_deltas[LID_CURVE_START..]) {
            *deltas = read_path(path);
        }
        ensure!(
            blink_deltas
                .iter()
                .flatten()
                .all(|delta| delta.is_finite() && delta.length_squared() < 0.04 * 0.04),
            "invalid eye stroke blink offset"
        );
        for (curve, (path, strip)) in paths.iter().zip(&mut strips).enumerate() {
            let points = read_path(path);
            ensure!(
                points.iter().all(|point| point.is_finite()),
                "nonfinite eye curve"
            );

            let mut distance = [0.0; SAMPLES];
            for index in 1..SAMPLES {
                distance[index] = distance[index - 1] + points[index].distance(points[index - 1]);
            }
            let total = distance[SAMPLES - 1];
            let width_scale = STROKES[curve / 2].width_scale();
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
                let offset = side * (width * width_scale * 0.5);
                *pair = [points[index] - offset, points[index] + offset];
            }
        }
        let paths = EXPRESSION_CURVES.as_chunks::<PATH_BYTES>().0;
        let expression_deltas = std::array::from_fn(|shape| {
            std::array::from_fn(|curve| read_path(&paths[shape * CURVE_COUNT + curve]))
        });
        ensure!(
            expression_deltas
                .iter()
                .flatten()
                .flatten()
                .all(|delta| { delta.is_finite() && delta.length_squared() < 0.035 * 0.035 }),
            "invalid eye expression curve offset"
        );
        Ok(Self {
            strips,
            blink_deltas,
            expression_deltas,
        })
    }

    pub(super) fn vertices(
        &self,
        head_from_bind: Mat4,
        blink: f32,
        expression: ExpressionPose,
    ) -> impl Iterator<Item = (Vec3, Stroke)> + '_ {
        let (shape, weight) = expression.curves();
        self.strips
            .iter()
            .zip(&self.blink_deltas)
            .zip(&self.expression_deltas[shape])
            .enumerate()
            .flat_map(move |(curve, ((strip, deltas), expression_deltas))| {
                let stroke = STROKES[curve / 2];
                let strength = if curve < LID_CURVE_START {
                    weight
                } else {
                    weight * (1.0 - blink)
                };
                strip.iter().zip(deltas).zip(expression_deltas).flat_map(
                    move |((pair, &delta), &expression_delta)| {
                        let offset = delta * blink + expression_delta * strength;
                        pair.iter().map(move |&point| {
                            (head_from_bind.transform_point3(point + offset), stroke)
                        })
                    },
                )
            })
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

fn read_path(path: &[u8; PATH_BYTES]) -> [Vec3; SAMPLES] {
    let (records, _) = path.as_chunks::<POINT_BYTES>();
    std::array::from_fn(|index| {
        let (axes, _) = records[index].as_chunks::<4>();
        Vec3::from_array(std::array::from_fn(|axis| f32::from_le_bytes(axes[axis])))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eye_curves_build_tapered_head_mounted_strips() {
        let curves = EyeHighlightCurves::new().unwrap();
        let vertices: Vec<_> = curves
            .vertices(Mat4::IDENTITY, 0.0, ExpressionPose::NEUTRAL)
            .collect();
        assert_eq!(vertices.len(), VERTEX_COUNT as usize);
        for (curve, points) in vertices.chunks_exact(SAMPLES * 2).enumerate() {
            let side = if curve % 2 == 0 { -1.0 } else { 1.0 };
            assert!(points.iter().all(|(point, _)| point.x * side > 0.0));
            assert!(
                points
                    .iter()
                    .all(|&(_, stroke)| stroke == STROKES[curve / 2])
            );
        }

        for (curve, strip) in curves.strips.iter().enumerate() {
            let scale = STROKES[curve / 2].width_scale();
            let width = |index: usize| strip[index][0].distance(strip[index][1]);
            assert!((width(0) - END_WIDTH * scale).abs() < 1e-6);
            assert!((width(SAMPLES / 2) - WIDTH * scale).abs() < 1e-6);
            assert!((width(SAMPLES - 1) - END_WIDTH * scale).abs() < 1e-6);
        }
        let triangles: Vec<_> = EyeHighlightCurves::triangles(0).collect();
        assert_eq!(triangles.len() * 3, INDEX_COUNT);
        for triangle in triangles {
            let [a, b, c] = triangle.map(|index| vertices[index as usize].0);
            assert!((b - a).cross(c - a).dot(Vec3::NEG_Z) > 0.0);
        }
        let head = Mat4::from_translation(Vec3::new(0.1, 0.2, -0.3)) * Mat4::from_rotation_y(0.5);
        for ((posed, _), &(bind, _)) in curves
            .vertices(head, 0.0, ExpressionPose::NEUTRAL)
            .zip(&vertices)
        {
            assert!(posed.abs_diff_eq(head.transform_point3(bind), 1e-6));
        }
        let mut brow_motion = BROW_BLINK
            .as_chunks::<PATH_BYTES>()
            .0
            .iter()
            .flat_map(read_path)
            .flat_map(|delta| [delta; 2]);
        for ((closed, stroke), (open, _)) in curves
            .vertices(Mat4::IDENTITY, 1.0, ExpressionPose::NEUTRAL)
            .zip(vertices)
        {
            match stroke {
                Stroke::Hair | Stroke::Outline => {
                    let delta = brow_motion.next().unwrap();
                    assert!(closed.abs_diff_eq(open + delta * 0.75, 1e-6));
                    assert!(closed.y < open.y);
                }
                Stroke::Pink | Stroke::Black => assert!(closed.y < open.y),
            }
        }
        assert!(brow_motion.next().is_none());
    }
}
