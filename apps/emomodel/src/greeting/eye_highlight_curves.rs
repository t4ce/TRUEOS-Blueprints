use anyhow::{Result, ensure};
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
const PINK_LID_WIDTH: f32 = 0.0021;
const BLACK_LID_WIDTH: f32 = 0.0026;
const LID_TIP_RATIO: f32 = 0.30;
pub(super) const VERTEX_COUNT: u32 = (CURVE_COUNT * SAMPLES * 2) as u32;
pub(super) const INDEX_COUNT: usize = CURVE_COUNT * (SAMPLES - 1) * 6;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stroke {
    Hair,
    Outline,
    Pink,
    Black,
}

enum Curve {
    Brow([[Vec3; 2]; SAMPLES]),
    Lid {
        centers: [Vec3; SAMPLES],
        half_widths: [f32; SAMPLES],
    },
}

pub(super) struct EyeHighlightCurves {
    paths: Vec<Curve>,
    blink_deltas: [[Vec3; SAMPLES]; CURVE_COUNT],
    expression_deltas: [[[Vec3; SAMPLES]; CURVE_COUNT]; EMOTION_COUNT],
}

impl EyeHighlightCurves {
    pub(super) fn new() -> Result<Self> {
        let mut paths = Vec::with_capacity(CURVE_COUNT);
        let (bind_paths, lid_deltas) = CURVES.split_at(POSITION_BYTES);
        let (bind_paths, _) = bind_paths.as_chunks::<PATH_BYTES>();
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
        for (curve, path) in bind_paths.iter().enumerate() {
            let centers = read_path(path);
            ensure!(
                centers.iter().all(|point| point.is_finite()),
                "nonfinite eye curve"
            );
            let sides: [Vec3; SAMPLES] =
                std::array::from_fn(|index| across(&centers, index).normalize_or_zero());
            ensure!(
                sides.iter().all(|side| *side != Vec3::ZERO),
                "collapsed eye curve tangent"
            );

            let mut distance = [0.0; SAMPLES];
            for index in 1..SAMPLES {
                distance[index] = distance[index - 1] + centers[index].distance(centers[index - 1]);
            }
            let total = distance[SAMPLES - 1];
            let stroke = STROKES[curve / 2];
            let shape = match stroke {
                Stroke::Pink | Stroke::Black => {
                    let peak = if stroke == Stroke::Pink {
                        PINK_LID_WIDTH
                    } else {
                        BLACK_LID_WIDTH
                    };
                    let half_widths = distance.map(|along| {
                        let t = along / total;
                        let taper = LID_TIP_RATIO + (1.0 - LID_TIP_RATIO) * 4.0 * t * (1.0 - t);
                        0.5 * peak * taper
                    });
                    Curve::Lid {
                        centers,
                        half_widths,
                    }
                }
                Stroke::Hair | Stroke::Outline => {
                    let half_scale = if stroke == Stroke::Hair { 0.5 } else { 0.25 };
                    Curve::Brow(std::array::from_fn(|index| {
                        let tip = distance[index].min(total - distance[index]);
                        let t = (tip / END_TAPER).min(1.0);
                        let width = END_WIDTH + (WIDTH - END_WIDTH) * t * t * (3.0 - 2.0 * t);
                        let offset = sides[index] * (width * half_scale);
                        [centers[index] - offset, centers[index] + offset]
                    }))
                }
            };
            paths.push(shape);
        }
        let expression_paths = EXPRESSION_CURVES.as_chunks::<PATH_BYTES>().0;
        let expression_deltas = std::array::from_fn(|shape| {
            std::array::from_fn(|curve| read_path(&expression_paths[shape * CURVE_COUNT + curve]))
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
            paths,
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
        self.paths
            .iter()
            .zip(&self.blink_deltas)
            .zip(&self.expression_deltas[shape])
            .enumerate()
            .flat_map(move |(curve, ((path, deltas), expression_deltas))| {
                let stroke = STROKES[curve / 2];
                let offset = |index: usize, strength: f32| {
                    deltas[index] * blink + expression_deltas[index] * strength
                };
                let strip: [[Vec3; 2]; SAMPLES] = match path {
                    Curve::Brow(strip) => {
                        std::array::from_fn(|index| strip[index].map(|p| p + offset(index, weight)))
                    }
                    Curve::Lid {
                        centers,
                        half_widths,
                    } => {
                        let strength = weight * (1.0 - blink);
                        let posed =
                            std::array::from_fn(|index| centers[index] + offset(index, strength));
                        // Keep the ribbon perpendicular to the current curve through the blink.
                        std::array::from_fn(|index| {
                            let side = across(&posed, index)
                                .try_normalize()
                                .unwrap_or_else(|| across(centers, index).normalize());
                            let edge = side * half_widths[index];
                            [posed[index] - edge, posed[index] + edge]
                        })
                    }
                };
                strip
                    .into_iter()
                    .flatten()
                    .map(move |point| (head_from_bind.transform_point3(point), stroke))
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

fn across(points: &[Vec3; SAMPLES], index: usize) -> Vec3 {
    let before = points[index.saturating_sub(1)];
    let after = points[(index + 1).min(SAMPLES - 1)];
    (after - before).cross(Vec3::NEG_Z)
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

        for (curve, path) in curves.paths[..LID_CURVE_START].iter().enumerate() {
            let Curve::Brow(strip) = path else {
                panic!("expected a brow strip");
            };
            let scale = if STROKES[curve / 2] == Stroke::Hair {
                1.0
            } else {
                0.5
            };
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

    #[test]
    fn lid_width_tapers_and_stays_perpendicular_through_the_blink() {
        let curves = EyeHighlightCurves::new().unwrap();
        for blink in [0.0, 0.5, 1.0] {
            let vertices: Vec<_> = curves
                .vertices(Mat4::IDENTITY, blink, ExpressionPose::NEUTRAL)
                .collect();
            for (curve, strip) in vertices.chunks_exact(2 * SAMPLES).enumerate() {
                let Curve::Lid {
                    centers,
                    half_widths,
                } = &curves.paths[curve]
                else {
                    continue;
                };
                let peak = if STROKES[curve / 2] == Stroke::Pink {
                    PINK_LID_WIDTH
                } else {
                    BLACK_LID_WIDTH
                };
                let posed = std::array::from_fn(|index| {
                    centers[index] + curves.blink_deltas[curve][index] * blink
                });
                assert!((half_widths[0] * 2.0 - peak * LID_TIP_RATIO).abs() < 1e-6);
                assert_eq!(half_widths.first(), half_widths.last());
                assert!(half_widths.iter().copied().fold(0.0, f32::max) * 2.0 > peak * 0.98);
                for (index, pair) in strip.chunks_exact(2).enumerate() {
                    let [start, end] = [pair[0].0, pair[1].0];
                    let edge = end - start;
                    assert!(((start + end) * 0.5).abs_diff_eq(posed[index], 1e-6));
                    assert!(edge.abs_diff_eq(
                        across(&posed, index).normalize() * (2.0 * half_widths[index]),
                        1e-6
                    ));
                }
            }
            for triangle in EyeHighlightCurves::triangles(0) {
                let [a, b, c] = triangle.map(|index| vertices[index as usize].0);
                assert!((b - a).cross(c - a).dot(Vec3::NEG_Z) > 0.0);
            }
        }
    }
}
