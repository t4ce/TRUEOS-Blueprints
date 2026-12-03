use std::ops::Range;

use anyhow::{Result, ensure};
use glam::Vec3;

use crate::speech_mouth::MouthShape;

const DELTAS: &[u8] = include_bytes!("../../assets/AvatarSample_B-mouth.bin");
const VOWELS: &[u8] = include_bytes!("../../assets/AvatarSample_B-vowels.bin");
const TRANSITION_NS: u64 = 220_000_000;

pub(super) struct MouthMotion {
    deltas: Vec<[Vec3; 6]>,
    oral: Range<usize>,
    start_ns: u64,
    from: f32,
    open: bool,
}

impl MouthMotion {
    pub(super) fn new(face: Range<usize>, oral: Range<usize>) -> Result<Self> {
        ensure!(
            face.start == 0 && face.len() == oral.len() && oral.start >= face.end,
            "unexpected mouth geometry layout"
        );
        let (records, remainder) = DELTAS.as_chunks::<28>();
        ensure!(
            !records.is_empty() && remainder.is_empty(),
            "invalid mouth delta data"
        );
        let mut deltas = vec![[Vec3::ZERO; 6]; face.len()];
        let mut previous = None;
        for record in records {
            let [index, cx, cy, cz, ax, ay, az] = record.as_chunks::<4>().0 else {
                unreachable!()
            };
            let index = u32::from_le_bytes(*index) as usize;
            let closed = Vec3::from_array([*cx, *cy, *cz].map(f32::from_le_bytes));
            let open = Vec3::from_array([*ax, *ay, *az].map(f32::from_le_bytes));
            ensure!(
                index < deltas.len()
                    && previous.is_none_or(|previous| index > previous)
                    && [closed, open]
                        .iter()
                        .all(|delta| { delta.is_finite() && delta.length_squared() < 0.02 * 0.02 }),
                "invalid mouth vertex or displacement"
            );
            deltas[index][..2].copy_from_slice(&[closed, open]);
            previous = Some(index);
        }
        let (records, remainder) = VOWELS.as_chunks::<52>();
        ensure!(
            !records.is_empty() && remainder.is_empty(),
            "invalid vowel delta data"
        );
        let mut previous = None;
        for record in records {
            let [index, packed @ ..] = record.as_chunks::<4>().0 else {
                unreachable!()
            };
            let index = u32::from_le_bytes(*index) as usize;
            ensure!(
                index < deltas.len() && previous.is_none_or(|previous| index > previous),
                "invalid vowel vertex"
            );
            for (slot, vector) in deltas[index][2..].iter_mut().zip(packed.as_chunks::<3>().0) {
                let delta = Vec3::from_array(vector.map(f32::from_le_bytes));
                ensure!(
                    delta.is_finite() && delta.length_squared() < 0.025 * 0.025,
                    "invalid vowel displacement"
                );
                *slot = delta;
            }
            previous = Some(index);
        }
        Ok(Self {
            deltas,
            oral,
            start_ns: 0,
            from: 0.0,
            open: false,
        })
    }

    pub(super) fn toggle(&mut self, now_ns: u64) -> bool {
        self.from = self.amount(now_ns);
        self.start_ns = now_ns;
        self.open = !self.open;
        self.open
    }

    pub(super) fn amount(&self, now_ns: u64) -> f32 {
        let elapsed = now_ns.saturating_sub(self.start_ns).min(TRANSITION_NS);
        let t = elapsed as f32 / TRANSITION_NS as f32;
        let eased = t * t * (3.0 - 2.0 * t);
        let target = if self.open { 1.0 } else { 0.0 };
        self.from + (target - self.from) * eased
    }

    pub(super) fn delta(&self, index: usize, amount: f32) -> Vec3 {
        let Some([closed, open, ..]) = self.poses(index) else {
            return Vec3::ZERO;
        };
        closed.lerp(*open, amount)
    }

    pub(super) fn speech_delta(&self, index: usize, shape: MouthShape) -> Vec3 {
        let Some([closed, vowels @ ..]) = self.poses(index) else {
            return Vec3::ZERO;
        };
        vowels
            .iter()
            .zip(shape.weights)
            .filter(|&(_, weight)| weight != 0.0)
            .fold(*closed, |delta, (&vowel, weight)| {
                delta + (vowel - *closed) * weight
            })
    }

    fn poses(&self, index: usize) -> Option<&[Vec3; 6]> {
        let at = if self.oral.contains(&index) {
            index - self.oral.start
        } else {
            index
        };
        self.deltas.get(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::AUTHORED_FACE_VERTICES;

    fn motion() -> MouthMotion {
        MouthMotion::new(
            0..AUTHORED_FACE_VERTICES,
            16_000..16_000 + AUTHORED_FACE_VERTICES,
        )
        .unwrap()
    }

    #[test]
    fn reverses_opening_without_jumping() {
        let mut motion = motion();
        assert_eq!(motion.amount(100), 0.0);
        assert!(motion.toggle(100));
        let halfway = 100 + TRANSITION_NS / 2;
        assert_eq!(motion.amount(halfway), 0.5);
        assert!(!motion.toggle(halfway));
        assert_eq!(motion.amount(halfway), 0.5);
        assert_eq!(motion.amount(halfway + TRANSITION_NS), 0.0);
        assert!(motion.toggle(halfway + TRANSITION_NS));
        assert_eq!(motion.amount(halfway + 2 * TRANSITION_NS), 1.0);
    }

    #[test]
    fn moves_the_oral_mesh_and_leaves_old_eye_whites_still() {
        let motion = motion();
        let asset = gltf::Gltf::from_slice(crate::HUMANOID_GLB).unwrap();
        let primitive = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|primitive| primitive.material().name() == Some(crate::mesh::MOUTH_MATERIAL))
            .unwrap();
        let reader = primitive.reader(|_| asset.blob.as_deref());
        let indices: Vec<_> = reader.read_indices().unwrap().into_u32().collect();
        let (oral, whites) = indices.split_at(1_696 * 3);
        assert!(
            oral.iter()
                .all(|&index| motion.deltas[index as usize][1] != Vec3::ZERO)
        );
        assert!(
            whites
                .iter()
                .all(|&index| motion.deltas[index as usize] == [Vec3::ZERO; 6])
        );

        let index = oral
            .iter()
            .map(|&index| index as usize)
            .min_by(|&a, &b| motion.deltas[a][1].y.total_cmp(&motion.deltas[b][1].y))
            .unwrap();
        let [closed, open, ..] = motion.deltas[index];
        assert!(open.y - closed.y < -0.005);
        assert!(
            motion
                .delta(motion.oral.start + index, 1.0)
                .abs_diff_eq(open, 1e-6)
        );
    }

    #[test]
    fn speech_uses_five_distinct_authored_vowels_and_blends_back_to_close() {
        let motion = motion();
        let vowel = |index| MouthShape {
            weights: std::array::from_fn(|i| f32::from(i == index)),
        };
        for vowel_index in 0..5 {
            let shape = vowel(vowel_index);
            let mixed = MouthShape {
                weights: shape.weights.map(|weight| weight * 0.5),
            };
            for other in 0..vowel_index {
                assert!(
                    motion.deltas.iter().any(|deltas| {
                        deltas[vowel_index + 1].distance(deltas[other + 1]) > 0.001
                    })
                );
            }
            let index = motion
                .deltas
                .iter()
                .position(|deltas| deltas[vowel_index + 1].distance(deltas[0]) > 0.001)
                .unwrap();
            for at in [index, motion.oral.start + index] {
                let closed = motion.speech_delta(at, MouthShape::CLOSED);
                let opened = motion.speech_delta(at, shape);
                assert!(
                    motion
                        .speech_delta(at, mixed)
                        .abs_diff_eq(closed.lerp(opened, 0.5), 1e-6)
                );
                if vowel_index == 0 {
                    assert!(opened.abs_diff_eq(motion.delta(at, 1.0), 1e-6));
                }
            }
        }
    }
}
