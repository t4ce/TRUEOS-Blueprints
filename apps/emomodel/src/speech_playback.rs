#[cfg(target_os = "trueos")]
use crate::speech_mouth::{MouthShape, SpeechMouth};

const HEADER_BYTES: usize = 32;
const MAX_TEXT_BYTES: usize = 16 * 1024;
#[cfg(target_os = "trueos")]
const QUERY_SPOKEN_CHUNK: u32 = 9;
#[cfg(target_os = "trueos")]
const RETRY_NS: u64 = 1_000_000_000;

#[cfg(target_os = "trueos")]
unsafe extern "C" {
    fn trueos_cabi_http_audio_stream_v1(
        action: u32,
        stream: u64,
        data: *const u8,
        bytes: usize,
    ) -> i64;
}

#[derive(PartialEq, Eq)]
struct ChunkKey {
    stream: u64,
    start_frame: u64,
}

struct Snapshot<'a> {
    key: ChunkKey,
    elapsed_ns: u64,
    duration_ns: u64,
    text: &'a str,
}

impl<'a> Snapshot<'a> {
    fn decode(bytes: &'a [u8]) -> Option<Self> {
        let (header, text) = bytes.split_first_chunk::<HEADER_BYTES>()?;
        let &[stream, start_frame, played_frame, duration] = header.as_chunks::<8>().0 else {
            unreachable!()
        };
        let [stream, start_frame, played_frame, duration] =
            [stream, start_frame, played_frame, duration].map(u64::from_le_bytes);
        if stream == 0 || text.is_empty() || text.len() > MAX_TEXT_BYTES {
            return None;
        }
        let nanos = |frames: u64| frames.saturating_mul(1_000_000_000) / 48_000;
        Some(Self {
            key: ChunkKey {
                stream,
                start_frame,
            },
            elapsed_ns: nanos(played_frame.checked_sub(start_frame)?),
            duration_ns: nanos(duration),
            text: std::str::from_utf8(text).ok()?,
        })
    }
}

#[derive(Default)]
struct SpeechTiming {
    estimated: bool,
    anchor: Option<(u64, f64)>,
}

impl SpeechTiming {
    fn position(&mut self, elapsed_ns: u64, actual_ns: u64, estimate_ns: u64) -> u64 {
        if actual_ns == 0 {
            self.estimated = true;
            return elapsed_ns;
        }
        if std::mem::take(&mut self.estimated) && elapsed_ns < actual_ns {
            // Keep the current viseme when PTTS reports the final duration.
            // Retiming the remaining fraction takes it to close at the end of PCM.
            let progress = elapsed_ns as f64 / estimate_ns.max(1) as f64;
            if progress < 1.0 {
                self.anchor = Some((elapsed_ns, progress));
            }
        }
        let Some((origin_ns, progress)) = self.anchor else {
            return elapsed_ns;
        };
        let remaining =
            (elapsed_ns.saturating_sub(origin_ns) as f64 / (actual_ns - origin_ns) as f64).min(1.0);
        ((progress + (1.0 - progress) * remaining) * actual_ns as f64).round() as u64
    }
}

#[cfg(target_os = "trueos")]
pub(super) struct SpeechPlayback {
    buffer: Vec<u8>,
    chunk: Option<(ChunkKey, SpeechMouth, SpeechTiming)>,
    retry_after_ns: Option<u64>,
}

#[cfg(target_os = "trueos")]
impl SpeechPlayback {
    pub(super) fn new() -> Self {
        Self {
            buffer: vec![0; HEADER_BYTES + MAX_TEXT_BYTES],
            chunk: None,
            retry_after_ns: None,
        }
    }

    pub(super) fn sample(&mut self, now_ns: u64) -> Option<MouthShape> {
        if self.retry_after_ns.is_some_and(|retry| now_ns < retry) {
            return None;
        }
        let size = unsafe {
            trueos_cabi_http_audio_stream_v1(
                QUERY_SPOKEN_CHUNK,
                0,
                self.buffer.as_mut_ptr(),
                self.buffer.len(),
            )
        };
        if size < 0 {
            if self.retry_after_ns.is_none() {
                crate::greeting::report(format_args!("avatar speech playback unavailable: {size}"));
            }
            self.retry_after_ns = Some(now_ns.saturating_add(RETRY_NS));
            return None;
        }
        self.retry_after_ns = None;
        let snapshot = Snapshot::decode(self.buffer.get(..size as usize)?)?;
        if self
            .chunk
            .as_ref()
            .is_none_or(|(key, _, _)| *key != snapshot.key)
        {
            self.chunk = Some((
                snapshot.key,
                SpeechMouth::new(snapshot.text),
                SpeechTiming::default(),
            ));
        }
        let (_, mouth, timing) = self.chunk.as_mut().expect("speech chunk loaded");
        let position = timing.position(
            snapshot.elapsed_ns,
            snapshot.duration_ns,
            mouth.estimated_duration_ns(),
        );
        Some(mouth.sample(position, snapshot.duration_ns))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_progress_excludes_the_intro_and_previous_chunks() {
        let mut bytes = [12u64, 96_000, 120_000, 48_000]
            .map(u64::to_le_bytes)
            .concat();
        assert!(Snapshot::decode(&bytes).is_none());
        bytes.extend_from_slice(b"Hello.");
        let snapshot = Snapshot::decode(&bytes).unwrap();
        assert_eq!(snapshot.key.stream, 12);
        assert_eq!(snapshot.key.start_frame, 96_000);
        assert_eq!(snapshot.elapsed_ns, 500_000_000);
        assert_eq!(snapshot.duration_ns, 1_000_000_000);
        assert_eq!(snapshot.text, "Hello.");
    }

    #[test]
    fn sealing_keeps_the_current_shape_and_retimes_the_remaining_speech() {
        let mut timing = SpeechTiming::default();
        assert_eq!(timing.position(50, 0, 100), 50);
        assert_eq!(timing.position(50, 200, 100), 100);
        assert_eq!(timing.position(125, 200, 100), 150);
        assert_eq!(timing.position(200, 200, 100), 200);
    }
}
