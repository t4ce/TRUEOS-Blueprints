use super::saiyajin_pose::SoftRng;

const SECOND_NS: u64 = 1_000_000_000;
const WIND_GUST_DURATION_NS: u64 = SECOND_NS;
const PULSES_PER_SECOND: u64 = 3;
const OPENING_PULSES: u64 = 4;
const OPENING_GUST_DURATION_NS: u64 = OPENING_PULSES * SECOND_NS / PULSES_PER_SECOND;
const MIN_CALM_NS: u64 = 500_000_000;
const MAX_CALM_NS: u64 = 1_000_000_000;

pub(super) struct WindGusts {
    rng: SoftRng,
    started_ns: u64,
    period_ns: u64,
}

impl WindGusts {
    pub(super) fn new(seed: u64) -> Self {
        let mut rng = SoftRng::new(seed);
        let period_ns = OPENING_GUST_DURATION_NS + calm_duration_ns(&mut rng);
        Self {
            rng,
            started_ns: 0,
            period_ns,
        }
    }

    pub(super) fn sample(&mut self, elapsed_ns: u64) -> f32 {
        while self.phase_ns(elapsed_ns) >= self.period_ns {
            self.started_ns += self.period_ns;
            self.period_ns = WIND_GUST_DURATION_NS + calm_duration_ns(&mut self.rng);
        }
        let (duration_ns, strength) = if self.started_ns == 0 {
            (OPENING_GUST_DURATION_NS, 2.0)
        } else {
            (WIND_GUST_DURATION_NS, 1.0)
        };
        strength * gust_strength(self.phase_ns(elapsed_ns), duration_ns)
    }

    fn phase_ns(&self, elapsed_ns: u64) -> u64 {
        elapsed_ns.saturating_sub(self.started_ns)
    }
}

fn calm_duration_ns(rng: &mut SoftRng) -> u64 {
    MIN_CALM_NS + (rng.unit() * (MAX_CALM_NS - MIN_CALM_NS) as f64) as u64
}

fn gust_strength(phase_ns: u64, duration_ns: u64) -> f32 {
    if phase_ns >= duration_ns {
        return 0.0;
    }
    let pulse_ns = phase_ns * PULSES_PER_SECOND % SECOND_NS;
    let phase = pulse_ns as f32 / SECOND_NS as f32;
    0.5 - 0.5 * (std::f32::consts::TAU * phase).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gust_has_three_pulses_in_one_second() {
        for pulse in 0..PULSES_PER_SECOND {
            let start = pulse * SECOND_NS / PULSES_PER_SECOND;
            let peak = (2 * pulse + 1) * SECOND_NS / (2 * PULSES_PER_SECOND);
            assert!(gust_strength(start, WIND_GUST_DURATION_NS).abs() < 1e-6);
            assert!((gust_strength(peak, WIND_GUST_DURATION_NS) - 1.0).abs() < 1e-6);
        }
        assert_eq!(
            gust_strength(WIND_GUST_DURATION_NS, WIND_GUST_DURATION_NS),
            0.0
        );
    }

    #[test]
    fn only_the_opening_gust_is_longer_and_twice_as_strong() {
        let mut gusts = WindGusts::new(123);
        for pulse in 0..OPENING_PULSES {
            let start = pulse * SECOND_NS / PULSES_PER_SECOND;
            let peak = (2 * pulse + 1) * SECOND_NS / (2 * PULSES_PER_SECOND);
            assert!(gusts.sample(start).abs() < 1e-6);
            assert!((gusts.sample(peak) - 2.0).abs() < 1e-6);
        }
        assert!(gusts.sample(OPENING_GUST_DURATION_NS - 10_000_000) < 0.03);
        assert_eq!(gusts.sample(OPENING_GUST_DURATION_NS), 0.0);

        let regular_start_ns = gusts.period_ns;
        assert!((gusts.sample(regular_start_ns + SECOND_NS / 6) - 1.0).abs() < 1e-6);
        assert_eq!(gusts.sample(regular_start_ns + WIND_GUST_DURATION_NS), 0.0);
    }

    #[test]
    fn randomized_calm_intervals_survive_skipped_frames() {
        let seed = 0x7ab8_64e1_0f43_e2c5;
        let mut sampled = WindGusts::new(seed);
        let mut calm = [0; 6];
        let mut elapsed_ns = 0;
        for (index, calm_ns) in calm.iter_mut().enumerate() {
            let active_ns = if index == 0 {
                OPENING_GUST_DURATION_NS
            } else {
                WIND_GUST_DURATION_NS
            };
            *calm_ns = sampled.period_ns - active_ns;
            assert!((MIN_CALM_NS..MAX_CALM_NS).contains(calm_ns));
            assert_eq!(sampled.sample(elapsed_ns + sampled.period_ns - 1), 0.0);
            elapsed_ns += sampled.period_ns;
            assert_eq!(sampled.sample(elapsed_ns), 0.0);
            assert_eq!(sampled.phase_ns(elapsed_ns), 0);
        }
        assert!(calm.windows(2).any(|pair| pair[0] != pair[1]));

        let mut skipped = WindGusts::new(seed);
        let delayed_strength = skipped.sample(elapsed_ns + 125_000_000);
        assert_eq!(delayed_strength, sampled.sample(elapsed_ns + 125_000_000));
        assert_eq!(skipped.phase_ns(elapsed_ns + 125_000_000), 125_000_000);
        assert_eq!(skipped.period_ns, sampled.period_ns);
    }
}
