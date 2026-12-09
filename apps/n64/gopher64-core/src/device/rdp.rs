use crate::{device, ui};

pub const DPC_START_REG: usize = 0;
pub const DPC_END_REG: usize = 1;
pub const DPC_CURRENT_REG: usize = 2;
pub const DPC_STATUS_REG: usize = 3;
const DPC_CLOCK_REG: usize = 4;
const DPC_BUFBUSY_REG: usize = 5;
const DPC_PIPEBUSY_REG: usize = 6;
const DPC_TMEM_REG: usize = 7;
pub const DPC_REGS_COUNT: usize = 8;

//const DPS_TBIST_REG: usize = 0;
//const DPS_TEST_MODE_REG: usize = 1;
//const DPS_BUFTEST_ADDR_REG: usize = 2;
//const DPS_BUFTEST_DATA_REG: usize = 3;
pub const DPS_REGS_COUNT: usize = 4;

/* DPC status - read */
const DPC_STATUS_XBUS_DMEM_DMA: u32 = 1 << 0;
const DPC_STATUS_FREEZE: u32 = 1 << 1;
const DPC_STATUS_FLUSH: u32 = 1 << 2;
const DPC_STATUS_START_GCLK: u32 = 1 << 3;
const DPC_STATUS_TMEM_BUSY: u32 = 1 << 4;
const DPC_STATUS_PIPE_BUSY: u32 = 1 << 5;
const DPC_STATUS_CMD_BUSY: u32 = 1 << 6;
const DPC_STATUS_CBUF_READY: u32 = 1 << 7;
//const DPC_STATUS_DMA_BUSY: u32 = 1 << 8;
//const DPC_STATUS_END_VALID: u32 = 1 << 9;
const DPC_STATUS_START_VALID: u32 = 1 << 10;
/* DPC status - write */
const DPC_CLR_XBUS_DMEM_DMA: u32 = 1 << 0;
const DPC_SET_XBUS_DMEM_DMA: u32 = 1 << 1;
const DPC_CLR_FREEZE: u32 = 1 << 2;
const DPC_SET_FREEZE: u32 = 1 << 3;
const DPC_CLR_FLUSH: u32 = 1 << 4;
const DPC_SET_FLUSH: u32 = 1 << 5;
const DPC_CLR_TMEM_CTR: u32 = 1 << 6;
const DPC_CLR_PIPE_CTR: u32 = 1 << 7;
const DPC_CLR_CMD_CTR: u32 = 1 << 8;
const DPC_CLR_CLOCK_CTR: u32 = 1 << 9;

#[derive(Clone, Default)]
pub struct Timing {
    busy_until: u64,
    cycle_type: u32,
    framebuffer_size: u32,
    texture_size: u32,
    scissor: [i32; 4],
    field: bool,
    keep_odd: i32,
}

impl Timing {
    fn rows(&self, top: i32, bottom: i32) -> u64 {
        if bottom <= top {
            return 0;
        }
        if !self.field {
            return (bottom - top) as u64;
        }
        let below = |y: i32| (y - self.keep_odd + 1) >> 1;
        (below(bottom) - below(top)) as u64
    }

    fn pixels(&self, pixels: u64) -> u64 {
        match self.cycle_type {
            0 => pixels,
            1 => pixels * 2,
            _ => (pixels * (4u64 << self.framebuffer_size)).div_ceil(64),
        }
    }

    fn rectangle(&self, w1: u32, w2: u32) -> (u64, u64) {
        let mut xl = ((w1 >> 12) & 0xfff) as i32;
        let mut yl = (w1 & 0xfff) as i32;
        let xh = ((w2 >> 12) & 0xfff) as i32;
        let yh = (w2 & 0xfff) as i32;
        if self.cycle_type >= 2 {
            xl += 4;
            yl += 4;
        }
        let [sxh, syh, sxl, syl] = self.scissor;
        let width = ((xl >> 2).min(sxl) - (xh >> 2).max(sxh)).max(0) as u64;
        let rows = self.rows((yh >> 2).max(syh), (yl >> 2).min(syl));
        (width * rows, rows)
    }

    fn triangle_pixels(&self, words: &[u32]) -> u64 {
        let signed_y = |value: u32| ((value << 18) as i32) >> 18;
        let yl = signed_y(words[0]);
        let ym = signed_y(words[1] >> 16);
        let yh = signed_y(words[1]);
        let xl = words[2] as i32 as i64;
        let xh = words[4] as i32 as i64;
        let dxhdy = words[5] as i32 as i64;
        let [sxh, syh, sxl, syl] = self.scissor;
        let width = ((xh + dxhdy * i64::from(ym - yh) / 4 - xl).unsigned_abs() >> 16)
            .min((sxl - sxh).max(0) as u64);
        width * self.rows((yh >> 2).max(syh), (yl >> 2).min(syl)) / 2
    }

    fn command(&mut self, opcode: u32, words: &[u32], now: u64) -> Option<u64> {
        let w1 = words[0];
        let w2 = words[1];
        let clocks = match opcode {
            0x26..=0x29 => 50,
            8..=15 => 16 + self.pixels(self.triangle_pixels(words)),
            0x24 | 0x25 => {
                let (pixels, rows) = self.rectangle(w1, w2);
                16 + self.pixels(pixels) + rows * 16
            }
            0x36 => 16 + self.pixels(self.rectangle(w1, w2).0),
            0x30 => {
                let sl = ((w1 >> 12) & 0xfff) >> 2;
                let sh = ((w2 >> 12) & 0xfff) >> 2;
                32 + if sh >= sl { u64::from(sh - sl + 1) } else { 0 }
            }
            0x33 | 0x34 => {
                let sl = (w1 >> 12) & 0xfff;
                let tl = w1 & 0xfff;
                let sh = (w2 >> 12) & 0xfff;
                let th = w2 & 0xfff;
                let columns = if sh >= sl {
                    if opcode == 0x33 {
                        sh - sl + 1
                    } else {
                        ((sh - sl) >> 2) + 1
                    }
                } else {
                    0
                };
                let rows = if opcode == 0x33 {
                    1
                } else if th >= tl {
                    ((th - tl) >> 2) + 1
                } else {
                    0
                };
                let texels = u64::from(columns) * u64::from(rows);
                16 + (texels * (4u64 << self.texture_size)).div_ceil(64) + u64::from(rows) * 16
            }
            _ => 0,
        };
        self.busy_until = self.busy_until.saturating_add(clocks * 3 / 2);
        match opcode {
            0x3f => self.framebuffer_size = (w1 >> 19) & 3,
            0x3d => self.texture_size = (w1 >> 19) & 3,
            0x2d => {
                self.scissor = [
                    (((w1 >> 12) & 0xfff) >> 2) as i32,
                    ((w1 & 0xfff) >> 2) as i32,
                    (((w2 >> 12) & 0xfff) >> 2) as i32,
                    ((w2 & 0xfff) >> 2) as i32,
                ];
                self.field = w2 & (1 << 25) != 0;
                self.keep_odd = ((w2 >> 24) & 1) as i32;
            }
            0x2f => self.cycle_type = (w1 >> 20) & 3,
            _ => {}
        }
        (opcode == 0x29).then(|| self.busy_until.saturating_sub(now))
    }
}

#[derive(Clone)]
pub struct Rdp {
    pub regs_dpc: [u32; DPC_REGS_COUNT],
    pub regs_dps: [u32; DPS_REGS_COUNT],
    pub wait_frozen: bool,
    pub last_status_value: u32,
    pub command_words: Vec<u32>,
    pub frame_commands: Vec<crate::RdpCommand>,
    pub error: Option<String>,
    pub timing: Timing,
}

pub fn read_regs_dpc(
    device: &mut device::Device,
    address: u64,
    _access_size: device::memory::AccessSize,
) -> u32 {
    if !device.rsp.cpu.running {
        device::cop0::add_cycles(device, 20);
    }
    let reg = (address & 0xFFFF) >> 2;
    match reg as usize {
        DPC_STATUS_REG => {
            let value =
                device.rdp.regs_dpc[reg as usize] & (DPC_STATUS_PIPE_BUSY | DPC_STATUS_CMD_BUSY);
            if value == device.rdp.last_status_value && value != 0 {
                device.rsp.cpu.sync_point = true;
            }
            device.rdp.last_status_value = value;
            device.rdp.regs_dpc[reg as usize]
        }
        DPC_CLOCK_REG => 0xFFFFFF, // needed for JFG
        DPC_CURRENT_REG => {
            if device.rdp.wait_frozen {
                device.rsp.cpu.sync_point = true;
            }
            device.rdp.regs_dpc[reg as usize]
        }
        _ => device.rdp.regs_dpc[reg as usize],
    }
}

pub fn write_regs_dpc(device: &mut device::Device, address: u64, value: u32, mask: u32) {
    let reg = (address & 0xFFFF) >> 2;
    match reg as usize {
        DPC_CURRENT_REG | DPC_CLOCK_REG | DPC_BUFBUSY_REG | DPC_PIPEBUSY_REG | DPC_TMEM_REG => {}
        DPC_STATUS_REG => update_dpc_status(device, value & mask),
        DPC_START_REG => {
            if (device.rdp.regs_dpc[DPC_STATUS_REG] & DPC_STATUS_START_VALID) == 0 {
                device::memory::masked_write_32(
                    &mut device.rdp.regs_dpc[reg as usize],
                    value & 0xFFFFF8,
                    mask,
                )
            }
            device.rdp.regs_dpc[DPC_STATUS_REG] |= DPC_STATUS_START_VALID
        }
        DPC_END_REG => {
            device::memory::masked_write_32(
                &mut device.rdp.regs_dpc[reg as usize],
                value & 0xFFFFF8,
                mask,
            );
            if (device.rdp.regs_dpc[DPC_STATUS_REG] & DPC_STATUS_START_VALID) != 0 {
                device.rdp.regs_dpc[DPC_CURRENT_REG] = device.rdp.regs_dpc[DPC_START_REG];
                device.rdp.regs_dpc[DPC_STATUS_REG] &= !DPC_STATUS_START_VALID
            }
            if device.rdp.regs_dpc[DPC_STATUS_REG] & DPC_STATUS_FREEZE == 0 {
                run_rdp(device)
            } else {
                device.rdp.wait_frozen = true;
            }
        }
        _ => device::memory::masked_write_32(&mut device.rdp.regs_dpc[reg as usize], value, mask),
    }
}

fn run_rdp(device: &mut device::Device) {
    let current = device.rdp.regs_dpc[DPC_CURRENT_REG] & 0x00ff_fff8;
    let end = device.rdp.regs_dpc[DPC_END_REG] & 0x00ff_fff8;
    if let Err(error) = process_commands(device, current, end) {
        device.rdp.error = Some(error);
        device.cpu.running = false;
    }
    device.rdp.regs_dpc[DPC_STATUS_REG] |= DPC_STATUS_START_GCLK | DPC_STATUS_PIPE_BUSY;
    device.rdp.regs_dpc[DPC_PIPEBUSY_REG] = 0xff_ffff;
}

fn process_commands(device: &mut device::Device, current: u32, end: u32) -> Result<(), String> {
    if end <= current {
        return Ok(());
    }
    let length = (end - current) as usize;
    if length > 0x40000 || device.rdp.command_words.len() * 4 + length > 0x40000 {
        return Err("RDP command buffer exceeds limit".into());
    }
    let xbus = device.rdp.regs_dpc[DPC_STATUS_REG] & DPC_STATUS_XBUS_DMEM_DMA != 0;
    let rsp_cycles = if device.rsp.cpu.running {
        device::rsp_cpu::elapsed_cpu_cycles(device)
    } else {
        0
    };
    let now = device.cpu.cop0.regs[device::cop0::COP0_COUNT_REG].saturating_add(rsp_cycles);
    device.rdp.timing.busy_until = device.rdp.timing.busy_until.max(now);
    device
        .rdp
        .command_words
        .try_reserve(length / 4)
        .map_err(|error| error.to_string())?;
    for offset in (current as usize..end as usize).step_by(4) {
        let word = if xbus {
            let address = offset & 0xfff;
            u32::from_be_bytes(device.rsp.mem[address..address + 4].try_into().unwrap())
        } else {
            let address = offset & (device.rdram.mem.len() - 1);
            u32::from_ne_bytes(device.rdram.mem[address..address + 4].try_into().unwrap())
        };
        device.rdp.command_words.push(word);
    }
    device.rdp.regs_dpc[DPC_CURRENT_REG] = end;
    let mut consumed = 0;
    let mut interrupt_timer = None;
    while consumed < device.rdp.command_words.len() {
        let opcode = (device.rdp.command_words[consumed] >> 24) & 63;
        let words = match opcode {
            8..=15 => [8, 12, 24, 28, 24, 28, 40, 44][(opcode - 8) as usize],
            0x24 | 0x25 => 4,
            _ => 2,
        };
        if device.rdp.command_words.len() - consumed < words {
            break;
        }
        let w1 = device.rdp.command_words[consumed];
        let w2 = device.rdp.command_words[consumed + 1];
        let command = if (8..=15).contains(&opcode) {
            let color = if opcode >= 12 {
                let rg = device.rdp.command_words[consumed + 8];
                let ba = device.rdp.command_words[consumed + 9];
                let channel = |value: u32| (value as u16 as i16).clamp(0, 255) as u8;
                u32::from_le_bytes([channel(rg >> 16), channel(rg), channel(ba >> 16), 255])
            } else {
                crate::DEFAULT_OUTLINE_COLOR
            };
            Some(crate::RdpCommand::Triangle {
                words: device.rdp.command_words[consumed..consumed + 8]
                    .try_into()
                    .unwrap(),
                color,
            })
        } else {
            match opcode {
                0x3f => Some(crate::RdpCommand::ColorImage {
                    address: w2 & 0x00ff_ffff,
                    width: (w1 & 0x3ff) + 1,
                    size: (w1 >> 19) & 3,
                }),
                0x3e => Some(crate::RdpCommand::DepthImage {
                    address: w2 & 0x00ff_ffff,
                }),
                0x2d => Some(crate::RdpCommand::Scissor { words: [w1, w2] }),
                0x2f => Some(crate::RdpCommand::OtherModes { word: w1 }),
                0x36 => Some(crate::RdpCommand::FillRectangle { words: [w1, w2] }),
                _ => None,
            }
        };
        if let Some(command) = command {
            if device.rdp.frame_commands.len() >= 131_072 {
                return Err("RDP frame exceeds command capture limit".into());
            }
            device
                .rdp
                .frame_commands
                .try_reserve(1)
                .map_err(|error| error.to_string())?;
            device.rdp.frame_commands.push(command);
        }
        if let Some(timer) = device.rdp.timing.command(
            opcode,
            &device.rdp.command_words[consumed..consumed + words],
            now,
        ) {
            interrupt_timer = Some(timer);
        }
        consumed += words;
    }
    device.rdp.command_words.drain(..consumed);
    if !device.rdp.command_words.is_empty() {
        device.rdp.regs_dpc[DPC_START_REG] = end;
    }
    if let Some(timer) = interrupt_timer {
        device.rdp.regs_dpc[DPC_STATUS_REG] |= DPC_STATUS_CMD_BUSY;
        device::events::create_event(device, device::events::EVENT_TYPE_DP, rsp_cycles + timer);
    }
    Ok(())
}

// keep the RDP's busy_until relative to COUNT when the CPU rewrites COUNT
pub fn translate_busy_until(device: &mut device::Device, old_count: u64, new_count: u64) {
    device.rdp.timing.busy_until =
        new_count.saturating_add(device.rdp.timing.busy_until.saturating_sub(old_count));
}

pub fn read_regs_dps(
    device: &mut device::Device,
    address: u64,
    _access_size: device::memory::AccessSize,
) -> u32 {
    device::cop0::add_cycles(device, 20);
    device.rdp.regs_dps[((address & 0xFFFF) >> 2) as usize]
}

pub fn write_regs_dps(device: &mut device::Device, address: u64, value: u32, mask: u32) {
    device::memory::masked_write_32(
        &mut device.rdp.regs_dps[((address & 0xFFFF) >> 2) as usize],
        value,
        mask,
    )
}

fn update_dpc_status(device: &mut device::Device, w: u32) {
    /* clear / set xbus_dmem_dma */
    if w & DPC_CLR_XBUS_DMEM_DMA != 0 {
        device.rdp.regs_dpc[DPC_STATUS_REG] &= !DPC_STATUS_XBUS_DMEM_DMA
    }
    if w & DPC_SET_XBUS_DMEM_DMA != 0 {
        device.rdp.regs_dpc[DPC_STATUS_REG] |= DPC_STATUS_XBUS_DMEM_DMA
    }

    /* clear / set freeze */
    if w & DPC_CLR_FREEZE != 0 {
        device.rdp.regs_dpc[DPC_STATUS_REG] &= !DPC_STATUS_FREEZE;
        if device.rdp.wait_frozen {
            run_rdp(device);
            device.rdp.wait_frozen = false;
        }
    }
    if w & DPC_SET_FREEZE != 0 {
        device.rdp.regs_dpc[DPC_STATUS_REG] |= DPC_STATUS_FREEZE;
    }

    /* clear / set flush */
    if w & DPC_CLR_FLUSH != 0 {
        device.rdp.regs_dpc[DPC_STATUS_REG] &= !DPC_STATUS_FLUSH
    }
    if w & DPC_SET_FLUSH != 0 {
        device.rdp.regs_dpc[DPC_STATUS_REG] |= DPC_STATUS_FLUSH
    }

    if w & DPC_CLR_TMEM_CTR != 0 {
        device.rdp.regs_dpc[DPC_STATUS_REG] &= !DPC_STATUS_TMEM_BUSY;
        device.rdp.regs_dpc[DPC_TMEM_REG] = 0
    }
    if w & DPC_CLR_PIPE_CTR != 0 {
        device.rdp.regs_dpc[DPC_STATUS_REG] &= !DPC_STATUS_PIPE_BUSY;
        device.rdp.regs_dpc[DPC_PIPEBUSY_REG] = 0
    }
    if w & DPC_CLR_CMD_CTR != 0 {
        device.rdp.regs_dpc[DPC_STATUS_REG] &= !DPC_STATUS_CMD_BUSY;
        device.rdp.regs_dpc[DPC_BUFBUSY_REG] = 0
    }

    /* clear clock counter */
    if w & DPC_CLR_CLOCK_CTR != 0 {
        device.rdp.regs_dpc[DPC_CLOCK_REG] = 0
    }
}

pub fn init(device: &mut device::Device) {
    device.rdp.regs_dpc[DPC_STATUS_REG] |=
        DPC_STATUS_START_GCLK | DPC_STATUS_PIPE_BUSY | DPC_STATUS_CBUF_READY;
    device.rdp.regs_dpc[DPC_PIPEBUSY_REG] = 0xFFFFFF;
}

pub fn rdp_interrupt_event(device: &mut device::Device) {
    device.rdp.regs_dpc[DPC_STATUS_REG] &=
        !(DPC_STATUS_START_GCLK | DPC_STATUS_PIPE_BUSY | DPC_STATUS_CMD_BUSY);

    device::mi::set_rcp_interrupt(device, device::mi::MI_INTR_DP)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_composition_state_in_submission_order() {
        let mut device = device::Device::new(false);
        device::rdram::init(&mut device);
        let words = [
            0x3e00_0000,
            0x0010_0000,
            0x3f10_013f,
            0x0020_0000,
            0x2d00_0020,
            0x0050_03a0,
            0x2fb0_0000,
            0,
            0x364f_c39c,
            0x20,
            0x0800_0000,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        for (index, word) in words.iter().enumerate() {
            device.rdram.mem[index * 4..index * 4 + 4].copy_from_slice(&u32::to_ne_bytes(*word));
        }
        process_commands(&mut device, 0, words.len() as u32 * 4).unwrap();
        assert!(matches!(
            &device.rdp.frame_commands[..],
            [
                crate::RdpCommand::DepthImage {
                    address: 0x0010_0000
                },
                crate::RdpCommand::ColorImage {
                    address: 0x0020_0000,
                    width: 320,
                    size: 2
                },
                crate::RdpCommand::Scissor { .. },
                crate::RdpCommand::OtherModes { .. },
                crate::RdpCommand::FillRectangle { .. },
                crate::RdpCommand::Triangle { .. },
            ]
        ));
    }

    #[test]
    fn triangle_split_between_submissions_is_not_lost() {
        let mut device = device::Device::new(false);
        device::rdram::init(&mut device);
        let words = [0x0800_0000, 1, 2, 3, 4, 5, 6, 7];
        for (index, word) in words.iter().enumerate() {
            let offset = 0x100 + index * 4;
            device.rdram.mem[offset..offset + 4].copy_from_slice(&u32::to_ne_bytes(*word));
        }
        process_commands(&mut device, 0x100, 0x110).unwrap();
        assert!(device.rdp.frame_commands.is_empty());
        assert_eq!(device.rdp.command_words.len(), 4);
        assert_eq!(device.rdp.regs_dpc[DPC_START_REG], 0x110);
        assert_eq!(device.rdp.regs_dpc[DPC_CURRENT_REG], 0x110);
        process_commands(&mut device, 0x110, 0x120).unwrap();
        assert!(
            matches!(&device.rdp.frame_commands[..], [crate::RdpCommand::Triangle { words: captured, color }] if captured == &words && *color == crate::DEFAULT_OUTLINE_COLOR)
        );
        assert!(device.rdp.command_words.is_empty());
        assert_eq!(device.rdp.regs_dpc[DPC_START_REG], 0x110);
        assert_eq!(device.rdp.regs_dpc[DPC_CURRENT_REG], 0x120);
    }

    #[test]
    fn shade_colors_follow_triangles_and_clamp_signed_components() {
        let mut device = device::Device::new(false);
        device::rdram::init(&mut device);
        let mut words = [0u32; 32];
        words[0] = 0x0c00_0000;
        words[8] = (53 << 16) | 150;
        words[9] = 300 << 16;
        words[24] = 0x0800_0000;
        for (index, word) in words.iter().enumerate() {
            device.rdram.mem[index * 4..index * 4 + 4].copy_from_slice(&word.to_ne_bytes());
        }
        process_commands(&mut device, 0, 16).unwrap();
        assert!(device.rdp.frame_commands.is_empty());
        process_commands(&mut device, 16, 128).unwrap();
        let colors: Vec<_> = device
            .rdp
            .frame_commands
            .iter()
            .filter_map(|command| match command {
                crate::RdpCommand::Triangle { color, .. } => Some(*color),
                _ => None,
            })
            .collect();
        assert_eq!(
            colors,
            [
                u32::from_le_bytes([53, 150, 255, 255]),
                crate::DEFAULT_OUTLINE_COLOR
            ]
        );
        words[8] = (0xffff << 16) | 256;
        for (index, word) in words[..24].iter().enumerate() {
            device.rdram.mem[index * 4..index * 4 + 4].copy_from_slice(&word.to_ne_bytes());
        }
        process_commands(&mut device, 0, 96).unwrap();
        assert!(
            matches!(device.rdp.frame_commands.last(), Some(crate::RdpCommand::Triangle { color, .. }) if color.to_le_bytes() == [0, 255, 255, 255])
        );
    }

    #[test]
    fn xbus_wraps_and_full_sync_schedules_dp_interrupt() {
        let mut device = device::Device::new(false);
        device.rdp.regs_dpc[DPC_STATUS_REG] = DPC_STATUS_XBUS_DMEM_DMA;
        device.rsp.mem[0xff8..0x1000].copy_from_slice(&[0x29, 0, 0, 0, 0, 0, 0, 0]);
        device.rsp.mem[0..8].copy_from_slice(&[0x3f, 0, 0, 0, 0, 0, 0, 0]);
        process_commands(&mut device, 0xff8, 0x1008).unwrap();
        assert_eq!(device.rdp.regs_dpc[DPC_CURRENT_REG], 0x1008);
        assert!(device.rdp.command_words.is_empty());
        assert_ne!(device.rdp.regs_dpc[DPC_STATUS_REG] & DPC_STATUS_CMD_BUSY, 0);
        assert_eq!(
            device::events::get_event(&device, device::events::EVENT_TYPE_DP)
                .unwrap()
                .count,
            75
        );
    }

    #[test]
    fn full_sync_waits_for_queued_work_and_count_translation_preserves_it() {
        let mut device = device::Device::new(false);
        device::rdram::init(&mut device);
        device.cpu.cop0.regs[device::cop0::COP0_COUNT_REG] = 100;
        let words = [
            0x2d00_0000,
            (40 << 12) | 40, // 10x10 scissor
            0x3600_0000 | (40 << 12) | 40,
            0, // 100-pixel fill
            0x2900_0000,
            0, // SyncFull
        ];
        for (index, word) in words.iter().enumerate() {
            device.rdram.mem[index * 4..index * 4 + 4].copy_from_slice(&u32::to_ne_bytes(*word));
        }
        process_commands(&mut device, 0, 24).unwrap();
        assert_eq!(
            device::events::get_event(&device, device::events::EVENT_TYPE_DP)
                .unwrap()
                .count,
            349
        );
        translate_busy_until(&mut device, 100, 30);
        assert_eq!(device.rdp.timing.busy_until, 279);
    }

    #[test]
    fn command_and_frame_limits_fail_explicitly() {
        let mut device = device::Device::new(false);
        device::rdram::init(&mut device);
        assert!(process_commands(&mut device, 0, 0x40008).is_err());
        device
            .rdp
            .frame_commands
            .resize(131_072, crate::RdpCommand::OtherModes { word: 0 });
        device.rdram.mem[0..4].copy_from_slice(&0x0800_0000u32.to_ne_bytes());
        assert!(process_commands(&mut device, 0, 32).is_err());
    }
}
