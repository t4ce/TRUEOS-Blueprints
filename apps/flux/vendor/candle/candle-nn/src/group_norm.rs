//! Group Normalization.
//!
//! This layer applies Group Normalization over a mini-batch of inputs.
use candle::{DType, Result, Tensor};

// This group norm version handles both weight and bias so removes the mean.
#[derive(Clone, Debug)]
pub struct GroupNorm {
    weight: Tensor,
    bias: Tensor,
    eps: f64,
    num_channels: usize,
    num_groups: usize,
}

impl GroupNorm {
    pub fn new(
        weight: Tensor,
        bias: Tensor,
        num_channels: usize,
        num_groups: usize,
        eps: f64,
    ) -> Result<Self> {
        if !num_channels.is_multiple_of(num_groups) {
            candle::bail!(
                "GroupNorm: num_groups ({num_groups}) must divide num_channels ({num_channels})"
            )
        }
        Ok(Self {
            weight,
            bias,
            eps,
            num_channels,
            num_groups,
        })
    }
}

impl GroupNorm {
    /// Fused GroupNorm (and optional SiLU) over contiguous F32 CPU tensors.
    ///
    /// Reduces the stock 9-pass / 8-allocation graph into 2 streaming reads + 1
    /// write + 1 allocation across `external_range_runner()` (using
    /// `b_sz * num_channels` units so all APs engage even when `num_groups=32`).
    fn forward_impl(&self, x: &Tensor, apply_silu: bool) -> Result<Tensor> {
        let x_shape = x.dims();
        if x_shape.len() <= 2 {
            candle::bail!("input rank for GroupNorm should be at least 3");
        }
        let (b_sz, n_channels) = (x_shape[0], x_shape[1]);
        if n_channels != self.num_channels {
            candle::bail!(
                "unexpected num-channels in GroupNorm ({n_channels} <> {}",
                self.num_channels
            )
        }
        let spatial: usize = x_shape[2..].iter().product();
        if x.dtype() == DType::F32
            && self.weight.dtype() == DType::F32
            && self.bias.dtype() == DType::F32
            && spatial > 0
            && x.is_contiguous()
            && self.weight.is_contiguous()
            && self.bias.is_contiguous()
            && matches!(x.device(), candle::Device::Cpu)
        {
            return self.forward_f32_fused(x, b_sz, n_channels, spatial, apply_silu);
        }

        let hidden_size = spatial * n_channels / self.num_groups;
        let x_dtype = x.dtype();
        let internal_dtype = match x_dtype {
            DType::F16 | DType::BF16 => DType::F32,
            d => d,
        };
        let x = x.reshape((b_sz, self.num_groups, hidden_size))?;
        let x = x.to_dtype(internal_dtype)?;
        let mean_x = (x.sum_keepdim(2)? / hidden_size as f64)?;
        let x = x.broadcast_sub(&mean_x)?;
        let norm_x = (x.sqr()?.sum_keepdim(2)? / hidden_size as f64)?;
        let x_normed = x.broadcast_div(&(norm_x + self.eps)?.sqrt()?)?;
        let mut w_dims = vec![1; x_shape.len()];
        w_dims[1] = n_channels;
        let weight = self.weight.reshape(w_dims.clone())?;
        let bias = self.bias.reshape(w_dims)?;
        let out = x_normed
            .to_dtype(x_dtype)?
            .reshape(x_shape)?
            .broadcast_mul(&weight)?
            .broadcast_add(&bias)?;
        if apply_silu {
            out.silu()
        } else {
            Ok(out)
        }
    }

    fn forward_f32_fused(
        &self,
        x: &Tensor,
        b_sz: usize,
        n_channels: usize,
        spatial: usize,
        apply_silu: bool,
    ) -> Result<Tensor> {
        let (xs, xl) = x.storage_and_layout();
        let (ws, wl) = self.weight.storage_and_layout();
        let (bs, bl) = self.bias.storage_and_layout();
        let (candle::Storage::Cpu(candle::CpuStorage::F32(xv)),
             candle::Storage::Cpu(candle::CpuStorage::F32(wv)),
             candle::Storage::Cpu(candle::CpuStorage::F32(bv))) = (&*xs, &*ws, &*bs)
        else {
            unreachable!("checked CPU F32 storage above");
        };
        let x_slice = &xv[xl.start_offset()..xl.start_offset() + b_sz * n_channels * spatial];
        let w_slice = &wv[wl.start_offset()..wl.start_offset() + n_channels];
        let b_slice = &bv[bl.start_offset()..bl.start_offset() + n_channels];

        let total_ch = b_sz * n_channels;
        // Per-channel Welford stats in f64 (mean, m2) for numerical stability.
        let mut ch_mean = vec![0.0f64; total_ch];
        let mut ch_m2 = vec![0.0f64; total_ch];

        struct StatsCtx {
            x_ptr: usize,
            mean_ptr: usize,
            m2_ptr: usize,
            spatial: usize,
        }
        fn run_stats(ctx_ptr: usize, range: std::ops::Range<usize>) {
            let ctx = unsafe { &*(ctx_ptr as *const StatsCtx) };
            let x_ptr = ctx.x_ptr as *const f32;
            let mean_ptr = ctx.mean_ptr as *mut f64;
            let m2_ptr = ctx.m2_ptr as *mut f64;
            let sp = ctx.spatial;
            for ch in range {
                let row = unsafe { std::slice::from_raw_parts(x_ptr.add(ch * sp), sp) };
                // Shifted sum + sum-of-squares in f64: no division in the hot
                // loop (auto-vectorizes) and avoids catastrophic cancellation.
                let anchor = row[0] as f64;
                let mut s1 = 0.0f64;
                let mut s2 = 0.0f64;
                for &v in row {
                    let d = v as f64 - anchor;
                    s1 += d;
                    s2 += d * d;
                }
                let n = sp as f64;
                let mean = anchor + s1 / n;
                let m2 = (s2 - (s1 * s1) / n).max(0.0);
                unsafe {
                    *mean_ptr.add(ch) = mean;
                    *m2_ptr.add(ch) = m2;
                }
            }
        }

        let stats_ctx = Box::new(StatsCtx {
            x_ptr: x_slice.as_ptr() as usize,
            mean_ptr: ch_mean.as_mut_ptr() as usize,
            m2_ptr: ch_m2.as_mut_ptr() as usize,
            spatial,
        });
        let stats_ptr = (&*stats_ctx as *const StatsCtx) as usize;
        if total_ch >= 64 {
            if let Some(runner) = candle::quantized::repack::external_range_runner() {
                runner(total_ch, stats_ptr, run_stats);
            } else {
                use rayon::prelude::*;
                (0..total_ch).into_par_iter().for_each(|ch| {
                    run_stats(stats_ptr, ch..ch + 1);
                });
            }
        } else {
            run_stats(stats_ptr, 0..total_ch);
        }
        drop(stats_ctx);

        // Merge per-channel (mean, m2) into per-group (mean, inv_std) via Chan's formula.
        let ch_per_group = n_channels / self.num_groups;
        let sp_f = spatial as f64;
        let mut grp_mean = vec![0.0f32; b_sz * self.num_groups];
        let mut grp_inv_std = vec![0.0f32; b_sz * self.num_groups];
        for b in 0..b_sz {
            for g in 0..self.num_groups {
                let c0 = b * n_channels + g * ch_per_group;
                let mut n = 0.0f64;
                let mut mean = 0.0f64;
                let mut m2 = 0.0f64;
                for c in c0..c0 + ch_per_group {
                    let nc = sp_f;
                    let mc = ch_mean[c];
                    let m2c = ch_m2[c];
                    if n == 0.0 {
                        n = nc;
                        mean = mc;
                        m2 = m2c;
                    } else {
                        let total = n + nc;
                        let delta = mc - mean;
                        mean += delta * (nc / total);
                        m2 += m2c + delta * delta * (n * nc / total);
                        n = total;
                    }
                }
                let var = m2 / n;
                grp_mean[b * self.num_groups + g] = mean as f32;
                grp_inv_std[b * self.num_groups + g] = (1.0 / (var + self.eps).sqrt()) as f32;
            }
        }

        // Single output allocation + fused normalize / affine / optional SiLU.
        let mut out = Vec::<f32>::with_capacity(total_ch * spatial);
        unsafe { out.set_len(total_ch * spatial) };

        struct ApplyCtx {
            x_ptr: usize,
            out_ptr: usize,
            w_ptr: usize,
            b_ptr: usize,
            gm_ptr: usize,
            gi_ptr: usize,
            n_channels: usize,
            ch_per_group: usize,
            num_groups: usize,
            spatial: usize,
            apply_silu: bool,
        }
        fn run_apply(ctx_ptr: usize, range: std::ops::Range<usize>) {
            let ctx = unsafe { &*(ctx_ptr as *const ApplyCtx) };
            let x_ptr = ctx.x_ptr as *const f32;
            let out_ptr = ctx.out_ptr as *mut f32;
            let w_ptr = ctx.w_ptr as *const f32;
            let b_ptr = ctx.b_ptr as *const f32;
            let gm_ptr = ctx.gm_ptr as *const f32;
            let gi_ptr = ctx.gi_ptr as *const f32;
            let sp = ctx.spatial;
            for ch in range {
                let b = ch / ctx.n_channels;
                let c = ch % ctx.n_channels;
                let g = c / ctx.ch_per_group;
                let g_idx = b * ctx.num_groups + g;
                let mean = unsafe { *gm_ptr.add(g_idx) };
                let inv_std = unsafe { *gi_ptr.add(g_idx) };
                let w = unsafe { *w_ptr.add(c) };
                let bias = unsafe { *b_ptr.add(c) };
                let scale = w * inv_std;
                let shift = bias - mean * scale;
                let src = unsafe { std::slice::from_raw_parts(x_ptr.add(ch * sp), sp) };
                let dst = unsafe { std::slice::from_raw_parts_mut(out_ptr.add(ch * sp), sp) };
                if ctx.apply_silu {
                    for (d, &v) in dst.iter_mut().zip(src.iter()) {
                        let y = v * scale + shift;
                        *d = y / (1.0 + (-y).exp());
                    }
                } else {
                    for (d, &v) in dst.iter_mut().zip(src.iter()) {
                        *d = v * scale + shift;
                    }
                }
            }
        }

        let apply_ctx = Box::new(ApplyCtx {
            x_ptr: x_slice.as_ptr() as usize,
            out_ptr: out.as_mut_ptr() as usize,
            w_ptr: w_slice.as_ptr() as usize,
            b_ptr: b_slice.as_ptr() as usize,
            gm_ptr: grp_mean.as_ptr() as usize,
            gi_ptr: grp_inv_std.as_ptr() as usize,
            n_channels,
            ch_per_group,
            num_groups: self.num_groups,
            spatial,
            apply_silu,
        });
        let apply_ptr = (&*apply_ctx as *const ApplyCtx) as usize;
        if total_ch >= 64 {
            if let Some(runner) = candle::quantized::repack::external_range_runner() {
                runner(total_ch, apply_ptr, run_apply);
            } else {
                use rayon::prelude::*;
                (0..total_ch).into_par_iter().for_each(|ch| {
                    run_apply(apply_ptr, ch..ch + 1);
                });
            }
        } else {
            run_apply(apply_ptr, 0..total_ch);
        }
        drop(apply_ctx);

        Tensor::from_vec(out, x.shape(), x.device())
    }

    pub fn forward_silu(&self, x: &Tensor) -> Result<Tensor> {
        self.forward_impl(x, true)
    }
}

impl crate::Module for GroupNorm {
    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        self.forward_impl(x, false)
    }
}

pub fn group_norm(
    num_groups: usize,
    num_channels: usize,
    eps: f64,
    vb: crate::VarBuilder,
) -> Result<GroupNorm> {
    let weight = vb.get_with_hints(num_channels, "weight", crate::Init::Const(1.))?;
    let bias = vb.get_with_hints(num_channels, "bias", crate::Init::Const(0.))?;
    GroupNorm::new(weight, bias, num_channels, num_groups, eps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn test_range_runner(
        total_units: usize,
        ctx_ptr: usize,
        run_range: fn(usize, std::ops::Range<usize>),
    ) {
        let n_threads = 4usize;
        let chunk = total_units.div_ceil(n_threads * 4).max(1);
        let cursor = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..n_threads {
                let cursor = Arc::clone(&cursor);
                s.spawn(move || loop {
                    let start = cursor.fetch_add(chunk, Ordering::Relaxed);
                    if start >= total_units {
                        break;
                    }
                    let end = (start + chunk).min(total_units);
                    run_range(ctx_ptr, start..end);
                });
            }
        });
    }

    #[test]
    fn group_norm_fused_and_silu_match_reference() {
        let dev = candle::Device::Cpu;
        let (b, c, h, w, groups, eps) = (1usize, 128usize, 32usize, 32usize, 32usize, 1e-6f64);
        let x_data: Vec<f32> = (0..b * c * h * w)
            .map(|i| ((i * 31 + 11) % 251) as f32 * 0.02 - 2.5)
            .collect();
        let w_data: Vec<f32> = (0..c).map(|i| 0.5 + (i % 13) as f32 * 0.1).collect();
        let b_data: Vec<f32> = (0..c).map(|i| (i as f32 - 64.0) * 0.01).collect();

        let x = Tensor::from_vec(x_data.clone(), (b, c, h, w), &dev).unwrap();
        let weight = Tensor::from_vec(w_data.clone(), c, &dev).unwrap();
        let bias = Tensor::from_vec(b_data.clone(), c, &dev).unwrap();
        let gn = GroupNorm::new(weight, bias, c, groups, eps).unwrap();

        // Scalar reference per group.
        let ch_per_grp = c / groups;
        let spatial = h * w;
        let mut ref_gn = vec![0.0f32; b * c * spatial];
        let mut ref_silu = vec![0.0f32; b * c * spatial];
        for g in 0..groups {
            let start = g * ch_per_grp * spatial;
            let len = ch_per_grp * spatial;
            let slice = &x_data[start..start + len];
            let mean: f64 = slice.iter().map(|&v| v as f64).sum::<f64>() / len as f64;
            let var: f64 = slice
                .iter()
                .map(|&v| {
                    let d = v as f64 - mean;
                    d * d
                })
                .sum::<f64>()
                / len as f64;
            let inv_std = 1.0 / (var + eps).sqrt();
            for lc in 0..ch_per_grp {
                let ch = g * ch_per_grp + lc;
                for p in 0..spatial {
                    let idx = ch * spatial + p;
                    let y = (((x_data[idx] as f64 - mean) * inv_std) as f32) * w_data[ch] + b_data[ch];
                    ref_gn[idx] = y;
                    ref_silu[idx] = y / (1.0 + (-y).exp());
                }
            }
        }

        candle::quantized::repack::set_external_range_runner(Some(test_range_runner));
        let out_gn = gn.forward_impl(&x, false).unwrap().flatten_all().unwrap().to_vec1::<f32>().unwrap();
        let out_silu = gn.forward_silu(&x).unwrap().flatten_all().unwrap().to_vec1::<f32>().unwrap();
        candle::quantized::repack::set_external_range_runner(None);

        for (i, (a, r)) in out_gn.iter().zip(&ref_gn).enumerate() {
            assert!((a - r).abs() < 1e-4, "gn mismatch at {i}: got {a} expected {r}");
        }
        for (i, (a, r)) in out_silu.iter().zip(&ref_silu).enumerate() {
            assert!((a - r).abs() < 1e-4, "gn+silu mismatch at {i}: got {a} expected {r}");
        }
    }
}
