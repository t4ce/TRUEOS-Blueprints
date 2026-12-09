#![allow(dead_code, unused_imports)]

mod device;
mod savestates {}
mod ui;

use std::io;

pub const DEFAULT_OUTLINE_COLOR: u32 = u32::from_le_bytes([215, 215, 215, 255]);

#[derive(Clone, Debug)]
pub enum RdpCommand {
    ColorImage { address: u32, width: u32, size: u32 },
    DepthImage { address: u32 },
    Scissor { words: [u32; 2] },
    OtherModes { word: u32 },
    FillRectangle { words: [u32; 2] },
    Triangle { words: [u32; 8], color: u32 },
}

#[derive(Clone, Copy, Debug)]
pub struct Scanout {
    pub origin: u32,
    pub pixel_size: u32,
    pub source_extent: Option<[f32; 2]>,
}

pub trait EepromStorage {
    fn load(&mut self) -> io::Result<Option<Vec<u8>>>;
    fn save(&mut self, bytes: &[u8]) -> io::Result<()>;
}

pub struct Machine {
    device: Box<device::Device>,
    entry: u64,
}

impl Machine {
    pub fn new(rom: &[u8]) -> Result<Self, &'static str> {
        if rom.len() < 0x1000 || rom[..4] != [0x80, 0x37, 0x12, 0x40] {
            return Err("invalid N64 ROM");
        }

        if !std::is_x86_feature_detected!("ssse3") || !std::is_x86_feature_detected!("sse4.1") {
            return Err("Gopher64 RSP requires SSSE3 and SSE4.1");
        }
        let save_type = if &rom[0x3c..0x3e] == b"ED" {
            match rom[0x3f] >> 4 {
                0 => None,
                1 => Some(ui::storage::SaveTypes::Eeprom4k),
                2 => Some(ui::storage::SaveTypes::Eeprom16k),
                _ => return Err("unsupported cartridge save type"),
            }
        } else if &rom[0x3b..0x3e] == b"NSM" {
            Some(ui::storage::SaveTypes::Eeprom4k)
        } else {
            return Err("unsupported cartridge save type");
        };
        if std::str::from_utf8(&rom[0x3b..0x3e]).is_err() {
            return Err("invalid cartridge identifier");
        }
        let entry = u32::from_be_bytes(rom[8..12].try_into().unwrap()) as i32 as i64 as u64;
        let mut device = device::Device::new(false);
        device::cart::rom::init(&mut device, rom);
        if let Some(save_type) = save_type {
            device.ui.storage.save_type.push(save_type);
        }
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

    pub fn with_eeprom_storage(
        rom: &[u8],
        mut storage: Box<dyn EepromStorage>,
    ) -> io::Result<Self> {
        let mut machine = Self::new(rom).map_err(io::Error::other)?;
        if let Some(mut bytes) = storage.load()? {
            if !matches!(bytes.len(), 512 | device::cart::EEPROM_MAX_SIZE) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid EEPROM save length: {}", bytes.len()),
                ));
            }
            bytes.resize(device::cart::EEPROM_MAX_SIZE, 0xff);
            machine.device.ui.storage.saves.eeprom.data = bytes;
        }
        machine.device.ui.storage.eeprom_backend = Some(storage);
        Ok(machine)
    }

    fn check_storage(&self) -> io::Result<()> {
        if let Some(error) = &self.device.ui.storage.error {
            return Err(io::Error::other(format!("cartridge save failed: {error}")));
        }
        Ok(())
    }

    fn check_rdp(&self) -> io::Result<()> {
        if let Some(error) = &self.device.rdp.error {
            return Err(io::Error::other(format!("RDP command failed: {error}")));
        }
        Ok(())
    }

    pub fn boot_to_entry(&mut self, budget: u64) -> io::Result<u64> {
        self.check_storage()?;
        let (reached, steps) = device::cpu::run_until(&mut self.device, Some(self.entry), budget);
        self.check_storage()?;
        self.check_rdp()?;
        if reached {
            Ok(steps)
        } else {
            Err(io::Error::other(
                "ROM entry was not reached within instruction budget",
            ))
        }
    }

    pub fn run_frame(
        &mut self,
        budget: u64,
        commands: &mut Vec<RdpCommand>,
    ) -> io::Result<(u64, Scanout)> {
        self.check_storage()?;
        self.check_rdp()?;
        self.device.capture_frames = true;
        self.device.frame_ready = false;
        let (_, instructions) = device::cpu::run_until(&mut self.device, None, budget);
        self.check_storage()?;
        self.check_rdp()?;
        if !self.device.frame_ready {
            return Err(io::Error::other(
                "frame not reached before CPU stopped or instruction budget expired",
            ));
        }
        commands.clear();
        std::mem::swap(commands, &mut self.device.rdp.frame_commands);
        Ok((instructions, device::vi::scanout(&self.device)))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct MemoryStorage {
        bytes: Rc<RefCell<Option<Vec<u8>>>>,
        fail_save: bool,
    }

    impl EepromStorage for MemoryStorage {
        fn load(&mut self) -> io::Result<Option<Vec<u8>>> {
            Ok(self.bytes.borrow().clone())
        }

        fn save(&mut self, bytes: &[u8]) -> io::Result<()> {
            if self.fail_save {
                return Err(io::Error::other("write denied"));
            }
            *self.bytes.borrow_mut() = Some(bytes.to_vec());
            Ok(())
        }
    }

    fn cartridge_write(machine: &mut Machine) {
        let command = [5, 1, 1, 2, 3, 4, 5, 6, 7, 8];
        let mut reply = [0];
        assert!(device::cart::process(&mut machine.device, 4, &command, &mut reply).is_ok());
    }

    #[test]
    fn eeprom_write_persists_and_loads_for_next_machine() {
        let rom = include_bytes!("../../assets/gamejam2024.z64");
        let bytes = Rc::new(RefCell::new(None));
        let backend = || {
            Box::new(MemoryStorage {
                bytes: bytes.clone(),
                fail_save: false,
            })
        };
        let mut machine = Machine::with_eeprom_storage(rom, backend()).unwrap();
        assert_eq!(
            &machine.device.ui.storage.saves.eeprom.data[8..16],
            &[0xff; 8]
        );
        cartridge_write(&mut machine);
        assert_eq!(
            bytes.borrow().as_ref().unwrap().len(),
            device::cart::EEPROM_MAX_SIZE
        );
        drop(machine);
        let restored = Machine::with_eeprom_storage(rom, backend()).unwrap();
        assert_eq!(
            &restored.device.ui.storage.saves.eeprom.data[8..16],
            &[1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    #[test]
    fn invalid_save_and_write_errors_are_reported() {
        let rom = include_bytes!("../../assets/gamejam2024.z64");
        let bytes = Rc::new(RefCell::new(Some(vec![0; 7])));
        let backend = Box::new(MemoryStorage {
            bytes: bytes.clone(),
            fail_save: false,
        });
        assert_eq!(
            Machine::with_eeprom_storage(rom, backend)
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::InvalidData
        );
        *bytes.borrow_mut() = Some(vec![0x42; 512]);
        let backend = Box::new(MemoryStorage {
            bytes,
            fail_save: true,
        });
        let mut machine = Machine::with_eeprom_storage(rom, backend).unwrap();
        assert_eq!(machine.device.ui.storage.saves.eeprom.data[512], 0xff);
        cartridge_write(&mut machine);
        assert!(
            machine
                .boot_to_entry(1)
                .unwrap_err()
                .to_string()
                .contains("write denied")
        );
        assert!(machine.device.ui.storage.saves.eeprom.write_pending);
    }

    #[test]
    fn cartridge_selection_accepts_nsm_and_explicit_eeprom_headers() {
        let mut rom = include_bytes!("../../assets/gamejam2024.z64").to_vec();
        rom[0x3b..0x3e].copy_from_slice(b"NSM");
        let machine = Machine::new(&rom).unwrap();
        assert!(
            machine
                .device
                .ui
                .storage
                .save_type
                .contains(&ui::storage::SaveTypes::Eeprom4k)
        );
        rom[0x3c..0x3e].copy_from_slice(b"ED");
        rom[0x3f] = 0x20;
        let machine = Machine::new(&rom).unwrap();
        assert!(
            machine
                .device
                .ui
                .storage
                .save_type
                .contains(&ui::storage::SaveTypes::Eeprom16k)
        );
        rom[0x3f] = 0x30;
        assert_eq!(
            Machine::new(&rom).err(),
            Some("unsupported cartridge save type")
        );
    }
}
