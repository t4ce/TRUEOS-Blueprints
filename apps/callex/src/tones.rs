//! Call boundary sounds prepared from the existing PTTS notification assets.

pub(crate) use ptts_cue_assets::DONE as STOP;
pub(crate) use ptts_cue_assets::STARTTALK as START;

#[cfg(test)]
mod tests {
    use super::{START, STOP};

    #[test]
    fn tones_are_distinct_bounded_stereo_pcm() {
        const FRAME_BYTES: usize = 2 * size_of::<i16>();
        for (pcm, frames) in [(START, 48_000), (STOP, 38_400)] {
            assert_eq!(pcm.len(), frames * FRAME_BYTES);
            let peak = pcm
                .chunks_exact(size_of::<i16>())
                .map(|pair| i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs())
                .max()
                .unwrap();
            assert!(peak > 4_000);
            let final_frame = &pcm[pcm.len() - FRAME_BYTES..];
            for pair in final_frame.chunks_exact(size_of::<i16>()) {
                assert!(i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs() < 260);
            }
        }
        assert_ne!(&START[..STOP.len()], STOP);
    }
}
