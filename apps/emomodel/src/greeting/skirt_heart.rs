use anyhow::{Context, Result, ensure};
use glam::{Vec2, Vec3};

use super::metal_wire::{MetalWire, Mount, Profile, decode_vector};

const RINGS: usize = 72;
const CURVE: &[u8; RINGS * 12] = include_bytes!("../../assets/skirt-heart-curve.bin");
const PROFILE: Profile = Profile {
    width: 0.0033,
    depth: 0.0033 * 0.8,
    // Seat the rear of the flattened wire into the waistband.
    stand_off: 0.00165,
    sides: 12,
};
pub(super) const GOLD: [u8; 3] = [202, 161, 81];

fn skirt_mount(positions: &[[f32; 3]], indices: &[u32], center: Vec2) -> Result<Mount> {
    indices
        .as_chunks::<3>()
        .0
        .iter()
        .filter_map(|triangle| {
            let triangle = triangle.map(|index| index as usize);
            let [a, b, c] = triangle.map(|index| Vec3::from_array(positions[index]));
            let (ab, ac) = ((b - a).truncate(), (c - a).truncate());
            let area = ab.perp_dot(ac);
            if area.abs() < 1.0e-8 {
                return None;
            }
            let offset = center - a.truncate();
            let v = offset.perp_dot(ac) / area;
            let w = ab.perp_dot(offset) / area;
            let weights = Vec3::new(1.0 - v - w, v, w);
            (weights.min_element() >= -1.0e-5).then_some((
                weights.dot(Vec3::new(a.z, b.z, c.z)),
                Mount::new(triangle, weights),
            ))
        })
        // -Z is the front of the authored skirt.
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, mount)| mount)
        .context("heart center is outside the skirt")
}

pub(super) struct SkirtHeart(MetalWire);

impl SkirtHeart {
    pub(super) fn new(positions: &[[f32; 3]], indices: &[u32]) -> Result<Self> {
        let samples = CURVE.as_chunks::<12>().0;
        let mut centers: [Vec3; RINGS] = std::array::from_fn(|ring| decode_vector(&samples[ring]));
        ensure!(
            centers.iter().all(|point| point.is_finite()),
            "nonfinite skirt heart curve"
        );
        let centroid = centers.iter().copied().sum::<Vec3>() / RINGS as f32;
        let mount = skirt_mount(positions, indices, centroid.truncate())?;
        // Soften the tip and notch where the wider sweep would fold over itself.
        for _ in 0..20 {
            let previous = centers;
            for turn in [RINGS, RINGS + RINGS / 2] {
                for ring in turn - 4..=turn + 4 {
                    let neighbors = previous[(ring - 1) % RINGS] + previous[(ring + 1) % RINGS];
                    centers[ring % RINGS] = 0.50 * previous[ring % RINGS] + 0.25 * neighbors;
                }
            }
        }
        Ok(Self(MetalWire::new(
            &centers,
            Vec3::NEG_Z,
            PROFILE,
            mount,
            |index| Vec3::from_array(positions[index]),
        )?))
    }

    pub(super) fn vertex_count(&self) -> usize {
        self.0.vertex_count()
    }

    pub(super) fn indices(&self) -> &[u32] {
        self.0.indices()
    }

    pub(super) fn vertices(
        &self,
        skirt: &[[f32; 3]],
    ) -> Result<impl ExactSizeIterator<Item = (Vec3, Vec3)> + '_> {
        self.0.vertices(&|index| Vec3::from_array(skirt[index]))
    }
}
