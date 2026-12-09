const REPORT_INTERVAL_NS: u64 = 5_000_000_000;

#[derive(Clone, Copy, Default)]
pub struct Times {
    pub input: u64,
    pub emulation: u64,
    pub audio: u64,
    pub composition: u64,
    pub geometry: u64,
    pub upload: u64,
    pub submit: u64,
    pub publish: u64,
    pub active: u64,
    pub sleep: u64,
}

impl Times {
    fn add(&mut self, other: Self) {
        self.input += other.input;
        self.emulation += other.emulation;
        self.audio += other.audio;
        self.composition += other.composition;
        self.geometry += other.geometry;
        self.upload += other.upload;
        self.submit += other.submit;
        self.publish += other.publish;
        self.active += other.active;
        self.sleep += other.sleep;
    }

    fn average_us(self, frames: u64) -> Self {
        let average = |ns: u64| ns / frames / 1_000;
        Self {
            input: average(self.input),
            emulation: average(self.emulation),
            audio: average(self.audio),
            composition: average(self.composition),
            geometry: average(self.geometry),
            upload: average(self.upload),
            submit: average(self.submit),
            publish: average(self.publish),
            active: average(self.active),
            sleep: average(self.sleep),
        }
    }
}

pub struct Report {
    pub frames: u64,
    pub window_ms: u64,
    pub fps_tenths: u64,
    pub avg_us: Times,
    pub max_active_ms: u64,
    pub avg_lines: u64,
    pub max_lines: u64,
    pub avg_instructions: u64,
}

pub struct Budget {
    started: u64,
    frames: u64,
    times: Times,
    max_active: u64,
    lines: u64,
    max_lines: u64,
    instructions: u64,
}

impl Budget {
    pub fn new(started: u64) -> Self {
        Self {
            started,
            frames: 0,
            times: Times::default(),
            max_active: 0,
            lines: 0,
            max_lines: 0,
            instructions: 0,
        }
    }

    pub fn record(&mut self, times: Times, lines: usize, instructions: u64) {
        self.frames += 1;
        self.times.add(times);
        self.max_active = self.max_active.max(times.active);
        self.lines += lines as u64;
        self.max_lines = self.max_lines.max(lines as u64);
        self.instructions += instructions;
    }

    pub fn report(&self, now: u64) -> Option<Report> {
        let elapsed = now.saturating_sub(self.started);
        if self.frames == 0 || elapsed < REPORT_INTERVAL_NS {
            return None;
        }
        Some(Report {
            frames: self.frames,
            window_ms: elapsed / 1_000_000,
            fps_tenths: ((u128::from(self.frames) * 10_000_000_000) / u128::from(elapsed)) as u64,
            avg_us: self.times.average_us(self.frames),
            max_active_ms: self.max_active / 1_000_000,
            avg_lines: self.lines / self.frames,
            max_lines: self.max_lines,
            avg_instructions: self.instructions / self.frames,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_all_frames_and_wall_clock_cadence() {
        let mut budget = Budget::new(0);
        assert!(budget.report(5_000_000_000).is_none());
        budget.record(
            Times {
                emulation: 12_000_000,
                active: 20_000_000,
                sleep: 3_000_000,
                ..Times::default()
            },
            100,
            1_000,
        );
        budget.record(
            Times {
                emulation: 18_000_000,
                active: 30_000_000,
                sleep: 5_000_000,
                ..Times::default()
            },
            300,
            3_000,
        );
        assert!(budget.report(4_999_999_999).is_none());
        let report = budget.report(5_000_000_000).unwrap();
        assert_eq!(
            (report.frames, report.window_ms, report.fps_tenths),
            (2, 5000, 4)
        );
        assert_eq!(
            (
                report.avg_us.emulation,
                report.avg_us.active,
                report.avg_us.sleep
            ),
            (15_000, 25_000, 4_000)
        );
        assert_eq!(
            (report.max_active_ms, report.avg_lines, report.max_lines),
            (30, 200, 300)
        );
        assert_eq!(report.avg_instructions, 2_000);
    }
}
