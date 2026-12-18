use std::sync::OnceLock;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CpuFeatures {
    pub(crate) avx: bool,
    pub(crate) avx2: bool,
    pub(crate) fma: bool,
    pub(crate) f16c: bool,
    pub(crate) avx512f: bool,
    pub(crate) avx512bw: bool,
    pub(crate) avx512vl: bool,
    pub(crate) avx512bf16: bool,
    pub(crate) avx512vnni: bool,
    pub(crate) neon: bool,
    pub(crate) dotprod: bool,
    pub(crate) i8mm: bool,
    pub(crate) fp16: bool,
    pub(crate) bf16: bool,
}

pub(crate) fn get() -> CpuFeatures {
    static FEATURES: OnceLock<CpuFeatures> = OnceLock::new();
    *FEATURES.get_or_init(detect)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn detect() -> CpuFeatures {
    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::{__cpuid, __cpuid_count, _xgetbv};
        let max_leaf = __cpuid(0).eax;
        if max_leaf < 1 {
            return CpuFeatures::default();
        }
        let leaf1 = __cpuid(1);
        let osxsave = leaf1.ecx & (1 << 27) != 0;
        let avx_bit = leaf1.ecx & (1 << 28) != 0;
        let xcr0 = if osxsave { unsafe { _xgetbv(0) } } else { 0 };
        let ymm_ok = osxsave && avx_bit && (xcr0 & 0b0110) == 0b0110;
        if !ymm_ok {
            return CpuFeatures::default();
        }
        let fma = leaf1.ecx & (1 << 12) != 0;
        let f16c = leaf1.ecx & (1 << 29) != 0;
        let (avx2, avx512f, avx512bw, avx512vl, avx512vnni, avx512bf16) = if max_leaf >= 7 {
            let l7_0 = __cpuid_count(7, 0);
            let avx2 = l7_0.ebx & (1 << 5) != 0;
            let zmm_ok = (xcr0 & 0b1110_0110) == 0b1110_0110;
            let avx512f = zmm_ok && (l7_0.ebx & (1 << 16) != 0);
            let avx512bw = avx512f && (l7_0.ebx & (1 << 30) != 0);
            let avx512vl = avx512f && (l7_0.ebx & (1 << 31) != 0);
            let avx512vnni = avx512f && (l7_0.ecx & (1 << 11) != 0);
            let avx512bf16 =
                avx512f && l7_0.eax >= 1 && (__cpuid_count(7, 1).eax & (1 << 5) != 0);
            (avx2, avx512f, avx512bw, avx512vl, avx512vnni, avx512bf16)
        } else {
            (false, false, false, false, false, false)
        };
        CpuFeatures {
            avx: true,
            avx2,
            fma,
            f16c,
            avx512f,
            avx512bw,
            avx512vl,
            avx512bf16,
            avx512vnni,
            ..CpuFeatures::default()
        }
    }
    #[cfg(target_arch = "x86")]
    CpuFeatures {
        avx: std::is_x86_feature_detected!("avx"),
        avx2: std::is_x86_feature_detected!("avx2"),
        fma: std::is_x86_feature_detected!("fma"),
        f16c: std::is_x86_feature_detected!("f16c"),
        avx512f: std::is_x86_feature_detected!("avx512f"),
        avx512bw: std::is_x86_feature_detected!("avx512bw"),
        avx512vl: std::is_x86_feature_detected!("avx512vl"),
        avx512bf16: std::is_x86_feature_detected!("avx512bf16"),
        avx512vnni: std::is_x86_feature_detected!("avx512vnni"),
        ..CpuFeatures::default()
    }
}

#[cfg(target_arch = "aarch64")]
fn detect() -> CpuFeatures {
    CpuFeatures {
        neon: true,
        dotprod: std::arch::is_aarch64_feature_detected!("dotprod"),
        i8mm: std::arch::is_aarch64_feature_detected!("i8mm"),
        fp16: std::arch::is_aarch64_feature_detected!("fp16"),
        bf16: std::arch::is_aarch64_feature_detected!("bf16"),
        ..CpuFeatures::default()
    }
}

#[cfg(all(target_arch = "arm", not(target_arch = "aarch64")))]
fn detect() -> CpuFeatures {
    CpuFeatures {
        neon: cfg!(target_feature = "neon"),
        fp16: cfg!(target_feature = "fp16"),
        ..CpuFeatures::default()
    }
}

#[cfg(not(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "arm",
    target_arch = "aarch64"
)))]
fn detect() -> CpuFeatures {
    CpuFeatures::default()
}
