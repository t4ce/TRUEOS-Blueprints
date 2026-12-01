use std::ops::Range;

use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};

const DELTAS: &[u8] = include_bytes!("../../assets/AvatarSample_B-mouth.bin");
const TRANSITION_NS: u64 = 220_000_000;

pub(super) struct MouthMotion {
    deltas: Vec<[Vec3; 2]>,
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
        let mut deltas = vec![[Vec3::ZERO; 2]; face.len()];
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
            deltas[index] = [closed, open];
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

    pub(super) fn position(
        &self,
        index: usize,
        position: [f32; 3],
        head_from_bind: Mat4,
        amount: f32,
    ) -> [f32; 3] {
        let at = if self.oral.contains(&index) {
            index - self.oral.start
        } else {
            index
        };
        let Some(&[closed, open]) = self.deltas.get(at) else {
            return position;
        };
        let delta = closed.lerp(open, amount);
        if delta == Vec3::ZERO {
            return position;
        }
        (Vec3::from_array(position) + head_from_bind.transform_vector3(delta)).to_array()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn motion() -> MouthMotion {
        MouthMotion::new(0..4_171, 15_079..19_250).unwrap()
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
    fn moves_the_oral_mesh_with_the_head_and_leaves_old_eye_whites_still() {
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
                .all(|&index| motion.deltas[index as usize] == [Vec3::ZERO; 2])
        );

        let index = oral
            .iter()
            .map(|&index| index as usize)
            .min_by(|&a, &b| motion.deltas[a][1].y.total_cmp(&motion.deltas[b][1].y))
            .unwrap();
        let [closed, open] = motion.deltas[index];
        assert!(open.y - closed.y < -0.005);
        let head = Mat4::from_translation(Vec3::splat(2.0)) * Mat4::from_rotation_z(1.0);
        let position = Vec3::new(0.3, 1.2, 0.1);
        let actual = motion.position(motion.oral.start + index, position.to_array(), head, 1.0);
        assert!(
            Vec3::from_array(actual).abs_diff_eq(position + head.transform_vector3(open), 1e-6)
        );
    }
}
