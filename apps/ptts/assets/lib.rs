#![no_std]

//! PTTS notification clips prepared as stereo 48 kHz signed 16-bit PCM.

pub static STARTTALK: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/starttalk.pcm"));
pub static DONE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/done.pcm"));
