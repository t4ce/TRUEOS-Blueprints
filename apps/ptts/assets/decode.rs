use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::errors::Error;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::probe::Hint;

/// Decode notification assets on the build host for native stereo PCM output.
pub fn decode(path: &Path) -> Vec<u8> {
    let source = MediaSourceStream::new(
        Box::new(File::open(path).expect("open cue MP3")),
        Default::default(),
    );
    let mut hint = Hint::new();
    hint.with_extension("mp3");
    let mut options = symphonia::core::formats::FormatOptions::default();
    options.enable_gapless = true;
    let mut format = symphonia::default::get_probe()
        .format(&hint, source, &options, &Default::default())
        .expect("probe cue MP3")
        .format;
    let track = format.default_track().expect("cue track");
    let id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &Default::default())
        .expect("cue decoder");
    let mut pcm = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(error)) if error.kind() == ErrorKind::UnexpectedEof => break,
            Err(error) => panic!("{}: {error}", path.display()),
        };
        if packet.track_id() != id {
            continue;
        }
        let audio = decoder.decode(&packet).expect("decode cue MP3");
        assert_eq!(audio.spec().rate, 48_000, "cue must be 48 kHz");
        assert_eq!(audio.spec().channels.count(), 2, "cue must be stereo");
        let mut samples = SampleBuffer::<i16>::new(audio.capacity() as u64, *audio.spec());
        samples.copy_interleaved_ref(audio);
        pcm.extend(
            samples
                .samples()
                .iter()
                .flat_map(|sample| sample.to_le_bytes()),
        );
        assert!(pcm.len() <= 48_000 * 4 * 5, "cue exceeds five seconds");
    }
    assert!(!pcm.is_empty(), "empty cue");
    pcm
}
