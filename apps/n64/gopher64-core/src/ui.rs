use crate::device;

#[derive(Default)]
pub struct Ui {
    pub game_id: String,
    pub game_hash: String,
    pub storage: storage::Storage,
    pub usb: usb::Usb,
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
    pub fn play_audio(_: &mut crate::device::Device, _: usize, _: u64) {}
    pub fn update_freq(_: &mut crate::device::Device) {}
}
