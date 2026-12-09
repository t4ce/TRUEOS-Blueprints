#![allow(dead_code, unused_imports)]

mod device;
mod savestates {}
mod ui;

pub struct Machine {
    device: Box<device::Device>,
    entry: u64,
}

#[derive(Debug)]
pub struct RdpSubmission {
    pub instructions: u64,
    pub start: u32,
    pub end: u32,
    pub xbus: bool,
}

impl Machine {
    pub fn new(rom: &[u8]) -> Result<Self, &'static str> {
        if rom.len() < 0x1000 || rom[..4] != [0x80, 0x37, 0x12, 0x40] {
            return Err("invalid N64 ROM");
        }
        if !std::is_x86_feature_detected!("ssse3") || !std::is_x86_feature_detected!("sse4.1") {
            return Err("Gopher64 RSP requires SSSE3 and SSE4.1");
        }
        if &rom[0x3c..0x3e] != b"ED" || rom[0x3f] >> 4 != 1 {
            return Err("unsupported cartridge save type");
        }
        let entry = u32::from_be_bytes(rom[8..12].try_into().unwrap()) as i32 as i64 as u64;
        let mut device = device::Device::new(false);
        device::cart::rom::init(&mut device, rom);
        device
            .ui
            .storage
            .save_type
            .push(ui::storage::SaveTypes::Eeprom4k);
        device::cart::format_eeprom(&mut device);
        device::rdram::init(&mut device);
        device::mi::init(&mut device);
        device::pif::init(&mut device);
        device::memory::init(&mut device);
        device::cache::init(&mut device);
        device::rsp_interface::init(&mut device);
        device::rdp::init(&mut device);
        device::cpu::init(&mut device);
        device::vi::init(&mut device);
        Ok(Self { device, entry })
    }

    pub fn boot_to_entry(&mut self, budget: u64) -> Result<u64, &'static str> {
        let (reached, steps) = device::cpu::run_until(&mut self.device, Some(self.entry), budget);
        if reached {
            Ok(steps)
        } else if self.device.rdp_requested {
            Err("RDP command requested before ROM entry")
        } else {
            Err("ROM entry was not reached within instruction budget")
        }
    }

    pub fn run_to_rdp(&mut self, budget: u64) -> Result<RdpSubmission, &'static str> {
        if self.device.rdp_requested {
            return Err("RDP submission is already pending");
        }
        let (_, instructions) = device::cpu::run_until(&mut self.device, None, budget);
        if !self.device.rdp_requested {
            return Err("no RDP submission before CPU stopped or instruction budget expired");
        }
        let (start, end, xbus) = device::rdp::pending_range(&self.device);
        Ok(RdpSubmission {
            instructions,
            start,
            end,
            xbus,
        })
    }

    pub fn program_counter(&self) -> u64 {
        self.device.cpu.pc
    }

    pub fn read_rdram_byte(&self, address: usize) -> Option<u8> {
        self.device
            .rdram
            .mem
            .get(address ^ self.device.byte_swap)
            .copied()
    }
}
