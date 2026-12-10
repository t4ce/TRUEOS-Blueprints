use std::io;

use sha2::{Digest, Sha256};

pub mod atlas;
pub mod audio;
#[cfg(test)]
mod bindings_config;
pub mod compositor;
pub mod controls;
mod edge_geometry;
#[cfg(test)]
mod growth_probe;
#[cfg(test)]
mod hle_probe;
pub mod perf;
pub mod probe;
pub mod roms;
pub mod storage;

pub fn embedded_rom() -> io::Result<&'static [u8]> {
    let rom = &include_bytes!("../assets/gamejam2024.z64")[..];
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
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid big-endian N64 ROM",
        ));
    }
    if Sha256::digest(rom).as_slice() != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "embedded homebrew ROM hash mismatch",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use n64_headless_core::Machine;

    #[test]
    fn embedded_rom_is_the_homebrew_cartridge() {
        let rom = embedded_rom().unwrap();
        assert_eq!(&rom[0x20..0x34], b"N64BREW GAMEJAM 2024");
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

    #[test]
    fn homebrew_boot_reaches_loaded_game_code() {
        let rom = embedded_rom().unwrap();
        let mut machine = Machine::new(rom).unwrap();
        let instructions = machine.boot_to_entry(50_000_000).unwrap();

        assert!(instructions > 0);
        assert_eq!(machine.program_counter(), 0xffff_ffff_8000_0400);
        for (offset, expected) in rom[0x2072..0x20b2].iter().enumerate() {
            assert_eq!(machine.read_rdram_byte(0x400 + offset), Some(*expected));
        }
    }

    #[test]
    fn rejects_invalid_cartridge_and_bounds_boot() {
        assert!(Machine::new(&[]).is_err());
        let mut machine = Machine::new(embedded_rom().unwrap()).unwrap();
        assert!(machine.boot_to_entry(0).is_err());
    }

    #[test]
    fn homebrew_runs_live_frames_to_triangle_commands() {
        let mut machine = Machine::new(embedded_rom().unwrap()).unwrap();
        machine.boot_to_entry(50_000_000).unwrap();
        let mut commands = Vec::new();
        let mut compositor = compositor::Compositor::default();
        assert!(machine.run_frame(0, &mut commands).is_err());
        let mut frames_with_triangles = 0;
        let mut total_edges = 0;
        let mut colored_edges = 0;
        let mut max_color_runs = 0;
        for frame in 0..1800 {
            let (instructions, scanout) = machine.run_frame(10_000_000, &mut commands).unwrap();
            assert!(instructions > 0);
            compositor.apply(&commands).unwrap();
            let lines = compositor.scanout(scanout);
            colored_edges += lines
                .iter()
                .filter(|line| line.color != n64_headless_core::DEFAULT_OUTLINE_COLOR)
                .count();
            let runs = usize::from(!lines.is_empty())
                + lines
                    .windows(2)
                    .filter(|pair| pair[0].color != pair[1].color)
                    .count();
            max_color_runs = max_color_runs.max(runs);
            if !lines.is_empty() {
                if frames_with_triangles == 0 {
                    eprintln!("first live triangles in frame {frame}: {}", lines.len());
                }
                frames_with_triangles += 1;
                total_edges += lines.len();
            }
        }
        eprintln!(
            "live frames with triangles: {frames_with_triangles}, edges: {total_edges}, \
             colored edges: {colored_edges}, max ordered color runs: {max_color_runs}"
        );
        assert!(frames_with_triangles > 1);
        assert!(colored_edges > 0);
    }
}
