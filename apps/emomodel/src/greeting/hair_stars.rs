use anyhow::{Result, ensure};
use glam::Vec3;

use super::metal_wire::{MetalWire, Mount, Profile, decode_vector};

const STAR_COUNT: usize = 3;
const RINGS: usize = 60;
const CURVES: &[u8; STAR_COUNT * (RINGS + 1) * 12] =
    include_bytes!("../../assets/hair-star-curves.bin");
// Project the front clips' centers onto the short lock underneath them.
// The pendant uses its top contact on the outer ribbon.
const MOUNTS: [([usize; 3], Vec3); STAR_COUNT] = [
    ([1547, 1552, 1543], Vec3::new(0.4907, 0.3891, 0.1202)),
    ([1558, 1560, 1551], Vec3::new(0.6207, 0.1627, 0.2166)),
    ([263, 270, 258], Vec3::new(0.75044, 0.24956, 0.0)),
];
const MOUNT_VERTEX_COUNT: usize = 1561;
pub(super) const WIDTH_RADIUS: f32 = 0.00085 * 4.0 / 3.0;
const PROFILE: Profile = Profile {
    width: WIDTH_RADIUS,
    depth: WIDTH_RADIUS * 0.8,
    stand_off: 0.00065,
    sides: 8,
};
pub(super) const SILVER: [u8; 3] = [192, 199, 208];

pub(super) struct HairStars {
    stars: [MetalWire; STAR_COUNT],
    indices: Vec<u32>,
}

impl HairStars {
    pub(super) fn new(
        bind: impl ExactSizeIterator<Item = Vec3>,
        first_hair_vertex: usize,
    ) -> Result<Self> {
        ensure!(
            bind.len() >= MOUNT_VERTEX_COUNT,
            "missing star clip mount vertices"
        );
        let positions = bind.take(MOUNT_VERTEX_COUNT).collect::<Vec<_>>();
        let samples = CURVES.as_chunks::<{ (RINGS + 1) * 12 }>().0;
        let make = |star: usize| {
            let vectors = samples[star].as_chunks::<12>().0;
            let normal = decode_vector(&vectors[0]);
            let centers: [Vec3; RINGS] =
                std::array::from_fn(|ring| decode_vector(&vectors[ring + 1]));
            ensure!(
                normal.is_normalized() && centers.iter().all(|point| point.is_finite()),
                "invalid hair star curve"
            );
            let (triangle, weights) = MOUNTS[star];
            let mount = Mount::new(triangle.map(|index| first_hair_vertex + index), weights);
            MetalWire::new(&centers, normal, PROFILE, mount, |index| {
                positions[index - first_hair_vertex]
            })
        };
        let stars = [make(0)?, make(1)?, make(2)?];
        let clip_size = stars[0].vertex_count() as u32;
        let indices = stars
            .iter()
            .enumerate()
            .flat_map(|(clip, star)| {
                star.indices()
                    .iter()
                    .map(move |index| clip as u32 * clip_size + index)
            })
            .collect();
        Ok(Self { stars, indices })
    }

    pub(super) fn vertex_count(&self) -> usize {
        self.stars.iter().map(MetalWire::vertex_count).sum()
    }

    pub(super) fn indices(&self) -> &[u32] {
        &self.indices
    }

    pub(super) fn vertices(
        &self,
        position_at: impl Fn(usize) -> Vec3,
    ) -> Result<impl Iterator<Item = (Vec3, Vec3)> + '_> {
        let [first, second, pendant] = &self.stars;
        Ok(first
            .vertices(&position_at)?
            .chain(second.vertices(&position_at)?)
            .chain(pendant.vertices(&position_at)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        HUMANOID_GLB, animation::Animation, mesh::PREVIEW_MATERIALS, short_hair::ShortHair,
    };

    #[test]
    fn wire_stars_follow_the_flexed_mounts_and_keep_their_shape() {
        let mut avatar = Animation::nod(HUMANOID_GLB, &PREVIEW_MATERIALS, None).unwrap();
        let first_hair = avatar.bind_positions(0).len() + avatar.bind_positions(1).len();
        let hair_range = first_hair..first_hair + avatar.bind_positions(2).len();
        let mut short_hair = ShortHair::new(HUMANOID_GLB, hair_range).unwrap();
        let stars = HairStars::new(avatar.bind_positions(2), first_hair).unwrap();
        let rings = RINGS * PROFILE.sides;
        assert_eq!(stars.vertex_count(), STAR_COUNT * rings);
        assert_eq!(stars.indices().len(), stars.vertex_count() * 6);
        assert!(
            stars
                .indices()
                .iter()
                .all(|&index| (index as usize) < stars.vertex_count())
        );

        avatar.apply(0.6);
        let head = avatar.head_from_bind().unwrap();
        let pose = avatar.skin();
        short_hair.update(pose.positions, pose.normals, head, 0, Vec3::ZERO);
        let calm: Vec<_> = stars
            .vertices(|index| Vec3::from_array(short_hair.position_at(index, pose.positions)))
            .unwrap()
            .collect();
        short_hair.update(
            pose.positions,
            pose.normals,
            head,
            90_000_000,
            Vec3::new(12.0, 24.0, -12.0),
        );
        let wind: Vec<_> = stars
            .vertices(|index| Vec3::from_array(short_hair.position_at(index, pose.positions)))
            .unwrap()
            .collect();
        for (clip, (old, new)) in calm
            .chunks_exact(rings)
            .zip(wind.chunks_exact(rings))
            .enumerate()
        {
            assert!(old[0].0.distance(new[0].0) > 1e-6, "star {}", clip + 1);
            assert!(old[0].1.distance(new[0].1) > 1e-5, "star {}", clip + 1);
            assert!((old[2].0.distance(old[6].0) - 2.0 * WIDTH_RADIUS).abs() < 1e-6);
            for (&(before, _), &(after, normal)) in old.iter().zip(new) {
                assert!(normal.is_normalized());
                assert!((before.distance(old[0].0) - after.distance(new[0].0)).abs() < 1e-5);
            }
        }
    }
}
