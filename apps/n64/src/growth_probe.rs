//! Compares the Fast3D triangles each rendered frame draws with the outline
//! lines the compositor retains. Needs a user-supplied ROM, so it is ignored by
//! default:
//!
//! N64_ROM="/path/game.z64" cargo test --release --lib growth_probe -- --ignored --nocapture
use std::io;

use crate::compositor::Compositor;
use n64_headless_core::{ControllerState, EepromStorage, Machine};

struct Memory;

impl EepromStorage for Memory {
    fn load(&mut self) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn save(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }
}

#[test]
#[ignore]
fn retained_lines_against_triangles_drawn() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let frames: u32 = std::env::var("N64_FRAMES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1500);
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    let mut commands = Vec::new();
    let mut compositor = Compositor::default();
    println!("frame rdp_triangles dl_triangles retained_lines retained/3*rdp_triangles");
    let mut peak = 0;
    for frame in 0..frames {
        // Taps Start and A in turn so menus and cutscenes advance toward gameplay.
        let buttons = match frame % 80 {
            _ if frame < 300 => 0,
            0..5 => ControllerState::START,
            40..45 => ControllerState::A,
            _ => 0,
        };
        machine.set_player_one(ControllerState {
            buttons,
            ..Default::default()
        });
        let (_, scanout) = machine.run_frame(10_000_000, &mut commands).unwrap();
        let f3d = machine.take_f3d_frame();
        compositor.apply(&commands).unwrap();
        let retained = compositor.scanout(scanout).len();
        peak = peak.max(retained);
        let triangles = commands
            .iter()
            .filter(|command| matches!(command, n64_headless_core::RdpCommand::Triangle { .. }))
            .count();
        if frame % 250 == 249 {
            println!(
                "{frame} {triangles} {} {retained} {:.1}",
                f3d.triangles,
                retained as f32 / (triangles.max(1) * 3) as f32
            );
        }
    }
    println!("peak retained lines {peak}");
}
