//! Self-measured CPU speed and core identity for the core that runs the
//! emulator. Everything is derived from the caller's clock, so the numbers
//! describe what this Blueprint actually gets, not what firmware advertises.
use std::arch::{
    asm,
    x86_64::{__cpuid_count, _rdtsc},
};
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};

const CHAIN_LEN: u64 = 16;
const TSC_CALIBRATION_NS: u64 = 100_000_000;

static TSC_KHZ: AtomicU64 = AtomicU64::new(0);
const IMUL_LATENCY_CYCLES: u64 = 3;
const LINE_BYTES: usize = 64;
const WORDS_PER_LINE: usize = LINE_BYTES / size_of::<u32>();

/// Calibrates the TSC against a coarse monotonic clock and returns its kHz.
/// Both ends of the window are taken the instant the coarse clock ticks, so the
/// error is the tick-read latency over the window, not the tick length.
pub fn calibrate_tsc(coarse_ns: fn() -> u64) -> u64 {
    let edge = || {
        let first = coarse_ns();
        loop {
            let ns = coarse_ns();
            if ns != first {
                return (ns, unsafe { _rdtsc() });
            }
        }
    };
    let (start_ns, start_tsc) = edge();
    let (end_ns, end_tsc) = loop {
        let (ns, tsc) = edge();
        if ns.saturating_sub(start_ns) >= TSC_CALIBRATION_NS {
            break (ns, tsc);
        }
    };
    let khz = end_tsc.wrapping_sub(start_tsc) * 1_000_000 / end_ns.saturating_sub(start_ns).max(1);
    TSC_KHZ.store(khz, Ordering::Relaxed);
    khz
}

/// Nanoseconds from the calibrated TSC; resolves a few nanoseconds where the
/// platform clock resolves a millisecond. Zero until `calibrate_tsc` has run.
pub fn tsc_ns() -> u64 {
    let khz = TSC_KHZ.load(Ordering::Relaxed);
    if khz == 0 {
        return 0;
    }
    (u128::from(unsafe { _rdtsc() }) * 1_000_000 / u128::from(khz)) as u64
}

/// Sixteen dependent 64-bit multiplies per pass. A P-core multiply takes three
/// cycles; an E-core takes about five, so the result reads low on an E-core.
fn imul_chain(passes: u64) -> u64 {
    let mut x = 1u64;
    let mut n = passes;
    unsafe {
        asm!(
            "2:",
            "imul {x}, {k}", "imul {x}, {k}", "imul {x}, {k}", "imul {x}, {k}",
            "imul {x}, {k}", "imul {x}, {k}", "imul {x}, {k}", "imul {x}, {k}",
            "imul {x}, {k}", "imul {x}, {k}", "imul {x}, {k}", "imul {x}, {k}",
            "imul {x}, {k}", "imul {x}, {k}", "imul {x}, {k}", "imul {x}, {k}",
            "dec {n}",
            "jnz 2b",
            x = inout(reg) x,
            n = inout(reg) n,
            k = in(reg) 0x9e37_79b9_7f4a_7c15u64,
            options(nomem, nostack),
        );
    }
    x ^ n
}

/// Sixteen dependent register adds per pass, one cycle each on every Intel core
/// type. Adding an immediate is avoided because recent P-cores can resolve it
/// during rename.
fn add_chain(passes: u64) -> u64 {
    let mut x = 0u64;
    let mut n = passes;
    unsafe {
        asm!(
            "2:",
            "add {x}, {k}", "add {x}, {k}", "add {x}, {k}", "add {x}, {k}",
            "add {x}, {k}", "add {x}, {k}", "add {x}, {k}", "add {x}, {k}",
            "add {x}, {k}", "add {x}, {k}", "add {x}, {k}", "add {x}, {k}",
            "add {x}, {k}", "add {x}, {k}", "add {x}, {k}", "add {x}, {k}",
            "dec {n}",
            "jnz 2b",
            x = inout(reg) x,
            n = inout(reg) n,
            k = in(reg) 3u64,
            options(nomem, nostack),
        );
    }
    x ^ n
}

/// Best-of-`rounds` effective clock in MHz for a dependent chain whose links
/// take `cycles` cycles. The fastest round is the least disturbed one.
fn chain_mhz(
    now: fn() -> u64,
    chain: fn(u64) -> u64,
    cycles: u64,
    passes: u64,
    rounds: u32,
) -> u64 {
    let mut best = 0;
    for _ in 0..rounds {
        let start = now();
        black_box(chain(black_box(passes)));
        let elapsed = now().saturating_sub(start);
        if elapsed != 0 {
            best = best.max(passes * CHAIN_LEN * cycles * 1_000 / elapsed);
        }
    }
    best
}

#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub imul_mhz: u64,
    pub add_mhz: u64,
}

/// Effective core clock. `add_mhz` is the clock on any core type. `imul_mhz`
/// assumes the P-core multiply latency, so it matches `add_mhz` on a P-core and
/// falls to about 60% of it on an E-core.
pub fn clock(now: fn() -> u64, passes: u64, rounds: u32) -> Clock {
    Clock {
        imul_mhz: chain_mhz(now, imul_chain, IMUL_LATENCY_CYCLES, passes, rounds),
        add_mhz: chain_mhz(now, add_chain, 1, passes * 3, rounds),
    }
}

/// Dependent-load latency in picoseconds for a random cycle through `bytes`
/// of cache lines. Returns `None` if the buffer cannot be allocated.
pub fn load_latency_ps(now: fn() -> u64, bytes: usize, steps: u64) -> Option<u64> {
    let lines = bytes / LINE_BYTES;
    if lines < 2 || u32::try_from(lines * WORDS_PER_LINE).is_err() {
        return None;
    }
    let mut table = Vec::new();
    table.try_reserve_exact(lines * WORDS_PER_LINE).ok()?;
    table.resize(lines * WORDS_PER_LINE, 0u32);
    let mut order: Vec<u32> = (0..lines as u32).collect();
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    // Sattolo's shuffle yields one cycle covering every line.
    for i in (1..lines).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        order.swap(i, (seed % i as u64) as usize);
    }
    for (index, &line) in order.iter().enumerate() {
        let next = order[(index + 1) % lines];
        table[line as usize * WORDS_PER_LINE] = next * WORDS_PER_LINE as u32;
    }
    let mut at = order[0] as usize * WORDS_PER_LINE;
    for _ in 0..steps.min(lines as u64) {
        at = table[at] as usize;
    }
    let start = now();
    for _ in 0..steps {
        at = table[at] as usize;
    }
    let elapsed = now().saturating_sub(start);
    black_box(at);
    Some(elapsed * 1_000 / steps)
}

/// Hybrid core type reported by CPUID leaf 0x1a for the executing core:
/// 0x40 is a P-core, 0x20 an E-core. None when the leaf is hidden or absent.
pub fn cpuid_core_type() -> Option<u8> {
    if __cpuid_count(0, 0).eax < 0x1a {
        return None;
    }
    match (__cpuid_count(0x1a, 0).eax >> 24) as u8 {
        0 => None,
        kind => Some(kind),
    }
}

/// Advertised base, maximum and bus MHz from CPUID leaf 0x16. Zeros mean the
/// leaf is hidden or unsupported, which is common under virtualization.
pub fn cpuid_frequency_mhz() -> Option<[u32; 3]> {
    if __cpuid_count(0, 0).eax < 0x16 {
        return None;
    }
    let leaf = __cpuid_count(0x16, 0);
    Some([leaf.eax & 0xffff, leaf.ebx & 0xffff, leaf.ecx & 0xffff])
}

pub fn core_type_name(kind: Option<u8>) -> &'static str {
    match kind {
        Some(0x40) => "P",
        Some(0x20) => "E",
        Some(_) => "other",
        None => "?",
    }
}

/// Packed kernel placement: CPU slot in the low 32 bits and registered core
/// kind (1 performance, 2 efficiency) in bits 32..39. None if unavailable.
pub fn decode_placement(packed: u64) -> Option<(u32, &'static str)> {
    if packed >> 40 != 0 {
        return None;
    }
    let kind = match (packed >> 32) as u8 {
        0 => "?",
        1 => "P",
        2 => "E",
        _ => return None,
    };
    Some((packed as u32, kind))
}

#[cfg(all(target_os = "trueos", not(test)))]
pub fn placement() -> Option<(u32, &'static str)> {
    unsafe extern "Rust" {
        fn trueos_service_lane_current_placement() -> u64;
    }
    decode_placement(unsafe { trueos_service_lane_current_placement() })
}

#[cfg(not(all(target_os = "trueos", not(test))))]
pub fn placement() -> Option<(u32, &'static str)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;
    use std::time::Instant;

    fn coarse() -> u64 {
        now() / 1_000_000 * 1_000_000
    }

    fn now() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }

    #[test]
    fn dependent_chains_measure_a_plausible_clock() {
        let khz = calibrate_tsc(coarse);
        assert!((500_000..10_000_000).contains(&khz), "{khz}");
        let measured = clock(tsc_ns, 200_000, 3);
        for mhz in [measured.imul_mhz, measured.add_mhz] {
            assert!((300..20_000).contains(&mhz), "{measured:?}");
        }
    }

    #[test]
    fn latency_grows_with_the_working_set() {
        let small = load_latency_ps(now, 16 * 1024, 2_000_000).unwrap();
        let large = load_latency_ps(now, 64 * 1024 * 1024, 500_000).unwrap();
        assert!(small > 0 && large > small, "{small} {large}");
        assert!(load_latency_ps(now, 0, 10).is_none());
    }

    #[test]
    fn placement_decoding_matches_the_kernel_wire_format() {
        assert_eq!(decode_placement((1 << 32) | 7), Some((7, "P")));
        assert_eq!(decode_placement((2 << 32) | 18), Some((18, "E")));
        assert_eq!(decode_placement(u64::MAX), None);
        assert_eq!(decode_placement(3 << 32), None);
    }
}
