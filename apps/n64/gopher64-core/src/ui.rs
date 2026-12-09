use crate::device;

#[derive(Default)]
pub struct Ui {
    pub game_id: String,
    pub game_hash: String,
    pub storage: storage::Storage,
    pub usb: usb::Usb,
    pub audio: audio::Audio,
}

impl Ui {
    pub fn new() -> Self {
        Self::default()
    }
}

pub mod storage {
    use crate::device;

    #[derive(PartialEq)]
    pub enum SaveTypes {
        Eeprom4k,
        Eeprom16k,
        Sram,
        Sram768k,
        Sram1m,
        Flash,
        Mempak,
        Sdcard,
        Romsave,
    }
    #[derive(Default)]
    pub struct Save {
        pub data: Vec<u8>,
        pub write_pending: bool,
    }
    #[derive(Default)]
    pub struct RomSave {
        pub data: rustc_hash::FxHashMap<u32, u8>,
        pub write_pending: bool,
    }
    #[derive(Default)]
    pub struct Saves {
        pub eeprom: Save,
        pub sram: Save,
        pub flash: Save,
        pub mempak: Save,
        pub sdcard: Save,
        pub romsave: RomSave,
        pub write_to_disk: bool,
    }
    #[derive(Default)]
    pub struct Storage {
        pub saves: Saves,
        pub save_type: Vec<SaveTypes>,
        pub eeprom_backend: Option<Box<dyn crate::EepromStorage>>,
        pub error: Option<String>,
    }
    pub fn schedule_save(device: &mut device::Device, save_type: SaveTypes) {
        if save_type == SaveTypes::Romsave
            && !device::cart::rom::romsave_persists(device.cart.cic_seed)
        {
            return;
        }
        let storage = &mut device.ui.storage;
        let result = match save_type {
            SaveTypes::Eeprom4k | SaveTypes::Eeprom16k => {
                storage.saves.eeprom.write_pending = true;
                match storage.eeprom_backend.as_mut() {
                    Some(backend) => backend.save(&storage.saves.eeprom.data),
                    None => Err(std::io::Error::other("no EEPROM storage configured")),
                }
            }
            _ => Err(std::io::Error::other("unsupported cartridge save type")),
        };
        match result {
            Ok(()) => storage.saves.eeprom.write_pending = false,
            Err(error) => {
                storage.error = Some(error.to_string());
                device.cpu.running = false;
            }
        }
    }
    pub fn save_event(_: &mut device::Device) {
        panic!("unexpected deferred save event in headless boot");
    }
}

pub mod usb {
    #[derive(Default)]
    pub struct Usb {
        pub cart_rx: Option<std::sync::mpsc::Receiver<UsbData>>,
        pub usb_tx: Option<std::sync::mpsc::Sender<UsbData>>,
    }
    pub struct UsbData {
        pub data: Vec<u8>,
        pub data_type: u32,
        pub data_size: u32,
    }
    pub fn send_to_usb(tx: &mut std::sync::mpsc::Sender<UsbData>, data: UsbData) {
        tx.send(data).expect("USB receiver disconnected");
    }
}

pub mod video {
    pub const MESSAGE_LENGTH_MESSAGE_SHORT: u32 = 0;
    pub fn onscreen_message(message: &str, _: u32) {
        eprintln!("{message}");
    }
    pub fn check_rdram_read(_: u32, _: u32) {}
    pub fn check_rdram_write(_: u32, _: u32) {}
    pub fn translate_rdp_busy_until(_: u64, _: u64) {}
}

pub mod audio {
    use crate::{AudioChunk, device};

    const MAX_FRAMES: usize = 192_000;

    #[derive(Default)]
    pub struct Audio {
        pub capturing: bool,
        pub chunks: Vec<AudioChunk>,
        pub frames: usize,
        pub error: Option<String>,
    }

    pub fn play_audio(device: &mut device::Device, address: usize, length: u64) {
        if !device.ui.audio.capturing || device.ui.audio.error.is_some() {
            return;
        }
        let result = capture(device, address, length);
        if let Err(error) = result {
            device.ui.audio.error = Some(error.to_owned());
            device.cpu.running = false;
        }
    }

    fn capture(
        device: &mut device::Device,
        address: usize,
        length: u64,
    ) -> Result<(), &'static str> {
        let length = usize::try_from(length).map_err(|_| "audio DMA length overflow")?;
        if length % 4 != 0 || address % 4 != 0 {
            return Err("unaligned audio DMA");
        }
        let end = address
            .checked_add(length)
            .ok_or("audio DMA address overflow")?;
        if end > device.rdram.mem.len() {
            return Err("audio DMA outside RDRAM");
        }
        let rate = device.ai.freq;
        if !(8_000..=192_000).contains(&rate) {
            return Err("unsupported N64 audio sample rate");
        }
        let frames = length / 4;
        if frames > MAX_FRAMES.saturating_sub(device.ui.audio.frames) {
            return Err("N64 audio capture exceeds per-frame limit");
        }
        if device
            .ui
            .audio
            .chunks
            .last()
            .is_none_or(|chunk| chunk.sample_rate != rate)
        {
            device.ui.audio.chunks.push(AudioChunk {
                sample_rate: rate,
                samples: Vec::new(),
            });
        }
        let samples = &mut device
            .ui
            .audio
            .chunks
            .last_mut()
            .expect("audio chunk")
            .samples;
        for offset in (address..end).step_by(4) {
            let byte = |index: usize| device.rdram.mem[index ^ device.byte_swap];
            samples.push([
                i16::from_be_bytes([byte(offset), byte(offset + 1)]),
                i16::from_be_bytes([byte(offset + 2), byte(offset + 3)]),
            ]);
        }
        device.ui.audio.frames += frames;
        Ok(())
    }

    pub fn update_freq(_: &mut crate::device::Device) {}

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn captures_signed_stereo_rdram_and_preserves_rate_changes() {
            let mut device = device::Device::new(false);
            device.rdram.mem = vec![0; 8];
            for (index, byte) in [0x12, 0x34, 0xfe, 0xdc, 0x80, 0, 0x7f, 0xff]
                .into_iter()
                .enumerate()
            {
                device.rdram.mem[index ^ device.byte_swap] = byte;
            }
            device.ui.audio.capturing = true;
            device.ai.freq = 32_000;
            play_audio(&mut device, 0, 4);
            device.ai.freq = 44_100;
            play_audio(&mut device, 4, 4);
            assert_eq!(device.ui.audio.chunks.len(), 2);
            assert_eq!(device.ui.audio.chunks[0].sample_rate, 32_000);
            assert_eq!(device.ui.audio.chunks[0].samples, [[0x1234, -292]]);
            assert_eq!(device.ui.audio.chunks[1].sample_rate, 44_100);
            assert_eq!(device.ui.audio.chunks[1].samples, [[i16::MIN, i16::MAX]]);
        }

        #[test]
        fn rejects_invalid_dma_and_does_not_capture_when_disabled() {
            let mut device = device::Device::new(false);
            device.rdram.mem = vec![0; 8];
            play_audio(&mut device, 8, 4);
            assert!(device.ui.audio.error.is_none());
            device.ui.audio.capturing = true;
            play_audio(&mut device, 8, 4);
            assert_eq!(
                device.ui.audio.error.as_deref(),
                Some("audio DMA outside RDRAM")
            );
        }
    }
}
