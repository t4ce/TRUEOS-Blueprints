use std::borrow::Cow;

use rayon::iter::{IntoParallelIterator, ParallelIterator};

use crate::{
    conv::ParamsConv2D,
    cpu_backend::{copy_strided_src_, Im2Col, Map1, Map2, MatMul},
    shape::dims4,
    Layout, Result, WithDType,
};

pub(super) struct Conv2D<'a>(pub(super) &'a crate::conv::ParamsConv2D);

#[allow(dead_code)]
enum Conv2dImpl {
    TiledIm2Col,
    FullIm2Col,
    Direct,
}

const DEFAULT_CONV2D_IMPL: Conv2dImpl = Conv2dImpl::TiledIm2Col;

impl Map2 for Conv2D<'_> {
    const OP: &'static str = "conv2d";
    fn f<T: WithDType + num_traits::Num + Copy + 'static>(
        &self,
        inp: &[T],
        inp_l: &Layout,
        k: &[T],
        k_l: &Layout,
    ) -> Result<Vec<T>> {
        let p = self.0;

        // Specialization: pick the best algorithm based on parameters.
        // 1x1 convolutions with stride=1, padding=0, dilation=1
        if p.k_h == 1 && p.k_w == 1 && p.stride == 1 && p.padding == 0 && p.dilation == 1 {
            return conv2d_1x1(p, inp, inp_l, k, k_l);
        } else if p.k_h == 1 && p.k_w == 1 {
            // Other 1x1 convolutions for now are assumed faster with full im2col,
            // although with large enough input size, tiled will start beating it.
            return conv2d_im2col_gemm(p, inp, inp_l, k, k_l);
        }
        // TODO other cases

        // No fast path, fallback to default general impl.
        match DEFAULT_CONV2D_IMPL {
            Conv2dImpl::TiledIm2Col => conv2d_tiled(p, inp, inp_l, k, k_l),
            Conv2dImpl::Direct => conv2d_direct(p, inp, inp_l, k, k_l),
            Conv2dImpl::FullIm2Col => conv2d_im2col_gemm(p, inp, inp_l, k, k_l),
        }
    }
}

/// Fast kernel for 1x1 convolutions with stride=1, padding=0, dilation=1
/// These are just matrix multiplications: [c_out, c_in] @ [c_in, b*h*w] -> [c_out, b*h*w].
fn conv2d_1x1<T: WithDType + num_traits::Num + Copy + 'static>(
    p: &ParamsConv2D,
    inp: &[T],
    inp_l: &Layout,
    k: &[T],
    k_l: &Layout,
) -> Result<Vec<T>> {
    let inp = &inp[inp_l.start_offset()..];
    let inp_stride = inp_l.stride();
    let (inp_s0, inp_s1, inp_s2, inp_s3) =
        (inp_stride[0], inp_stride[1], inp_stride[2], inp_stride[3]);
    let k = &k[k_l.start_offset()..];
    let k_stride = k_l.stride();
    let (k_s0, k_s1) = (k_stride[0], k_stride[1]);
    let (out_h, out_w) = (p.out_h(), p.out_w());

    let spatial_size = out_h * out_w;
    let dst = vec![T::zero(); p.b_size * p.c_out * spatial_size];
    let k_reshaped: Cow<[T]> = if k_s0 == p.c_in && k_s1 == 1 {
        // Already contiguous, use slice directly
        Cow::Borrowed(&k[..p.c_out * p.c_in])
    } else {
        // Reshape kernel to [c_out, c_in]
        let mut k_reshaped = Vec::with_capacity(p.c_out * p.c_in);
        (0..p.c_out).for_each(|c_out_idx| {
            (0..p.c_in).for_each(|c_in_idx| {
                let k_idx = c_out_idx * k_s0 + c_in_idx * k_s1;
                k_reshaped.push(k[k_idx]);
            });
        });
        Cow::Owned(k_reshaped)
    };
    let k_layout = Layout::contiguous((p.c_out, p.c_in));

    // Process each batch across spatial tiles via `external_range_runner()` when available.
    if matches!(T::DTYPE, crate::DType::F32 | crate::DType::F64)
        && inp_s1 == spatial_size
        && inp_s2 == p.i_w
        && inp_s3 == 1
        && spatial_size >= 64
    {
        let tile_cap = (spatial_size.div_ceil(128).max(64).min(512) / 16).max(1) * 16;
        let num_tiles = spatial_size.div_ceil(tile_cap);
        let total_units = p.b_size * num_tiles;
        struct Conv1x1Ctx {
            inp_ptr: usize,
            k_ptr: usize,
            dst_ptr: usize,
            inp_s0: usize,
            c_in: usize,
            c_out: usize,
            spatial_size: usize,
            tile_cap: usize,
            num_tiles: usize,
        }
        fn run_1x1<T: WithDType + Copy + 'static>(ctx_ptr: usize, range: std::ops::Range<usize>) {
            let ctx = unsafe { &*(ctx_ptr as *const Conv1x1Ctx) };
            for unit in range {
                let b_idx = unit / ctx.num_tiles;
                let tile_idx = unit % ctx.num_tiles;
                let tile_start = tile_idx * ctx.tile_cap;
                let tile_size = (ctx.spatial_size - tile_start).min(ctx.tile_cap);
                let inp_base = b_idx * ctx.inp_s0 + tile_start;
                let out_base = b_idx * ctx.c_out * ctx.spatial_size + tile_start;
                match T::DTYPE {
                    crate::DType::F32 => unsafe {
                        gemm::gemm(
                            ctx.c_out,
                            tile_size,
                            ctx.c_in,
                            (ctx.dst_ptr as *mut f32).add(out_base),
                            1,
                            ctx.spatial_size as isize,
                            false,
                            ctx.k_ptr as *const f32,
                            1,
                            ctx.c_in as isize,
                            (ctx.inp_ptr as *const f32).add(inp_base),
                            1,
                            ctx.spatial_size as isize,
                            0.0f32,
                            1.0f32,
                            false,
                            false,
                            false,
                            gemm::Parallelism::None,
                        );
                    },
                    crate::DType::F64 => unsafe {
                        gemm::gemm(
                            ctx.c_out,
                            tile_size,
                            ctx.c_in,
                            (ctx.dst_ptr as *mut f64).add(out_base),
                            1,
                            ctx.spatial_size as isize,
                            false,
                            ctx.k_ptr as *const f64,
                            1,
                            ctx.c_in as isize,
                            (ctx.inp_ptr as *const f64).add(inp_base),
                            1,
                            ctx.spatial_size as isize,
                            0.0f64,
                            1.0f64,
                            false,
                            false,
                            false,
                            gemm::Parallelism::None,
                        );
                    },
                    _ => unreachable!(),
                }
            }
        }
        let ctx = Box::new(Conv1x1Ctx {
            inp_ptr: inp.as_ptr() as usize,
            k_ptr: k_reshaped.as_ptr() as usize,
            dst_ptr: dst.as_ptr() as usize,
            inp_s0,
            c_in: p.c_in,
            c_out: p.c_out,
            spatial_size,
            tile_cap,
            num_tiles,
        });
        let ctx_ptr = (&*ctx as *const Conv1x1Ctx) as usize;
        if let Some(runner) = crate::quantized::repack::external_range_runner() {
            runner(total_units, ctx_ptr, run_1x1::<T>);
        } else {
            (0..total_units).into_par_iter().for_each(|unit| {
                run_1x1::<T>(ctx_ptr, unit..unit + 1);
            });
        }
        return Ok(dst);
    }

    (0..p.b_size).into_par_iter().try_for_each(|b_idx| {
        // Reshape input to [c_in, h*w] for this batch
        let mut inp_reshaped = Vec::with_capacity(p.c_in * spatial_size);
        for c_in_idx in 0..p.c_in {
            for h_idx in 0..p.i_h {
                for w_idx in 0..p.i_w {
                    let inp_idx =
                        b_idx * inp_s0 + c_in_idx * inp_s1 + h_idx * inp_s2 + w_idx * inp_s3;
                    inp_reshaped.push(inp[inp_idx]);
                }
            }
        }
        let inp_layout = Layout::contiguous((p.c_in, spatial_size));

        // Perform matmul: [c_out, c_in] @ [c_in, spatial_size] -> [c_out, spatial_size]
        let matmul = MatMul((1, p.c_out, spatial_size, p.c_in));
        let result = matmul.f(&k_reshaped, &k_layout, &inp_reshaped, &inp_layout)?;

        // Copy result to output
        let out_offset = b_idx * p.c_out * spatial_size;
        for (i, r) in result.iter().enumerate() {
            unsafe {
                let ptr = dst.as_ptr().add(out_offset + i) as *mut T;
                *ptr = *r;
            }
        }
        Ok::<(), crate::Error>(())
    })?;

    Ok(dst)
}

/// General tiled convolution implementation using gemm.
///
/// Uses pixel-major im2col tiles with contiguous channel copies, writes directly
/// into the NCHW output via strided `gemm::gemm`, and dispatches across
/// `external_range_runner()` when installed (falling back to rayon otherwise).
fn conv2d_tiled<T: WithDType + num_traits::Num + Copy + 'static>(
    p: &ParamsConv2D,
    inp: &[T],
    inp_l: &Layout,
    k: &[T],
    k_l: &Layout,
) -> Result<Vec<T>> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    let inp = &inp[inp_l.start_offset()..];
    let (inp_s0, inp_s1, inp_s2, inp_s3) = dims4(inp_l.stride())?;
    let k = &k[k_l.start_offset()..];
    let (k_s0, k_s1, k_s2, k_s3) = dims4(k_l.stride())?;
    let (out_h, out_w) = (p.out_h(), p.out_w());
    let total_out_pixels = out_h * out_w;

    // Output shape: [b_size, c_out, out_h, out_w].
    let mut dst = vec![T::zero(); p.b_size * p.c_out * total_out_pixels];
    if total_out_pixels == 0 || p.b_size == 0 || p.c_out == 0 {
        return Ok(dst);
    }

    // Convert NCHW input to NHWC layout so `c_in` is stride-1 for contiguous im2col copies.
    let cont_s0 = p.i_h * p.i_w * p.c_in;
    let cont_s1 = p.i_w * p.c_in;
    let cont_s2 = p.c_in;
    let mut inp_cont = alloc_uninit_vec::<T>(p.b_size * cont_s0);

    struct TransposeCtx {
        inp_ptr: usize,
        out_ptr: usize,
        inp_s0: usize,
        inp_s1: usize,
        inp_s2: usize,
        inp_s3: usize,
        cont_s0: usize,
        cont_s1: usize,
        cont_s2: usize,
        i_h: usize,
        i_w: usize,
        c_in: usize,
    }
    fn run_transpose_rows<T: Copy>(ctx_ptr: usize, range: std::ops::Range<usize>) {
        let ctx = unsafe { &*(ctx_ptr as *const TransposeCtx) };
        let inp = ctx.inp_ptr as *const T;
        let out = ctx.out_ptr as *mut T;
        for row in range {
            let b_idx = row / ctx.i_h;
            let h_idx = row % ctx.i_h;
            let src_bh = b_idx * ctx.inp_s0 + h_idx * ctx.inp_s2;
            let dst_bh = b_idx * ctx.cont_s0 + h_idx * ctx.cont_s1;
            for w_idx in 0..ctx.i_w {
                let src_bhw = src_bh + w_idx * ctx.inp_s3;
                let dst_bhw = dst_bh + w_idx * ctx.cont_s2;
                for c_idx in 0..ctx.c_in {
                    unsafe {
                        *out.add(dst_bhw + c_idx) = *inp.add(src_bhw + c_idx * ctx.inp_s1);
                    }
                }
            }
        }
    }

    let total_rows = p.b_size * p.i_h;
    if total_rows >= 64 {
        if let Some(runner) = crate::quantized::repack::external_range_runner() {
            let ctx = Box::new(TransposeCtx {
                inp_ptr: inp.as_ptr() as usize,
                out_ptr: inp_cont.as_mut_ptr() as usize,
                inp_s0,
                inp_s1,
                inp_s2,
                inp_s3,
                cont_s0,
                cont_s1,
                cont_s2,
                i_h: p.i_h,
                i_w: p.i_w,
                c_in: p.c_in,
            });
            let ctx_ptr = (&*ctx as *const TransposeCtx) as usize;
            runner(total_rows, ctx_ptr, run_transpose_rows::<T>);
            drop(ctx);
        } else {
            let ctx = TransposeCtx {
                inp_ptr: inp.as_ptr() as usize,
                out_ptr: inp_cont.as_mut_ptr() as usize,
                inp_s0,
                inp_s1,
                inp_s2,
                inp_s3,
                cont_s0,
                cont_s1,
                cont_s2,
                i_h: p.i_h,
                i_w: p.i_w,
                c_in: p.c_in,
            };
            let ctx_ptr = (&ctx as *const TransposeCtx) as usize;
            (0..total_rows).into_par_iter().for_each(|row| {
                run_transpose_rows::<T>(ctx_ptr, row..row + 1);
            });
        }
    } else {
        let ctx = TransposeCtx {
            inp_ptr: inp.as_ptr() as usize,
            out_ptr: inp_cont.as_mut_ptr() as usize,
            inp_s0,
            inp_s1,
            inp_s2,
            inp_s3,
            cont_s0,
            cont_s1,
            cont_s2,
            i_h: p.i_h,
            i_w: p.i_w,
            c_in: p.c_in,
        };
        run_transpose_rows::<T>((&ctx as *const TransposeCtx) as usize, 0..total_rows);
    }

    // Flatten kernel [c_out, c_in, k_h, k_w] -> [c_out, k_h * k_w * c_in].
    let k_size = p.c_in * p.k_h * p.k_w;
    let mut k_flat = Vec::with_capacity(p.c_out * k_size);
    for dst_c_idx in 0..p.c_out {
        for kh in 0..p.k_h {
            for kw in 0..p.k_w {
                for c_in_idx in 0..p.c_in {
                    let k_idx = dst_c_idx * k_s0 + c_in_idx * k_s1 + kh * k_s2 + kw * k_s3;
                    k_flat.push(k[k_idx]);
                }
            }
        }
    }

    // Size tiles so that:
    // 1. We expose at least 64 units to `external_range_runner` whenever possible
    //    (engaging all APs even on 64x64 and 128x128 VAE stages).
    // 2. Each worker's pixel-major `col_tile` stays around <= 1.5 MiB (L2-friendly).
    // 3. Tile boundaries stay 16-element aligned to avoid false sharing in NCHW `dst`.
    let elem_bytes = std::mem::size_of::<T>().max(1);
    let max_tile_for_l2 = ((1536 * 1024) / (k_size.max(1) * elem_bytes)).max(64);
    let min_tiles_tile = total_out_pixels.div_ceil(128).max(64);
    let raw_tile = min_tiles_tile.min(max_tile_for_l2).min(512);
    let tile_cap = (raw_tile / 16).max(1) * 16;

    let num_tiles = total_out_pixels.div_ceil(tile_cap);
    let total_units = p.b_size * num_tiles;

    struct ConvTileCtx {
        inp_ptr: usize,
        inp_len: usize,
        k_ptr: usize,
        k_len: usize,
        dst_ptr: usize,
        cont_s0: usize,
        cont_s1: usize,
        cont_s2: usize,
        i_h: usize,
        i_w: usize,
        c_in: usize,
        c_out: usize,
        k_h: usize,
        k_w: usize,
        k_size: usize,
        stride: usize,
        padding: usize,
        dilation: usize,
        out_w: usize,
        total_out_pixels: usize,
        tile_cap: usize,
        num_tiles: usize,
        has_err: AtomicBool,
        err: Mutex<Option<crate::Error>>,
    }

    fn run_conv_tiles<T: WithDType + num_traits::Num + Copy + 'static>(
        ctx_ptr: usize,
        range: std::ops::Range<usize>,
    ) {
        let ctx = unsafe { &*(ctx_ptr as *const ConvTileCtx) };
        if ctx.has_err.load(Ordering::Relaxed) {
            return;
        }
        let inp_cont = unsafe { std::slice::from_raw_parts(ctx.inp_ptr as *const T, ctx.inp_len) };
        let k_flat = unsafe { std::slice::from_raw_parts(ctx.k_ptr as *const T, ctx.k_len) };
        let dst_base_ptr = ctx.dst_ptr as *mut T;
        let k_size = ctx.k_size;
        let c_in = ctx.c_in;
        let kw_cin = ctx.k_w * c_in;
        let i_h_i = ctx.i_h as isize;
        let i_w_i = ctx.i_w as isize;
        let pad_i = ctx.padding as isize;

        // Reusable pixel-major im2col buffer [tile_size, k_size] across all tiles in this chunk.
        let mut col_tile = alloc_uninit_vec::<T>(ctx.tile_cap * k_size);
        let k_layout = Layout::contiguous((ctx.c_out, k_size));

        for unit in range {
            let b_idx = unit / ctx.num_tiles;
            let tile_idx = unit % ctx.num_tiles;
            let tile_start = tile_idx * ctx.tile_cap;
            let tile_end = (tile_start + ctx.tile_cap).min(ctx.total_out_pixels);
            let tile_size = tile_end - tile_start;
            let inp_offset = b_idx * ctx.cont_s0;
            let out_batch_offset = b_idx * ctx.c_out * ctx.total_out_pixels;

            // Fill pixel-major im2col tile [tile_size, k_size] with contiguous `c_in` copies.
            for p_idx in 0..tile_size {
                let out_idx = tile_start + p_idx;
                let out_y = out_idx / ctx.out_w;
                let out_x = out_idx % ctx.out_w;
                let col_px = &mut col_tile[p_idx * k_size..(p_idx + 1) * k_size];
                let mut kk = 0usize;
                for kh in 0..ctx.k_h {
                    let in_y = (out_y * ctx.stride + kh * ctx.dilation) as isize - pad_i;
                    if in_y < 0 || in_y >= i_h_i {
                        col_px[kk..kk + kw_cin].fill(T::zero());
                        kk += kw_cin;
                        continue;
                    }
                    let row_base = inp_offset + (in_y as usize) * ctx.cont_s1;
                    for kw in 0..ctx.k_w {
                        let in_x = (out_x * ctx.stride + kw * ctx.dilation) as isize - pad_i;
                        if in_x < 0 || in_x >= i_w_i {
                            col_px[kk..kk + c_in].fill(T::zero());
                        } else {
                            let src_off = row_base + (in_x as usize) * ctx.cont_s2;
                            col_px[kk..kk + c_in]
                                .copy_from_slice(&inp_cont[src_off..src_off + c_in]);
                        }
                        kk += c_in;
                    }
                }
            }

            // Compute [c_out, k_size] @ [k_size, tile_size] -> NCHW dst[:, tile_start..tile_end].
            // For F32/F64, write directly into the final NCHW output with strided `gemm::gemm`
            // (zero intermediate result buffer, zero scatter copy).
            match T::DTYPE {
                crate::DType::F32 => unsafe {
                    gemm::gemm(
                        ctx.c_out,
                        tile_size,
                        k_size,
                        dst_base_ptr.add(out_batch_offset + tile_start) as *mut f32,
                        1,
                        ctx.total_out_pixels as isize,
                        false,
                        k_flat.as_ptr() as *const f32,
                        1,
                        k_size as isize,
                        col_tile.as_ptr() as *const f32,
                        k_size as isize,
                        1,
                        0.0f32,
                        1.0f32,
                        false,
                        false,
                        false,
                        gemm::Parallelism::None,
                    );
                },
                crate::DType::F64 => unsafe {
                    gemm::gemm(
                        ctx.c_out,
                        tile_size,
                        k_size,
                        dst_base_ptr.add(out_batch_offset + tile_start) as *mut f64,
                        1,
                        ctx.total_out_pixels as isize,
                        false,
                        k_flat.as_ptr() as *const f64,
                        1,
                        k_size as isize,
                        col_tile.as_ptr() as *const f64,
                        k_size as isize,
                        1,
                        0.0f64,
                        1.0f64,
                        false,
                        false,
                        false,
                        gemm::Parallelism::None,
                    );
                },
                _ => {
                    let col_l = Layout::new(
                        (k_size, tile_size).into(),
                        vec![1, k_size],
                        0,
                    );
                    let matmul = MatMul((1, ctx.c_out, tile_size, k_size));
                    match matmul.f(k_flat, &k_layout, &col_tile[..tile_size * k_size], &col_l) {
                        Ok(result) => {
                            for c_out_idx in 0..ctx.c_out {
                                let dst_off = out_batch_offset
                                    + c_out_idx * ctx.total_out_pixels
                                    + tile_start;
                                let src_off = c_out_idx * tile_size;
                                unsafe {
                                    std::ptr::copy_nonoverlapping(
                                        result.as_ptr().add(src_off),
                                        dst_base_ptr.add(dst_off),
                                        tile_size,
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            if !ctx.has_err.swap(true, Ordering::Relaxed) {
                                *ctx.err.lock().unwrap_or_else(|x| x.into_inner()) = Some(e);
                            }
                            return;
                        }
                    }
                }
            }
        }
    }

    let ctx = Box::new(ConvTileCtx {
        inp_ptr: inp_cont.as_ptr() as usize,
        inp_len: inp_cont.len(),
        k_ptr: k_flat.as_ptr() as usize,
        k_len: k_flat.len(),
        dst_ptr: dst.as_mut_ptr() as usize,
        cont_s0,
        cont_s1,
        cont_s2,
        i_h: p.i_h,
        i_w: p.i_w,
        c_in: p.c_in,
        c_out: p.c_out,
        k_h: p.k_h,
        k_w: p.k_w,
        k_size,
        stride: p.stride,
        padding: p.padding,
        dilation: p.dilation,
        out_w,
        total_out_pixels,
        tile_cap,
        num_tiles,
        has_err: AtomicBool::new(false),
        err: Mutex::new(None),
    });
    let ctx_ptr = (&*ctx as *const ConvTileCtx) as usize;

    if let Some(runner) = crate::quantized::repack::external_range_runner() {
        runner(total_units, ctx_ptr, run_conv_tiles::<T>);
    } else {
        (0..total_units).into_par_iter().for_each(|unit| {
            run_conv_tiles::<T>(ctx_ptr, unit..unit + 1);
        });
    }

    if let Some(e) = ctx.err.lock().unwrap_or_else(|x| x.into_inner()).take() {
        return Err(e);
    }

    Ok(dst)
}

/// General direct convolution impl. Decently fast for small inputs and kernels, but loses to full/tiled gemm.
fn conv2d_direct<T: WithDType + num_traits::Num + Copy + 'static>(
    p: &ParamsConv2D,
    inp: &[T],
    inp_l: &Layout,
    k: &[T],
    k_l: &Layout,
) -> Result<Vec<T>> {
    let inp = &inp[inp_l.start_offset()..];
    let (inp_s0, inp_s1, inp_s2, inp_s3) = crate::shape::dims4(inp_l.stride())?;
    let k = &k[k_l.start_offset()..];
    let (k_s0, k_s1, k_s2, k_s3) = crate::shape::dims4(k_l.stride())?;
    let (out_h, out_w) = (p.out_h(), p.out_w());

    // Output shape: [b_size, c_out, out_h, out_w].
    let dst = vec![T::zero(); p.b_size * p.c_out * out_h * out_w];

    // Convert NCHW input to NHWC layout for direct convolution.
    let cont_s0 = p.i_h * p.i_w * p.c_in;
    let cont_s1 = p.i_w * p.c_in;
    let cont_s2 = p.c_in;
    let mut inp_cont = vec![T::zero(); p.b_size * p.c_in * p.i_h * p.i_w];
    for b_idx in 0..p.b_size {
        for h_idx in 0..p.i_h {
            for w_idx in 0..p.i_w {
                for c_idx in 0..p.c_in {
                    let src_idx = b_idx * inp_s0 + c_idx * inp_s1 + h_idx * inp_s2 + w_idx * inp_s3;
                    let dst_idx = b_idx * cont_s0 + h_idx * cont_s1 + w_idx * cont_s2 + c_idx;
                    inp_cont[dst_idx] = inp[src_idx]
                }
            }
        }
    }
    let inp_cont_len = inp_cont.len();

    let k_cache: Vec<Vec<T>> = (0..p.c_out)
        .map(|dst_c_idx| {
            (0..p.k_h * p.k_w)
                .flat_map(|kw_kh| {
                    let offset_h = kw_kh / p.k_w;
                    let offset_w = kw_kh % p.k_w;
                    (0..p.c_in).map(move |c_in_idx| {
                        k[dst_c_idx * k_s0 + c_in_idx * k_s1 + offset_h * k_s2 + offset_w * k_s3]
                    })
                })
                .collect()
        })
        .collect();

    for b_idx in 0..p.b_size {
        for offset_h in 0..p.k_h {
            for offset_w in 0..p.k_w {
                let k_offset = offset_h * p.k_w + offset_w;

                (0..p.c_out).into_par_iter().for_each(|dst_c_idx| {
                    let k_cont = &k_cache[dst_c_idx][k_offset * p.c_in..(k_offset + 1) * p.c_in];
                    let base_dst_idx = dst_c_idx * out_w * out_h;
                    let batch_dst_idx = base_dst_idx + b_idx * p.c_out * out_h * out_w;
                    let batch_src_idx = b_idx * cont_s0;

                    for dst_h in 0..out_h {
                        let src_h = p.stride * dst_h + offset_h * p.dilation;
                        if src_h < p.padding || src_h >= p.i_h + p.padding {
                            continue;
                        }
                        let src_h = src_h - p.padding;
                        let h_dst_idx = batch_dst_idx + dst_h * out_w;
                        let h_src_idx = batch_src_idx + src_h * cont_s1;

                        for dst_w in 0..out_w {
                            let src_w = p.stride * dst_w + offset_w * p.dilation;
                            if src_w < p.padding || src_w >= p.i_w + p.padding {
                                continue;
                            }
                            let src_w = src_w - p.padding;
                            let dst_idx = h_dst_idx + dst_w;
                            let inp_idx_1 = h_src_idx + src_w * cont_s2;
                            let inp_idx_2 = (inp_idx_1 + p.c_in).min(inp_cont_len);
                            let inp_cont = &inp_cont[inp_idx_1..inp_idx_2];
                            let mut d = T::zero();
                            unsafe {
                                T::vec_dot(inp_cont.as_ptr(), k_cont.as_ptr(), &mut d, p.c_in);
                                let ptr = dst.as_ptr().add(dst_idx) as *mut T;
                                *ptr += d;
                            }
                        }
                    }
                });
            }
        }
    }

    Ok(dst)
}

#[allow(clippy::uninit_vec)]
fn alloc_uninit_vec<T: WithDType + Copy + 'static>(size: usize) -> Vec<T> {
    let mut v = Vec::with_capacity(size);
    unsafe { v.set_len(size) };
    v
}

/// Full im2col + gemm convolution implementation.
///
/// For large inputs im2col and copy_strided_src for output gets expensive.
fn conv2d_im2col_gemm<T: WithDType + num_traits::Num + Copy + 'static>(
    p: &ParamsConv2D,
    inp: &[T],
    inp_l: &Layout,
    kernel: &[T],
    kernel_l: &Layout,
) -> Result<Vec<T>> {
    let op = Im2Col {
        h_k: p.k_h,
        w_k: p.k_w,
        padding: p.padding,
        stride: p.stride,
        dilation: p.dilation,
    };
    let col = op.f(inp, inp_l)?;
    let b = p.b_size;
    let n = p.c_out;
    let (h_out, w_out) = (p.out_h(), p.out_w());
    let k = op.h_k * op.w_k * p.c_in;
    let m = h_out * w_out;
    let col_l = Layout::contiguous((b, m, k));
    let res: Vec<T> = if kernel_l.is_contiguous() {
        let kernel_l = Layout::contiguous_with_offset((1, n, k), kernel_l.start_offset())
            .transpose(1, 2)?
            .broadcast_as((b, k, n))?;
        MatMul((b, m, n, k)).f(&col, &col_l, kernel, &kernel_l)?
    } else {
        // copy_strided_src_ materializes the kernel into kernel_c starting at index 0, so the
        // matmul layout must use offset 0, not the original (strided) kernel's start offset.
        let mut kernel_c = alloc_uninit_vec(kernel_l.shape().elem_count());
        copy_strided_src_(kernel, &mut kernel_c, 0, kernel_l);
        let kernel_l = Layout::contiguous_with_offset((1, n, k), 0)
            .transpose(1, 2)?
            .broadcast_as((b, k, n))?;
        MatMul((b, m, n, k)).f(&col, &col_l, &kernel_c, &kernel_l)?
    };
    let res_l = Layout::contiguous((b, h_out, w_out, p.c_out))
        .transpose(1, 2)?
        .transpose(1, 3)?;
    let mut res_t = alloc_uninit_vec(res_l.shape().elem_count());
    copy_strided_src_(&res, &mut res_t, 0, &res_l);
    Ok(res_t)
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
    fn conv2d_tiled_matches_direct_f32_and_external_runner() {
        let cases = [
            // (b, c_in, c_out, h, w, k_h, k_w, pad, stride, dil)
            (1, 32, 64, 64, 64, 3, 3, 1, 1, 1),
            (1, 16, 24, 37, 29, 3, 3, 1, 1, 1),
            (2, 8, 12, 17, 19, 3, 3, 2, 2, 2),
            (1, 5, 7, 13, 11, 3, 5, 1, 1, 1),
        ];
        // Also verify 1x1 zero-copy multi-AP fast path directly.
        {
            let p1 = ParamsConv2D {
                b_size: 1,
                i_h: 16,
                i_w: 16,
                k_h: 1,
                k_w: 1,
                c_out: 24,
                c_in: 32,
                padding: 0,
                stride: 1,
                dilation: 1,
                cudnn_fwd_algo: None,
            };
            let inp: Vec<f32> = (0..32 * 16 * 16)
                .map(|i| ((i * 19 + 5) % 83) as f32 * 0.01 - 0.4)
                .collect();
            let k: Vec<f32> = (0..24 * 32)
                .map(|i| ((i * 11 + 3) % 79) as f32 * 0.01 - 0.3)
                .collect();
            let inp_l = Layout::contiguous((1, 32, 16, 16));
            let k_l = Layout::contiguous((24, 32, 1, 1));
            let ref_out = conv2d_direct(&p1, &inp, &inp_l, &k, &k_l).unwrap();
            crate::quantized::repack::set_external_range_runner(Some(test_range_runner));
            let fast_out = conv2d_1x1(&p1, &inp, &inp_l, &k, &k_l).unwrap();
            crate::quantized::repack::set_external_range_runner(None);
            for (i, (a, r)) in fast_out.iter().zip(&ref_out).enumerate() {
                assert!((a - r).abs() < 1e-4, "conv1x1 mismatch idx={i}: got {a} expected {r}");
            }
        }

        for &(b, c_in, c_out, h, w, k_h, k_w, pad, stride, dil) in &cases {
            let p = ParamsConv2D {
                b_size: b,
                i_h: h,
                i_w: w,
                k_h,
                k_w,
                c_out,
                c_in,
                padding: pad,
                stride,
                dilation: dil,
                cudnn_fwd_algo: None,
            };
            let inp: Vec<f32> = (0..b * c_in * h * w)
                .map(|i| ((i * 17 + 3) % 97) as f32 * 0.01 - 0.5)
                .collect();
            let k: Vec<f32> = (0..c_out * c_in * k_h * k_w)
                .map(|i| ((i * 13 + 7) % 89) as f32 * 0.01 - 0.4)
                .collect();
            let inp_l = Layout::contiguous((b, c_in, h, w));
            let k_l = Layout::contiguous((c_out, c_in, k_h, k_w));

            let ref_out = conv2d_direct(&p, &inp, &inp_l, &k, &k_l).unwrap();

            // Rayon fallback path
            crate::quantized::repack::set_external_range_runner(None);
            let rayon_out = conv2d_tiled(&p, &inp, &inp_l, &k, &k_l).unwrap();
            assert_eq!(rayon_out.len(), ref_out.len());
            for (i, (a, r)) in rayon_out.iter().zip(&ref_out).enumerate() {
                assert!(
                    (a - r).abs() < 1e-4,
                    "rayon mismatch case={p:?} idx={i}: got {a}, expected {r}"
                );
            }

            // External multi-threaded range runner path (simulating TRUEOS multi-AP)
            crate::quantized::repack::set_external_range_runner(Some(test_range_runner));
            let ext_out = conv2d_tiled(&p, &inp, &inp_l, &k, &k_l).unwrap();
            crate::quantized::repack::set_external_range_runner(None);
            for (i, (a, r)) in ext_out.iter().zip(&ref_out).enumerate() {
                assert!(
                    (a - r).abs() < 1e-4,
                    "ext mismatch case={p:?} idx={i}: got {a}, expected {r}"
                );
            }
        }
    }
}
