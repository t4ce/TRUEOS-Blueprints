use std::f32::consts::TAU;

use glam::Vec3;

use crate::{
    hair_rod::HEADBAND_LINK_COUNT,
    hair_rope::{rod_rest_units, sample_split_rod},
};

pub(crate) const FOLLOWERS_PER_GUIDE: usize = 2;
const ATTACHMENT_HEIGHTS: [f32; FOLLOWERS_PER_GUIDE] = [0.24, 0.67];
const ATTACHMENT_JITTER: f32 = 0.035;
const TIP_REACH: [f32; FOLLOWERS_PER_GUIDE] = [0.72, 0.84];
const TIP_REACH_JITTER: f32 = 0.09;
const TIP_START: f32 = 0.75;
const TIP_SWAY: f32 = 0.001;
const TWO_TONE_MIX_BOOST: f32 = 1.25;
const MAX_FOLLOWER_MIX: f32 = 0.475;

pub(crate) fn follower_mix(index: usize, neighbor_rank: usize) -> f32 {
    // Keep reciprocal followers on opposite sides of the midpoint.
    let mix = 0.27 + 0.16 * unit_hash(follower_seed(index, neighbor_rank) ^ 0x4e09_a6d1);
    (mix * TWO_TONE_MIX_BOOST).min(MAX_FOLLOWER_MIX)
}

pub(crate) fn for_each_follower_line(
    index: usize,
    neighbor_rank: usize,
    points: &[Vec3],
    neighbor: &[Vec3],
    phase: f32,
    sway_scale: f32,
    mut emit: impl FnMut(Vec3, Vec3, f32, f32),
) -> usize {
    if points.len() < HEADBAND_LINK_COUNT + 4 || neighbor.len() < 4 {
        return 0;
    }

    // Drop the authored scalp point so both rods start at the solved launch.
    let source = &points[1..];
    let neighbor = &neighbor[1..];
    let segments = source.len() - 1;
    let rest_length = rod_rest_units(segments, segments);
    let seed = follower_seed(index, neighbor_rank);
    let mix = follower_mix(index, neighbor_rank);
    let blend_at = |progress| {
        sample_split_rod(source, progress).lerp(sample_split_rod(neighbor, progress), mix)
    };
    let height = ATTACHMENT_HEIGHTS[neighbor_rank]
        + (2.0 * unit_hash(seed ^ 0x72db_9763) - 1.0) * ATTACHMENT_JITTER;
    let attachment = height * HEADBAND_LINK_COUNT as f32;
    let mut previous_progress = attachment / rest_length;
    let mut previous = blend_at(previous_progress);

    let last_rest = rod_rest_units(segments - 1, segments);
    let reach = TIP_REACH[neighbor_rank] + TIP_REACH_JITTER * unit_hash(seed ^ 0x6dd2_cad3);
    let end_progress = (last_rest + (rest_length - last_rest) * reach) / rest_length;
    let tip = blend_at(end_progress);
    let sway_start = TIP_START.max(previous_progress);
    let sway = if sway_scale == 0.0 {
        Vec3::ZERO
    } else {
        let tangent = (tip - blend_at(sway_start)).normalize_or(Vec3::NEG_Y);
        let speed = if unit_hash(seed ^ 0x387a_0541) < 0.55 {
            1.0
        } else {
            2.0
        };
        let (sin, cos) = (speed * phase + TAU * unit_hash(seed ^ 0x39bf_54ad)).sin_cos();
        let drift = (TIP_SWAY * sway_scale) * Vec3::new(cos, 0.0, 0.7 * sin);
        drift - tangent * tangent.dot(drift)
    };
    let tip_length = (end_progress - sway_start).max(f32::EPSILON);

    let first_knot = (1..segments)
        .find(|&knot| rod_rest_units(knot, segments) > attachment)
        .unwrap_or(segments);
    for (knot, &point) in source[..segments].iter().enumerate().skip(first_knot) {
        let progress = rod_rest_units(knot, segments) / rest_length;
        let toward_tip = ((progress - sway_start) / tip_length).clamp(0.0, 1.0);
        let ease = toward_tip * toward_tip * (3.0 - 2.0 * toward_tip);
        let next = point.lerp(sample_split_rod(neighbor, progress), mix) + sway * ease;
        emit(previous, next, previous_progress, progress);
        previous = next;
        previous_progress = progress;
    }
    emit(previous, tip + sway, previous_progress, end_progress);
    segments - first_knot + 1
}

fn follower_seed(index: usize, neighbor_rank: usize) -> u32 {
    (index as u32)
        .wrapping_mul(FOLLOWERS_PER_GUIDE as u32)
        .wrapping_add(neighbor_rank as u32)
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

    fn rod<const N: usize>(root: Vec3, point_at: impl Fn(f32) -> Vec3) -> [Vec3; N] {
        let segments = N - 2;
        let rest_length = rod_rest_units(segments, segments);
        std::array::from_fn(|knot| {
            if knot == 0 {
                root
            } else {
                root + point_at(rod_rest_units(knot - 1, segments) / rest_length)
            }
        })
    }

    fn follower(
        index: usize,
        rank: usize,
        source: &[Vec3],
        neighbor: &[Vec3],
        phase: f32,
    ) -> Vec<Vec3> {
        sampled_follower(index, rank, source, neighbor, phase)
            .into_iter()
            .map(|(point, _)| point)
            .collect()
    }

    fn sampled_follower(
        index: usize,
        rank: usize,
        source: &[Vec3],
        neighbor: &[Vec3],
        phase: f32,
    ) -> Vec<(Vec3, f32)> {
        let mut points = Vec::new();
        let segments = for_each_follower_line(
            index,
            rank,
            source,
            neighbor,
            phase,
            1.0,
            |start, end, start_progress, end_progress| {
                if points.is_empty() {
                    points.push((start, start_progress));
                }
                assert_eq!(points.last(), Some(&(start, start_progress)));
                assert!(end_progress > start_progress);
                points.push((end, end_progress));
            },
        );
        assert_eq!(segments, points.len() - 1);
        points
    }

    #[test]
    fn follower_interpolates_bent_guides_with_unequal_segment_counts() {
        let source = rod::<10>(Vec3::ZERO, |t| -0.5 * t * Vec3::Y);
        let neighbor = rod::<14>(0.04 * Vec3::X, |t| {
            -0.7 * t * Vec3::Y + 0.15 * t * t * Vec3::Z
        });
        let strand = follower(43, 0, &source, &neighbor, 0.0);
        let mix = strand[0].x / 0.04;
        assert!((0.3375 - 1e-6..=MAX_FOLLOWER_MIX + 1e-6).contains(&mix));
        let segments = source.len() - 2;
        let rest_length = rod_rest_units(segments, segments);
        let progress = -strand[0].y / (0.5 + mix * 0.2);
        assert!((0.20..0.28).contains(&(progress * rest_length / HEADBAND_LINK_COUNT as f32)));
        for (knot, &point) in strand.iter().enumerate().skip(1).take(4) {
            let progress = rod_rest_units(knot, segments) / rest_length;
            let from = source[knot + 1];
            let to = sample_split_rod(&neighbor[1..], progress);
            assert!(point.abs_diff_eq(from.lerp(to, mix), 1.0e-6));
        }
        assert!(strand.iter().all(|point| point.is_finite()));
    }

    #[test]
    fn reciprocal_followers_stay_separate_and_have_staggered_attachments_and_ends() {
        let a = rod::<10>(Vec3::ZERO, |t| -0.5 * t * Vec3::Y);
        let b = rod::<10>(0.04 * Vec3::X, |t| -0.5 * t * Vec3::Y);
        let first = follower(43, 0, &a, &b, 0.0);
        let second = follower(43, 1, &a, &b, 0.0);
        let reciprocal = follower(87, 0, &b, &a, 0.0);
        assert!(first[0].x < 0.02 && second[0].x < 0.02 && reciprocal[0].x > 0.02);
        assert!(first[0].y > second[0].y);
        assert!(first.last().unwrap().y > second.last().unwrap().y);
        for line in [&first, &second, &reciprocal] {
            assert!((a.last().unwrap().y..a[a.len() - 2].y).contains(&line.last().unwrap().y));
        }
    }

    #[test]
    fn neighbor_mix_stays_in_the_source_half_at_every_rank() {
        let source = rod::<13>(Vec3::ZERO, |t| -0.5 * t * Vec3::Y);
        let neighbor_offset = 0.04;
        let neighbor = rod::<9>(neighbor_offset * Vec3::X, |t| -0.5 * t * Vec3::Y);
        let mut capped = false;
        for guide in 0..32 {
            for rank in 0..FOLLOWERS_PER_GUIDE {
                let line = sampled_follower(guide, rank, &source, &neighbor, 1.0);
                let mix = line[0].0.x / neighbor_offset;
                assert!((0.3375 - 1e-6..=MAX_FOLLOWER_MIX + 1e-6).contains(&mix));
                capped |= (MAX_FOLLOWER_MIX - mix).abs() < 1e-6;
            }
        }
        assert!(capped);
    }

    #[test]
    fn only_the_tips_shift_with_phase() {
        let a = rod::<10>(Vec3::ZERO, |t| -0.5 * t * Vec3::Y);
        let b = rod::<10>(0.04 * Vec3::X, |t| -0.5 * t * Vec3::Y);
        let first = follower(43, 0, &a, &b, 0.0);
        let later = follower(43, 0, &a, &b, 2.0);
        assert_eq!(first[0], later[0]);
        for (&before, &after) in first.iter().zip(&later) {
            assert_eq!(before.y, after.y);
            if -before.y <= 0.5 * TIP_START {
                assert_eq!(before, after);
            }
            assert!(before.distance(after) <= 2.0 * TIP_SWAY + 1.0e-6);
        }
        assert!(first.last().unwrap().distance(*later.last().unwrap()) > 1.0e-5);

        let still = |phase| {
            let mut points = Vec::new();
            for_each_follower_line(43, 0, &a, &b, phase, 0.0, |_, end, _, _| points.push(end));
            points
        };
        assert_eq!(still(0.0), still(2.0));
    }
}
