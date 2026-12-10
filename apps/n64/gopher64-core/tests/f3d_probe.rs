//! Measures how much of a game's Fast3D vertex and matrix traffic repeats from
//! one video frame to the next. Needs a user-supplied ROM, so it is ignored by
//! default:
//!
//! N64_ROM="/path/game.z64" cargo test --release --test f3d_probe -- --ignored --nocapture
use std::collections::HashSet;
use std::io;

use n64_headless_core::{ControllerState, EepromStorage, Machine};

#[derive(Default)]
struct Memory(Option<Vec<u8>>);

impl EepromStorage for Memory {
    fn load(&mut self) -> io::Result<Option<Vec<u8>>> {
        Ok(self.0.clone())
    }

    fn save(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0 = Some(bytes.to_vec());
        Ok(())
    }
}

fn percent(part: u64, whole: u64) -> u64 {
    if whole == 0 { 0 } else { part * 100 / whole }
}

#[test]
#[ignore]
fn f3d_repetition() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let frames: u32 = std::env::var("N64_FRAMES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1500);
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory::default())).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    let mut commands = Vec::new();
    let mut previous_vertices = HashSet::new();
    let mut previous_matrices = HashSet::new();
    let mut ucodes = HashSet::new();
    // blocks, same blocks, bytes, same bytes, matrices, same matrices, triangles, frames
    let mut totals = [0u64; 8];
    let mut rendered = 0u32;
    println!(
        "frame tasks cmds dls tris vtxblk vtxbytes same_blk% same_bytes% mtx same_mtx% distinct_mtx rdp lines unresolved unknown trunc"
    );
    for frame_number in 0..frames {
        let pressed = (300..310).contains(&frame_number) || (600..610).contains(&frame_number);
        machine.set_player_one(ControllerState {
            buttons: if pressed { ControllerState::START } else { 0 },
            ..Default::default()
        });
        machine.run_frame(10_000_000, &mut commands).unwrap();
        let frame = machine.take_f3d_frame();
        ucodes.extend(frame.ucode.iter().copied());
        if frame.tasks == 0 {
            continue;
        }
        rendered += 1;
        let known = |block: &n64_headless_core::f3d::VertexBlock| {
            previous_vertices.contains(&(block.count, block.hash))
        };
        let bytes: u64 = frame
            .vertices
            .iter()
            .map(|block| u64::from(block.count) * 16)
            .sum();
        let same_blocks = frame.vertices.iter().filter(|block| known(block)).count() as u64;
        let same_bytes: u64 = frame
            .vertices
            .iter()
            .filter(|block| known(block))
            .map(|block| u64::from(block.count) * 16)
            .sum();
        let same_matrices = frame
            .matrices
            .iter()
            .filter(|matrix| previous_matrices.contains(&matrix.hash))
            .count() as u64;
        let blocks = frame.vertices.len() as u64;
        let matrix_count = frame.matrices.len() as u64;
        for (slot, value) in totals.iter_mut().zip([
            blocks,
            same_blocks,
            bytes,
            same_bytes,
            matrix_count,
            same_matrices,
            u64::from(frame.triangles),
            1,
        ]) {
            *slot += value;
        }
        let matrices: HashSet<_> = frame.matrices.iter().map(|matrix| matrix.hash).collect();
        if rendered % 50 == 0 {
            println!(
                "{frame_number}/{rendered} {} {} {} {} {blocks} {bytes} {} {} {matrix_count} {} {} {} {} {} {} {}",
                frame.tasks,
                frame.commands,
                frame.display_lists,
                frame.triangles,
                percent(same_blocks, blocks),
                percent(same_bytes, bytes),
                percent(same_matrices, matrix_count),
                matrices.len(),
                frame.rdp_commands,
                commands.len(),
                frame.unresolved,
                frame.unknown_opcodes,
                frame.truncated,
            );
        }
        previous_vertices = frame
            .vertices
            .iter()
            .map(|block| (block.count, block.hash))
            .collect();
        previous_matrices = matrices;
    }
    println!(
        "overall: ucodes={ucodes:x?} identical to previous frame: vertex blocks {}% of {}, vertex bytes {}%, matrices {}% of {}; triangles/frame {} over {rendered} rendered frames of {frames}",
        percent(totals[1], totals[0]),
        totals[0],
        percent(totals[3], totals[2]),
        percent(totals[5], totals[4]),
        totals[4],
        totals[6] / totals[7].max(1),
    );
}
