//! x86 repacked quantized kernels: weights tiled [n/16][k-blocks][16 rows] so one
//! vpdpbusd (AVX512-VNNI) produces 16 output columns for 4 k-values per instruction.
//! Activations are BlockQ8K rows; q4k/q6k quants are unsigned so vpdpbusd applies
//! directly with the min/offset terms corrected through the q8k bsums, and q8_0
//! weights are stored offset by +128 with the same correction.

use super::k_quants::{BlockQ4K, BlockQ6K, BlockQ8K, BlockQ8_0, QK8_0, QK_K};
use super::{GgmlType, QuantizedType};
use half::f16;

pub(crate) const TILE_N: usize = 16;

// One k-superblock (256 values) for 16 output rows.
#[repr(C)]
pub(crate) struct TileQ4K {
    // per-subblock (8) per-row (16) effective scales/mins, pre-unpacked from the 6-bit fields
    pub(crate) scales: [[f32; TILE_N]; 8],
    pub(crate) mins: [[f32; TILE_N]; 8],
    // nibble-packed: [k8-group (32)][row (16)][4 bytes]; byte j = q[8g+j] | q[8g+j+4] << 4
    pub(crate) qs: [u8; QK_K / 8 * TILE_N * 4],
}

#[repr(C)]
pub(crate) struct TileQ6K {
    pub(crate) scales: [[f32; TILE_N]; 16],
    // raw 6-bit values as u8 (0..63; real value is v - 32): [k4-group (64)][row (16)][4 bytes]
    pub(crate) qs: [u8; QK_K / 4 * TILE_N * 4],
}

// One 32-value block group for 16 rows of q8_0 weights, stored offset by +128.
// 32-byte alignment gives exact 544-byte stride (17 * 32 == 16 * sizeof(BlockQ8_0))
// with zero padding overhead and cache-line-aligned 256-bit weight loads.
#[repr(C, align(32))]
#[derive(Clone, Copy)]
pub(crate) struct TileQ8_0 {
    pub(crate) d: [f16; TILE_N],
    pub(crate) qs: [u8; QK8_0 * TILE_N],
}
const _: () = assert!(std::mem::size_of::<TileQ8_0>() == TILE_N * std::mem::size_of::<BlockQ8_0>());
const _: () = assert!(std::mem::align_of::<TileQ8_0>() == 32);

// Per-32-element quantized activation block for Q8_0 matmuls.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ActQ8_0 {
    pub(crate) d: f32,
    pub(crate) bsum128: f32,
    pub(crate) qs: [i8; QK8_0],
}
const _: () = assert!(std::mem::size_of::<ActQ8_0>() == 40);

pub(crate) fn can_prepack_q8_0(n: usize, k: usize) -> bool {
    matches!(level(), Some(X86Level::AvxVnni | X86Level::Avx512Vnni))
        && n > 0
        && k > 0
        && n.is_multiple_of(TILE_N)
        && k.is_multiple_of(QK8_0)
}

pub(crate) struct PackedQ8_0 {
    pub(crate) tiles: Vec<TileQ8_0>,
    pub(crate) n: usize,
    pub(crate) k: usize,
}

impl PackedQ8_0 {
    pub(crate) fn from_storage(storage: &dyn QuantizedType, n: usize, k: usize) -> Self {
        Self {
            tiles: pack_q8_0_vec(storage, n, k),
            n,
            k,
        }
    }

    pub(crate) fn from_raw_bytes(raw: &[u8], n: usize, k: usize) -> Self {
        let kb = k / QK8_0;
        let n_tiles = n / TILE_N;
        let blk_bytes = std::mem::size_of::<BlockQ8_0>();
        debug_assert_eq!(raw.len(), n * kb * blk_bytes);
        let mut tiles: Vec<TileQ8_0> = Vec::with_capacity(n_tiles * kb);
        let tiles_ptr = tiles.as_mut_ptr();
        for t in 0..n_tiles {
            for b in 0..kb {
                let mut tile = TileQ8_0 {
                    d: [f16::ZERO; TILE_N],
                    qs: [0; QK8_0 * TILE_N],
                };
                for r in 0..TILE_N {
                    let off = ((t * TILE_N + r) * kb + b) * blk_bytes;
                    let d_bits = u16::from_le_bytes([raw[off], raw[off + 1]]);
                    tile.d[r] = f16::from_bits(d_bits);
                    let src_qs = unsafe { raw.as_ptr().add(off + 2) };
                    let dst_qs = tile.qs.as_mut_ptr();
                    for g in 0..QK8_0 / 4 {
                        let w = unsafe {
                            std::ptr::read_unaligned(src_qs.add(g * 4) as *const u32)
                        } ^ 0x8080_8080;
                        unsafe {
                            std::ptr::write_unaligned(
                                dst_qs.add((g * TILE_N + r) * 4) as *mut u32,
                                w,
                            );
                        }
                    }
                }
                unsafe { tiles_ptr.add(t * kb + b).write(tile) };
            }
        }
        unsafe { tiles.set_len(n_tiles * kb) };
        Self { tiles, n, k }
    }

    #[inline]
    fn unpack_row(&self, row: usize, dst: &mut [f32]) {
        let kb = self.k / QK8_0;
        let t = row / TILE_N;
        let r = row % TILE_N;
        for b in 0..kb {
            let tile = &self.tiles[t * kb + b];
            let d = tile.d[r].to_f32();
            let out = &mut dst[b * QK8_0..(b + 1) * QK8_0];
            for g in 0..QK8_0 / 4 {
                let base = (g * TILE_N + r) * 4;
                for j in 0..4 {
                    let q = (tile.qs[base + j] ^ 0x80) as i8;
                    out[g * 4 + j] = q as f32 * d;
                }
            }
        }
    }
}

impl QuantizedType for PackedQ8_0 {
    fn dtype(&self) -> super::GgmlDType {
        super::GgmlDType::Q8_0
    }

    fn matmul_t(
        &self,
        (m, k, n): (usize, usize, usize),
        lhs: &[f32],
        dst: &mut [f32],
    ) -> crate::Result<()> {
        if k != self.k || n != self.n {
            crate::bail!(
                "PackedQ8_0 shape mismatch: got ({m}, {k}, {n}), expected (*, {}, {})",
                self.k,
                self.n
            );
        }
        let lhs_q = quantize_lhs_q8_0(lhs, m, k);
        matmul_q8_0_tiles(&self.tiles, &lhs_q, m, k, n, dst);
        Ok(())
    }

    fn matmul_t_kslice(
        &self,
        m: usize,
        k_start: usize,
        k_len: usize,
        lhs: &[f32],
        dst: &mut [f32],
    ) -> crate::Result<bool> {
        if !k_start.is_multiple_of(QK8_0) || !k_len.is_multiple_of(QK8_0) || k_len == 0 {
            return Ok(false);
        }
        let kb_start = k_start / QK8_0;
        let kb_sub = k_len / QK8_0;
        let kb_full = self.k / QK8_0;
        if kb_start + kb_sub > kb_full {
            crate::bail!(
                "PackedQ8_0 kslice out of range: start={k_start} len={k_len} k={}",
                self.k
            );
        }
        let lhs_q = quantize_lhs_q8_0(lhs, m, k_len);
        matmul_q8_0_tiles_kslice(&self.tiles, &lhs_q, m, kb_full, kb_start, kb_sub, self.n, dst);
        Ok(true)
    }

    fn matmul_t_f16(
        &self,
        (m, k, n): (usize, usize, usize),
        lhs: &[f16],
        dst: &mut [f16],
    ) -> crate::Result<()> {
        let lhs_f32: Vec<f32> = lhs.iter().map(|v| v.to_f32()).collect();
        let mut dst_f32 = vec![0f32; m * n];
        self.matmul_t((m, k, n), &lhs_f32, &mut dst_f32)?;
        for (o, v) in dst.iter_mut().zip(dst_f32) {
            *o = f16::from_f32(v);
        }
        Ok(())
    }

    fn embedding(&self, ids: &[u32], rows: usize, hidden: usize) -> crate::Result<crate::CpuStorage> {
        if rows != self.n || hidden != self.k {
            crate::bail!(
                "PackedQ8_0 embedding shape mismatch: ({rows}, {hidden}) vs ({}, {})",
                self.n,
                self.k
            );
        }
        let mut out = vec![0f32; ids.len() * hidden];
        for (out_row, &row_id) in ids.iter().enumerate() {
            let row = row_id as usize;
            if row >= rows {
                crate::bail!("embedding id {row} is out of range for {rows} rows");
            }
            self.unpack_row(row, &mut out[out_row * hidden..(out_row + 1) * hidden]);
        }
        Ok(crate::CpuStorage::F32(out))
    }

    fn dequantize(&self, elem_count: usize) -> crate::Result<crate::CpuStorage> {
        if elem_count != self.n * self.k {
            crate::bail!(
                "PackedQ8_0 dequantize elem_count {elem_count} != {}",
                self.n * self.k
            );
        }
        let mut ys = vec![0f32; elem_count];
        for row in 0..self.n {
            self.unpack_row(row, &mut ys[row * self.k..(row + 1) * self.k]);
        }
        Ok(crate::CpuStorage::F32(ys))
    }

    fn storage_size_in_bytes(&self) -> usize {
        self.tiles.len() * std::mem::size_of::<TileQ8_0>()
    }

    fn as_ptr(&self) -> *const u8 {
        self.tiles.as_ptr() as *const u8
    }

    fn raw_data(&self) -> std::borrow::Cow<'_, [u8]> {
        let kb = self.k / QK8_0;
        let blk_bytes = std::mem::size_of::<BlockQ8_0>();
        let mut out = vec![0u8; self.n * kb * blk_bytes];
        for row in 0..self.n {
            let t = row / TILE_N;
            let r = row % TILE_N;
            for b in 0..kb {
                let tile = &self.tiles[t * kb + b];
                let off = (row * kb + b) * blk_bytes;
                let d_bytes = tile.d[r].to_bits().to_le_bytes();
                out[off] = d_bytes[0];
                out[off + 1] = d_bytes[1];
                let dst_qs = unsafe { out.as_mut_ptr().add(off + 2) };
                for g in 0..QK8_0 / 4 {
                    let w = unsafe {
                        std::ptr::read_unaligned(
                            tile.qs.as_ptr().add((g * TILE_N + r) * 4) as *const u32,
                        )
                    } ^ 0x8080_8080;
                    unsafe {
                        std::ptr::write_unaligned(dst_qs.add(g * 4) as *mut u32, w);
                    }
                }
            }
        }
        std::borrow::Cow::Owned(out)
    }

    fn packed_q8_0_bytes(&self) -> Option<&[u8]> {
        Some(unsafe {
            std::slice::from_raw_parts(
                self.tiles.as_ptr() as *const u8,
                self.tiles.len() * std::mem::size_of::<TileQ8_0>(),
            )
        })
    }

    fn block_size(&self) -> usize {
        QK8_0
    }

    fn from_float(&mut self, xs: &[f32]) {
        let kb = self.k / QK8_0;
        let mut row_blks = vec![BlockQ8_0::zeros(); kb];
        for row in 0..self.n {
            BlockQ8_0::from_float(&xs[row * self.k..(row + 1) * self.k], &mut row_blks);
            let t = row / TILE_N;
            let r = row % TILE_N;
            for (b, blk) in row_blks.iter().enumerate() {
                let tile = &mut self.tiles[t * kb + b];
                tile.d[r] = blk.d;
                for g in 0..QK8_0 / 4 {
                    let w = unsafe {
                        std::ptr::read_unaligned(blk.qs.as_ptr().add(g * 4) as *const u32)
                    } ^ 0x8080_8080;
                    unsafe {
                        std::ptr::write_unaligned(
                            tile.qs.as_mut_ptr().add((g * TILE_N + r) * 4) as *mut u32,
                            w,
                        );
                    }
                }
            }
        }
    }

    fn from_float_imatrix(&mut self, xs: &[f32], imatrix_weights: &[f32], n_per_row: usize) {
        let mut blks = vec![BlockQ8_0::zeros(); self.n * (self.k / QK8_0)];
        BlockQ8_0::from_float_imatrix(xs, &mut blks, imatrix_weights, n_per_row);
        self.tiles = pack_q8_0_from_blocks(&blks, self.n, self.k);
    }

    fn size(&self) -> usize {
        self.storage_size_in_bytes()
    }
}

pub(crate) enum PackedX86 {
    Q4K(Vec<TileQ4K>),
    Q6K(Vec<TileQ6K>),
    Q8_0(Vec<TileQ8_0>),
}

#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy)]
enum PackedSlice<'a> {
    Q4K(&'a [TileQ4K]),
    Q6K(&'a [TileQ6K]),
    Q8_0(&'a [TileQ8_0]),
}

#[cfg(target_arch = "x86_64")]
impl PackedX86 {
    fn as_slice(&self) -> PackedSlice<'_> {
        match self {
            Self::Q4K(v) => PackedSlice::Q4K(v.as_slice()),
            Self::Q6K(v) => PackedSlice::Q6K(v.as_slice()),
            Self::Q8_0(v) => PackedSlice::Q8_0(v.as_slice()),
        }
    }
}

pub(crate) fn select(dtype: super::GgmlDType, m: usize, n: usize, k: usize) -> bool {
    use super::GgmlDType as D;
    let Some(lv) = level() else {
        return false;
    };
    if k == 0 || !n.is_multiple_of(TILE_N) {
        return false;
    }
    match dtype {
        D::Q4K => k.is_multiple_of(QK_K),
        // Keep Q6K GEMV on compact weights; expanded tiles cost bandwidth
        // without reuse across multiple activation rows.
        D::Q6K => m > 1 && k.is_multiple_of(QK_K),
        // pure avx2 maddubs overflows on the +128 u8 range; q8_0 needs real dpbusd
        D::Q8_0 => lv != X86Level::Avx2 && k.is_multiple_of(QK8_0),
        _ => false,
    }
}

fn q4k_blocks(storage: &dyn QuantizedType) -> &[BlockQ4K] {
    let data = storage.storage_size_in_bytes();
    let ptr = storage.as_ptr() as *const BlockQ4K;
    unsafe { std::slice::from_raw_parts(ptr, data / std::mem::size_of::<BlockQ4K>()) }
}
fn q6k_blocks(storage: &dyn QuantizedType) -> &[BlockQ6K] {
    let data = storage.storage_size_in_bytes();
    let ptr = storage.as_ptr() as *const BlockQ6K;
    unsafe { std::slice::from_raw_parts(ptr, data / std::mem::size_of::<BlockQ6K>()) }
}
fn q8_0_blocks(storage: &dyn QuantizedType) -> &[BlockQ8_0] {
    let data = storage.storage_size_in_bytes();
    let ptr = storage.as_ptr() as *const BlockQ8_0;
    unsafe { std::slice::from_raw_parts(ptr, data / std::mem::size_of::<BlockQ8_0>()) }
}

// ggml's 6-bit scale/min unpack for q4k/q5k superblocks.
fn get_scale_min_k4(j: usize, scales: &[u8; 12]) -> (u8, u8) {
    if j < 4 {
        (scales[j] & 63, scales[j + 4] & 63)
    } else {
        (
            (scales[j + 4] & 0x0F) | ((scales[j - 4] >> 6) << 4),
            (scales[j + 4] >> 4) | ((scales[j] >> 6) << 4),
        )
    }
}

pub(crate) fn pack_q4k(storage: &dyn QuantizedType, n: usize, k: usize) -> PackedX86 {
    let blocks = q4k_blocks(storage);
    let kb = k / QK_K;
    let n_tiles = n / TILE_N;
    let mut out: Vec<TileQ4K> = Vec::with_capacity(n_tiles * kb);
    for t in 0..n_tiles {
        for b in 0..kb {
            let mut tile = TileQ4K {
                scales: [[0.0; TILE_N]; 8],
                mins: [[0.0; TILE_N]; 8],
                qs: [0; QK_K / 8 * TILE_N * 4],
            };
            for r in 0..TILE_N {
                let blk = &blocks[(t * TILE_N + r) * kb + b];
                let d = blk.d.to_f32();
                let dmin = blk.dmin.to_f32();
                for sub in 0..8 {
                    let (sc, mn) = get_scale_min_k4(sub, &blk.scales);
                    tile.scales[sub][r] = d * sc as f32;
                    tile.mins[sub][r] = dmin * mn as f32;
                }
                // q4k qs: 32-byte chunks c hold values [c*64, c*64+32) in the low nibbles
                // and [c*64+32, c*64+64) in the high nibbles
                let mut vals = [0u8; QK_K];
                for c in 0..4 {
                    for j in 0..32 {
                        let byte = blk.qs[c * 32 + j];
                        vals[c * 64 + j] = byte & 0x0F;
                        vals[c * 64 + 32 + j] = byte >> 4;
                    }
                }
                for g in 0..QK_K / 8 {
                    for j in 0..4 {
                        tile.qs[(g * TILE_N + r) * 4 + j] =
                            vals[g * 8 + j] | (vals[g * 8 + j + 4] << 4);
                    }
                }
            }
            out.push(tile);
        }
    }
    PackedX86::Q4K(out)
}

pub(crate) fn pack_q6k(storage: &dyn QuantizedType, n: usize, k: usize) -> PackedX86 {
    let blocks = q6k_blocks(storage);
    let kb = k / QK_K;
    let n_tiles = n / TILE_N;
    let mut out: Vec<TileQ6K> = Vec::with_capacity(n_tiles * kb);
    for t in 0..n_tiles {
        for b in 0..kb {
            let mut tile = TileQ6K {
                scales: [[0.0; TILE_N]; 16],
                qs: [0; QK_K / 4 * TILE_N * 4],
            };
            for r in 0..TILE_N {
                let blk = &blocks[(t * TILE_N + r) * kb + b];
                let d = blk.d.to_f32();
                for sub in 0..16 {
                    tile.scales[sub][r] = d * blk.scales[sub] as f32;
                }
                // q6k: ql 128 bytes (low 4 bits), qh 64 bytes (high 2 bits), in 128-value halves
                let mut vals = [0u8; QK_K];
                for h in 0..2 {
                    let ql = &blk.ql[h * 64..];
                    let qh = &blk.qh[h * 32..];
                    for j in 0..32 {
                        vals[h * 128 + j] = (ql[j] & 0x0F) | ((qh[j] & 3) << 4);
                        vals[h * 128 + j + 32] = (ql[j + 32] & 0x0F) | (((qh[j] >> 2) & 3) << 4);
                        vals[h * 128 + j + 64] = (ql[j] >> 4) | (((qh[j] >> 4) & 3) << 4);
                        vals[h * 128 + j + 96] = (ql[j + 32] >> 4) | (((qh[j] >> 6) & 3) << 4);
                    }
                }
                for g in 0..QK_K / 4 {
                    for j in 0..4 {
                        tile.qs[(g * TILE_N + r) * 4 + j] = vals[g * 4 + j];
                    }
                }
            }
            out.push(tile);
        }
    }
    PackedX86::Q6K(out)
}

fn pack_q8_0_from_blocks(blocks: &[BlockQ8_0], n: usize, k: usize) -> Vec<TileQ8_0> {
    let kb = k / QK8_0;
    let n_tiles = n / TILE_N;
    let mut out: Vec<TileQ8_0> = Vec::with_capacity(n_tiles * kb);
    let out_ptr = out.as_mut_ptr();
    for t in 0..n_tiles {
        for b in 0..kb {
            let mut tile = TileQ8_0 {
                d: [f16::ZERO; TILE_N],
                qs: [0; QK8_0 * TILE_N],
            };
            for r in 0..TILE_N {
                let blk = &blocks[(t * TILE_N + r) * kb + b];
                tile.d[r] = blk.d;
                for g in 0..QK8_0 / 4 {
                    let w = unsafe {
                        std::ptr::read_unaligned(blk.qs.as_ptr().add(g * 4) as *const u32)
                    } ^ 0x8080_8080;
                    unsafe {
                        std::ptr::write_unaligned(
                            tile.qs.as_mut_ptr().add((g * TILE_N + r) * 4) as *mut u32,
                            w,
                        );
                    }
                }
            }
            unsafe { out_ptr.add(t * kb + b).write(tile) };
        }
    }
    unsafe { out.set_len(n_tiles * kb) };
    out
}

pub(crate) fn pack_q8_0_vec(storage: &dyn QuantizedType, n: usize, k: usize) -> Vec<TileQ8_0> {
    pack_q8_0_from_blocks(q8_0_blocks(storage), n, k)
}

pub(crate) fn pack_q8_0(storage: &dyn QuantizedType, n: usize, k: usize) -> PackedX86 {
    PackedX86::Q8_0(pack_q8_0_vec(storage, n, k))
}

#[cfg(target_arch = "x86_64")]
mod kernels {
    use super::*;
    use core::arch::x86_64::*;

    // acc[m][16] f32 for up to MT activation rows against one 16-row weight tile
    pub(crate) const MAX_MT: usize = 4;

    #[inline(always)]
    unsafe fn bcast4(act: &[i8], off: usize) -> __m512i {
        _mm512_set1_epi32(std::ptr::read_unaligned(act.as_ptr().add(off) as *const i32))
    }

    // q4k: one superblock tile against `mt` q8k activation blocks. Subblocks are
    // processed in pairs with independent integer accumulators to break the dpbusd
    // latency chain when mt is small (decode gemv).
    #[target_feature(enable = "avx512f,avx512vnni,avx512bw")]
    pub(crate) unsafe fn q4k_tile(tile: &TileQ4K, acts: &[&BlockQ8K], acc: &mut [[__m512; 1]]) {
        let mask = _mm512_set1_epi8(0x0F_u8 as i8);
        for sub2 in 0..4 {
            let sa = sub2 * 2;
            let sb = sa + 1;
            let mut isum_a = [_mm512_setzero_si512(); MAX_MT];
            let mut isum_b = [_mm512_setzero_si512(); MAX_MT];
            for g4 in 0..4 {
                let ga = sa * 4 + g4;
                let gb = sb * 4 + g4;
                let wa = _mm512_loadu_si512(tile.qs.as_ptr().add(ga * TILE_N * 4) as *const _);
                let wb = _mm512_loadu_si512(tile.qs.as_ptr().add(gb * TILE_N * 4) as *const _);
                let lo_a = _mm512_and_si512(wa, mask);
                let hi_a = _mm512_and_si512(_mm512_srli_epi16(wa, 4), mask);
                let lo_b = _mm512_and_si512(wb, mask);
                let hi_b = _mm512_and_si512(_mm512_srli_epi16(wb, 4), mask);
                for (m, act) in acts.iter().enumerate() {
                    isum_a[m] =
                        _mm512_dpbusd_epi32(isum_a[m], lo_a, bcast4(&act.qs, sa * 32 + g4 * 8));
                    isum_a[m] =
                        _mm512_dpbusd_epi32(isum_a[m], hi_a, bcast4(&act.qs, sa * 32 + g4 * 8 + 4));
                    isum_b[m] =
                        _mm512_dpbusd_epi32(isum_b[m], lo_b, bcast4(&act.qs, sb * 32 + g4 * 8));
                    isum_b[m] =
                        _mm512_dpbusd_epi32(isum_b[m], hi_b, bcast4(&act.qs, sb * 32 + g4 * 8 + 4));
                }
            }
            for (sub, isum) in [(sa, &isum_a), (sb, &isum_b)] {
                let scale = _mm512_loadu_ps(tile.scales[sub].as_ptr());
                let min = _mm512_loadu_ps(tile.mins[sub].as_ptr());
                for (m, act) in acts.iter().enumerate() {
                    let dall = act.d;
                    let f = _mm512_cvtepi32_ps(isum[m]);
                    acc[m][0] =
                        _mm512_fmadd_ps(f, _mm512_mul_ps(scale, _mm512_set1_ps(dall)), acc[m][0]);
                    let bsum = (act.bsums[sub * 2] as i32 + act.bsums[sub * 2 + 1] as i32) as f32;
                    acc[m][0] = _mm512_fnmadd_ps(min, _mm512_set1_ps(dall * bsum), acc[m][0]);
                }
            }
        }
    }

    // q6k: values are v-32; vpdpbusd on raw u6 then subtract 32 * bsum per 16-value subblock.
    #[target_feature(enable = "avx512f,avx512vnni,avx512bw")]
    pub(crate) unsafe fn q6k_tile(tile: &TileQ6K, acts: &[&BlockQ8K], acc: &mut [[__m512; 1]]) {
        for sub in 0..16 {
            let mut isum = [_mm512_setzero_si512(); MAX_MT];
            // subblock = 16 k-values = 4 k4-groups
            for g4 in 0..4 {
                let g = sub * 4 + g4;
                let w = _mm512_loadu_si512(tile.qs.as_ptr().add(g * TILE_N * 4) as *const _);
                for (m, act) in acts.iter().enumerate() {
                    let a = bcast4(&act.qs, sub * 16 + g4 * 4);
                    isum[m] = _mm512_dpbusd_epi32(isum[m], w, a);
                }
            }
            let scale = _mm512_loadu_ps(tile.scales[sub].as_ptr());
            for (m, act) in acts.iter().enumerate() {
                let dall = act.d;
                let bsum = act.bsums[sub] as f32;
                let f = _mm512_sub_ps(_mm512_cvtepi32_ps(isum[m]), _mm512_set1_ps(32.0 * bsum));
                acc[m][0] =
                    _mm512_fmadd_ps(f, _mm512_mul_ps(scale, _mm512_set1_ps(dall)), acc[m][0]);
            }
        }
    }

    // q8_0 (+128 offset weights), two 32-value block groups per call with independent
    // integer accumulators so the dpbusd latency chain never serializes at small m.
    #[target_feature(enable = "avx512f,avx512vnni,avx512bw")]
    pub(crate) unsafe fn q8_0_tile2(
        t0: &TileQ8_0,
        t1: &TileQ8_0,
        acts: &[&BlockQ8K],
        sub32: usize,
        acc: &mut [[__m512; 1]],
    ) {
        let mut isum_a = [_mm512_setzero_si512(); MAX_MT];
        let mut isum_b = [_mm512_setzero_si512(); MAX_MT];
        for g4 in 0..8 {
            let wa = _mm512_loadu_si512(t0.qs.as_ptr().add(g4 * TILE_N * 4) as *const _);
            let wb = _mm512_loadu_si512(t1.qs.as_ptr().add(g4 * TILE_N * 4) as *const _);
            for (m, act) in acts.iter().enumerate() {
                isum_a[m] =
                    _mm512_dpbusd_epi32(isum_a[m], wa, bcast4(&act.qs, sub32 * 32 + g4 * 4));
                isum_b[m] =
                    _mm512_dpbusd_epi32(isum_b[m], wb, bcast4(&act.qs, (sub32 + 1) * 32 + g4 * 4));
            }
        }
        for (blk, isum, tile) in [(sub32, &isum_a, t0), (sub32 + 1, &isum_b, t1)] {
            let dw = _mm512_cvtph_ps(_mm256_loadu_si256(tile.d.as_ptr() as *const _));
            for (m, act) in acts.iter().enumerate() {
                let bsum = (act.bsums[blk * 2] as i32 + act.bsums[blk * 2 + 1] as i32) as f32;
                let f = _mm512_sub_ps(_mm512_cvtepi32_ps(isum[m]), _mm512_set1_ps(128.0 * bsum));
                acc[m][0] = _mm512_fmadd_ps(f, _mm512_mul_ps(dw, _mm512_set1_ps(act.d)), acc[m][0]);
            }
        }
    }
}

// Full matmul over the packed tiles: lhs is m rows already quantized to BlockQ8K,
// parallelized over (m-tiles x n-tiles) on the barrier pool by the caller's chunker.
// Per-unit bodies live in #[target_feature] fns so intrinsics inline under portable
// (target-cpu=generic) release builds; closures cannot carry the attribute.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vnni,avx512bw")]
#[allow(clippy::too_many_arguments)]
unsafe fn matmul_unit_512(
    packed: PackedSlice<'_>,
    lhs_q: &[BlockQ8K],
    kb: usize,
    nt: usize,
    m0: usize,
    mt: usize,
    dst_ptr: *mut f32,
    n: usize,
) {
    use core::arch::x86_64::*;
    let mut act_refs: [&BlockQ8K; kernels::MAX_MT] = [&lhs_q[m0 * kb]; kernels::MAX_MT];
    let mut acc = [[_mm512_setzero_ps(); 1]; kernels::MAX_MT];
    for b in 0..kb {
        for (i, a) in act_refs.iter_mut().enumerate().take(mt) {
            *a = &lhs_q[(m0 + i) * kb + b];
        }
        match packed {
            PackedSlice::Q4K(tiles) => {
                kernels::q4k_tile(&tiles[nt * kb + b], &act_refs[..mt], &mut acc)
            }
            PackedSlice::Q6K(tiles) => {
                kernels::q6k_tile(&tiles[nt * kb + b], &act_refs[..mt], &mut acc)
            }
            PackedSlice::Q8_0(tiles) => {
                // q8_0 tiles cover 32 k-values each; 8 tiles per q8k superblock
                for s in (0..8).step_by(2) {
                    kernels::q8_0_tile2(
                        &tiles[nt * (kb * 8) + b * 8 + s],
                        &tiles[nt * (kb * 8) + b * 8 + s + 1],
                        &act_refs[..mt],
                        s,
                        &mut acc,
                    );
                }
            }
        }
    }
    for (i, row) in acc[..mt].iter().enumerate() {
        _mm512_storeu_ps(dst_ptr.add((m0 + i) * n + nt * TILE_N), row[0]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn matmul_unit_256(
    packed: PackedSlice<'_>,
    lhs_q: &[BlockQ8K],
    kb: usize,
    nt: usize,
    m0: usize,
    mt: usize,
    dst_ptr: *mut f32,
    n: usize,
    vnni: bool,
) {
    use core::arch::x86_64::*;
    let mut act_refs: [&BlockQ8K; kernels::MAX_MT] = [&lhs_q[m0 * kb]; kernels::MAX_MT];
    let mut acc = [[_mm256_setzero_ps(); 2]; kernels::MAX_MT];
    for b in 0..kb {
        for (i, a) in act_refs.iter_mut().enumerate().take(mt) {
            *a = &lhs_q[(m0 + i) * kb + b];
        }
        match packed {
            PackedSlice::Q4K(tiles) => {
                let t = &tiles[nt * kb + b];
                if vnni {
                    kernels256::q4k_tile_avxvnni(t, &act_refs[..mt], &mut acc)
                } else {
                    kernels256::q4k_tile_avx2(t, &act_refs[..mt], &mut acc)
                }
            }
            PackedSlice::Q6K(tiles) => {
                let t = &tiles[nt * kb + b];
                if vnni {
                    kernels256::q6k_tile_avxvnni(t, &act_refs[..mt], &mut acc)
                } else {
                    kernels256::q6k_tile_avx2(t, &act_refs[..mt], &mut acc)
                }
            }
            PackedSlice::Q8_0(tiles) => {
                for s in (0..8).step_by(2) {
                    kernels256::q8_0_tile2_avxvnni(
                        &tiles[nt * (kb * 8) + b * 8 + s],
                        &tiles[nt * (kb * 8) + b * 8 + s + 1],
                        &act_refs[..mt],
                        s,
                        &mut acc,
                    );
                }
            }
        }
    }
    for (i, row) in acc[..mt].iter().enumerate() {
        _mm256_storeu_ps(dst_ptr.add((m0 + i) * n + nt * TILE_N), row[0]);
        _mm256_storeu_ps(dst_ptr.add((m0 + i) * n + nt * TILE_N + 8), row[1]);
    }
}

#[cfg(target_arch = "x86_64")]
struct MatmulHeapCtx {
    packed_kind: u8, // 0 = Q4K, 1 = Q6K, 2 = Q8_0
    packed_ptr: usize,
    packed_len: usize,
    lhs_ptr: usize,
    lhs_len: usize,
    dst_ptr: usize,
    kb: usize,
    m: usize,
    n: usize,
    m_units: usize,
    lv: X86Level,
}

#[cfg(target_arch = "x86_64")]
fn run_matmul_heap_range(ctx_ptr: usize, range: std::ops::Range<usize>) {
    let ctx = unsafe { &*(ctx_ptr as *const MatmulHeapCtx) };
    let packed = match ctx.packed_kind {
        0 => PackedSlice::Q4K(unsafe {
            std::slice::from_raw_parts(ctx.packed_ptr as *const TileQ4K, ctx.packed_len)
        }),
        1 => PackedSlice::Q6K(unsafe {
            std::slice::from_raw_parts(ctx.packed_ptr as *const TileQ6K, ctx.packed_len)
        }),
        _ => PackedSlice::Q8_0(unsafe {
            std::slice::from_raw_parts(ctx.packed_ptr as *const TileQ8_0, ctx.packed_len)
        }),
    };
    let lhs_q = unsafe { std::slice::from_raw_parts(ctx.lhs_ptr as *const BlockQ8K, ctx.lhs_len) };
    let dst_ptr = ctx.dst_ptr as *mut f32;
    let mt_step = kernels::MAX_MT;
    for unit in range {
        let nt = unit / ctx.m_units;
        let m0 = (unit % ctx.m_units) * mt_step;
        let mt = (ctx.m - m0).min(mt_step);
        unsafe {
            if ctx.lv == X86Level::Avx512Vnni {
                matmul_unit_512(packed, lhs_q, ctx.kb, nt, m0, mt, dst_ptr, ctx.n);
            } else {
                matmul_unit_256(
                    packed,
                    lhs_q,
                    ctx.kb,
                    nt,
                    m0,
                    mt,
                    dst_ptr,
                    ctx.n,
                    ctx.lv == X86Level::AvxVnni,
                );
            }
        }
    }
}

pub(crate) fn matmul_tiles(
    packed: &PackedX86,
    lhs_q: &[BlockQ8K],
    m: usize,
    k: usize,
    n: usize,
    dst: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        let lv = level().expect("select() gated");
        let kb = k / QK_K;
        let n_tiles = n / TILE_N;
        let mt_step = kernels::MAX_MT;
        let dst_ptr = dst.as_mut_ptr() as usize;
        let total_units = n_tiles * m.div_ceil(mt_step);
        let m_units = m.div_ceil(mt_step);
        if total_units >= 64 && crate::utils::barrier_pool().n_workers() == 0 {
            if let Some(runner) = super::repack::external_range_runner() {
                let (packed_kind, packed_ptr, packed_len) = match packed {
                    PackedX86::Q4K(v) => (0u8, v.as_ptr() as usize, v.len()),
                    PackedX86::Q6K(v) => (1u8, v.as_ptr() as usize, v.len()),
                    PackedX86::Q8_0(v) => (2u8, v.as_ptr() as usize, v.len()),
                };
                let ctx = Box::new(MatmulHeapCtx {
                    packed_kind,
                    packed_ptr,
                    packed_len,
                    lhs_ptr: lhs_q.as_ptr() as usize,
                    lhs_len: lhs_q.len(),
                    dst_ptr,
                    kb,
                    m,
                    n,
                    m_units,
                    lv,
                });
                let ctx_ptr = (&*ctx as *const MatmulHeapCtx) as usize;
                runner(total_units, ctx_ptr, run_matmul_heap_range);
                drop(ctx);
                return;
            }
        }
        let packed_slice = packed.as_slice();
        crate::utils::barrier_pool().execute_chunked(total_units, |range| {
            let dst_ptr = dst_ptr as *mut f32;
            for unit in range {
                let nt = unit / m_units;
                let m0 = (unit % m_units) * mt_step;
                let mt = (m - m0).min(mt_step);
                unsafe {
                    if lv == X86Level::Avx512Vnni {
                        matmul_unit_512(packed_slice, lhs_q, kb, nt, m0, mt, dst_ptr, n);
                    } else {
                        matmul_unit_256(
                            packed_slice,
                            lhs_q,
                            kb,
                            nt,
                            m0,
                            mt,
                            dst_ptr,
                            n,
                            lv == X86Level::AvxVnni,
                        );
                    }
                }
            }
        });
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (packed, lhs_q, m, k, n, dst);
        unreachable!("x86 repack kernels on non-x86 arch");
    }
}

pub(crate) fn pack(
    dtype: super::GgmlDType,
    storage: &dyn QuantizedType,
    n: usize,
    k: usize,
) -> PackedX86 {
    use super::GgmlDType as D;
    match dtype {
        D::Q4K => pack_q4k(storage, n, k),
        D::Q6K => pack_q6k(storage, n, k),
        D::Q8_0 => pack_q8_0(storage, n, k),
        _ => unreachable!("select() gates dtypes"),
    }
}

struct QuantizeLhsCtx {
    lhs_ptr: usize,
    out_ptr: usize,
    k: usize,
    kb: usize,
}

fn run_quantize_q8k_range(ctx_ptr: usize, range: std::ops::Range<usize>) {
    let ctx = unsafe { &*(ctx_ptr as *const QuantizeLhsCtx) };
    let lhs_ptr = ctx.lhs_ptr as *const f32;
    let out_ptr = ctx.out_ptr as *mut BlockQ8K;
    for r in range {
        let row = unsafe { std::slice::from_raw_parts(lhs_ptr.add(r * ctx.k), ctx.k) };
        let dst = unsafe { std::slice::from_raw_parts_mut(out_ptr.add(r * ctx.kb), ctx.kb) };
        BlockQ8K::from_float(row, dst);
    }
}

// Quantize lhs rows to BlockQ8K, parallelizing only when there are multiple rows.
pub(crate) fn quantize_lhs(lhs: &[f32], m: usize, k: usize) -> Vec<BlockQ8K> {
    let kb = k / QK_K;
    let mut out: Vec<BlockQ8K> = Vec::with_capacity(m * kb);
    let out_ptr = out.as_mut_ptr() as usize;
    if m == 1 {
        let dst = unsafe { std::slice::from_raw_parts_mut(out_ptr as *mut BlockQ8K, kb) };
        BlockQ8K::from_float(&lhs[..k], dst);
        unsafe { out.set_len(kb) };
        return out;
    }
    if m >= 64 && crate::utils::barrier_pool().n_workers() == 0 {
        if let Some(runner) = super::repack::external_range_runner() {
            let ctx = Box::new(QuantizeLhsCtx {
                lhs_ptr: lhs.as_ptr() as usize,
                out_ptr,
                k,
                kb,
            });
            let ctx_ptr = (&*ctx as *const QuantizeLhsCtx) as usize;
            runner(m, ctx_ptr, run_quantize_q8k_range);
            drop(ctx);
            unsafe { out.set_len(m * kb) };
            return out;
        }
    }
    crate::utils::barrier_pool().execute_chunked(m, |range| {
        let out_ptr = out_ptr as *mut BlockQ8K;
        for r in range {
            let row = &lhs[r * k..(r + 1) * k];
            let dst = unsafe { std::slice::from_raw_parts_mut(out_ptr.add(r * kb), kb) };
            BlockQ8K::from_float(row, dst);
        }
    });
    unsafe { out.set_len(m * kb) };
    out
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn quantize_act_q8_0_row_avx2(xs: &[f32], out: &mut [ActQ8_0]) {
    use core::arch::x86_64::*;
    debug_assert_eq!(xs.len(), out.len() * QK8_0);
    let sign_mask = _mm256_set1_ps(-0.0f32);
    let perm = _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7);
    let xor_128 = _mm256_set1_epi8(-128i8);
    let zero = _mm256_setzero_si256();
    let mut ptr = xs.as_ptr();
    for blk in out.iter_mut() {
        let v0 = _mm256_loadu_ps(ptr);
        let v1 = _mm256_loadu_ps(ptr.add(8));
        let v2 = _mm256_loadu_ps(ptr.add(16));
        let v3 = _mm256_loadu_ps(ptr.add(24));
        ptr = ptr.add(QK8_0);

        let a01 = _mm256_max_ps(_mm256_andnot_ps(sign_mask, v0), _mm256_andnot_ps(sign_mask, v1));
        let a23 = _mm256_max_ps(_mm256_andnot_ps(sign_mask, v2), _mm256_andnot_ps(sign_mask, v3));
        let am = _mm256_max_ps(a01, a23);
        let m128 = _mm_max_ps(_mm256_castps256_ps128(am), _mm256_extractf128_ps(am, 1));
        let m128 = _mm_max_ps(m128, _mm_movehl_ps(m128, m128));
        let m128 = _mm_max_ss(m128, _mm_movehdup_ps(m128));
        let amax = _mm_cvtss_f32(m128);

        if amax == 0.0f32 {
            blk.d = 0.0f32;
            blk.bsum128 = 0.0f32;
            _mm256_storeu_si256(blk.qs.as_mut_ptr() as *mut __m256i, zero);
            continue;
        }

        let d = amax / 127.0f32;
        let id = _mm256_set1_ps(127.0f32 / amax);
        let q0 = _mm256_cvtps_epi32(_mm256_mul_ps(v0, id));
        let q1 = _mm256_cvtps_epi32(_mm256_mul_ps(v1, id));
        let q2 = _mm256_cvtps_epi32(_mm256_mul_ps(v2, id));
        let q3 = _mm256_cvtps_epi32(_mm256_mul_ps(v3, id));
        let p = _mm256_packs_epi16(_mm256_packs_epi32(q0, q1), _mm256_packs_epi32(q2, q3));
        let q_bytes = _mm256_permutevar8x32_epi32(p, perm);
        _mm256_storeu_si256(blk.qs.as_mut_ptr() as *mut __m256i, q_bytes);

        let sad = _mm256_sad_epu8(_mm256_xor_si256(q_bytes, xor_128), zero);
        let sad128 = _mm_add_epi64(_mm256_castsi256_si128(sad), _mm256_extracti128_si256(sad, 1));
        let sum_u = _mm_cvtsi128_si64(sad128) + _mm_extract_epi64(sad128, 1);
        let bsum = (sum_u as i32) - (32 * 128);
        blk.d = d;
        blk.bsum128 = (bsum * 128) as f32;
    }
}

fn quantize_act_q8_0_row(xs: &[f32], out: &mut [ActQ8_0]) {
    #[cfg(target_arch = "x86_64")]
    if level().is_some() {
        unsafe { quantize_act_q8_0_row_avx2(xs, out) };
        return;
    }
    for (i, blk) in out.iter_mut().enumerate() {
        let slice = &xs[i * QK8_0..(i + 1) * QK8_0];
        let mut amax = 0.0f32;
        for &v in slice {
            amax = amax.max(v.abs());
        }
        if amax == 0.0f32 {
            blk.d = 0.0;
            blk.bsum128 = 0.0;
            blk.qs.fill(0);
            continue;
        }
        let d = amax / 127.0f32;
        let id = 127.0f32 / amax;
        let mut bsum = 0i32;
        for (q, &v) in blk.qs.iter_mut().zip(slice) {
            let qi = (v * id).round().clamp(-128.0, 127.0) as i8;
            *q = qi;
            bsum += qi as i32;
        }
        blk.d = d;
        blk.bsum128 = (bsum * 128) as f32;
    }
}

fn run_quantize_q8_0_range(ctx_ptr: usize, range: std::ops::Range<usize>) {
    let ctx = unsafe { &*(ctx_ptr as *const QuantizeLhsCtx) };
    let lhs_ptr = ctx.lhs_ptr as *const f32;
    let out_ptr = ctx.out_ptr as *mut ActQ8_0;
    for r in range {
        let row = unsafe { std::slice::from_raw_parts(lhs_ptr.add(r * ctx.k), ctx.k) };
        let dst = unsafe { std::slice::from_raw_parts_mut(out_ptr.add(r * ctx.kb), ctx.kb) };
        quantize_act_q8_0_row(row, dst);
    }
}

pub(crate) fn quantize_lhs_q8_0(lhs: &[f32], m: usize, k: usize) -> Vec<ActQ8_0> {
    let t0 = std::time::Instant::now();
    let kb = k / QK8_0;
    let mut out: Vec<ActQ8_0> = Vec::with_capacity(m * kb);
    let out_ptr = out.as_mut_ptr() as usize;
    if m == 1 {
        let dst = unsafe { std::slice::from_raw_parts_mut(out_ptr as *mut ActQ8_0, kb) };
        quantize_act_q8_0_row(&lhs[..k], dst);
        unsafe { out.set_len(kb) };
        super::repack::record_q8_quant_ns(t0.elapsed().as_nanos() as u64);
        return out;
    }
    if m >= 64 && crate::utils::barrier_pool().n_workers() == 0 {
        if let Some(runner) = super::repack::external_range_runner() {
            let ctx = Box::new(QuantizeLhsCtx {
                lhs_ptr: lhs.as_ptr() as usize,
                out_ptr,
                k,
                kb,
            });
            let ctx_ptr = (&*ctx as *const QuantizeLhsCtx) as usize;
            runner(m, ctx_ptr, run_quantize_q8_0_range);
            drop(ctx);
            unsafe { out.set_len(m * kb) };
            super::repack::record_q8_quant_ns(t0.elapsed().as_nanos() as u64);
            return out;
        }
    }
    crate::utils::barrier_pool().execute_chunked(m, |range| {
        let out_ptr = out_ptr as *mut ActQ8_0;
        for r in range {
            let row = &lhs[r * k..(r + 1) * k];
            let dst = unsafe { std::slice::from_raw_parts_mut(out_ptr.add(r * kb), kb) };
            quantize_act_q8_0_row(row, dst);
        }
    });
    unsafe { out.set_len(m * kb) };
    super::repack::record_q8_quant_ns(t0.elapsed().as_nanos() as u64);
    out
}

// Fused multi-projection gemv: one lhs quantization and one barrier region across
// all projections sharing the same activations (qkv, gate/up). 512-bit only; the
// per-unit body reuses matmul_unit_512 so intrinsics inline in portable builds.
pub(crate) fn gemv_fused(
    parts: &[(&PackedX86, usize)],
    lhs_q: &[BlockQ8K],
    m: usize,
    k: usize,
    dsts: &mut [Vec<f32>],
) {
    #[cfg(target_arch = "x86_64")]
    {
        let kb = k / QK_K;
        let mt_step = kernels::MAX_MT;
        let m_units = m.div_ceil(mt_step);
        // (n, dst ptr, unit offset)
        let mut metas: Vec<(usize, usize, usize)> = Vec::with_capacity(parts.len());
        let mut total = 0usize;
        for (i, (_p, n)) in parts.iter().enumerate() {
            metas.push((*n, dsts[i].as_mut_ptr() as usize, total));
            total += (n / TILE_N) * m_units;
        }
        let parts_ref = parts;
        crate::utils::barrier_pool().execute_chunked(total, |range| {
            for unit in range {
                let pi = metas
                    .iter()
                    .rposition(|(_n, _d, off)| unit >= *off)
                    .unwrap();
                let (n, dst_ptr, off) = metas[pi];
                let local = unit - off;
                let nt = local / m_units;
                let m0 = (local % m_units) * mt_step;
                let mt = (m - m0).min(mt_step);
                unsafe {
                    matmul_unit_512(
                        parts_ref[pi].0.as_slice(),
                        lhs_q,
                        kb,
                        nt,
                        m0,
                        mt,
                        dst_ptr as *mut f32,
                        n,
                    );
                }
            }
        });
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (parts, lhs_q, m, k, dsts);
        unreachable!("x86 repack kernels on non-x86 arch");
    }
}

// AMX-int8 path for large-m (prefill) q4k matmuls: weights unpacked to i8 in tile
// layout (B tile = 8 rows x 64 bytes = 32k x 16n VNNI-paired), activations repacked
// per 16-row block, tdpbssd accumulating 16x16 i32 per 32-k subblock so the q4k
// per-subblock scales apply exactly.
#[repr(C)]
pub(crate) struct TileQ4KAmx {
    pub(crate) scales: [[f32; TILE_N]; 8],
    pub(crate) mins: [[f32; TILE_N]; 8],
    // [subblock (8)][k4-row (8)][16 cols * 4 k] unsigned 4-bit values as i8
    pub(crate) qs: [u8; QK_K * TILE_N],
}

pub(crate) fn amx_available() -> bool {
    use std::sync::OnceLock;
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        // forced downlevel testing must exercise the 256-bit paths end to end
        if level() != Some(X86Level::Avx512Vnni) {
            return false;
        }
        // is_x86_feature_detected!("amx-int8") is unstable; read CPUID leaf 7 directly
        #[cfg(target_arch = "x86_64")]
        let has_amx = {
            let info = core::arch::x86_64::__cpuid_count(7, 0);
            info.edx & (1 << 25) != 0 && info.edx & (1 << 24) != 0
        };
        #[cfg(not(target_arch = "x86_64"))]
        let has_amx = false;
        if !has_amx {
            return false;
        }
        // Linux gates AMX tile state behind a per-process permission request; other
        // OSes would need their own enablement, so AMX stays off there.
        #[cfg(target_os = "linux")]
        {
            const ARCH_REQ_XCOMP_PERM: i32 = 0x1023;
            const XFEATURE_XTILEDATA: u64 = 18;
            let r = unsafe {
                libc::syscall(
                    libc::SYS_arch_prctl,
                    ARCH_REQ_XCOMP_PERM,
                    XFEATURE_XTILEDATA,
                )
            };
            r == 0
        }
        #[cfg(not(target_os = "linux"))]
        false
    })
}

pub(crate) fn pack_q4k_amx(storage: &dyn QuantizedType, n: usize, k: usize) -> Vec<TileQ4KAmx> {
    let blocks = q4k_blocks(storage);
    let kb = k / QK_K;
    let n_tiles = n / TILE_N;
    let mut out: Vec<TileQ4KAmx> = Vec::with_capacity(n_tiles * kb);
    for t in 0..n_tiles {
        for b in 0..kb {
            let mut tile = TileQ4KAmx {
                scales: [[0.0; TILE_N]; 8],
                mins: [[0.0; TILE_N]; 8],
                qs: [0; QK_K * TILE_N],
            };
            for r in 0..TILE_N {
                let blk = &blocks[(t * TILE_N + r) * kb + b];
                let d = blk.d.to_f32();
                let dmin = blk.dmin.to_f32();
                for sub in 0..8 {
                    let (sc, mn) = get_scale_min_k4(sub, &blk.scales);
                    tile.scales[sub][r] = d * sc as f32;
                    tile.mins[sub][r] = dmin * mn as f32;
                }
                let mut vals = [0u8; QK_K];
                for c in 0..4 {
                    for j in 0..32 {
                        let byte = blk.qs[c * 32 + j];
                        vals[c * 64 + j] = byte & 0x0F;
                        vals[c * 64 + 32 + j] = byte >> 4;
                    }
                }
                for sub in 0..8 {
                    for krow in 0..8 {
                        for j in 0..4 {
                            tile.qs[((sub * 8 + krow) * TILE_N + r) * 4 + j] =
                                vals[sub * 32 + krow * 4 + j];
                        }
                    }
                }
            }
            out.push(tile);
        }
    }
    out
}

#[cfg(target_arch = "x86_64")]
mod amx {
    use super::*;
    use core::arch::x86_64::*;

    #[repr(C, align(64))]
    struct TileCfg {
        palette: u8,
        start_row: u8,
        _rsvd: [u8; 14],
        colsb: [u16; 16],
        rows: [u8; 16],
    }

    // tmm0 = C (16x16 i32), tmm1 = A (16 x 32 i8), tmm2 = B (8 x 64 i8)
    unsafe fn configure() {
        let mut cfg = TileCfg {
            palette: 1,
            start_row: 0,
            _rsvd: [0; 14],
            colsb: [0; 16],
            rows: [0; 16],
        };
        const _: () = assert!(std::mem::size_of::<TileCfg>() == 64);
        // tmm0-3: C (16x16 i32); tmm4-5: A (16x32 i8); tmm6-7: B (8x64 i8)
        for t in 0..4 {
            cfg.colsb[t] = 64;
            cfg.rows[t] = 16;
        }
        for t in 4..6 {
            cfg.colsb[t] = 32;
            cfg.rows[t] = 16;
        }
        for t in 6..8 {
            cfg.colsb[t] = 64;
            cfg.rows[t] = 8;
        }
        core::arch::asm!(
            "ldtilecfg [{cfg}]",
            cfg = in(reg) &cfg,
            options(nostack)
        );
    }

    thread_local! {
        static AMX_READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn ensure_configured() {
        AMX_READY.with(|f| {
            if !f.get() {
                unsafe { configure() };
                f.set(true);
            }
        });
    }

    // One (m16-block, n-tile) product over the full k range.
    // a_pack: [kb][8 subs][16 rows * 32 bytes]; returns via dst rows of n floats.
    // 32m x 32n macro-tile: 4 C tiles per (2 A, 2 B) loads so tdp throughput is not
    // gated on tile loads. a_pack holds 32 m-rows (two 16-row halves interleaved by sub).
    #[target_feature(enable = "avx512f,avx512bw")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn q4k_m32(
        tiles: &[TileQ4KAmx],
        nt0: usize,
        n_tiles: usize,
        kb: usize,
        a_pack: &[i8],
        acts: &[&[BlockQ8K]],
        mt: usize,
        dst: *mut f32,
        n: usize,
    ) {
        ensure_configured();
        let two_n = nt0 + 1 < n_tiles;
        let mut c_scratch = [0i32; 4 * 16 * 16];
        let mut facc = [0f32; 32 * 32];
        let a_half = kb * 8 * 16 * 32;
        unsafe {
            for b in 0..kb {
                let t0 = &tiles[nt0 * kb + b];
                let t1 = &tiles[(nt0 + two_n as usize) * kb + b];
                for sub in 0..8 {
                    let a0 = a_pack.as_ptr().add((b * 8 + sub) * 16 * 32);
                    let a1 = a_pack.as_ptr().add(a_half + (b * 8 + sub) * 16 * 32);
                    let b0 = t0.qs.as_ptr().add(sub * 8 * TILE_N * 4);
                    let b1 = t1.qs.as_ptr().add(sub * 8 * TILE_N * 4);
                    core::arch::asm!(
                        "tilezero tmm0",
                        "tilezero tmm1",
                        "tilezero tmm2",
                        "tilezero tmm3",
                        "tileloadd tmm4, [{a0} + {sa}*1]",
                        "tileloadd tmm6, [{b0} + {sb}*1]",
                        "tdpbssd tmm0, tmm4, tmm6",
                        "tileloadd tmm7, [{b1} + {sb}*1]",
                        "tdpbssd tmm1, tmm4, tmm7",
                        "tileloadd tmm5, [{a1} + {sa}*1]",
                        "tdpbssd tmm2, tmm5, tmm6",
                        "tdpbssd tmm3, tmm5, tmm7",
                        "tilestored [{c} + {sc}*1], tmm0",
                        "tilestored [{c} + {sc}*1 + 1024], tmm1",
                        "tilestored [{c} + {sc}*1 + 2048], tmm2",
                        "tilestored [{c} + {sc}*1 + 3072], tmm3",
                        a0 = in(reg) a0,
                        a1 = in(reg) a1,
                        b0 = in(reg) b0,
                        b1 = in(reg) b1,
                        c = in(reg) c_scratch.as_mut_ptr(),
                        sa = in(reg) 32usize,
                        sb = in(reg) 64usize,
                        sc = in(reg) 64usize,
                        options(nostack)
                    );
                    for half in 0..2 {
                        let rows = if half == 0 {
                            mt.min(16)
                        } else {
                            mt.saturating_sub(16)
                        };
                        if rows == 0 {
                            continue;
                        }
                        for ntl in 0..1 + two_n as usize {
                            let tile = if ntl == 0 { t0 } else { t1 };
                            let scale = _mm512_loadu_ps(tile.scales[sub].as_ptr());
                            let min = _mm512_loadu_ps(tile.mins[sub].as_ptr());
                            let cbase = (half * 2 + ntl) * 256;
                            for mi in 0..rows {
                                let act = &acts[half * 16 + mi][b];
                                let dall = act.d;
                                let ci = _mm512_loadu_si512(
                                    c_scratch.as_ptr().add(cbase + mi * 16) as *const _,
                                );
                                let cf = _mm512_cvtepi32_ps(ci);
                                let fo = (half * 16 + mi) * 32 + ntl * 16;
                                let f = _mm512_loadu_ps(facc.as_ptr().add(fo));
                                let bsum = (act.bsums[sub * 2] as i32
                                    + act.bsums[sub * 2 + 1] as i32)
                                    as f32;
                                let f = _mm512_fmadd_ps(
                                    cf,
                                    _mm512_mul_ps(scale, _mm512_set1_ps(dall)),
                                    f,
                                );
                                let f = _mm512_fnmadd_ps(min, _mm512_set1_ps(dall * bsum), f);
                                _mm512_storeu_ps(facc.as_mut_ptr().add(fo), f);
                            }
                        }
                    }
                }
            }
            let n_cols = 16 * (1 + two_n as usize);
            for mi in 0..mt {
                std::ptr::copy_nonoverlapping(
                    facc.as_ptr().add(mi * 32),
                    dst.add(mi * n + nt0 * TILE_N),
                    n_cols,
                );
            }
        }
    }
}

// AMX matmul: m >= 32, q4k only. acts are per-row BlockQ8K slices.
pub(crate) fn matmul_amx_q4k(
    tiles: &[TileQ4KAmx],
    lhs_q: &[BlockQ8K],
    m: usize,
    k: usize,
    n: usize,
    dst: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        let kb = k / QK_K;
        let n_tiles = n / TILE_N;
        let m_blocks = m.div_ceil(32);
        let dst_ptr = dst.as_mut_ptr() as usize;
        let lhs_ref = lhs_q;
        crate::utils::barrier_pool().execute_chunked(m_blocks, |range| {
            let dst_ptr = dst_ptr as *mut f32;
            // per-thread activation repack buffer (two 16-row halves), reused across n
            let a_half = kb * 8 * 16 * 32;
            let mut a_pack = vec![0i8; 2 * a_half];
            let mut act_rows: Vec<&[BlockQ8K]> = Vec::with_capacity(32);
            for mb in range {
                let m0 = mb * 32;
                let mt = (m - m0).min(32);
                act_rows.clear();
                for i in 0..mt {
                    act_rows.push(&lhs_ref[(m0 + i) * kb..(m0 + i + 1) * kb]);
                }
                a_pack.fill(0);
                for (i, row) in act_rows.iter().enumerate() {
                    let base = (i / 16) * a_half;
                    let r = i % 16;
                    for b in 0..kb {
                        let qs = &row[b].qs;
                        for sub in 0..8 {
                            let dst_off = base + ((b * 8 + sub) * 16 + r) * 32;
                            a_pack[dst_off..dst_off + 32]
                                .copy_from_slice(&qs[sub * 32..sub * 32 + 32]);
                        }
                    }
                }
                let mut nt = 0;
                while nt < n_tiles {
                    unsafe {
                        amx::q4k_m32(
                            tiles,
                            nt,
                            n_tiles,
                            kb,
                            &a_pack,
                            &act_rows,
                            mt,
                            dst_ptr.add(m0 * n),
                            n,
                        )
                    };
                    nt += 2;
                }
            }
        });
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (tiles, lhs_q, m, k, n, dst);
        unreachable!()
    }
}

// 256-bit kernel tier for CPUs without AVX512: AVX-VNNI (vpdpbusd ymm) or pure AVX2
// (maddubs+madd, safe for the u4/u6 x i8 operand ranges). Same tile layout, each
// 16-column group processed as two ymm halves.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum X86Level {
    Avx512Vnni,
    AvxVnni,
    Avx2,
}

pub(crate) fn level_name() -> &'static str {
    match level() {
        Some(X86Level::Avx512Vnni) => "avx512-vnni",
        Some(X86Level::AvxVnni) => "avx-vnni-256",
        Some(X86Level::Avx2) => "avx2",
        None => "scalar",
    }
}

pub(crate) fn level() -> Option<X86Level> {
    use std::sync::OnceLock;
    static LEVEL: OnceLock<Option<X86Level>> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        let force_avx2 = std::env::var("MISTRALRS_FORCE_AVX2").as_deref() == Ok("1");
        let force_vnni = std::env::var("MISTRALRS_FORCE_AVXVNNI").as_deref() == Ok("1");
        #[cfg(target_arch = "x86_64")]
        {
            use core::arch::x86_64::{__cpuid, __cpuid_count, _xgetbv};
            let max_leaf = __cpuid(0).eax;
            if max_leaf < 7 {
                return None;
            }
            let leaf1 = __cpuid(1);
            let osxsave = leaf1.ecx & (1 << 27) != 0;
            let avx_bit = leaf1.ecx & (1 << 28) != 0;
            let fma = leaf1.ecx & (1 << 12) != 0;
            let f16c = leaf1.ecx & (1 << 29) != 0;
            if !osxsave || !avx_bit || !fma {
                return None;
            }
            let xcr0 = unsafe { _xgetbv(0) };
            if (xcr0 & 0b0110) != 0b0110 {
                return None;
            }
            let l7_0 = __cpuid_count(7, 0);
            let avx2 = l7_0.ebx & (1 << 5) != 0;
            if !avx2 {
                return None;
            }
            let zmm_ok = (xcr0 & 0b1110_0110) == 0b1110_0110;
            let avx512_vnni = zmm_ok
                && f16c
                && (l7_0.ebx & (1 << 16) != 0)
                && (l7_0.ebx & (1 << 30) != 0)
                && (l7_0.ecx & (1 << 11) != 0);
            if !force_avx2 && !force_vnni && avx512_vnni {
                return Some(X86Level::Avx512Vnni);
            }
            let avx_vnni = l7_0.eax >= 1 && (__cpuid_count(7, 1).eax & (1 << 4) != 0);
            if !force_avx2 && f16c && (force_vnni || avx_vnni) {
                return Some(X86Level::AvxVnni);
            }
            return Some(X86Level::Avx2);
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let _ = (force_avx2, force_vnni);
            None
        }
    })
}

const Q8_MT_STEP: usize = 6;

#[cfg(target_arch = "x86_64")]
struct Q8MatmulHeapCtx {
    tiles_ptr: usize,
    tiles_len: usize,
    lhs_ptr: usize,
    lhs_len: usize,
    dst_ptr: usize,
    kb_full: usize,
    kb_start: usize,
    kb_sub: usize,
    m: usize,
    n: usize,
    m_units: usize,
    n_tiles: usize,
    nt_offset: usize,
    panel_m: usize,
    lv: X86Level,
}

/// Maps a flat work unit to `(nt, m_unit)` in cache-blocked `(m_panel, nt)`
/// order so large `lhs_q` buffers (e.g. `linear2` k=12288) stay hot in L2
/// instead of thrashing across every `nt` column.
#[cfg(target_arch = "x86_64")]
#[inline]
fn decode_q8_unit(unit: usize, m_units: usize, n_tiles: usize, panel_m: usize) -> (usize, usize) {
    let full_panels = m_units / panel_m;
    let per_panel = panel_m * n_tiles;
    let full_total = full_panels * per_panel;
    if unit < full_total {
        let p = unit / per_panel;
        let rem = unit % per_panel;
        (rem / panel_m, p * panel_m + (rem % panel_m))
    } else {
        let tail_m = m_units - full_panels * panel_m;
        let rem = unit - full_total;
        (rem / tail_m, full_panels * panel_m + (rem % tail_m))
    }
}

/// Chooses the number of `Q8_MT_STEP`-row `m_units` per panel so each panel's
/// `lhs_q` working set fits comfortably in a P-core's ~2 MiB L2 cache.
#[cfg(target_arch = "x86_64")]
#[inline]
fn q8_panel_m_units(m_units: usize, kb: usize) -> usize {
    let bytes_per_m_unit = (Q8_MT_STEP * kb * std::mem::size_of::<ActQ8_0>()).max(1);
    let total_lhs_bytes = m_units * bytes_per_m_unit;
    if total_lhs_bytes <= 1536 * 1024 {
        return m_units.max(1);
    }
    ((1024 * 1024) / bytes_per_m_unit).clamp(1, m_units.max(1))
}

#[cfg(target_arch = "x86_64")]
fn run_q8_matmul_heap_range(ctx_ptr: usize, range: std::ops::Range<usize>) {
    let ctx = unsafe { &*(ctx_ptr as *const Q8MatmulHeapCtx) };
    let tiles =
        unsafe { std::slice::from_raw_parts(ctx.tiles_ptr as *const TileQ8_0, ctx.tiles_len) };
    let lhs_q =
        unsafe { std::slice::from_raw_parts(ctx.lhs_ptr as *const ActQ8_0, ctx.lhs_len) };
    let dst_ptr = ctx.dst_ptr as *mut f32;
    for unit in range {
        let (nt_rel, mu) = decode_q8_unit(unit, ctx.m_units, ctx.n_tiles, ctx.panel_m);
        let nt = ctx.nt_offset + nt_rel;
        let m0 = mu * Q8_MT_STEP;
        let mt = (ctx.m - m0).min(Q8_MT_STEP);
        unsafe {
            dispatch_q8_0_unit_kslice(
                ctx.lv,
                tiles,
                lhs_q,
                ctx.kb_full,
                ctx.kb_start,
                ctx.kb_sub,
                nt,
                m0,
                mt,
                dst_ptr,
                ctx.n,
            );
        }
    }
}

pub(crate) fn matmul_q8_0_tiles(
    tiles: &[TileQ8_0],
    lhs_q: &[ActQ8_0],
    m: usize,
    k: usize,
    n: usize,
    dst: &mut [f32],
) {
    let kb = k / QK8_0;
    matmul_q8_0_tiles_kslice(tiles, lhs_q, m, kb, 0, kb, n, dst);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn matmul_q8_0_tiles_kslice(
    tiles: &[TileQ8_0],
    lhs_q: &[ActQ8_0],
    m: usize,
    kb_full: usize,
    kb_start: usize,
    kb_sub: usize,
    n: usize,
    dst: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        let t0 = std::time::Instant::now();
        let lv = level().expect("Q8_0 VNNI gated");
        let n_tiles = n / TILE_N;
        let m_units = m.div_ceil(Q8_MT_STEP);
        let panel_m = q8_panel_m_units(m_units, kb_sub);
        let total_units = n_tiles * m_units;
        let dst_ptr = dst.as_mut_ptr() as usize;
        if total_units >= 64 && crate::utils::barrier_pool().n_workers() == 0 {
            if let Some(runner) = super::repack::external_range_runner() {
                let mut gpu_job: Option<(usize, usize, super::repack::ExternalQ8FinishFn)> = None;
                if kb_start == 0 && kb_sub == kb_full && m >= 256 && n_tiles >= 32 {
                    if let Some((submit_q8, finish_q8)) = super::repack::external_q8_split_runner() {
                        if let Some((n_gpu, handle)) = submit_q8(
                            tiles.as_ptr() as usize,
                            lhs_q.as_ptr() as usize,
                            m,
                            kb_full,
                            n_tiles,
                        ) {
                            if n_gpu > 0 && n_gpu < n_tiles {
                                gpu_job = Some((n_gpu, handle, finish_q8));
                            } else {
                                let _ = finish_q8(handle, dst_ptr, m, 0, n);
                            }
                        }
                    }
                }
                let nt_offset = gpu_job.map(|(n_gpu, _, _)| n_gpu).unwrap_or(0);
                let cpu_n_tiles = n_tiles - nt_offset;
                let cpu_panel_m = q8_panel_m_units(m_units, kb_sub);
                let cpu_units = cpu_n_tiles * m_units;
                let ctx = Box::new(Q8MatmulHeapCtx {
                    tiles_ptr: tiles.as_ptr() as usize,
                    tiles_len: tiles.len(),
                    lhs_ptr: lhs_q.as_ptr() as usize,
                    lhs_len: lhs_q.len(),
                    dst_ptr,
                    kb_full,
                    kb_start,
                    kb_sub,
                    m,
                    n,
                    m_units,
                    n_tiles: cpu_n_tiles,
                    nt_offset,
                    panel_m: cpu_panel_m,
                    lv,
                });
                let ctx_ptr = (&*ctx as *const Q8MatmulHeapCtx) as usize;
                runner(cpu_units, ctx_ptr, run_q8_matmul_heap_range);
                drop(ctx);
                if let Some((n_gpu, handle, finish_q8)) = gpu_job {
                    if !finish_q8(handle, dst_ptr, m, n_gpu, n) {
                        let fb_units = n_gpu * m_units;
                        let fb_ctx = Box::new(Q8MatmulHeapCtx {
                            tiles_ptr: tiles.as_ptr() as usize,
                            tiles_len: tiles.len(),
                            lhs_ptr: lhs_q.as_ptr() as usize,
                            lhs_len: lhs_q.len(),
                            dst_ptr,
                            kb_full,
                            kb_start,
                            kb_sub,
                            m,
                            n,
                            m_units,
                            n_tiles: n_gpu,
                            nt_offset: 0,
                            panel_m,
                            lv,
                        });
                        let fb_ptr = (&*fb_ctx as *const Q8MatmulHeapCtx) as usize;
                        runner(fb_units, fb_ptr, run_q8_matmul_heap_range);
                        drop(fb_ctx);
                    }
                }
                super::repack::record_q8_matmul(t0.elapsed().as_nanos() as u64, total_units as u64);
                return;
            }
        }
        crate::utils::barrier_pool().execute_chunked(total_units, |range| {
            let dst_ptr = dst_ptr as *mut f32;
            for unit in range {
                let (nt, mu) = decode_q8_unit(unit, m_units, n_tiles, panel_m);
                let m0 = mu * Q8_MT_STEP;
                let mt = (m - m0).min(Q8_MT_STEP);
                unsafe {
                    dispatch_q8_0_unit_kslice(
                        lv, tiles, lhs_q, kb_full, kb_start, kb_sub, nt, m0, mt, dst_ptr, n,
                    );
                }
            }
        });
        super::repack::record_q8_matmul(t0.elapsed().as_nanos() as u64, total_units as u64);
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (tiles, lhs_q, m, kb_full, kb_start, kb_sub, n, dst);
        unreachable!("x86 Q8_0 kernels on non-x86 arch");
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn dispatch_q8_0_unit_kslice(
    lv: X86Level,
    tiles: &[TileQ8_0],
    lhs_q: &[ActQ8_0],
    kb_full: usize,
    kb_start: usize,
    kb_sub: usize,
    nt: usize,
    m0: usize,
    mt: usize,
    dst_ptr: *mut f32,
    n: usize,
) {
    let tiles_sub = &tiles[nt * kb_full + kb_start..nt * kb_full + kb_start + kb_sub];
    if lv == X86Level::Avx512Vnni {
        match mt {
            6 => q8_vnni::unit_512::<6>(tiles_sub, lhs_q, kb_sub, 0, m0, dst_ptr.add(nt * TILE_N), n),
            5 => q8_vnni::unit_512::<5>(tiles_sub, lhs_q, kb_sub, 0, m0, dst_ptr.add(nt * TILE_N), n),
            4 => q8_vnni::unit_512::<4>(tiles_sub, lhs_q, kb_sub, 0, m0, dst_ptr.add(nt * TILE_N), n),
            3 => q8_vnni::unit_512::<3>(tiles_sub, lhs_q, kb_sub, 0, m0, dst_ptr.add(nt * TILE_N), n),
            2 => q8_vnni::unit_512::<2>(tiles_sub, lhs_q, kb_sub, 0, m0, dst_ptr.add(nt * TILE_N), n),
            _ => q8_vnni::unit_512::<1>(tiles_sub, lhs_q, kb_sub, 0, m0, dst_ptr.add(nt * TILE_N), n),
        }
    } else {
        match mt {
            6 => q8_vnni::unit_256_large::<6>(tiles_sub, lhs_q, kb_sub, 0, m0, dst_ptr.add(nt * TILE_N), n),
            5 => q8_vnni::unit_256_large::<5>(tiles_sub, lhs_q, kb_sub, 0, m0, dst_ptr.add(nt * TILE_N), n),
            4 => q8_vnni::unit_256_large::<4>(tiles_sub, lhs_q, kb_sub, 0, m0, dst_ptr.add(nt * TILE_N), n),
            3 => q8_vnni::unit_256_inreg::<3>(tiles_sub, lhs_q, kb_sub, 0, m0, dst_ptr.add(nt * TILE_N), n),
            2 => q8_vnni::unit_256_inreg::<2>(tiles_sub, lhs_q, kb_sub, 0, m0, dst_ptr.add(nt * TILE_N), n),
            _ => q8_vnni::unit_256_m1(tiles_sub, lhs_q, kb_sub, 0, m0, dst_ptr.add(nt * TILE_N), n),
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn dispatch_q8_0_unit(
    lv: X86Level,
    tiles: &[TileQ8_0],
    lhs_q: &[ActQ8_0],
    kb: usize,
    nt: usize,
    m0: usize,
    mt: usize,
    dst_ptr: *mut f32,
    n: usize,
) {
    if lv == X86Level::Avx512Vnni {
        match mt {
            6 => q8_vnni::unit_512::<6>(tiles, lhs_q, kb, nt, m0, dst_ptr, n),
            5 => q8_vnni::unit_512::<5>(tiles, lhs_q, kb, nt, m0, dst_ptr, n),
            4 => q8_vnni::unit_512::<4>(tiles, lhs_q, kb, nt, m0, dst_ptr, n),
            3 => q8_vnni::unit_512::<3>(tiles, lhs_q, kb, nt, m0, dst_ptr, n),
            2 => q8_vnni::unit_512::<2>(tiles, lhs_q, kb, nt, m0, dst_ptr, n),
            _ => q8_vnni::unit_512::<1>(tiles, lhs_q, kb, nt, m0, dst_ptr, n),
        }
    } else {
        match mt {
            6 => q8_vnni::unit_256_large::<6>(tiles, lhs_q, kb, nt, m0, dst_ptr, n),
            5 => q8_vnni::unit_256_large::<5>(tiles, lhs_q, kb, nt, m0, dst_ptr, n),
            4 => q8_vnni::unit_256_large::<4>(tiles, lhs_q, kb, nt, m0, dst_ptr, n),
            3 => q8_vnni::unit_256_inreg::<3>(tiles, lhs_q, kb, nt, m0, dst_ptr, n),
            2 => q8_vnni::unit_256_inreg::<2>(tiles, lhs_q, kb, nt, m0, dst_ptr, n),
            _ => q8_vnni::unit_256_m1(tiles, lhs_q, kb, nt, m0, dst_ptr, n),
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod q8_vnni {
    use super::*;
    use core::arch::x86_64::*;

    #[repr(C, align(32))]
    struct FAcc<const MT: usize>([[f32; TILE_N]; MT]);

    // GEMV (MT=1): unrolls 2 K-blocks with 4 independent vpdpbusd accumulators and
    // keeps both 256-bit float accumulators in registers across the entire K loop.
    #[target_feature(enable = "avx2,avxvnni,fma,f16c")]
    pub(super) unsafe fn unit_256_m1(
        tiles: &[TileQ8_0],
        lhs_q: &[ActQ8_0],
        kb: usize,
        nt: usize,
        m0: usize,
        dst_ptr: *mut f32,
        n: usize,
    ) {
        let t_base = tiles.as_ptr().add(nt * kb);
        let a_base = lhs_q.as_ptr().add(m0 * kb);
        let mut acc0 = _mm256_setzero_ps();
        let mut acc1 = _mm256_setzero_ps();
        let mut b = 0usize;
        while b + 2 <= kb {
            let t0 = &*t_base.add(b);
            let t1 = &*t_base.add(b + 1);
            let a0 = &*a_base.add(b);
            let a1 = &*a_base.add(b + 1);
            let mut sa0 = _mm256_setzero_si256();
            let mut sa1 = _mm256_setzero_si256();
            let mut sb0 = _mm256_setzero_si256();
            let mut sb1 = _mm256_setzero_si256();
            let a0_i32 = a0.qs.as_ptr() as *const i32;
            let a1_i32 = a1.qs.as_ptr() as *const i32;
            for g4 in 0..8 {
                let va = _mm256_set1_epi32(*a0_i32.add(g4));
                let vb = _mm256_set1_epi32(*a1_i32.add(g4));
                let wa0 = _mm256_load_si256(t0.qs.as_ptr().add(g4 * 64) as *const __m256i);
                let wa1 = _mm256_load_si256(t0.qs.as_ptr().add(g4 * 64 + 32) as *const __m256i);
                let wb0 = _mm256_load_si256(t1.qs.as_ptr().add(g4 * 64) as *const __m256i);
                let wb1 = _mm256_load_si256(t1.qs.as_ptr().add(g4 * 64 + 32) as *const __m256i);
                sa0 = _mm256_dpbusd_avx_epi32(sa0, wa0, va);
                sa1 = _mm256_dpbusd_avx_epi32(sa1, wa1, va);
                sb0 = _mm256_dpbusd_avx_epi32(sb0, wb0, vb);
                sb1 = _mm256_dpbusd_avx_epi32(sb1, wb1, vb);
            }
            let dwa0 = _mm256_cvtph_ps(_mm_load_si128(t0.d.as_ptr() as *const __m128i));
            let dwa1 = _mm256_cvtph_ps(_mm_load_si128(t0.d.as_ptr().add(8) as *const __m128i));
            let ad0 = _mm256_set1_ps(a0.d);
            let bs0 = _mm256_set1_ps(a0.bsum128);
            acc0 = _mm256_fmadd_ps(
                _mm256_sub_ps(_mm256_cvtepi32_ps(sa0), bs0),
                _mm256_mul_ps(dwa0, ad0),
                acc0,
            );
            acc1 = _mm256_fmadd_ps(
                _mm256_sub_ps(_mm256_cvtepi32_ps(sa1), bs0),
                _mm256_mul_ps(dwa1, ad0),
                acc1,
            );

            let dwb0 = _mm256_cvtph_ps(_mm_load_si128(t1.d.as_ptr() as *const __m128i));
            let dwb1 = _mm256_cvtph_ps(_mm_load_si128(t1.d.as_ptr().add(8) as *const __m128i));
            let ad1 = _mm256_set1_ps(a1.d);
            let bs1 = _mm256_set1_ps(a1.bsum128);
            acc0 = _mm256_fmadd_ps(
                _mm256_sub_ps(_mm256_cvtepi32_ps(sb0), bs1),
                _mm256_mul_ps(dwb0, ad1),
                acc0,
            );
            acc1 = _mm256_fmadd_ps(
                _mm256_sub_ps(_mm256_cvtepi32_ps(sb1), bs1),
                _mm256_mul_ps(dwb1, ad1),
                acc1,
            );
            b += 2;
        }
        if b < kb {
            let t0 = &*t_base.add(b);
            let a0 = &*a_base.add(b);
            let mut sa0 = _mm256_setzero_si256();
            let mut sa1 = _mm256_setzero_si256();
            let a0_i32 = a0.qs.as_ptr() as *const i32;
            for g4 in 0..8 {
                let va = _mm256_set1_epi32(*a0_i32.add(g4));
                let wa0 = _mm256_load_si256(t0.qs.as_ptr().add(g4 * 64) as *const __m256i);
                let wa1 = _mm256_load_si256(t0.qs.as_ptr().add(g4 * 64 + 32) as *const __m256i);
                sa0 = _mm256_dpbusd_avx_epi32(sa0, wa0, va);
                sa1 = _mm256_dpbusd_avx_epi32(sa1, wa1, va);
            }
            let dwa0 = _mm256_cvtph_ps(_mm_load_si128(t0.d.as_ptr() as *const __m128i));
            let dwa1 = _mm256_cvtph_ps(_mm_load_si128(t0.d.as_ptr().add(8) as *const __m128i));
            let ad0 = _mm256_set1_ps(a0.d);
            let bs0 = _mm256_set1_ps(a0.bsum128);
            acc0 = _mm256_fmadd_ps(
                _mm256_sub_ps(_mm256_cvtepi32_ps(sa0), bs0),
                _mm256_mul_ps(dwa0, ad0),
                acc0,
            );
            acc1 = _mm256_fmadd_ps(
                _mm256_sub_ps(_mm256_cvtepi32_ps(sa1), bs0),
                _mm256_mul_ps(dwa1, ad0),
                acc1,
            );
        }
        let out = dst_ptr.add(m0 * n + nt * TILE_N);
        _mm256_storeu_ps(out, acc0);
        _mm256_storeu_ps(out.add(8), acc1);
    }

    // Small-MT (MT=2, 3): 2*MT float accumulators + 2*MT int accumulators + 3 temps <= 15 YMMs.
    #[target_feature(enable = "avx2,avxvnni,fma,f16c")]
    pub(super) unsafe fn unit_256_inreg<const MT: usize>(
        tiles: &[TileQ8_0],
        lhs_q: &[ActQ8_0],
        kb: usize,
        nt: usize,
        m0: usize,
        dst_ptr: *mut f32,
        n: usize,
    ) {
        let t_base = tiles.as_ptr().add(nt * kb);
        let mut acc = [[_mm256_setzero_ps(); 2]; MT];
        for b in 0..kb {
            let tile = &*t_base.add(b);
            let mut isum = [[_mm256_setzero_si256(); 2]; MT];
            for g4 in 0..8 {
                let w0 = _mm256_load_si256(tile.qs.as_ptr().add(g4 * 64) as *const __m256i);
                let w1 = _mm256_load_si256(tile.qs.as_ptr().add(g4 * 64 + 32) as *const __m256i);
                for i in 0..MT {
                    let act_i32 = lhs_q.as_ptr().add((m0 + i) * kb + b);
                    let a = _mm256_set1_epi32(*((*act_i32).qs.as_ptr() as *const i32).add(g4));
                    isum[i][0] = _mm256_dpbusd_avx_epi32(isum[i][0], w0, a);
                    isum[i][1] = _mm256_dpbusd_avx_epi32(isum[i][1], w1, a);
                }
            }
            let dw0 = _mm256_cvtph_ps(_mm_load_si128(tile.d.as_ptr() as *const __m128i));
            let dw1 = _mm256_cvtph_ps(_mm_load_si128(tile.d.as_ptr().add(8) as *const __m128i));
            for i in 0..MT {
                let act = &*lhs_q.as_ptr().add((m0 + i) * kb + b);
                let ad = _mm256_set1_ps(act.d);
                let bs = _mm256_set1_ps(act.bsum128);
                acc[i][0] = _mm256_fmadd_ps(
                    _mm256_sub_ps(_mm256_cvtepi32_ps(isum[i][0]), bs),
                    _mm256_mul_ps(dw0, ad),
                    acc[i][0],
                );
                acc[i][1] = _mm256_fmadd_ps(
                    _mm256_sub_ps(_mm256_cvtepi32_ps(isum[i][1]), bs),
                    _mm256_mul_ps(dw1, ad),
                    acc[i][1],
                );
            }
        }
        for i in 0..MT {
            let out = dst_ptr.add((m0 + i) * n + nt * TILE_N);
            _mm256_storeu_ps(out, acc[i][0]);
            _mm256_storeu_ps(out.add(8), acc[i][1]);
        }
    }

    // Main GEMM kernel (MT=4, 5, 6): hoists the full K-block loop to eliminate
    // per-block call overhead and pointer-array rebuilds. Keeps all 2*MT integer
    // accumulators (up to 12 YMMs) + w0, w1, a (3 YMMs) = 15 YMMs live in the
    // 8-step vpdpbusd loop with zero stack spills, folding once per 32 K-values
    // into an aligned L1 buffer passed via raw pointer so LLVM does not hoist
    // facc into YMMs across the inner loop.
    #[inline(never)]
    #[target_feature(enable = "avx2,avxvnni,fma,f16c")]
    unsafe fn dot_kb_vnni<const MT: usize>(
        mut t_ptr: *const TileQ8_0,
        mut act_rows: [*const ActQ8_0; MT],
        kb: usize,
        facc_ptr: *mut f32,
    ) {
        for b in 0..kb {
            if b + 2 < kb {
                // Prefetch the full 544-byte TileQ8_0 (9 x 64 B cache lines)
                // instead of only the first 64 bytes, plus upcoming activation blocks.
                let pf = t_ptr.add(2) as *const i8;
                _mm_prefetch(pf, _MM_HINT_T0);
                _mm_prefetch(pf.add(64), _MM_HINT_T0);
                _mm_prefetch(pf.add(128), _MM_HINT_T0);
                _mm_prefetch(pf.add(192), _MM_HINT_T0);
                _mm_prefetch(pf.add(256), _MM_HINT_T0);
                _mm_prefetch(pf.add(320), _MM_HINT_T0);
                _mm_prefetch(pf.add(384), _MM_HINT_T0);
                _mm_prefetch(pf.add(448), _MM_HINT_T0);
                _mm_prefetch(pf.add(512), _MM_HINT_T0);
            }
            if b + 4 < kb {
                for i in 0..MT {
                    _mm_prefetch(act_rows[i].add(4) as *const i8, _MM_HINT_T0);
                }
            }
            let tile = &*t_ptr;
            let mut isum = [[_mm256_setzero_si256(); 2]; MT];
            for g4 in 0..8 {
                let w0 = _mm256_load_si256(tile.qs.as_ptr().add(g4 * 64) as *const __m256i);
                let w1 = _mm256_load_si256(tile.qs.as_ptr().add(g4 * 64 + 32) as *const __m256i);
                for i in 0..MT {
                    let a = _mm256_set1_epi32(*((*act_rows[i]).qs.as_ptr() as *const i32).add(g4));
                    isum[i][0] = _mm256_dpbusd_avx_epi32(isum[i][0], w0, a);
                    isum[i][1] = _mm256_dpbusd_avx_epi32(isum[i][1], w1, a);
                }
            }
            let dw0 = _mm256_cvtph_ps(_mm_load_si128(tile.d.as_ptr() as *const __m128i));
            let dw1 = _mm256_cvtph_ps(_mm_load_si128(tile.d.as_ptr().add(8) as *const __m128i));
            for i in 0..MT {
                let act = &*act_rows[i];
                let ad = _mm256_set1_ps(act.d);
                let bs = _mm256_set1_ps(act.bsum128);
                let f0 = _mm256_sub_ps(_mm256_cvtepi32_ps(isum[i][0]), bs);
                let f1 = _mm256_sub_ps(_mm256_cvtepi32_ps(isum[i][1]), bs);
                let row_ptr = facc_ptr.add(i * TILE_N);
                let c0 = _mm256_load_ps(row_ptr);
                let c1 = _mm256_load_ps(row_ptr.add(8));
                _mm256_store_ps(row_ptr, _mm256_fmadd_ps(f0, _mm256_mul_ps(dw0, ad), c0));
                _mm256_store_ps(
                    row_ptr.add(8),
                    _mm256_fmadd_ps(f1, _mm256_mul_ps(dw1, ad), c1),
                );
                act_rows[i] = act_rows[i].add(1);
            }
            t_ptr = t_ptr.add(1);
        }
    }

    #[target_feature(enable = "avx2,avxvnni,fma,f16c")]
    pub(super) unsafe fn unit_256_large<const MT: usize>(
        tiles: &[TileQ8_0],
        lhs_q: &[ActQ8_0],
        kb: usize,
        nt: usize,
        m0: usize,
        dst_ptr: *mut f32,
        n: usize,
    ) {
        let mut facc = FAcc([[0.0f32; TILE_N]; MT]);
        let t_base = tiles.as_ptr().add(nt * kb);
        let mut act_rows = [std::ptr::null::<ActQ8_0>(); MT];
        for i in 0..MT {
            act_rows[i] = lhs_q.as_ptr().add((m0 + i) * kb);
        }
        dot_kb_vnni::<MT>(t_base, act_rows, kb, facc.0.as_mut_ptr().cast::<f32>());
        for i in 0..MT {
            let out = dst_ptr.add((m0 + i) * n + nt * TILE_N);
            _mm256_storeu_ps(out, _mm256_load_ps(facc.0[i].as_ptr()));
            _mm256_storeu_ps(out.add(8), _mm256_load_ps(facc.0[i].as_ptr().add(8)));
        }
    }

    #[target_feature(enable = "avx512f,avx512vnni,avx512bw,f16c")]
    pub(super) unsafe fn unit_512<const MT: usize>(
        tiles: &[TileQ8_0],
        lhs_q: &[ActQ8_0],
        kb: usize,
        nt: usize,
        m0: usize,
        dst_ptr: *mut f32,
        n: usize,
    ) {
        let t_base = tiles.as_ptr().add(nt * kb);
        let mut acc = [_mm512_setzero_ps(); MT];
        for b in 0..kb {
            let tile = &*t_base.add(b);
            let mut isum = [_mm512_setzero_si512(); MT];
            for g4 in 0..8 {
                let w = _mm512_load_si512(tile.qs.as_ptr().add(g4 * 64) as *const _);
                for i in 0..MT {
                    let act = &*lhs_q.as_ptr().add((m0 + i) * kb + b);
                    let a = _mm512_set1_epi32(*(act.qs.as_ptr() as *const i32).add(g4));
                    isum[i] = _mm512_dpbusd_epi32(isum[i], w, a);
                }
            }
            let dw = _mm512_cvtph_ps(_mm256_load_si256(tile.d.as_ptr() as *const _));
            for i in 0..MT {
                let act = &*lhs_q.as_ptr().add((m0 + i) * kb + b);
                let f = _mm512_sub_ps(_mm512_cvtepi32_ps(isum[i]), _mm512_set1_ps(act.bsum128));
                acc[i] = _mm512_fmadd_ps(f, _mm512_mul_ps(dw, _mm512_set1_ps(act.d)), acc[i]);
            }
        }
        for i in 0..MT {
            _mm512_storeu_ps(dst_ptr.add((m0 + i) * n + nt * TILE_N), acc[i]);
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod kernels256 {
    use super::kernels::MAX_MT;
    use super::*;
    use core::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    unsafe fn bcast4_256(act: &[i8], off: usize) -> __m256i {
        _mm256_set1_epi32(std::ptr::read_unaligned(act.as_ptr().add(off) as *const i32))
    }

    #[target_feature(enable = "avx2,avxvnni")]
    unsafe fn dp_vnni(acc: __m256i, w_u8: __m256i, a_i8: __m256i) -> __m256i {
        _mm256_dpbusd_avx_epi32(acc, w_u8, a_i8)
    }

    // dpbusd stand-in for pure AVX2: maddubs (u8 x i8 -> i16 pairs) then madd against ones.
    #[target_feature(enable = "avx2")]
    unsafe fn dp_avx2(acc: __m256i, w_u8: __m256i, a_i8: __m256i) -> __m256i {
        let prod16 = _mm256_maddubs_epi16(w_u8, a_i8);
        _mm256_add_epi32(acc, _mm256_madd_epi16(prod16, _mm256_set1_epi16(1)))
    }

    macro_rules! q4k_tile_256 {
        ($fname:ident, $dp:path, $feat:literal) => {
            #[target_feature(enable = $feat)]
            pub(crate) unsafe fn $fname(
                tile: &TileQ4K,
                acts: &[&BlockQ8K],
                acc: &mut [[__m256; 2]],
            ) {
                let mask = _mm256_set1_epi8(0x0F_u8 as i8);
                for sub in 0..8 {
                    let mut isum = [[_mm256_setzero_si256(); 2]; MAX_MT];
                    for g4 in 0..4 {
                        let g = sub * 4 + g4;
                        for h in 0..2 {
                            let w = _mm256_loadu_si256(
                                tile.qs.as_ptr().add(g * TILE_N * 4 + h * 32) as *const _,
                            );
                            let lo = _mm256_and_si256(w, mask);
                            let hi = _mm256_and_si256(_mm256_srli_epi16(w, 4), mask);
                            for (m, act) in acts.iter().enumerate() {
                                let a_lo = bcast4_256(&act.qs, sub * 32 + g4 * 8);
                                let a_hi = bcast4_256(&act.qs, sub * 32 + g4 * 8 + 4);
                                isum[m][h] = $dp(isum[m][h], lo, a_lo);
                                isum[m][h] = $dp(isum[m][h], hi, a_hi);
                            }
                        }
                    }
                    for h in 0..2 {
                        let scale = _mm256_loadu_ps(tile.scales[sub].as_ptr().add(h * 8));
                        let min = _mm256_loadu_ps(tile.mins[sub].as_ptr().add(h * 8));
                        for (m, act) in acts.iter().enumerate() {
                            let dall = act.d;
                            let f = _mm256_cvtepi32_ps(isum[m][h]);
                            acc[m][h] = _mm256_fmadd_ps(
                                f,
                                _mm256_mul_ps(scale, _mm256_set1_ps(dall)),
                                acc[m][h],
                            );
                            let bsum =
                                (act.bsums[sub * 2] as i32 + act.bsums[sub * 2 + 1] as i32) as f32;
                            acc[m][h] =
                                _mm256_fnmadd_ps(min, _mm256_set1_ps(dall * bsum), acc[m][h]);
                        }
                    }
                }
            }
        };
    }
    q4k_tile_256!(q4k_tile_avxvnni, dp_vnni, "avx2,avxvnni,fma");
    q4k_tile_256!(q4k_tile_avx2, dp_avx2, "avx2,fma");

    macro_rules! q6k_tile_256 {
        ($fname:ident, $dp:path, $feat:literal) => {
            #[target_feature(enable = $feat)]
            pub(crate) unsafe fn $fname(
                tile: &TileQ6K,
                acts: &[&BlockQ8K],
                acc: &mut [[__m256; 2]],
            ) {
                for sub in 0..16 {
                    let mut isum = [[_mm256_setzero_si256(); 2]; MAX_MT];
                    for g4 in 0..4 {
                        let g = sub * 4 + g4;
                        for h in 0..2 {
                            let w = _mm256_loadu_si256(
                                tile.qs.as_ptr().add(g * TILE_N * 4 + h * 32) as *const _,
                            );
                            for (m, act) in acts.iter().enumerate() {
                                let a = bcast4_256(&act.qs, sub * 16 + g4 * 4);
                                isum[m][h] = $dp(isum[m][h], w, a);
                            }
                        }
                    }
                    for h in 0..2 {
                        let scale = _mm256_loadu_ps(tile.scales[sub].as_ptr().add(h * 8));
                        for (m, act) in acts.iter().enumerate() {
                            let dall = act.d;
                            let bsum = act.bsums[sub] as f32;
                            let f = _mm256_sub_ps(
                                _mm256_cvtepi32_ps(isum[m][h]),
                                _mm256_set1_ps(32.0 * bsum),
                            );
                            acc[m][h] = _mm256_fmadd_ps(
                                f,
                                _mm256_mul_ps(scale, _mm256_set1_ps(dall)),
                                acc[m][h],
                            );
                        }
                    }
                }
            }
        };
    }
    q6k_tile_256!(q6k_tile_avxvnni, dp_vnni, "avx2,avxvnni,fma");
    q6k_tile_256!(q6k_tile_avx2, dp_avx2, "avx2,fma");

    // q8_0 needs true dpbusd (u8 range overflows maddubs' i16 pairs), so vnni only.
    #[target_feature(enable = "avx2,avxvnni,fma")]
    pub(crate) unsafe fn q8_0_tile2_avxvnni(
        t0: &TileQ8_0,
        t1: &TileQ8_0,
        acts: &[&BlockQ8K],
        sub32: usize,
        acc: &mut [[__m256; 2]],
    ) {
        let mut isum_a = [[_mm256_setzero_si256(); 2]; MAX_MT];
        let mut isum_b = [[_mm256_setzero_si256(); 2]; MAX_MT];
        for g4 in 0..8 {
            for h in 0..2 {
                let wa =
                    _mm256_loadu_si256(t0.qs.as_ptr().add(g4 * TILE_N * 4 + h * 32) as *const _);
                let wb =
                    _mm256_loadu_si256(t1.qs.as_ptr().add(g4 * TILE_N * 4 + h * 32) as *const _);
                for (m, act) in acts.iter().enumerate() {
                    isum_a[m][h] = _mm256_dpbusd_avx_epi32(
                        isum_a[m][h],
                        wa,
                        bcast4_256(&act.qs, sub32 * 32 + g4 * 4),
                    );
                    isum_b[m][h] = _mm256_dpbusd_avx_epi32(
                        isum_b[m][h],
                        wb,
                        bcast4_256(&act.qs, (sub32 + 1) * 32 + g4 * 4),
                    );
                }
            }
        }
        for (blk, isum, tile) in [(sub32, &isum_a, t0), (sub32 + 1, &isum_b, t1)] {
            for h in 0..2 {
                let dw = _mm256_cvtph_ps(_mm_loadu_si128(tile.d.as_ptr().add(h * 8) as *const _));
                for (m, act) in acts.iter().enumerate() {
                    let bsum = (act.bsums[blk * 2] as i32 + act.bsums[blk * 2 + 1] as i32) as f32;
                    let f =
                        _mm256_sub_ps(_mm256_cvtepi32_ps(isum[m][h]), _mm256_set1_ps(128.0 * bsum));
                    acc[m][h] =
                        _mm256_fmadd_ps(f, _mm256_mul_ps(dw, _mm256_set1_ps(act.d)), acc[m][h]);
                }
            }
        }
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    fn decode_q8_unit_is_bijection() {
        for &(m_units, n_tiles, kb) in &[
            (175, 192, 384), // 512x512 linear2
            (175, 1728, 96), // 512x512 linear1
            (688, 192, 384), // 1024x1024 linear2
            (7, 5, 16),      // small
            (1, 16, 128),    // single row
        ] {
            let panel_m = q8_panel_m_units(m_units, kb);
            let total = m_units * n_tiles;
            let mut seen = vec![false; total];
            for u in 0..total {
                let (nt, mu) = decode_q8_unit(u, m_units, n_tiles, panel_m);
                assert!(
                    nt < n_tiles && mu < m_units,
                    "oob ({nt}, {mu}) for ({m_units}, {n_tiles}, {panel_m})"
                );
                let idx = nt * m_units + mu;
                assert!(!seen[idx], "duplicate ({nt}, {mu})");
                seen[idx] = true;
            }
            assert!(seen.iter().all(|&v| v));
        }
    }

    #[test]
    fn matmul_t_kslice_sums_to_full() {
        let (m, n, k1, k2) = (37usize, 48usize, 96usize, 160usize);
        let k = k1 + k2;
        let kb = k / QK8_0;
        let blk_bytes = std::mem::size_of::<BlockQ8_0>();
        let mut raw = vec![0u8; n * kb * blk_bytes];
        for r in 0..n {
            for b in 0..kb {
                let off = (r * kb + b) * blk_bytes;
                let d = f16::from_f32(0.02 + ((r + b) % 7) as f32 * 0.01);
                raw[off..off + 2].copy_from_slice(&d.to_bits().to_le_bytes());
                for i in 0..QK8_0 {
                    let q = (((r * 13 + b * 7 + i * 3) % 21) as i32 - 10) as i8;
                    raw[off + 2 + i] = q as u8;
                }
            }
        }
        let packed = PackedQ8_0::from_raw_bytes(&raw, n, k);
        let lhs: Vec<f32> = (0..m * k)
            .map(|i| ((i * 17 + 5) % 101) as f32 * 0.02 - 1.0)
            .collect();
        let mut lhs_a = vec![0f32; m * k1];
        let mut lhs_b = vec![0f32; m * k2];
        for row in 0..m {
            lhs_a[row * k1..(row + 1) * k1].copy_from_slice(&lhs[row * k..row * k + k1]);
            lhs_b[row * k2..(row + 1) * k2].copy_from_slice(&lhs[row * k + k1..(row + 1) * k]);
        }

        let mut full = vec![0f32; m * n];
        let mut part_a = vec![0f32; m * n];
        let mut part_b = vec![0f32; m * n];
        packed.matmul_t((m, k, n), &lhs, &mut full).unwrap();
        assert!(packed.matmul_t_kslice(m, 0, k1, &lhs_a, &mut part_a).unwrap());
        assert!(packed.matmul_t_kslice(m, k1, k2, &lhs_b, &mut part_b).unwrap());
        for i in 0..m * n {
            let sum = part_a[i] + part_b[i];
            assert!(
                (sum - full[i]).abs() <= 1e-3,
                "kslice mismatch at {i}: sum={sum} full={} diff={}",
                full[i],
                (sum - full[i]).abs()
            );
        }
        // Unaligned k_start returns Ok(false).
        assert!(!packed.matmul_t_kslice(m, 16, 32, &lhs[..m * 32], &mut part_a).unwrap());
    }
}
