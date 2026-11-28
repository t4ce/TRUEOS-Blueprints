use glam::Vec3;

const EXTRA_TIP_POINTS: usize = 3;
const MAX_ROUNDING: f32 = 0.0015;
const MAX_LINK_ROUNDING: f32 = 0.08;

#[derive(Clone, Copy, Default)]
pub(crate) struct StrandPoint {
    pub(crate) position: Vec3,
    pub(crate) progress: f32,
}

pub(crate) fn for_each_rounded_span(
    points: &[StrandPoint],
    mut emit: impl FnMut(StrandPoint, StrandPoint, Option<StrandPoint>),
) -> usize {
    let links = points.len().saturating_sub(1);
    let first_rounded = links.saturating_sub(EXTRA_TIP_POINTS);
    for (index, pair) in points.windows(2).enumerate() {
        let [start, end] = [pair[0], pair[1]];
        let midpoint = (index >= first_rounded).then(|| {
            let before = index.checked_sub(1).map(|i| points[i].position);
            let after = points.get(index + 2).map(|point| point.position);
            rounded_midpoint(start, end, before, after)
        });
        emit(start, end, midpoint);
    }
    links + links.min(EXTRA_TIP_POINTS)
}

fn rounded_midpoint(
    start: StrandPoint,
    end: StrandPoint,
    before: Option<Vec3>,
    after: Option<Vec3>,
) -> StrandPoint {
    let chord = end.position - start.position;
    let offset = chord.try_normalize().map_or(Vec3::ZERO, |axis| {
        let entrance = before.map_or(axis, |point| (end.position - point).normalize_or(axis));
        let exit = after.map_or(axis, |point| (point - start.position).normalize_or(axis));
        let bend = entrance - exit;
        let length = chord.length();
        // A Hermite midpoint, using chord-normal displacement to keep the
        // short split tip from overshooting when the links differ in length.
        let lateral = bend - axis * bend.dot(axis);
        (lateral * (0.125 * length)).clamp_length_max(MAX_ROUNDING.min(MAX_LINK_ROUNDING * length))
    });
    StrandPoint {
        position: start.position.lerp(end.position, 0.5) + offset,
        progress: 0.5 * (start.progress + end.progress),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strand<const N: usize>(positions: [Vec3; N]) -> [StrandPoint; N] {
        std::array::from_fn(|index| StrandPoint {
            position: positions[index],
            progress: index as f32 / (N - 1) as f32,
        })
    }

    #[test]
    fn only_the_last_three_links_receive_a_midpoint() {
        let points = strand([0.0, 0.09, 0.18, 0.25, 0.31, 0.34].map(|x| Vec3::X * x));
        let mut index = 0;
        let pieces = for_each_rounded_span(&points, |start, end, midpoint| {
            assert_eq!(start.position, points[index].position);
            assert_eq!(start.progress, points[index].progress);
            assert_eq!(end.position, points[index + 1].position);
            assert_eq!(end.progress, points[index + 1].progress);
            if let Some(midpoint) = midpoint {
                assert!(index >= 2);
                assert_eq!(midpoint.position, start.position.lerp(end.position, 0.5));
                assert_eq!(midpoint.progress, (start.progress + end.progress) * 0.5);
            } else {
                assert!(index < 2);
            }
            index += 1;
        });
        assert_eq!(index, 5);
        assert_eq!(pieces, 8);
    }

    #[test]
    fn a_bent_short_strand_has_bounded_lateral_rounding() {
        let points = strand([
            Vec3::ZERO,
            Vec3::new(0.04, 0.0, 0.0),
            Vec3::new(0.04, 0.015, 0.0),
            Vec3::new(0.049, 0.015, 0.007),
        ]);
        let mut rounded = false;
        let pieces = for_each_rounded_span(&points, |start, end, midpoint| {
            let midpoint = midpoint.unwrap();
            let chord = end.position - start.position;
            let offset = midpoint.position - start.position.lerp(end.position, 0.5);
            assert!(midpoint.position.is_finite());
            assert!(offset.dot(chord.normalize()).abs() < 1e-7);
            assert!(offset.length() <= MAX_ROUNDING + 1e-7);
            assert!(offset.length() <= MAX_LINK_ROUNDING * chord.length() + 1e-7);
            rounded |= offset.length() > 1e-4;
        });
        assert_eq!(pieces, 6);
        assert!(rounded);
    }
}
