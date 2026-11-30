use glam::Vec3;

use crate::obstacle::HAIR_CLEARANCE;

const EXTRA_TIP_POINTS: usize = 3;
const EXTRA_FOLLOWER_ROOT_POINTS: usize = 3;
const ROOT_TURN_TRIM: f32 = 0.72;
const MAX_ROOT_TURN_TRIM: f32 = 0.045;
// Start the launch fillet below the upright headband's 15° cone limit.
const ROOT_TURN_START_COSINE: f32 = 0.995;
const SHOULDER_TURN_START_COSINE: f32 = 0.94;
const FULL_TURN_COSINE: f32 = 0.5;
const MAX_ROUNDING: f32 = 0.0015;
const MAX_LINK_ROUNDING: f32 = 0.08;

#[derive(Clone, Copy, Default)]
pub(crate) struct StrandPoint {
    pub(crate) position: Vec3,
    pub(crate) progress: f32,
}

#[derive(Clone, Copy)]
pub(crate) enum RootRounding {
    Launch { fade_links: usize },
    Follower,
}

pub(crate) fn smooth_root_knots(points: &mut [StrandPoint], root: RootRounding) {
    let first = match root {
        RootRounding::Launch { .. } => 2, // Keep the authored scalp and launch fixed.
        RootRounding::Follower => 1,      // Keep the staggered attachment fixed.
    };
    let first_tip_link = points.len().saturating_sub(1 + EXTRA_TIP_POINTS);
    if first >= first_tip_link {
        return;
    }
    let mut before = points[first - 1].position;
    for (index, weight) in (first..first_tip_link).zip([0.5, 0.5, 0.5, 0.25]) {
        let joint = points[index].position;
        let after = points[index + 1].position;
        let incoming = before.distance(joint);
        let outgoing = joint.distance(after);
        let chord = before.lerp(after, incoming / (incoming + outgoing).max(f32::EPSILON));
        let max_shift = (0.25 * incoming.min(outgoing)).min(0.5 * HAIR_CLEARANCE);
        // Soften the headband-to-free-link handoff without adding draw pieces.
        // Read the original neighbors and leave room for the solver's clearance.
        points[index].position += ((chord - joint) * weight).clamp_length_max(max_shift);
        before = joint;
    }
}

/// Emit render spans with optional root and tip samples.
/// Opacity still uses the original link index counting from the tip.
pub(crate) fn for_each_rounded_span(
    points: &[StrandPoint],
    root: RootRounding,
    mut emit: impl FnMut(StrandPoint, StrandPoint, Option<StrandPoint>, usize),
) -> usize {
    let links = points.len().saturating_sub(1);
    let first_tip_link = links.saturating_sub(EXTRA_TIP_POINTS);
    let mut first_link = 0;
    let mut pieces = 0;
    if let RootRounding::Launch { fade_links } = root
        && first_tip_link >= 2
        && let Some(turn) = rounded_turn(
            points[0],
            points[1],
            points[2],
            MAX_ROOT_TURN_TRIM,
            ROOT_TURN_START_COSINE,
        )
    {
        if links - 2 >= fade_links {
            let [first, second] = turn.thirds();
            emit(points[0], first, Some(turn.entry), links - 1);
            emit(first, second, None, links - 1);
            emit(second, points[2], Some(turn.exit), links - 2);
            pieces = 5;
        } else {
            // Keep the two original opacity groups when the root meets the fade.
            emit(points[0], turn.middle, Some(turn.entry), links - 1);
            emit(turn.middle, points[2], Some(turn.exit), links - 2);
            pieces = 4;
        }
        first_link = 2;
    }

    for (index, pair) in points.windows(2).enumerate().skip(first_link) {
        let [start, end] = [pair[0], pair[1]];
        let follower_root =
            matches!(root, RootRounding::Follower) && index < EXTRA_FOLLOWER_ROOT_POINTS;
        let midpoint = (follower_root || index >= first_tip_link).then(|| {
            let before = index.checked_sub(1).map(|i| points[i].position);
            let after = points.get(index + 2).map(|point| point.position);
            rounded_midpoint(start, end, before, after)
        });
        emit(start, end, midpoint, links - 1 - index);
        pieces += 1 + usize::from(midpoint.is_some());
    }
    pieces
}

struct RootTurn {
    entry: StrandPoint,
    middle: StrandPoint,
    exit: StrandPoint,
    directions: [Vec3; 2],
    trim: f32,
}

impl RootTurn {
    fn thirds(&self) -> [StrandPoint; 2] {
        let [incoming, outgoing] = self.directions;
        let bisector = incoming + outgoing;
        let inward = outgoing - incoming;
        let half_sine = 0.5 * inward.length();
        let half_cosine = 0.5 * bisector.length();
        let (sine, cosine) = (half_sine.atan2(half_cosine) / 3.0).sin_cos();
        let radius = self.trim * half_cosine / half_sine;
        let forward_offset = (radius * sine) * bisector.normalize_or_zero();
        let inward_offset = (radius * (1.0 - cosine)) * inward.normalize();
        let center = self.middle.position + inward_offset;
        [
            StrandPoint {
                position: center - forward_offset,
                progress: self.middle.progress + (self.entry.progress - self.middle.progress) / 3.0,
            },
            StrandPoint {
                position: center + forward_offset,
                progress: self.middle.progress + (self.exit.progress - self.middle.progress) / 3.0,
            },
        ]
    }
}

pub(crate) fn shoulder_fillet(before: Vec3, joint: Vec3, after: Vec3) -> Option<[Vec3; 3]> {
    let point = |position| StrandPoint {
        position,
        progress: 0.0,
    };
    let turn = rounded_turn(
        point(before),
        point(joint),
        point(after),
        0.020,
        SHOULDER_TURN_START_COSINE,
    )?;
    Some([
        turn.entry.position,
        turn.middle.position,
        turn.exit.position,
    ])
}

fn rounded_turn(
    start: StrandPoint,
    joint: StrandPoint,
    end: StrandPoint,
    max_trim: f32,
    start_cosine: f32,
) -> Option<RootTurn> {
    let incoming = joint.position - start.position;
    let outgoing = end.position - joint.position;
    let direction_in = incoming.try_normalize()?;
    let direction_out = outgoing.try_normalize()?;
    let strength = ((start_cosine - direction_in.dot(direction_out))
        / (start_cosine - FULL_TURN_COSINE))
        .clamp(0.0, 1.0);
    let trim = strength * (ROOT_TURN_TRIM * incoming.length().min(outgoing.length())).min(max_trim);
    if trim < 0.0001 {
        return None;
    }

    let enter = trim / incoming.length();
    let leave = trim / outgoing.length();
    let entry = StrandPoint {
        position: joint.position - trim * direction_in,
        progress: joint.progress + (start.progress - joint.progress) * enter,
    };
    let exit = StrandPoint {
        position: joint.position + trim * direction_out,
        progress: joint.progress + (end.progress - joint.progress) * leave,
    };
    // Sample the middle of the circular arc tangent to both links. The
    // solved joint guides the arc, while the points on either side stay fixed.
    let half_angle_cosine = 0.5 * (direction_in + direction_out).length();
    let middle = StrandPoint {
        position: joint.position
            + (0.5 * trim / (1.0 + half_angle_cosine)) * (direction_out - direction_in),
        progress: joint.progress,
    };
    Some(RootTurn {
        entry,
        middle,
        exit,
        directions: [direction_in, direction_out],
        trim,
    })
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

    const LAUNCH: RootRounding = RootRounding::Launch { fade_links: 5 };

    fn strand<const N: usize>(positions: [Vec3; N]) -> [StrandPoint; N] {
        std::array::from_fn(|index| StrandPoint {
            position: positions[index],
            progress: index as f32 / (N - 1) as f32,
        })
    }

    #[test]
    fn a_straight_root_uses_no_samples_and_preserves_the_tip_rounding() {
        let points =
            strand([0.0, 0.09, 0.18, 0.25, 0.31, 0.37, 0.43, 0.48, 0.50].map(|x| Vec3::X * x));
        let mut index = 0;
        let pieces =
            for_each_rounded_span(&points, LAUNCH, |start, end, midpoint, links_from_tip| {
                assert_eq!(links_from_tip, points.len() - 2 - index);
                assert_eq!(start.position, points[index].position);
                assert_eq!(start.progress, points[index].progress);
                assert_eq!(end.position, points[index + 1].position);
                assert_eq!(end.progress, points[index + 1].progress);
                assert_eq!(midpoint.is_some(), index >= 5);
                if let Some(midpoint) = midpoint {
                    assert_eq!(midpoint.position, start.position.lerp(end.position, 0.5));
                    assert_eq!(midpoint.progress, (start.progress + end.progress) * 0.5);
                }
                index += 1;
            });
        assert_eq!(index, 8);
        assert_eq!(pieces, 11);
    }

    #[test]
    fn a_sharp_root_turn_is_spread_across_the_joint() {
        let points = strand([
            Vec3::ZERO,
            Vec3::X * 0.04,
            Vec3::new(0.0, 0.04, 0.0),
            Vec3::new(-0.04, 0.08, 0.0),
            Vec3::new(-0.08, 0.12, 0.0),
            Vec3::new(-0.12, 0.16, 0.0),
            Vec3::new(-0.16, 0.20, 0.0),
        ]);
        let mut spans = Vec::new();
        let pieces = for_each_rounded_span(&points, LAUNCH, |start, end, midpoint, index| {
            spans.push((start, end, midpoint, index));
        });
        let (root, arc_middle, entry, incoming_link) = spans[0];
        let (shared, shaft, exit, outgoing_link) = spans[1];
        assert_eq!(root.position, points[0].position);
        assert_eq!(shared.position, arc_middle.position);
        assert_eq!(shaft.position, points[2].position);
        assert_eq!(arc_middle.progress, points[1].progress);
        assert_eq!([incoming_link, outgoing_link], [5, 4]);
        assert!(arc_middle.position.distance(points[1].position) > 0.01);
        let root_path = [root, entry.unwrap(), arc_middle, exit.unwrap(), shaft];
        for turn in root_path.windows(3) {
            let incoming = (turn[1].position - turn[0].position).normalize();
            let outgoing = (turn[2].position - turn[1].position).normalize();
            assert!(incoming.dot(outgoing) > 0.35);
        }
        for (index, (start, end, _, _)) in spans.into_iter().enumerate().skip(2) {
            assert_eq!(start.position, points[index].position);
            assert_eq!(end.position, points[index + 1].position);
        }
        assert_eq!(pieces, 11);
    }

    #[test]
    fn an_upright_launch_can_round_below_the_headband_cone_limit() {
        let angle = 12.0_f32.to_radians();
        let outgoing = Vec3::new(angle.sin(), -angle.cos(), 0.0) * 0.05;
        let launch = Vec3::NEG_Y * 0.05;
        let points = strand(std::array::from_fn::<_, 9, _>(|index| match index {
            0 => Vec3::ZERO,
            _ => launch + outgoing * (index - 1) as f32,
        }));
        let mut path = vec![points[0]];
        let pieces = for_each_rounded_span(&points, LAUNCH, |_, end, midpoint, _| {
            path.extend(midpoint);
            path.push(end);
        });
        assert_eq!(pieces, 8 + 3 + EXTRA_TIP_POINTS);
        assert!(path.iter().all(|point| point.position != launch));
        for turn in path[..=5].windows(3) {
            let incoming = (turn[1].position - turn[0].position).normalize();
            let outgoing = (turn[2].position - turn[1].position).normalize();
            assert!(incoming.dot(outgoing) > angle.cos());
        }
    }

    #[test]
    fn early_knot_smoothing_reduces_zigzags_with_fixed_attachments_and_tips() {
        let points = strand(std::array::from_fn::<_, 10, _>(|index| {
            let x = [0.0, 0.0, 0.006, -0.006, 0.006, -0.006, 0.0, 0.0, 0.0, 0.0][index];
            Vec3::new(x, -0.04 * index as f32, 0.0)
        }));
        let turn = |points: &[StrandPoint], index: usize| {
            let incoming = points[index].position - points[index - 1].position;
            let outgoing = points[index + 1].position - points[index].position;
            incoming.normalize().dot(outgoing.normalize())
        };
        for (root, first) in [(LAUNCH, 2), (RootRounding::Follower, 1)] {
            let mut smooth = points;
            smooth_root_knots(&mut smooth, root);
            assert!(turn(&smooth, 4) > turn(&points, 4) + 0.08);
            for (index, (before, after)) in points.iter().zip(smooth).enumerate() {
                assert_eq!(before.progress, after.progress);
                if !(first..first + 4).contains(&index) {
                    assert_eq!(before.position, after.position);
                }
                assert!(before.position.distance(after.position) <= 0.5 * HAIR_CLEARANCE + 1e-7);
            }
        }
    }

    #[test]
    fn the_opaque_launch_uses_three_extra_pieces_for_the_turn() {
        let points = strand([
            Vec3::ZERO,
            Vec3::X * 0.04,
            Vec3::new(0.0, 0.04, 0.0),
            Vec3::new(-0.04, 0.08, 0.0),
            Vec3::new(-0.08, 0.12, 0.0),
            Vec3::new(-0.12, 0.16, 0.0),
            Vec3::new(-0.16, 0.20, 0.0),
            Vec3::new(-0.20, 0.24, 0.0),
        ]);
        let mut path = vec![points[0]];
        let pieces = for_each_rounded_span(&points, LAUNCH, |start, end, midpoint, _| {
            assert_eq!(path.last().unwrap().position, start.position);
            path.extend(midpoint);
            path.push(end);
        });
        assert_eq!(pieces, 13);
        assert_eq!(path.len(), pieces + 1);
        assert_eq!(path[5].position, points[2].position);
        assert!(
            !path
                .iter()
                .any(|point| point.position == points[1].position)
        );
        for turn in path[..=5].windows(3) {
            let incoming = (turn[1].position - turn[0].position).normalize();
            let outgoing = (turn[2].position - turn[1].position).normalize();
            assert!(incoming.dot(outgoing) > 0.70);
        }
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
        let mut tip_distances = Vec::new();
        let pieces = for_each_rounded_span(
            &points,
            RootRounding::Follower,
            |start, end, midpoint, links_from_tip| {
                tip_distances.push(links_from_tip);
                let midpoint = midpoint.unwrap();
                let chord = end.position - start.position;
                let offset = midpoint.position - start.position.lerp(end.position, 0.5);
                assert!(midpoint.position.is_finite());
                assert!(offset.dot(chord.normalize()).abs() < 1e-7);
                assert!(offset.length() <= MAX_ROUNDING + 1e-7);
                assert!(offset.length() <= MAX_LINK_ROUNDING * chord.length() + 1e-7);
                rounded |= offset.length() > 1e-4;
            },
        );
        assert_eq!(pieces, 6);
        assert_eq!(tip_distances, [2, 1, 0]);
        assert!(rounded);
    }
}
