use std::ops::Range;

use anyhow::{Result, ensure};
use glam::{Mat4, Vec2, Vec3};

use super::{eye_motion::GazeInfluence, saiyajin_pose::SoftRng};

const SHAPES: &[u8] = include_bytes!("../../assets/AvatarSample_B-expressions.bin");
const MIN_IDLE_NS: u64 = 5_000_000_000;
const MAX_IDLE_NS: u64 = 10_000_000_000;
const RISE_NS: u64 = 200_000_000;
const HOLD_NS: u64 = 180_000_000;
const FALL_NS: u64 = 260_000_000;
const CYCLE_NS: u64 = RISE_NS + HOLD_NS + FALL_NS + 100_000_000;
pub(super) const EMOTION_COUNT: usize = 5;
const HAPPY: usize = 0;
const MOUTH_TOP_Y: f32 = 1.35;
const PEAK_WEIGHTS: [f32; EMOTION_COUNT] = [0.90, 0.85, 0.85, 0.85, 0.85];
// Same order as the baked expression shapes. Positive Y looks up.
const GAZE_AIMS: [Vec2; EMOTION_COUNT] = [
    Vec2::new(0.0, 0.045),    // Happy
    Vec2::ZERO,               // Angry
    Vec2::new(-0.04, -0.11),  // Sad
    Vec2::new(0.055, -0.035), // Relaxed
    Vec2::ZERO,               // Surprised
];

#[derive(Clone, Copy)]
pub(super) struct ExpressionPose {
    shape: usize,
    weight: f32,
}

impl ExpressionPose {
    pub(super) const NEUTRAL: Self = Self {
        shape: 0,
        weight: 0.0,
    };

    pub(super) fn curves(self) -> (usize, f32) {
        (self.shape, self.weight)
    }

    pub(super) fn gaze(self) -> Option<GazeInfluence> {
        (self.weight > 0.0).then(|| GazeInfluence {
            aim: GAZE_AIMS[self.shape],
            weight: self.weight / PEAK_WEIGHTS[self.shape],
        })
    }

    pub(super) fn eye_surface_closure(self, blink: f32) -> f32 {
        if self.shape == HAPPY {
            // The authored Joy lids overlap at full weight. Fit the existing
            // eye recess to the point where the lids actually meet.
            let squint = (self.weight / 0.80).min(1.0);
            blink + (1.0 - blink) * squint
        } else {
            blink
        }
    }
}

struct Burst {
    shape: usize,
    cycles: u64,
    start_ns: u64,
}

impl Burst {
    fn sample(&self, now_ns: u64) -> Option<ExpressionPose> {
        let elapsed = now_ns.saturating_sub(self.start_ns);
        if elapsed >= self.cycles * CYCLE_NS {
            return None;
        }
        let phase = elapsed % CYCLE_NS;
        let rise = (phase as f32 / RISE_NS as f32).min(1.0);
        let fall = (phase.saturating_sub(RISE_NS + HOLD_NS) as f32 / FALL_NS as f32).min(1.0);
        let ease = |t: f32| t * t * (3.0 - 2.0 * t);
        Some(ExpressionPose {
            shape: self.shape,
            weight: PEAK_WEIGHTS[self.shape] * ease(rise) * (1.0 - ease(fall)),
        })
    }
}

pub(super) struct FaceExpressions {
    shapes: [Vec<Vec3>; EMOTION_COUNT],
    mouth_vertices: Vec<bool>,
    oral: Range<usize>,
    rng: SoftRng,
    burst: Option<Burst>,
    last_shape: Option<usize>,
    idle_until: Option<u64>,
    clicked: bool,
}

impl FaceExpressions {
    pub(super) fn new(
        face: Range<usize>,
        oral: Range<usize>,
        bind_positions: impl ExactSizeIterator<Item = Vec3>,
        seed: u64,
    ) -> Result<Self> {
        ensure!(
            face.start == 0
                && face.len() == oral.len()
                && oral.start >= face.end
                && face.len() == bind_positions.len(),
            "unexpected expression geometry layout"
        );
        let mut input = SHAPES;
        let mut shapes = std::array::from_fn(|_| vec![Vec3::ZERO; face.len()]);
        for shape in &mut shapes {
            let (count, rest) = input
                .split_first_chunk::<4>()
                .ok_or_else(|| anyhow::anyhow!("missing face expression record count"))?;
            let count = u32::from_le_bytes(*count) as usize;
            ensure!(
                (1..=shape.len()).contains(&count),
                "invalid expression count"
            );
            let (data, rest) = rest
                .split_at_checked(count * 16)
                .ok_or_else(|| anyhow::anyhow!("truncated face expression"))?;
            let mut previous = None;
            for record in data.as_chunks::<16>().0 {
                let [index, x, y, z] = record.as_chunks::<4>().0 else {
                    unreachable!()
                };
                let index = u32::from_le_bytes(*index) as usize;
                let delta = Vec3::from_array([*x, *y, *z].map(f32::from_le_bytes));
                ensure!(
                    index < shape.len()
                        && previous.is_none_or(|last| index > last)
                        && delta.is_finite()
                        && delta.length_squared() < 0.035 * 0.035,
                    "invalid expression displacement"
                );
                shape[index] = delta;
                previous = Some(index);
            }
            input = rest;
        }
        ensure!(input.is_empty(), "unexpected trailing face expression data");
        Ok(Self {
            shapes,
            mouth_vertices: bind_positions.map(|point| point.y < MOUTH_TOP_Y).collect(),
            oral,
            rng: SoftRng::new(seed),
            burst: None,
            last_shape: None,
            idle_until: None,
            clicked: false,
        })
    }

    pub(super) fn request(&mut self) {
        self.clicked = true;
    }

    pub(super) fn sample(&mut self, now_ns: u64) -> ExpressionPose {
        if let Some(burst) = &self.burst {
            if let Some(sample) = burst.sample(now_ns) {
                return sample;
            }
            self.burst = None;
            self.idle_until = None;
        }
        let deadline = *self.idle_until.get_or_insert_with(|| {
            let idle = MIN_IDLE_NS + ((MAX_IDLE_NS - MIN_IDLE_NS) as f64 * self.rng.unit()) as u64;
            now_ns.saturating_add(idle)
        });
        if !std::mem::take(&mut self.clicked) && now_ns < deadline {
            return ExpressionPose::NEUTRAL;
        }

        let options = EMOTION_COUNT - usize::from(self.last_shape.is_some());
        let choice = (self.rng.unit() * options as f64) as usize;
        let shape = choice + usize::from(self.last_shape.is_some_and(|last| choice >= last));
        self.last_shape = Some(shape);
        self.burst = Some(Burst {
            shape,
            cycles: if self.rng.unit() < 0.5 { 2 } else { 3 },
            start_ns: now_ns,
        });
        ExpressionPose { shape, weight: 0.0 }
    }

    pub(super) fn position(
        &self,
        index: usize,
        position: [f32; 3],
        head: Mat4,
        expression: ExpressionPose,
        blink: f32,
        mouth: (f32, Vec3),
    ) -> [f32; 3] {
        let at = self.shape_index(index);
        let Some(&delta) = self.shapes[expression.shape].get(at) else {
            return position;
        };
        let (manual_open, mouth_delta) = mouth;
        let offset = if self.mouth_vertices[at] {
            // The J control takes over the mouth as it opens. The brows and
            // lids keep their expression while the manual mouth is held.
            mouth_delta.lerp(delta, expression.weight * (1.0 - manual_open))
        } else {
            // Interpolate toward the closed eyelid rather than stacking two closures.
            delta * (expression.weight * (1.0 - blink))
        };
        if offset == Vec3::ZERO {
            position
        } else {
            (Vec3::from_array(position) + head.transform_vector3(offset)).to_array()
        }
    }

    pub(super) fn affects_position(&self, index: usize) -> bool {
        let at = self.shape_index(index);
        self.mouth_vertices.get(at).copied().unwrap_or(false)
            || self.shapes.iter().any(|shape| {
                shape.get(at).is_some_and(|&delta| delta != Vec3::ZERO)
            })
    }

    fn shape_index(&self, index: usize) -> usize {
        if self.oral.contains(&index) {
            index - self.oral.start
        } else {
            index
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::AUTHORED_FACE_VERTICES;

    fn expressions(seed: u64) -> FaceExpressions {
        let rig = crate::animation::Animation::procedural(
            crate::HUMANOID_GLB,
            &[crate::mesh::FACE_MATERIAL],
        )
        .unwrap();
        FaceExpressions::new(
            0..AUTHORED_FACE_VERTICES,
            16_000..16_000 + AUTHORED_FACE_VERTICES,
            rig.bind_positions(0),
            seed,
        )
        .unwrap()
    }

    #[test]
    fn rigid_rows_stay_fixed_under_expressions_and_manual_mouth_motion() {
        let motion = expressions(123);
        let mut rigid = 0;
        let mut affected = 0;
        for index in (0..AUTHORED_FACE_VERTICES).chain(motion.oral.clone()) {
            if motion.affects_position(index) {
                affected += 1;
                continue;
            }
            rigid += 1;
            let position = [0.2, 1.4, -0.1];
            for shape in 0..EMOTION_COUNT {
                assert_eq!(
                    motion.position(
                        index,
                        position,
                        Mat4::IDENTITY,
                        ExpressionPose { shape, weight: 1.0 },
                        0.0,
                        (1.0, Vec3::Y * 0.01),
                    ),
                    position,
                );
            }
        }
        assert!(rigid > 0 && affected > 0);
    }

    #[test]
    fn click_and_idle_run_two_or_three_complete_cycles() {
        let mut motion = expressions(123);
        assert_eq!(motion.sample(100).weight, 0.0);
        let deadline = motion.idle_until.unwrap();
        assert!((100 + MIN_IDLE_NS..=100 + MAX_IDLE_NS).contains(&deadline));
        assert!(motion.burst.is_none());

        motion.request();
        let started = 200;
        let selected = motion.sample(started).shape;
        let active = motion.burst.as_ref().unwrap();
        let cycles = active.cycles;
        assert!((2..=3).contains(&cycles));
        for index in 0..cycles {
            let start = started + index * CYCLE_NS;
            assert!(motion.sample(start).gaze().is_none());
            let peak = motion.sample(start + RISE_NS);
            assert!(peak.weight > 0.8);
            assert_eq!(peak.gaze().unwrap().weight, 1.0);
            assert_eq!(
                motion.sample(start + RISE_NS + HOLD_NS + FALL_NS).weight,
                0.0
            );
        }
        let ended = started + cycles * CYCLE_NS;
        assert_eq!(motion.sample(ended).weight, 0.0);
        assert!(motion.burst.is_none());
        let next = motion.idle_until.unwrap();
        assert!((ended + MIN_IDLE_NS..=ended + MAX_IDLE_NS).contains(&next));
        assert_ne!(motion.sample(next).shape, selected);
        assert!(motion.burst.is_some());
    }

    #[test]
    fn authored_emotions_compose_with_manual_mouth_and_blink() {
        let motion = expressions(123);
        let happy = ExpressionPose {
            shape: HAPPY,
            weight: 0.9,
        };
        assert_eq!(happy.eye_surface_closure(0.0), 1.0);
        let lip = motion.shapes[HAPPY]
            .iter()
            .zip(&motion.mouth_vertices)
            .position(|(&d, &lower)| lower && d != Vec3::ZERO)
            .unwrap();
        let lid = motion.shapes[HAPPY]
            .iter()
            .zip(&motion.mouth_vertices)
            .position(|(&d, &lower)| !lower && d != Vec3::ZERO)
            .unwrap();
        let identity = Mat4::IDENTITY;
        let manual = Vec3::new(0.0, -0.003, 0.0);
        assert_eq!(
            motion.position(lip, [0.0; 3], identity, happy, 0.0, (1.0, manual)),
            manual.to_array()
        );
        assert_ne!(
            motion.position(lid, [0.0; 3], identity, happy, 0.0, (1.0, manual)),
            [0.0; 3]
        );
        assert_eq!(
            motion.position(lid, [0.0; 3], identity, happy, 1.0, (1.0, manual)),
            [0.0; 3]
        );
        let head = Mat4::from_translation(Vec3::splat(2.0)) * Mat4::from_rotation_z(1.0);
        let position = Vec3::new(0.3, 1.2, 0.1);
        let posed = motion.position(lip, position.to_array(), head, happy, 0.0, (1.0, manual));
        assert!(
            Vec3::from_array(posed).abs_diff_eq(position + head.transform_vector3(manual), 1e-6)
        );
    }
}
