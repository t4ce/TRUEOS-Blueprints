#![allow(dead_code, unused_imports)]

mod device;
pub mod f3d;
pub mod f3d_combiner;
pub mod f3d_geometry;
pub mod f3d_texture;
mod savestates {}
mod ui;

use std::io;

pub const DEFAULT_OUTLINE_COLOR: u32 = u32::from_le_bytes([215, 215, 215, 255]);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ControllerState {
    pub buttons: u16,
    pub stick_x: i8,
    pub stick_y: i8,
}

#[derive(Debug)]
pub struct AudioChunk {
    pub sample_rate: u64,
    pub samples: Vec<[i16; 2]>,
}

impl ControllerState {
    pub const A: u16 = 0x8000;
    pub const B: u16 = 0x4000;
    pub const Z: u16 = 0x2000;
    pub const START: u16 = 0x1000;
    pub const D_UP: u16 = 0x0800;
    pub const D_DOWN: u16 = 0x0400;
    pub const D_LEFT: u16 = 0x0200;
    pub const D_RIGHT: u16 = 0x0100;
    pub const L: u16 = 0x0020;
    pub const R: u16 = 0x0010;
    pub const C_UP: u16 = 0x0008;
    pub const C_DOWN: u16 = 0x0004;
    pub const C_LEFT: u16 = 0x0002;
    pub const C_RIGHT: u16 = 0x0001;
}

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
    pub fn set_player_one(&mut self, state: ControllerState) {
        self.device.player_one = state;
    }

    pub fn enable_audio_capture(&mut self) {
        self.device.ui.audio.capturing = true;
    }

    pub fn take_audio(&mut self, output: &mut Vec<AudioChunk>) {
        output.clear();
        std::mem::swap(output, &mut self.device.ui.audio.chunks);
        self.device.ui.audio.frames = 0;
    }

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

    fn check_audio(&self) -> io::Result<()> {
        if let Some(error) = &self.device.ui.audio.error {
            return Err(io::Error::other(format!(
                "N64 audio capture failed: {error}"
            )));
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
        self.check_audio()?;
        self.device.capture_frames = true;
        self.device.frame_ready = false;
        let (_, instructions) = device::cpu::run_until(&mut self.device, None, budget);
        self.check_storage()?;
        self.check_rdp()?;
        self.check_audio()?;
        if !self.device.frame_ready {
            return Err(io::Error::other(
                "frame not reached before CPU stopped or instruction budget expired",
            ));
        }
        commands.clear();
        std::mem::swap(commands, &mut self.device.rdp.frame_commands);
        Ok((instructions, device::vi::scanout(&self.device)))
    }

    /// Records every RSP DMA read for `take_dma_trace`. Memory grows without
    /// bound while on, so it is for short probes only.
    pub fn trace_rsp_dma(enabled: bool) {
        device::rsp_interface::DMA_TRACE_ON.store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn take_dma_trace() -> Vec<(u32, u32, u32, Vec<u8>)> {
        std::mem::take(&mut *device::rsp_interface::DMA_TRACE.lock().unwrap())
    }

    /// Starts recording the Fast3D display lists the RSP is given. Off by
    /// default because walking them costs time on every graphics task.
    pub fn observe_f3d(&mut self, enabled: bool) {
        self.device.capture_f3d = enabled;
        if !enabled {
            self.device.f3d.clear_observations();
        }
    }

    /// Display-list observations since the previous call.
    pub fn take_f3d_frame(&mut self) -> f3d::Frame {
        let config = self.device.f3d.config;
        let mut frame = std::mem::take(&mut self.device.f3d);
        self.device.f3d.config = config;
        frame.config = config;
        frame
    }

    pub fn set_f3d_config(&mut self, config: f3d::Config) {
        self.device.f3d.config = config;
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

    #[test]
    #[ignore]
    fn dma_probe() {
        Machine::trace_rsp_dma(true);
        use std::collections::{HashMap, HashSet};
        let rom = std::fs::read("/home/t4ce/Repositories/N64/Super Mario 64 (USA).z64").unwrap();
        let mut m = Machine::new(&rom).unwrap();
        m.boot_to_entry(50_000_000).unwrap();
        let mut cmds = Vec::new();
        let mut prev: HashSet<(u32, Vec<u8>)> = HashSet::new();
        let mut shapes: HashMap<(u32, u32), (u64, u64)> = HashMap::new();
        for f in 0..1500u32 {
            if (300..310).contains(&f) || (600..610).contains(&f) {
                m.set_player_one(ControllerState { buttons: ControllerState::START, ..Default::default() });
            } else {
                m.set_player_one(ControllerState::default());
            }
            m.run_frame(10_000_000, &mut cmds).unwrap();
            let trace = Machine::take_dma_trace();
            let mut cur = HashSet::new();
            let (mut bytes, mut rep_bytes, mut n, mut rep_n) = (0u64, 0u64, 0u64, 0u64);
            for (addr, dmem, len, data) in &trace {
                let e = shapes.entry((*dmem, *len)).or_default();
                e.0 += 1;
                e.1 += *len as u64;
                if *len < 16 { continue; }
                n += 1;
                bytes += *len as u64;
                let key = (*addr, data.clone());
                if prev.contains(&key) { rep_n += 1; rep_bytes += *len as u64; }
                cur.insert(key);
            }
            if f % 100 == 99 {
                println!("frame {f}: dma={} bytes={} identical_to_prev_frame: {}/{} blocks, {}/{} bytes, rdp_cmds={}", n, bytes, rep_n, n, rep_bytes, bytes, cmds.len());
            }
            prev = cur;
        }
        let mut v: Vec<_> = shapes.into_iter().collect();
        v.sort_by_key(|(_, (_, b))| std::cmp::Reverse(*b));
        for ((dmem, len), (c, b)) in v.iter().take(14) { println!("dmem=0x{dmem:03x} len={len} count={c} bytes={b}"); }
    }

    #[test]
    fn rsp_dma_trace_records_nothing_unless_enabled() {
        let rom = include_bytes!("../../assets/gamejam2024.z64");
        let mut machine = Machine::new(rom).unwrap();
        machine.boot_to_entry(50_000_000).unwrap();
        let mut commands = Vec::new();
        for _ in 0..30 {
            machine.run_frame(10_000_000, &mut commands).unwrap();
        }
        assert!(Machine::take_dma_trace().is_empty());
    }

    #[test]
    fn joybus_exposes_only_player_one_and_reads_current_state() {
        let rom = include_bytes!("../../assets/gamejam2024.z64");
        let mut machine = Machine::new(rom).unwrap();
        let device = &mut machine.device;
        for port in 0..4 {
            let offset = port * 6;
            device.pif.ram[offset..offset + 6].copy_from_slice(&[1, 3, 0, 0, 0, 0]);
        }
        device.pif.ram[24] = 0xfe;
        device.pif.ram[63] = 1;
        device::pif::process_ram(device);
        device::pif::update_pif_ram(device);
        assert_eq!(&device.pif.ram[1..6], &[3, 0, 5, 0, 2]);
        for port in 1..4 {
            assert_eq!(device.pif.ram[port * 6 + 1], 0x83);
        }

        machine.set_player_one(ControllerState {
            buttons: ControllerState::A | ControllerState::START | ControllerState::C_LEFT,
            stick_x: -85,
            stick_y: 70,
        });
        let device = &mut machine.device;
        device.pif.ram[..8].copy_from_slice(&[1, 4, 1, 0, 0, 0, 0, 0xfe]);
        device.pif.ram[63] = 1;
        device::pif::process_ram(device);
        device::pif::update_pif_ram(device);
        assert_eq!(&device.pif.ram[1..7], &[4, 1, 0x90, 0x02, 0xab, 70]);

        machine.set_player_one(ControllerState::default());
        device::pif::update_pif_ram(&mut machine.device);
        assert_eq!(&machine.device.pif.ram[3..7], &[0, 0, 0, 0]);
    }

    #[test]
    fn joybus_no_pak_and_bad_commands() {
        let mut device = device::Device::new(false);
        let mut status = [0; 3];
        assert!(device::controller::process(&mut device, 0, &[0xff], &mut status).is_ok());
        assert_eq!(status, [5, 0, 2]);
        let mut reply = [0; 33];
        assert!(device::controller::process(&mut device, 0, &[2, 0, 0], &mut reply).is_ok());
        assert_eq!(reply[32], 0xff);
        assert!(matches!(
            device::controller::process(&mut device, 0, &[3, 0, 0], &mut reply),
            Err(device::pif::JoybusError::Timeout)
        ));
        assert!(matches!(
            device::controller::process(&mut device, 0, &[0x77], &mut reply),
            Err(device::pif::JoybusError::Timeout)
        ));
        let mut short = [0; 1];
        assert!(device::controller::process(&mut device, 0, &[0], &mut short).is_ok());
        assert_eq!(short, [5]);
    }

    #[test]
    fn joybus_reports_each_dpad_direction() {
        let mut device = device::Device::new(false);
        for (button, expected) in [
            (ControllerState::D_UP, 0x08),
            (ControllerState::D_DOWN, 0x04),
            (ControllerState::D_LEFT, 0x02),
            (ControllerState::D_RIGHT, 0x01),
        ] {
            device.player_one.buttons = button;
            let mut reply = [0; 4];
            assert!(device::controller::process(&mut device, 0, &[1], &mut reply).is_ok());
            assert_eq!(reply, [expected, 0, 0, 0]);
        }
    }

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
