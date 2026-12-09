use crate::device;
use device::pif::{JoybusAction, JoybusError, write_reply};

#[derive(Copy, Clone, PartialEq)]
pub enum PakType {
    None,
}

pub fn process(
    device: &mut device::Device,
    _channel: usize,
    tx: &[u8],
    rx: &mut [u8],
) -> Result<JoybusAction, JoybusError> {
    match tx.first().copied() {
        Some(0x00 | 0xff) => write_reply(rx, &[0x05, 0x00, 0x02]),
        Some(0x01) => {
            let state = device.player_one;
            let [hi, lo] = state.buttons.to_be_bytes();
            write_reply(rx, &[hi, lo, state.stick_x as u8, state.stick_y as u8]);
        }
        Some(0x02) if tx.len() >= 3 => {
            let mut reply = [0; 33];
            write_reply(&mut reply[..32], rx);
            reply[32] = !data_crc(&reply[..32]);
            write_reply(rx, &reply);
        }
        Some(0x03) if tx.len() >= 4 => {
            let data = &tx[3..tx.len().min(35)];
            let crc = if data.len() == 32 { data_crc(data) } else { 0 };
            write_reply(rx, &[!crc]);
        }
        _ => return Err(JoybusError::Timeout),
    }
    Ok(JoybusAction::None)
}

fn data_crc(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for byte in data.iter().copied().chain([0]) {
        for bit in (0..8).rev() {
            let tap = if crc & 0x80 != 0 { 0x85 } else { 0 };
            crc = (crc << 1) | ((byte >> bit) & 1);
            crc ^= tap;
        }
    }
    crc
}

pub fn start_pak_switch(_: &mut device::Device, _: usize) {
    panic!("controller pak switch requested without a pak");
}
