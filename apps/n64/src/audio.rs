use std::io;

use n64_headless_core::AudioChunk;

const OUTPUT_RATE: u64 = 48_000;
const MAX_APPEND: usize = 64 * 1024;
const SEGMENT_BYTES: usize = OUTPUT_RATE as usize * 4 * 10;
const MAX_PENDING: usize = OUTPUT_RATE as usize * 4;
const IDLE_NS: u64 = 4_000_000_000;

#[derive(Default)]
struct Resampler {
    rate: u64,
    previous: Option<[i16; 2]>,
    phase: u64,
}

impl Resampler {
    fn append(&mut self, chunk: &AudioChunk, output: &mut Vec<u8>) -> io::Result<()> {
        if !(8_000..=192_000).contains(&chunk.sample_rate) {
            return Err(io::Error::other("unsupported N64 audio sample rate"));
        }
        if self.rate != chunk.sample_rate {
            self.rate = chunk.sample_rate;
            self.previous = None;
            self.phase = 0;
        }
        for &current in &chunk.samples {
            if let Some(previous) = self.previous {
                while self.phase < OUTPUT_RATE {
                    if output.len() + 4 > MAX_PENDING {
                        return Err(io::Error::other("audio output backlog exceeds one second"));
                    }
                    for channel in 0..2 {
                        let start = i64::from(previous[channel]);
                        let delta = i64::from(current[channel]) - start;
                        let value = start + delta * self.phase as i64 / OUTPUT_RATE as i64;
                        output.extend_from_slice(&(value as i16).to_le_bytes());
                    }
                    self.phase += self.rate;
                }
                self.phase -= OUTPUT_RATE;
            }
            self.previous = Some(current);
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Output {
    resampler: Resampler,
    token: Option<u64>,
    draining: Option<u64>,
    written: usize,
    last_write_ns: u64,
    pcm: Vec<u8>,
}

impl Output {
    pub fn submit(&mut self, chunks: &[AudioChunk], now_ns: u64) -> io::Result<()> {
        for chunk in chunks {
            self.resampler.append(chunk, &mut self.pcm)?;
        }
        if self.pcm.len() > MAX_PENDING {
            return Err(io::Error::other("audio output backlog exceeds one second"));
        }
        if self.pcm.is_empty() {
            return Ok(());
        }
        if self.token.is_some() && now_ns.saturating_sub(self.last_write_ns) >= IDLE_NS {
            self.reset_stream()?;
        }
        let mut offset = 0;
        while offset < self.pcm.len() {
            if self.token.is_none() {
                if let Some(token) = self.draining {
                    match audio_call(4, token, &[]) {
                        0 => self.draining = None,
                        1 => break,
                        status => {
                            return Err(io::Error::other(format!(
                                "audio stream status failed ({status})"
                            )));
                        }
                    }
                }
                let mut status = audio_call(5, 0, &[]);
                if status == -22 {
                    status = audio_call(0, 0, &[]);
                }
                if status <= 0 {
                    return Err(io::Error::other(format!(
                        "audio stream open failed ({status})"
                    )));
                }
                self.token = Some(status as u64);
                self.written = 0;
            }
            let token = self.token.expect("audio stream open");
            let count = (self.pcm.len() - offset)
                .min(MAX_APPEND)
                .min(SEGMENT_BYTES - self.written);
            let status = audio_call(1, token, &self.pcm[offset..offset + count]);
            if status != 0 {
                return Err(io::Error::other(format!(
                    "audio stream write failed ({status})"
                )));
            }
            self.written += count;
            self.last_write_ns = now_ns;
            offset += count;
            if self.written == SEGMENT_BYTES {
                let status = audio_call(2, token, &[]);
                if status != 0 {
                    return Err(io::Error::other(format!(
                        "audio stream finish failed ({status})"
                    )));
                }
                self.token = None;
                self.draining = Some(token);
                self.written = 0;
            }
        }
        self.pcm.drain(..offset);
        Ok(())
    }

    fn reset_stream(&mut self) -> io::Result<()> {
        if let Some(token) = self.token.take() {
            let status = audio_call(3, token, &[]);
            if status != 0 && status != -2 {
                return Err(io::Error::other(format!(
                    "audio stream abort failed ({status})"
                )));
            }
        }
        self.written = 0;
        Ok(())
    }

    pub fn reset(&mut self) -> io::Result<()> {
        self.resampler = Resampler::default();
        self.pcm.clear();
        self.draining = None;
        self.reset_stream()
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if let Err(error) = self.reset_stream() {
            #[cfg(target_os = "trueos")]
            trueos::logl::log(trueos::logl::level::ERROR, format_args!("n64: {error}"));
            #[cfg(not(target_os = "trueos"))]
            eprintln!("n64: {error}");
        }
    }
}

#[cfg(all(target_os = "trueos", not(test)))]
fn audio_call(action: u32, token: u64, pcm: &[u8]) -> i64 {
    unsafe extern "C" {
        fn trueos_cabi_http_audio_stream_v1(
            action: u32,
            stream: u64,
            pcm_ptr: *const u8,
            pcm_bytes: usize,
        ) -> i64;
    }
    let ptr = if pcm.is_empty() {
        std::ptr::null()
    } else {
        pcm.as_ptr()
    };
    unsafe { trueos_cabi_http_audio_stream_v1(action, token, ptr, pcm.len()) }
}

#[cfg(all(not(target_os = "trueos"), not(test)))]
fn audio_call(_action: u32, _token: u64, _pcm: &[u8]) -> i64 {
    -19
}

#[cfg(test)]
fn audio_call(action: u32, _token: u64, pcm: &[u8]) -> i64 {
    tests::CALLS.with(|calls| calls.borrow_mut().push((action, pcm.len())));
    match action {
        0 | 5 => tests::OPEN_STATUS.with(|status| status.get()),
        4 => tests::DRAINING.with(|draining| i64::from(draining.get())),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    thread_local! {
        pub(super) static CALLS: RefCell<Vec<(u32, usize)>> = const { RefCell::new(Vec::new()) };
        pub(super) static DRAINING: Cell<bool> = const { Cell::new(false) };
        pub(super) static OPEN_STATUS: Cell<i64> = const { Cell::new(1) };
    }

    fn chunk(rate: u64, samples: &[[i16; 2]]) -> AudioChunk {
        AudioChunk {
            sample_rate: rate,
            samples: samples.to_vec(),
        }
    }

    #[test]
    fn resampling_preserves_stereo_and_chunk_boundaries() {
        let input = [[0, 1000], [3000, -2000], [6000, -5000], [9000, -8000]];
        let mut combined = Vec::new();
        Resampler::default()
            .append(&chunk(32_000, &input), &mut combined)
            .unwrap();
        let mut separate = Vec::new();
        let mut resampler = Resampler::default();
        resampler
            .append(&chunk(32_000, &input[..2]), &mut separate)
            .unwrap();
        resampler
            .append(&chunk(32_000, &input[2..]), &mut separate)
            .unwrap();
        assert_eq!(combined, separate);
        let samples: Vec<i16> = combined
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(
            samples,
            [0, 1000, 2000, -1000, 4000, -3000, 6000, -5000, 8000, -7000]
        );
    }

    #[test]
    fn resampler_downsamples_and_restarts_at_rate_change() {
        let mut resampler = Resampler::default();
        let mut output = Vec::new();
        resampler
            .append(
                &chunk(96_000, &[[1, -1], [2, -2], [3, -3], [4, -4]]),
                &mut output,
            )
            .unwrap();
        assert_eq!(output, [1, 0, 255, 255, 3, 0, 253, 255]);
        output.clear();
        resampler
            .append(&chunk(48_000, &[[10, -10], [20, -20]]), &mut output)
            .unwrap();
        assert_eq!(output, [10, 0, 246, 255]);
        assert!(resampler.append(&chunk(0, &[[0, 0]]), &mut output).is_err());
    }

    #[test]
    fn stream_rollover_waits_for_previous_segment() {
        CALLS.with(|calls| calls.borrow_mut().clear());
        DRAINING.with(|draining| draining.set(true));
        let mut output = Output::default();
        let frames = vec![[100, -100]; 48_001];
        for index in 0..10 {
            let samples = if index == 0 {
                &frames[..]
            } else {
                &frames[1..]
            };
            output
                .submit(&[chunk(48_000, samples)], index * 1_000_000_000)
                .unwrap();
        }
        output
            .submit(&[chunk(48_000, &[[100, -100]; 100])], 10_000_000_000)
            .unwrap();
        assert_eq!(output.pcm.len(), 400);
        CALLS.with(|calls| {
            let calls = calls.borrow();
            assert_eq!(calls.iter().filter(|(action, _)| *action == 5).count(), 1);
            assert_eq!(calls.iter().filter(|(action, _)| *action == 2).count(), 1);
            assert!(
                calls
                    .iter()
                    .filter(|(action, _)| *action == 1)
                    .all(|(_, size)| *size <= MAX_APPEND && size % 4 == 0)
            );
        });
        DRAINING.with(|draining| draining.set(false));
        output.submit(&[], 10_100_000_000).unwrap();
        assert!(output.pcm.is_empty());
        CALLS.with(|calls| {
            assert_eq!(
                calls
                    .borrow()
                    .iter()
                    .filter(|(action, _)| *action == 5)
                    .count(),
                2
            )
        });
    }

    #[test]
    fn reports_busy_sink_and_can_retry() {
        OPEN_STATUS.with(|status| status.set(-16));
        let mut output = Output::default();
        let samples = chunk(48_000, &[[1, 2], [3, 4]]);
        assert!(
            output
                .submit(&[samples], 0)
                .unwrap_err()
                .to_string()
                .contains("-16")
        );
        output.reset().unwrap();
        OPEN_STATUS.with(|status| status.set(1));
        output
            .submit(&[chunk(48_000, &[[1, 2], [3, 4]])], 1)
            .unwrap();
        assert!(output.token.is_some());
    }
}
