use glam::Vec3;

use crate::guide_followers::FOLLOWERS_PER_GUIDE;

const ROOT_RADIUS: f32 = 0.025;
const SAME_COLOR_DISTANCE_SCALE: f32 = 0.5;

pub(crate) fn is_accent_guide(index: usize) -> bool {
    index % 2 != 0
}

pub(crate) struct GuideNeighbors {
    indices: Vec<[Option<usize>; FOLLOWERS_PER_GUIDE]>,
}

impl GuideNeighbors {
    pub(crate) fn new(roots: &[Vec3]) -> Self {
        let radius_sq = ROOT_RADIUS * ROOT_RADIUS;
        let indices: Vec<_> = roots
            .iter()
            .enumerate()
            .map(|(index, &root)| {
                let mut nearest = [(radius_sq, None); FOLLOWERS_PER_GUIDE];
                for (candidate, &other) in roots.iter().enumerate() {
                    if candidate == index {
                        continue;
                    }
                    let distance_sq = root.distance_squared(other);
                    if distance_sq >= radius_sq {
                        continue;
                    }
                    let score = if is_accent_guide(index) == is_accent_guide(candidate) {
                        distance_sq * SAME_COLOR_DISTANCE_SCALE * SAME_COLOR_DISTANCE_SCALE
                    } else {
                        distance_sq
                    };
                    if let Some(slot) = nearest.iter().position(|&(distance, _)| score < distance) {
                        nearest[slot..].rotate_right(1);
                        nearest[slot] = (score, Some(candidate));
                    }
                }
                nearest.map(|(_, neighbor)| neighbor)
            })
            .collect();
        Self { indices }
    }

    pub(crate) fn for_guide(&self, index: usize) -> [Option<usize>; FOLLOWERS_PER_GUIDE] {
        self.indices[index]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_roots_break_ties_by_index() {
        let roots = [
            Vec3::ZERO,
            Vec3::X * 0.010,
            Vec3::Y * 0.024,
            Vec3::NEG_X * 0.010,
            Vec3::NEG_Y * 0.024,
            Vec3::Z * 0.040,
        ];
        let neighbors = GuideNeighbors::new(&roots);
        assert_eq!(neighbors.for_guide(0), [Some(1), Some(3)]);
        assert_eq!(neighbors.for_guide(5), [None; FOLLOWERS_PER_GUIDE]);
    }

    #[test]
    fn two_tone_ranks_matching_roots_at_half_distance_within_the_actual_radius() {
        assert!(!is_accent_guide(0));
        assert!(is_accent_guide(1));
        let roots = [Vec3::ZERO, Vec3::X * 0.01, Vec3::Y * 0.018];
        let neighbors = GuideNeighbors::new(&roots);
        assert_eq!(neighbors.for_guide(0), [Some(2), Some(1)]);

        let roots = [Vec3::ZERO, Vec3::X * 0.01, Vec3::Y * 0.026];
        let neighbors = GuideNeighbors::new(&roots);
        assert_eq!(neighbors.for_guide(0), [Some(1), None]);
    }

    #[test]
    fn each_preview_root_has_two_distinct_neighbors() {
        let (roots, _) = crate::hair_roots::back_hair_roots(true).unwrap();
        let neighbors = GuideNeighbors::new(&roots);
        for (index, &root) in roots.iter().enumerate() {
            let [Some(first), Some(second)] = neighbors.for_guide(index) else {
                panic!("guide {index} needs two nearby roots");
            };
            assert_ne!(first, second);
            for neighbor in [first, second] {
                assert_ne!(index, neighbor);
                assert!(root.distance(roots[neighbor]) < ROOT_RADIUS);
            }
        }
    }
}
