use std::io;

use n64_headless_core::Machine;
use trueos::{logl, vsys};

#[allow(dead_code)]
mod renderer;

const BOOT_INSTRUCTION_BUDGET: u64 = 50_000_000;
const GAME_INSTRUCTION_BUDGET: u64 = 100_000_000;

fn main() {
    if let Err(error) = boot() {
        logl::log(
            logl::level::ERROR,
            format_args!("n64: boot failed: {error}"),
        );
    }
}

fn boot() -> io::Result<()> {
    let rom = n64::embedded_rom()?;
    let mut machine = Machine::new(rom).map_err(io::Error::other)?;
    let instructions = machine
        .boot_to_entry(BOOT_INSTRUCTION_BUDGET)
        .map_err(io::Error::other)?;
    logl::log(
        logl::level::IMPORTANT,
        format_args!("n64: ROM reached game entry after {instructions} CPU instructions"),
    );
    let submission = machine
        .run_to_rdp(GAME_INSTRUCTION_BUDGET)
        .map_err(io::Error::other)?;
    logl::log(
        logl::level::IMPORTANT,
        format_args!(
            "n64: first RDP submission after {} game CPU instructions: {:#x}..{:#x} xbus={}; paused",
            submission.instructions, submission.start, submission.end, submission.xbus
        ),
    );
    loop {
        std::hint::black_box(&machine);
        vsys::sleep_ms(1000);
    }
}
