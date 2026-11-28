use std::f32::consts::{FRAC_PI_2, TAU};

use glam::{Vec2, Vec3};

use crate::{hair_rod::HEADBAND_LINK_COUNT, hair_rope::MAX_SEGMENTS, obstacle::HEAD_CENTER};

pub(crate) const FOLLOWERS_PER_GUIDE: usize = 4;
const ATTACHMENT_HEIGHTS: [f32; FOLLOWERS_PER_GUIDE] = [0.10, 0.31, 0.56, 0.82];
const ATTACHMENT_JITTER: f32 = 0.035;
const MIN_RADIUS: f32 = 0.004;
const MAX_RADIUS: f32 = 0.007;
const SPREAD_DISTANCE: f32 = 0.10;
const ANGLE_JITTER: f32 = 0.55;
const TIP_TWIST: f32 = 0.55;
const GROUP_START: f32 = 2.0 / 3.0;
const MAX_GROUP_PULL: f32 = 0.008;
const TIP_START: f32 = 0.75;
const MIN_TIP_SWAY: f32 = 0.0010;
const MAX_TIP_SWAY: f32 = 0.0020;

#[derive(Clone, Copy, Default)]
struct GuideSample {
    across: Vec3,
    side: Vec3,
    distance: f32,
}

pub(crate) fn for_each_follower_line(
    index: usize,
    points: &[Vec3],
    phase: f32,
    neighbor_pull: Vec3,
    mut emit: impl FnMut(Vec3, Vec3),
) -> usize {
    if points.len() < HEADBAND_LINK_COUNT + 2 {
        return 0;
    }

    let mut samples = [GuideSample::default(); MAX_SEGMENTS + 2];
    let samples = &mut samples[..points.len()];
    let mut tangent = (points[2] - points[1]).normalize_or(Vec3::NEG_Y);
    let mut across = (points[0] - HEAD_CENTER)
        .cross(tangent)
        .try_normalize()
        .unwrap_or_else(|| tangent.any_orthonormal_vector());
    let mut length = 0.0;
    for knot in 2..points.len() {
        let next = (knot + 1).min(points.len() - 1);
        tangent = (points[next] - points[knot - 1]).normalize_or(tangent);
        // Keep the offset axes aligned along bends in the solved guide.
        across = (across - tangent * across.dot(tangent))
            .try_normalize()
            .unwrap_or_else(|| tangent.any_orthonormal_vector());
        length += points[knot].distance(points[knot - 1]);
        samples[knot] = GuideSample {
            across,
            side: tangent.cross(across),
            distance: length,
        };
    }

    let guide_seed = index as u32;
    let guide_angle = TAU * unit_hash(guide_seed);
    let group_start = GROUP_START * length;
    let group_length = (length - group_start).max(f32::EPSILON);
    let tip_start = TIP_START * length;
    let tip_length = (length - tip_start).max(f32::EPSILON);
    let mut segments = 0;
    for (follower, height) in ATTACHMENT_HEIGHTS.into_iter().enumerate() {
        let seed = guide_seed
            .wrapping_mul(FOLLOWERS_PER_GUIDE as u32)
            .wrapping_add(follower as u32);
        // Point zero is the scalp root. The fixation applies to the three links
        // that start at point one, where the simulated chain leaves the scalp.
        let height = height + (2.0 * unit_hash(seed ^ 0x72db_9763) - 1.0) * ATTACHMENT_JITTER;
        let attachment = 1.0 + height * HEADBAND_LINK_COUNT as f32;
        let link = attachment as usize;
        let fraction = attachment.fract();
        let root_distance = samples[link].distance
            + fraction * (samples[link + 1].distance - samples[link].distance);
        let mut previous = points[link].lerp(points[link + 1], fraction);
        let radius = MIN_RADIUS + unit_hash(seed ^ 0x4e09_a6d1) * (MAX_RADIUS - MIN_RADIUS);
        let angle = guide_angle
            + FRAC_PI_2 * follower as f32
            + ANGLE_JITTER * soft_signed_hash(seed ^ 0x20bf_79b1);
        let outward = Vec2::from_angle(angle);
        let tail_outward =
            Vec2::from_angle(angle + TIP_TWIST * soft_signed_hash(seed ^ 0x6dd2_cad3));
        let speed = if unit_hash(seed ^ 0x387a_0541) < 0.55 {
            1.0
        } else {
            2.0
        };
        let track = Vec2::from_angle(speed * phase + TAU * unit_hash(seed ^ 0x39bf_54ad));
        let secondary = (phase + TAU * unit_hash(seed ^ 0x58d4_0b27)).sin();
        let amplitude =
            MIN_TIP_SWAY + (MAX_TIP_SWAY - MIN_TIP_SWAY) * unit_hash(seed ^ 0x7381_81c5);
        let sway = amplitude * Vec2::new(track.x, 0.55 * track.y + 0.25 * secondary);
        let pull = if unit_hash(seed ^ 0x882f_ac91) < 0.5 {
            let share = 0.20 + 0.20 * unit_hash(seed ^ 0x54ad_232b);
            (neighbor_pull * share).clamp_length_max(MAX_GROUP_PULL)
        } else {
            Vec3::ZERO
        };

        for (&point, sample) in points[link + 1..].iter().zip(&samples[link + 1..]) {
            let spread = radius * smoothstep((sample.distance - root_distance) / SPREAD_DISTANCE);
            let group_weight = smoothstep((sample.distance - group_start) / group_length);
            let motion = sway * smoothstep((sample.distance - tip_start) / tip_length);
            let mut offset = outward.lerp(tail_outward, group_weight) * spread + motion;
            if group_weight > 0.0 {
                // Let neighboring tails influence only the direction across this guide.
                offset += group_weight * Vec2::new(pull.dot(sample.across), pull.dot(sample.side));
            }
            let next = point + sample.across * offset.x + sample.side * offset.y;
            emit(previous, next);
            previous = next;
            segments += 1;
        }
    }
    segments
}

fn soft_signed_hash(seed: u32) -> f32 {
    // A triangular distribution keeps large changes rarer than small ones.
    unit_hash(seed) + unit_hash(seed ^ 0x9e37_79b9) - 1.0
}

fn smoothstep(progress: f32) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn unit_hash(mut seed: u32) -> f32 {
    seed ^= seed >> 16;
    seed = seed.wrapping_mul(0x7feb_352d);
    seed ^= seed >> 15;
    seed = seed.wrapping_mul(0x846c_a68b);
    seed ^= seed >> 16;
    (seed >> 8) as f32 / (1_u32 << 24) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn followers(index: usize, points: &[Vec3], phase: f32, pull: Vec3) -> Vec<Vec<Vec3>> {
        let mut strands: Vec<Vec<Vec3>> = Vec::new();
        let count = for_each_follower_line(index, points, phase, pull, |from, to| {
            if strands.last().and_then(|line| line.last()) != Some(&from) {
                strands.push(vec![from]);
            }
            strands.last_mut().unwrap().push(to);
        });
        assert_eq!(strands.len(), FOLLOWERS_PER_GUIDE);
        assert_eq!(
            count,
            strands.iter().map(|line| line.len() - 1).sum::<usize>()
        );
        strands
    }

    #[test]
    fn attachments_are_staggered_on_the_fixed_links_and_only_the_tips_move() {
        let points: [Vec3; 10] = std::array::from_fn(|knot| {
            HEAD_CENTER + Vec3::Z * 0.11 - Vec3::Y * (0.065 * knot as f32)
        });
        let rest = followers(43, &points, 0.0, Vec3::ZERO);
        let later = followers(43, &points, 1.1, Vec3::ZERO);
        let later_still = followers(43, &points, 2.6, Vec3::ZERO);
        for ((rest, later), later_still) in rest.iter().zip(&later).zip(&later_still) {
            let root = rest[0];
            assert_eq!(root, later[0]);
            assert_eq!(root, later_still[0]);
            assert_eq!(root.x, points[1].x);
            assert!((root.z - points[1].z).abs() < 1e-7);
            assert!((points[HEADBAND_LINK_COUNT + 1].y..points[1].y).contains(&root.y));

            let first = points.len() - (rest.len() - 1);
            for (knot, ((rest, later), point)) in rest[1..]
                .iter()
                .zip(&later[1..])
                .zip(&points[first..])
                .enumerate()
            {
                if first + knot <= 7 {
                    assert_eq!(rest, later);
                }
                assert!(rest.distance(*point) <= MAX_RADIUS + 1.05 * MAX_TIP_SWAY);
                assert!(later.distance(*point) <= MAX_RADIUS + 1.05 * MAX_TIP_SWAY);
            }
            let end = *rest.last().unwrap();
            assert!(
                end.distance(*later.last().unwrap()) > 1e-5
                    || end.distance(*later_still.last().unwrap()) > 1e-5
            );
        }
        assert!(rest.windows(2).all(|pair| pair[0][0].y > pair[1][0].y));
    }

    #[test]
    fn followers_stay_tight_when_the_guide_turns_upward() {
        let points: [Vec3; MAX_SEGMENTS + 2] = std::array::from_fn(|knot| {
            let phase = 0.42 * knot as f32;
            HEAD_CENTER + 0.08 * Vec3::new(phase.cos(), phase.sin(), phase)
        });
        for line in followers(43, &points, 2.0, Vec3::ZERO) {
            let first = points.len() - (line.len() - 1);
            for (&point, &guide) in line[1..].iter().zip(&points[first..]) {
                assert!(point.is_finite());
                assert!(point.distance(guide) <= MAX_RADIUS + 1.05 * MAX_TIP_SWAY);
            }
        }
    }

    #[test]
    fn follower_angles_vary_around_the_guide_and_stay_deterministic() {
        let points: [Vec3; 10] = std::array::from_fn(|knot| {
            HEAD_CENTER + Vec3::Z * 0.11 - Vec3::Y * (0.065 * knot as f32)
        });
        let lines = followers(43, &points, 0.0, Vec3::ZERO);
        assert_eq!(lines, followers(43, &points, 0.0, Vec3::ZERO));
        let directions: Vec<_> = lines
            .iter()
            .map(|line| (line[line.len() - 5] - points[5]).normalize())
            .collect();
        // At the middle knot, the angular variation has already disrupted the
        // exact quarter-turn pattern, before the tail twist or drift starts.
        assert!(
            directions
                .windows(2)
                .any(|pair| pair[0].dot(pair[1]).abs() > 0.05)
        );
    }

    #[test]
    fn nearby_tail_pull_moves_only_some_lower_strands_and_stays_lateral() {
        let points: [Vec3; 10] = std::array::from_fn(|knot| {
            HEAD_CENTER + Vec3::Z * 0.11 - Vec3::Y * (0.065 * knot as f32)
        });
        let alone = followers(43, &points, 0.0, Vec3::ZERO);
        let pull = 0.035 * Vec3::X - 0.010 * Vec3::Y;
        let grouped = followers(43, &points, 0.0, pull);
        let mut leaning = 0;
        for (line, grouped) in alone.iter().zip(&grouped) {
            assert_eq!(line[0], grouped[0]);
            let first = points.len() - line.len() + 1;
            for (knot, (&point, &grouped)) in line[1..].iter().zip(&grouped[1..]).enumerate() {
                if first + knot <= 6 {
                    assert_eq!(point, grouped);
                }
                assert_eq!(point.y, grouped.y);
                assert!(point.distance(grouped) <= MAX_GROUP_PULL + 1e-6);
            }
            let movement = *grouped.last().unwrap() - *line.last().unwrap();
            assert!(movement.x >= 0.0);
            leaning += usize::from(movement.x > 0.001);
        }
        assert!((1..FOLLOWERS_PER_GUIDE).contains(&leaning));
    }
}
