use glam::Vec3;

use crate::guide_followers::FOLLOWERS_PER_GUIDE;

const ROOT_RADIUS: f32 = 0.025;
const SAME_COLOR_DISTANCE_SCALE: f32 = 0.5;

pub(crate) fn is_accent_guide(index: usize) -> bool {
    index % 2 != 0
}

pub(crate) struct GuideNeighbors {
    indices: [Vec<[Option<usize>; FOLLOWERS_PER_GUIDE]>; 2],
}

impl GuideNeighbors {
    pub(crate) fn new(roots: &[Vec3]) -> Self {
        let radius_sq = ROOT_RADIUS * ROOT_RADIUS;
        let indices = [false, true].map(|two_tone| {
            roots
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
                        let score =
                            if two_tone && is_accent_guide(index) == is_accent_guide(candidate) {
                                distance_sq * SAME_COLOR_DISTANCE_SCALE * SAME_COLOR_DISTANCE_SCALE
                            } else {
                                distance_sq
                            };
                        if let Some(slot) = nearest.iter().position(|&(d, _)| score < d) {
                            nearest[slot..].rotate_right(1);
                            nearest[slot] = (score, Some(candidate));
                        }
                    }
                    nearest.map(|(_, neighbor)| neighbor)
                })
                .collect()
        });
        Self { indices }
    }

    pub(crate) fn for_guide(
        &self,
        index: usize,
        two_tone: bool,
    ) -> [Option<usize>; FOLLOWERS_PER_GUIDE] {
        self.indices[usize::from(two_tone)][index]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbors_are_the_two_nearest_roots_with_ties_broken_by_index() {
        let roots = [
            Vec3::ZERO,
            Vec3::X * 0.010,
            Vec3::Y * 0.010,
            Vec3::NEG_X * 0.009,
            Vec3::Y * 0.024,
            Vec3::Z * 0.040,
        ];
        let neighbors = GuideNeighbors::new(&roots);
        assert_eq!(neighbors.for_guide(0, false), [Some(3), Some(1)]);
        assert_eq!(neighbors.for_guide(5, false), [None; FOLLOWERS_PER_GUIDE]);
    }

    #[test]
    fn two_tone_ranks_matching_roots_at_half_distance_within_the_actual_radius() {
        assert!(!is_accent_guide(0));
        assert!(is_accent_guide(1));
        let roots = [Vec3::ZERO, Vec3::X * 0.01, Vec3::Y * 0.018];
        let neighbors = GuideNeighbors::new(&roots);
        assert_eq!(neighbors.for_guide(0, false), [Some(1), Some(2)]);
        assert_eq!(neighbors.for_guide(0, true), [Some(2), Some(1)]);

        let roots = [Vec3::ZERO, Vec3::X * 0.01, Vec3::Y * 0.026];
        let neighbors = GuideNeighbors::new(&roots);
        for two_tone in [false, true] {
            assert_eq!(neighbors.for_guide(0, two_tone), [Some(1), None]);
        }
    }

    #[test]
    fn each_preview_root_has_two_distinct_neighbors() {
        let (roots, _) = crate::hair_roots::back_hair_roots(true).unwrap();
        let neighbors = GuideNeighbors::new(&roots);
        for two_tone in [false, true] {
            for (index, root) in roots.iter().enumerate() {
                let [Some(first), Some(second)] = neighbors.for_guide(index, two_tone) else {
                    panic!("guide {index} needs two nearby roots");
                };
                assert_ne!(first, second);
                assert_ne!(index, first);
                assert_ne!(index, second);
                assert!(root.distance(roots[first]) < ROOT_RADIUS);
                assert!(root.distance(roots[second]) < ROOT_RADIUS);
            }
        }
    }
}
