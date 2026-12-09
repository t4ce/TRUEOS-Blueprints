use crate::device;

#[derive(Copy, Clone, PartialEq)]
pub enum PakType {
    None,
}

pub fn start_pak_switch(_: &mut device::Device, _: usize) {
    panic!("controller pak switch requested with no controllers");
}
