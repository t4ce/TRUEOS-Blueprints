use std::io::{self, Read};

use lz4_flex::frame::FrameDecoder;
use sha2::{Digest, Sha256};

#[path = "../../src/edge_lines.rs"]
pub mod edge_lines;
#[path = "../../src/synthetic.rs"]
pub mod synthetic;

const TRACE: &[u8] = include_bytes!("../../assets/homebrew-120.rdpdump.lz4");
const TRIANGLE_WORDS: [usize; 8] = [8, 12, 24, 28, 24, 28, 40, 44];

pub fn embedded_rom() -> io::Result<&'static [u8]> {
    let rom = &include_bytes!("../../assets/gamejam2024.z64")[..];
    validate_rom(rom)?;
    Ok(rom)
}

fn validate_rom(rom: &[u8]) -> io::Result<()> {
    let expected = [
        0x68, 0x56, 0x20, 0x62, 0x89, 0xfb, 0xfc, 0x9a, 0x79, 0xca, 0xe7, 0x3c, 0x19, 0xf5, 0x1f,
        0xec, 0x9e, 0x38, 0x3d, 0xe5, 0x50, 0xe0, 0x58, 0x55, 0x6e, 0x26, 0xde, 0xad, 0x92, 0x5c,
        0xfa, 0xe1,
    ];
    if rom.len() < 0x1000 || rom[..4] != [0x80, 0x37, 0x12, 0x40] {
        return Err(invalid("invalid big-endian N64 ROM"));
    }
    if Sha256::digest(rom).as_slice() != expected {
        return Err(invalid("embedded homebrew ROM hash mismatch"));
    }
    Ok(())
}

pub fn embedded_trace() -> io::Result<Trace<FrameDecoder<&'static [u8]>>> {
    Trace::new(FrameDecoder::new(TRACE))
}

/// Append the first eight edge setup words in native GPU buffer byte order.
///
/// `words` must contain at least eight words, as all validated triangles do.
pub fn append_words(bytes: &mut Vec<u8>, words: &[u32]) {
    for word in &words[..8] {
        bytes.extend_from_slice(&word.to_ne_bytes());
    }
}

/// Read the next embedded trace frame, rewinding at EOF.
pub fn next_looping_frame(
    trace: &mut Trace<FrameDecoder<&'static [u8]>>,
    words: &mut Vec<u8>,
) -> io::Result<()> {
    words.clear();
    if trace.next_frame(|_, triangle| append_words(words, triangle))? {
        return Ok(());
    }
    *trace = embedded_trace()?;
    if trace.next_frame(|_, triangle| append_words(words, triangle))? {
        Ok(())
    } else {
        Err(invalid("trace contains no frames"))
    }
}

pub struct Trace<R> {
    input: R,
    rdram_size: u32,
    hidden_size: u32,
    ended: bool,
}

impl<R: Read> Trace<R> {
    pub fn new(mut input: R) -> io::Result<Self> {
        let mut magic = [0; 8];
        input.read_exact(&mut magic)?;
        if &magic != b"RDPDUMP2" {
            return Err(invalid("invalid RDP dump header"));
        }
        let rdram_size = read_u32(&mut input)?;
        let hidden_size = read_u32(&mut input)?;
        if !matches!(rdram_size, 0x400000 | 0x800000) || hidden_size != 0x400000 {
            return Err(invalid("invalid RDP dump memory sizes"));
        }
        Ok(Self {
            input,
            rdram_size,
            hidden_size,
            ended: false,
        })
    }

    /// Visits the raw triangle commands up to the next frame boundary.
    /// Other records are consumed, not applied as replay state.
    pub fn next_frame(&mut self, mut triangle: impl FnMut(u32, &[u32])) -> io::Result<bool> {
        if self.ended {
            return Ok(false);
        }
        loop {
            match read_u32(&mut self.input)? {
                record @ (1 | 8) => {
                    let offset = read_u32(&mut self.input)?;
                    let size = read_u32(&mut self.input)?;
                    let limit = if record == 8 {
                        self.hidden_size
                    } else {
                        self.rdram_size
                    };
                    if offset > limit || size > limit - offset {
                        return Err(invalid("RDP dump memory update out of bounds"));
                    }
                    skip(&mut self.input, size)?;
                }
                2 => {
                    let opcode = read_u32(&mut self.input)?;
                    let count = read_u32(&mut self.input)? as usize;
                    if opcode > 63 || count > 44 {
                        return Err(invalid("invalid RDP command"));
                    }
                    let mut words = [0; 44];
                    for word in &mut words[..count] {
                        *word = read_u32(&mut self.input)?;
                    }
                    if (8..=15).contains(&opcode) {
                        if count != TRIANGLE_WORDS[(opcode - 8) as usize] {
                            return Err(invalid("invalid RDP triangle length"));
                        }
                        triangle(opcode, &words[..count]);
                    }
                }
                3 => skip(&mut self.input, 8)?,
                4 => return Ok(true),
                5 | 7 | 9 => (),
                6 => {
                    let mut extra = [0; 1];
                    if self.input.read(&mut extra)? != 0 {
                        return Err(invalid("data after RDP dump EOF"));
                    }
                    self.ended = true;
                    return Ok(false);
                }
                _ => return Err(invalid("unknown RDP dump record")),
            }
        }
    }
}

fn read_u32(input: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn skip(input: &mut impl Read, mut length: u32) -> io::Result<()> {
    let mut buffer = [0; 4096];
    while length != 0 {
        let count = (length as usize).min(buffer.len());
        input.read_exact(&mut buffer[..count])?;
        length -= count as u32;
    }
    Ok(())
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_rom_is_the_homebrew_cartridge() {
        let rom = embedded_rom().unwrap();
        assert_eq!(&rom[0x20..0x34], b"N64BREW GAMEJAM 2024");
    }

    #[test]
    fn live_game_edges_build_existing_line_geometry() {
        let mut machine = n64_headless_core::Machine::new(embedded_rom().unwrap()).unwrap();
        machine.boot_to_entry(50_000_000).unwrap();
        let mut commands = Vec::new();
        let mut edges = Vec::new();
        let mut colors = Vec::new();
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        let mut ranges = Vec::new();
        for _ in 0..180 {
            machine.run_frame(10_000_000, &mut commands).unwrap();
            edges.clear();
            colors.clear();
            for command in &commands {
                if let n64_headless_core::RdpCommand::Triangle { words, color } = command {
                    append_words(&mut edges, words);
                    colors.push(*color);
                }
            }
            if !edges.is_empty() {
                let count = edge_lines::build(&edges, &mut vertices, &mut indices).unwrap();
                assert_eq!(count as usize, edges.len() / 32 * 16);
                assert!(vertices.len() > 36);
                edge_lines::color_ranges(&colors, &mut ranges).unwrap();
                assert_eq!(
                    ranges
                        .iter()
                        .map(|range| range.index_count as usize)
                        .sum::<usize>(),
                    count as usize
                );
                if colors
                    .iter()
                    .any(|color| *color != n64_headless_core::DEFAULT_OUTLINE_COLOR)
                {
                    return;
                }
            }
        }
        panic!("no shade-colored live triangles within 180 frames");
    }

    #[test]
    fn embedded_rom_validation_rejects_bad_data() {
        assert!(validate_rom(&[0x80, 0x37, 0x12, 0x40]).is_err());
        let mut rom = embedded_rom().unwrap().to_vec();
        rom[0] = 0;
        assert!(validate_rom(&rom).is_err());
        rom[0] = 0x80;
        rom[0x1000] ^= 1;
        assert!(validate_rom(&rom).is_err());
    }

    fn header() -> Vec<u8> {
        let mut bytes = b"RDPDUMP2".to_vec();
        bytes.extend_from_slice(&0x400000u32.to_le_bytes());
        bytes.extend_from_slice(&0x400000u32.to_le_bytes());
        bytes
    }

    fn word(bytes: &mut Vec<u8>, value: u32) {
        bytes.extend_from_slice(&value.to_le_bytes());
    }

    #[test]
    fn embedded_trace_scans_all_frames_and_triangles() {
        let mut trace = embedded_trace().unwrap();
        let mut frames = 0;
        let mut triangles = 0;
        while trace.next_frame(|_, _| triangles += 1).unwrap() {
            frames += 1;
        }
        assert_eq!(frames, 120);
        assert_eq!(triangles, 34_612);
        assert!(!trace.next_frame(|_, _| panic!("already ended")).unwrap());
    }

    #[test]
    fn looping_frames_restart_without_losing_or_adding_a_frame() {
        let mut trace = embedded_trace().unwrap();
        let mut words = Vec::new();
        next_looping_frame(&mut trace, &mut words).unwrap();
        let first = words.clone();
        let mut triangles = first.len() / 32;
        let mut active_frame = Vec::new();
        for frame in 1..120 {
            next_looping_frame(&mut trace, &mut words).unwrap();
            triangles += words.len() / 32;
            if frame == 57 {
                active_frame = words.clone();
            }
        }
        assert_eq!(triangles, 34_612);
        assert!(!active_frame.is_empty());
        next_looping_frame(&mut trace, &mut words).unwrap();
        assert_eq!(words, first);
        for _ in 1..=57 {
            next_looping_frame(&mut trace, &mut words).unwrap();
        }
        assert_eq!(words, active_frame);
    }

    #[test]
    fn delivers_raw_triangle_and_skips_memory_updates() {
        let mut bytes = header();
        for value in [1, 0x3ffffe, 2] {
            word(&mut bytes, value);
        }
        bytes.extend_from_slice(&[0x11, 0x22]);
        for value in [2, 8, 8, 1, 2, 3, 4, 5, 6, 7, 8, 4, 6] {
            word(&mut bytes, value);
        }
        let mut trace = Trace::new(bytes.as_slice()).unwrap();
        let mut seen = Vec::new();
        assert!(
            trace
                .next_frame(|op, words| seen.push((op, words.to_vec())))
                .unwrap()
        );
        assert_eq!(seen, vec![(8, vec![1, 2, 3, 4, 5, 6, 7, 8])]);
        assert!(
            !trace
                .next_frame(|_, _| panic!("unexpected triangle"))
                .unwrap()
        );
    }

    #[test]
    fn rejects_invalid_or_truncated_records() {
        let mut out_of_bounds = header();
        for value in [8, 0x3fffff, 2] {
            word(&mut out_of_bounds, value);
        }
        let mut trace = Trace::new(out_of_bounds.as_slice()).unwrap();
        assert_eq!(
            trace.next_frame(|_, _| {}).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let mut truncated = header();
        for value in [2, 8, 8, 0] {
            word(&mut truncated, value);
        }
        let mut trace = Trace::new(truncated.as_slice()).unwrap();
        assert_eq!(
            trace.next_frame(|_, _| {}).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
