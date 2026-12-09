use crate::device;

const VI_STATUS_REG: usize = 0;
const VI_ORIGIN_REG: usize = 1;
//const VI_WIDTH_REG: usize = 2;
const VI_V_INTR_REG: usize = 3;
const VI_CURRENT_REG: usize = 4;
//const VI_BURST_REG: usize = 5;
const VI_V_SYNC_REG: usize = 6;
const VI_H_SYNC_REG: usize = 7;
//const VI_LEAP_REG: usize = 8;
const VI_H_START_REG: usize = 9;
const VI_V_START_REG: usize = 10;
//const VI_V_BURST_REG: usize = 11;
const VI_X_SCALE_REG: usize = 12;
const VI_Y_SCALE_REG: usize = 13;
const VI_REGS_COUNT: usize = 14;
const VI_V_MASK: u32 = 0x3ff;
const VI_TYPE_MASK: u32 = 3;
const MAX_LIMIT_FREQ: u64 = 3;

#[derive(Clone, Default)]
pub struct Vi {
    pub regs: [u32; VI_REGS_COUNT],
    pub clock: u64,
    // Timing for the current field. A zero half-line count means the VI is off.
    half_lines: u64,
    field_cycles: u64,
    scanout_field: u64,
    pub elapsed_time: f64,
}

impl Vi {
    fn configured_half_lines(&self) -> u64 {
        let v_sync = self.regs[VI_V_SYNC_REG] & VI_V_MASK;
        if self.regs[VI_STATUS_REG] & VI_TYPE_MASK == 0 || v_sync == 0 {
            0
        } else {
            u64::from(v_sync) + 1
        }
    }

    fn current_field(&self) -> u64 {
        // The scanline counter alternates fields only with an odd half-line total.
        self.scanout_field & self.half_lines
    }

    fn cycles_at_line(&self, line: u64) -> u64 {
        (line * self.field_cycles).div_ceil(self.half_lines)
    }
}

pub fn frame_time(device: &device::Device) -> f64 {
    device.vi.field_cycles as f64 / device.cpu.clock_rate as f64
}

fn schedule_field(device: &mut device::Device, start: u64) {
    device.vi.elapsed_time +=
        elapsed_field_cycles(device, start) as f64 / device.cpu.clock_rate as f64;

    let vi = &mut device.vi;
    let was_active = vi.half_lines != 0;
    vi.half_lines = vi.configured_half_lines();
    vi.scanout_field = if was_active && vi.half_lines != 0 {
        vi.scanout_field ^ 1
    } else {
        0
    };
    vi.field_cycles = if vi.half_lines == 0 {
        // Keep screen updates and host callbacks running with the VI off.
        device.cpu.clock_rate / if device.cart.pal { 50 } else { 60 }
    } else {
        let h_total = u64::from((vi.regs[VI_H_SYNC_REG] & 0xfff) + 1);
        vi.half_lines * h_total * device.cpu.clock_rate / (2 * vi.clock)
    };
    let end = start + vi.field_cycles;
    device::events::create_event_at(device, device::events::EVENT_TYPE_VI_FIELD, end);
    schedule_vertical_interrupt(device, start);
}

fn field_end(device: &device::Device) -> u64 {
    // The scheduler also translates this deadline when the guest writes COUNT.
    device.cpu.events[device::events::EVENT_TYPE_VI_FIELD].count
}

fn elapsed_field_cycles(device: &device::Device, now: u64) -> u64 {
    device
        .vi
        .field_cycles
        .saturating_sub(field_end(device).saturating_sub(now))
}

fn schedule_vertical_interrupt(device: &mut device::Device, earliest: u64) {
    let vi = &device.vi;
    let compare = u64::from(vi.regs[VI_V_INTR_REG] & VI_V_MASK);
    let field = vi.current_field();
    let mut line = compare & !1;
    // An even compare (including the SDKs' line 2) fires one scanline early in odd fields.
    if field == 1 && compare == line {
        line = line.saturating_sub(2);
    }
    if line + field < vi.half_lines {
        let count = field_end(device).saturating_sub(vi.field_cycles - vi.cycles_at_line(line));
        if count >= earliest {
            device::events::create_event_at(device, device::events::EVENT_TYPE_VI_INTERRUPT, count);
            return;
        }
    }
    device::events::remove_event(device, device::events::EVENT_TYPE_VI_INTERRUPT);
}

fn reprogram_vertical_interrupt(device: &mut device::Device, now: u64) {
    // An earlier event can leave an already-matched VI interrupt undispatched.
    if device::events::get_event(device, device::events::EVENT_TYPE_VI_INTERRUPT)
        .is_some_and(|event| event.count <= now)
    {
        vertical_interrupt_event(device);
    }
    schedule_vertical_interrupt(device, now + 1);
}

fn current_line(device: &device::Device) -> u32 {
    let vi = &device.vi;
    if vi.half_lines == 0 {
        return 0;
    }
    let now = device.cpu.cop0.regs[device::cop0::COP0_COUNT_REG];
    let elapsed = elapsed_field_cycles(device, now);
    let field = vi.current_field();
    let line = elapsed * vi.half_lines / vi.field_cycles;
    ((line.min(vi.half_lines - 1 - field) & !1) | field) as u32
}

pub fn read_regs(
    device: &mut device::Device,
    address: u64,
    _access_size: device::memory::AccessSize,
) -> u32 {
    let reg = ((address & 0xffff) >> 2) as usize;
    let value = if reg == VI_CURRENT_REG {
        current_line(device)
    } else {
        device.vi.regs[reg]
    };
    device::cop0::add_cycles(device, 20);
    value
}

pub fn write_regs(device: &mut device::Device, address: u64, value: u32, mask: u32) {
    let reg = ((address & 0xffff) >> 2) as usize;
    if reg == VI_CURRENT_REG {
        device::mi::clear_rcp_interrupt(device, device::mi::MI_INTR_VI);
        return;
    }

    let old = device.vi.regs[reg];
    device::memory::masked_write_32(&mut device.vi.regs[reg], value, mask);
    let value = device.vi.regs[reg];
    let changed = old ^ value;
    let now = device.cpu.cop0.regs[device::cop0::COP0_COUNT_REG];
    match reg {
        VI_STATUS_REG | VI_V_SYNC_REG => {
            // Latch timing at the field boundary unless the VI starts or stops.
            let active = device.vi.configured_half_lines() != 0;
            if active != (device.vi.half_lines != 0) {
                schedule_field(device, now);
            }
        }
        VI_V_INTR_REG if changed & VI_V_MASK != 0 => {
            reprogram_vertical_interrupt(device, now);
        }
        _ => {}
    }
}

pub fn update_screen(device: &mut device::Device) {
    if device.capture_frames {
        device.frame_ready = true;
        device.cpu.running = false;
    }
}

pub fn scanout(device: &device::Device) -> crate::Scanout {
    let regs = &device.vi.regs;
    let span = |reg: u32| {
        let start = (reg >> 16) & 0x3ff;
        let end = reg & 0x3ff;
        end.checked_sub(start).filter(|span| *span > 0)
    };
    let source_extent = span(regs[VI_H_START_REG])
        .zip(span(regs[VI_V_START_REG]))
        .and_then(|(horizontal, vertical)| {
            let x_scale = regs[VI_X_SCALE_REG] & 0xfff;
            let y_scale = regs[VI_Y_SCALE_REG] & 0xfff;
            (x_scale != 0 && y_scale != 0).then_some([
                horizontal as f32 * x_scale as f32 / 1024.0,
                vertical as f32 * y_scale as f32 / 2048.0,
            ])
        });
    crate::Scanout {
        origin: regs[VI_ORIGIN_REG] & 0x00ff_ffff,
        pixel_size: regs[VI_STATUS_REG] & VI_TYPE_MASK,
        source_extent,
    }
}

pub fn field_event(device: &mut device::Device) {
    let start = device.cpu.next_event_count;
    schedule_field(device, start);
    let vi = &device.vi;
    let v_start = u64::from((vi.regs[VI_V_START_REG] >> 16) & VI_V_MASK);
    // Let the vblank handler update the framebuffer before scanout.
    let offset = if v_start < vi.half_lines {
        vi.cycles_at_line(v_start)
    } else {
        0
    };
    device::events::create_event_at(
        device,
        device::events::EVENT_TYPE_UPDATE_SCREEN,
        start + offset,
    );
}

pub fn vertical_interrupt_event(device: &mut device::Device) {
    device::mi::set_rcp_interrupt(device, device::mi::MI_INTR_VI);
}

pub fn init(device: &mut device::Device) {
    device.vi.clock = if device.cart.pal { 49656530 } else { 48681812 };
    device.vi.regs[VI_V_INTR_REG] = VI_V_MASK;
    device.vi.regs[VI_H_SYNC_REG] = 0x7ff;
    schedule_field(device, device.cpu.cop0.regs[device::cop0::COP0_COUNT_REG]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scanout_extent_follows_vi_ranges_and_scale() {
        let mut device = device::Device::new(false);
        device.vi.regs[VI_H_START_REG] = 0x006c_02ec;
        device.vi.regs[VI_V_START_REG] = 0x0025_01ff;
        device.vi.regs[VI_X_SCALE_REG] = 0x200;
        device.vi.regs[VI_Y_SCALE_REG] = 0x400;
        assert_eq!(scanout(&device).source_extent, Some([320.0, 237.0]));
        device.vi.regs[VI_V_START_REG] = 0x0023_0203;
        device.vi.regs[VI_X_SCALE_REG] = 0x400;
        device.vi.regs[VI_Y_SCALE_REG] = 0x800;
        assert_eq!(scanout(&device).source_extent, Some([640.0, 480.0]));
        device.vi.regs[VI_H_START_REG] = 0;
        assert_eq!(scanout(&device).source_extent, None);
        device.vi.regs[VI_H_START_REG] = 0x006c_02ec;
        device.vi.regs[VI_Y_SCALE_REG] = 0;
        assert_eq!(scanout(&device).source_extent, None);
    }
}
