use glam::Vec3;

const NEIGHBOR_COUNT: usize = 3;
const ROOT_RADIUS: f32 = 0.025;
const TIP_FULL_PULL_RADIUS: f32 = 0.025;
const TIP_RELEASE_RADIUS: f32 = 0.065;

pub(crate) struct GuideNeighbors {
    indices: Vec<[Option<usize>; NEIGHBOR_COUNT]>,
}

impl GuideNeighbors {
    pub(crate) fn new(roots: &[Vec3]) -> Self {
        let indices = roots
            .iter()
            .enumerate()
            .map(|(index, &root)| {
                let mut nearest = [(ROOT_RADIUS * ROOT_RADIUS, None); NEIGHBOR_COUNT];
                for (candidate, &other) in roots.iter().enumerate() {
                    if candidate == index {
                        continue;
                    }
                    let distance_sq = root.distance_squared(other);
                    if let Some(slot) = nearest.iter().position(|&(d, _)| distance_sq < d) {
                        nearest[slot..].rotate_right(1);
                        nearest[slot] = (distance_sq, Some(candidate));
                    }
                }
                nearest.map(|(_, neighbor)| neighbor)
            })
            .collect();
        Self { indices }
    }

    pub(crate) fn tip_pull(&self, index: usize, tips: &[Vec3]) -> Vec3 {
        debug_assert_eq!(tips.len(), self.indices.len());
        let tip = tips[index];
        let mut pull = Vec3::ZERO;
        let mut total_weight: f32 = 0.0;
        let near_sq = TIP_FULL_PULL_RADIUS * TIP_FULL_PULL_RADIUS;
        let far_sq = TIP_RELEASE_RADIUS * TIP_RELEASE_RADIUS;
        for neighbor in self.indices[index].into_iter().flatten() {
            let delta = tips[neighbor] - tip;
            let separation =
                ((delta.length_squared() - near_sq) / (far_sq - near_sq)).clamp(0.0, 1.0);
            let weight = 1.0 - separation * separation * (3.0 - 2.0 * separation);
            pull += weight * delta;
            total_weight += weight;
        }
        // Normalize crowded groups while allowing isolated tips to release smoothly.
        pull / total_weight.max(1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbors_are_stable_and_limited_to_three_nearby_roots() {
        let roots = [
            Vec3::ZERO,
            Vec3::X * 0.010,
            Vec3::Y * 0.010,
            Vec3::NEG_X * 0.009,
            Vec3::Y * 0.024,
            Vec3::Z * 0.040,
        ];
        let neighbors = GuideNeighbors::new(&roots);
        assert_eq!(neighbors.indices[0], [Some(3), Some(1), Some(2)]);
        assert_eq!(neighbors.indices[5], [None; NEIGHBOR_COUNT]);
        assert_eq!(neighbors.tip_pull(5, &roots), Vec3::ZERO);
    }

    #[test]
    fn nearby_tips_pull_together_and_release_as_they_separate() {
        let neighbors = GuideNeighbors::new(&[Vec3::ZERO, Vec3::X * 0.01]);
        let near = Vec3::X * TIP_FULL_PULL_RADIUS;
        let middle = Vec3::X * 0.045;
        let far = Vec3::X * TIP_RELEASE_RADIUS;
        assert_eq!(neighbors.tip_pull(0, &[Vec3::ZERO, near]), near);
        let pull = neighbors.tip_pull(0, &[Vec3::ZERO, middle]);
        assert!(pull.x > 0.0 && pull.x < middle.x);
        assert_eq!(neighbors.tip_pull(0, &[Vec3::ZERO, far]), Vec3::ZERO);
    }
}
