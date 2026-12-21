use candle_core::Tensor;
use candle_transformers::models::flux::model::AsyncFlashAttnJob;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Instant;

const HEAD_DIM: usize = 128;
const MAX_HEADS: usize = 64;
const MAX_SEQ_LEN: usize = 8192;
const Q_TRIPLES_PER_GROUP: usize = 16;

// ---------------------------------------------------------------------------
// Minimal single-threaded Future executor (avoids pulling in pollster/tokio)
// ---------------------------------------------------------------------------
struct ThreadWaker(std::thread::Thread);
impl Wake for ThreadWaker {
    fn wake(self: std::sync::Arc<Self>) {
        self.0.unpark();
    }
    fn wake_by_ref(self: &std::sync::Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    let waker = Waker::from(std::sync::Arc::new(ThreadWaker(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(val) => return val,
            Poll::Pending => std::thread::park(),
        }
    }
}

// ---------------------------------------------------------------------------
// WGSL Shaders (1:1 ports of TRUEOS OpenCL C++ UHD 770 kernels)
// ---------------------------------------------------------------------------

const FLASH_ATTN_WGSL: &str = r#"
struct Params {
    heads: u32,
    seq_len: u32,
    q_triples_per_group: u32,
    scale: f32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> q_buf: array<vec4<u32>>;
@group(0) @binding(2) var<storage, read> k_buf: array<vec4<u32>>;
@group(0) @binding(3) var<storage, read> v_buf: array<vec4<u32>>;
@group(0) @binding(4) var<storage, read_write> out_buf: array<vec4<f32>>;

const ROW_U4: u32 = 16u;
const ROW_OUT_F4: u32 = 32u;
const KV_TILE: u32 = 16u;
const TILE_U4: u32 = 256u;
const NEG_INF: f32 = -3.402823466e+38;
const LOG2_E: f32 = 1.4426950408889634;

var<workgroup> smem_k: array<vec4<u32>, 256>;
var<workgroup> smem_v: array<vec4<u32>, 256>;
var<workgroup> red0: array<f32, 256>;
var<workgroup> red1: array<f32, 256>;
var<workgroup> red2: array<f32, 256>;
var<workgroup> w_smem0: array<f32, 256>;
var<workgroup> w_smem1: array<f32, 256>;
var<workgroup> w_smem2: array<f32, 256>;

@compute @workgroup_size(16, 16, 1)
fn flux_flash_attn_f32(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let group_q = wg_id.x;
    let head = wg_id.y;
    let lane = lid.x;
    let sg = lid.y;
    let sg_base = sg * 16u;
    let tid = sg_base + lane;

    let heads = params.heads;
    let seq_len = params.seq_len;
    let q_tpg = params.q_triples_per_group;
    let q_scale = params.scale * LOG2_E;

    let wg_valid = (heads > 0u) && (seq_len > 0u) && (q_tpg > 0u) && (head < heads);
    let q_group_start = group_q * (q_tpg * 3u);
    let active_wg = wg_valid && (q_group_start < seq_len);

    let safe_head = select(0u, head, head < heads);
    let safe_q_start = select(0u, q_group_start, q_group_start < seq_len);
    let head_u4_base = safe_head * seq_len * ROW_U4;
    let head_out_f4_base = safe_head * seq_len * ROW_OUT_F4;

    let q0_idx = safe_q_start + sg * 3u;
    let has_q0 = active_wg && (sg < q_tpg) && (q0_idx < seq_len);
    let q0_safe = select(safe_q_start, q0_idx, has_q0);
    let q1_idx = q0_safe + 1u;
    let q2_idx = q0_safe + 2u;
    let has_q1 = has_q0 && (q1_idx < seq_len);
    let has_q2 = has_q0 && (q2_idx < seq_len);

    let qr0 = q_buf[head_u4_base + q0_safe * ROW_U4 + lane];
    let qr1 = q_buf[head_u4_base + select(q0_safe, q1_idx, has_q1) * ROW_U4 + lane];
    let qr2 = q_buf[head_u4_base + select(q0_safe, q2_idx, has_q2) * ROW_U4 + lane];

    let q0_0 = unpack2x16float(qr0.x);
    let q0_1 = unpack2x16float(qr0.y);
    let q0_2 = unpack2x16float(qr0.z);
    let q0_3 = unpack2x16float(qr0.w);

    let q1_0 = unpack2x16float(qr1.x);
    let q1_1 = unpack2x16float(qr1.y);
    let q1_2 = unpack2x16float(qr1.z);
    let q1_3 = unpack2x16float(qr1.w);

    let q2_0 = unpack2x16float(qr2.x);
    let q2_1 = unpack2x16float(qr2.y);
    let q2_2 = unpack2x16float(qr2.z);
    let q2_3 = unpack2x16float(qr2.w);

    var o0_0 = 0.0; var o0_1 = 0.0; var o0_2 = 0.0; var o0_3 = 0.0;
    var o0_4 = 0.0; var o0_5 = 0.0; var o0_6 = 0.0; var o0_7 = 0.0;
    var o1_0 = 0.0; var o1_1 = 0.0; var o1_2 = 0.0; var o1_3 = 0.0;
    var o1_4 = 0.0; var o1_5 = 0.0; var o1_6 = 0.0; var o1_7 = 0.0;
    var o2_0 = 0.0; var o2_1 = 0.0; var o2_2 = 0.0; var o2_3 = 0.0;
    var o2_4 = 0.0; var o2_5 = 0.0; var o2_6 = 0.0; var o2_7 = 0.0;

    var m0 = NEG_INF; var l0 = 0.0;
    var m1 = NEG_INF; var l1 = 0.0;
    var m2 = NEG_INF; var l2 = 0.0;

    let loop_end = select(0u, seq_len, active_wg);
    for (var kv_base = 0u; kv_base < loop_end; kv_base += KV_TILE) {
        let bc = min(KV_TILE, seq_len - kv_base);

        if (sg < bc) {
            let g_idx = head_u4_base + (kv_base + sg) * ROW_U4 + lane;
            smem_k[tid] = k_buf[g_idx];
            smem_v[tid] = v_buf[g_idx];
        }
        workgroupBarrier();

        var s0_blk = NEG_INF;
        var s1_blk = NEG_INF;
        var s2_blk = NEG_INF;

        for (var j = 0u; j < bc; j += 1u) {
            let kr = smem_k[j * ROW_U4 + lane];
            let k0 = unpack2x16float(kr.x);
            let k1 = unpack2x16float(kr.y);
            let k2 = unpack2x16float(kr.z);
            let k3 = unpack2x16float(kr.w);

            let p0 = dot(q0_0, k0) + dot(q0_1, k1) + dot(q0_2, k2) + dot(q0_3, k3);
            let p1 = dot(q1_0, k0) + dot(q1_1, k1) + dot(q1_2, k2) + dot(q1_3, k3);
            let p2 = dot(q2_0, k0) + dot(q2_1, k1) + dot(q2_2, k2) + dot(q2_3, k3);

            red0[tid] = p0;
            red1[tid] = p1;
            red2[tid] = p2;
            workgroupBarrier();

            // 16-lane reduction within each subgroup
            if (lane < 8u) {
                red0[tid] += red0[tid + 8u];
                red1[tid] += red1[tid + 8u];
                red2[tid] += red2[tid + 8u];
            }
            workgroupBarrier();
            if (lane < 4u) {
                red0[tid] += red0[tid + 4u];
                red1[tid] += red1[tid + 4u];
                red2[tid] += red2[tid + 4u];
            }
            workgroupBarrier();
            if (lane < 2u) {
                red0[tid] += red0[tid + 2u];
                red1[tid] += red1[tid + 2u];
                red2[tid] += red2[tid + 2u];
            }
            workgroupBarrier();
            if (lane == 0u) {
                red0[tid] += red0[tid + 1u];
                red1[tid] += red1[tid + 1u];
                red2[tid] += red2[tid + 1u];
            }
            workgroupBarrier();

            if (lane == j) {
                s0_blk = red0[sg_base] * q_scale;
                s1_blk = red1[sg_base] * q_scale;
                s2_blk = red2[sg_base] * q_scale;
            }
        }

        // Reduce max across lanes 0..15 for online softmax
        red0[tid] = s0_blk;
        red1[tid] = s1_blk;
        red2[tid] = s2_blk;
        workgroupBarrier();
        if (lane < 8u) {
            red0[tid] = max(red0[tid], red0[tid + 8u]);
            red1[tid] = max(red1[tid], red1[tid + 8u]);
            red2[tid] = max(red2[tid], red2[tid + 8u]);
        }
        workgroupBarrier();
        if (lane < 4u) {
            red0[tid] = max(red0[tid], red0[tid + 4u]);
            red1[tid] = max(red1[tid], red1[tid + 4u]);
            red2[tid] = max(red2[tid], red2[tid + 4u]);
        }
        workgroupBarrier();
        if (lane < 2u) {
            red0[tid] = max(red0[tid], red0[tid + 2u]);
            red1[tid] = max(red1[tid], red1[tid + 2u]);
            red2[tid] = max(red2[tid], red2[tid + 2u]);
        }
        workgroupBarrier();
        if (lane == 0u) {
            red0[tid] = max(red0[tid], red0[tid + 1u]);
            red1[tid] = max(red1[tid], red1[tid + 1u]);
            red2[tid] = max(red2[tid], red2[tid + 1u]);
        }
        workgroupBarrier();

        let m0_new = max(m0, red0[sg_base]);
        let a0 = exp2(m0 - m0_new);
        let w0_blk = select(0.0, exp2(s0_blk - m0_new), lane < bc);
        m0 = m0_new;

        let m1_new = max(m1, red1[sg_base]);
        let a1 = exp2(m1 - m1_new);
        let w1_blk = select(0.0, exp2(s1_blk - m1_new), lane < bc);
        m1 = m1_new;

        let m2_new = max(m2, red2[sg_base]);
        let a2 = exp2(m2 - m2_new);
        let w2_blk = select(0.0, exp2(s2_blk - m2_new), lane < bc);
        m2 = m2_new;

        w_smem0[tid] = w0_blk;
        w_smem1[tid] = w1_blk;
        w_smem2[tid] = w2_blk;
        workgroupBarrier();

        var w0_sum = 0.0;
        var w1_sum = 0.0;
        var w2_sum = 0.0;
        for (var j = 0u; j < bc; j += 1u) {
            w0_sum += w_smem0[sg_base + j];
            w1_sum += w_smem1[sg_base + j];
            w2_sum += w_smem2[sg_base + j];
        }
        l0 = fma(l0, a0, w0_sum);
        l1 = fma(l1, a1, w1_sum);
        l2 = fma(l2, a2, w2_sum);

        o0_0 *= a0; o0_1 *= a0; o0_2 *= a0; o0_3 *= a0;
        o0_4 *= a0; o0_5 *= a0; o0_6 *= a0; o0_7 *= a0;
        o1_0 *= a1; o1_1 *= a1; o1_2 *= a1; o1_3 *= a1;
        o1_4 *= a1; o1_5 *= a1; o1_6 *= a1; o1_7 *= a1;
        o2_0 *= a2; o2_1 *= a2; o2_2 *= a2; o2_3 *= a2;
        o2_4 *= a2; o2_5 *= a2; o2_6 *= a2; o2_7 *= a2;

        for (var j = 0u; j < bc; j += 1u) {
            let vr = smem_v[j * ROW_U4 + lane];
            let w0 = w_smem0[sg_base + j];
            let w1 = w_smem1[sg_base + j];
            let w2 = w_smem2[sg_base + j];

            let v0 = unpack2x16float(vr.x);
            o0_0 = fma(w0, v0.x, o0_0); o0_1 = fma(w0, v0.y, o0_1);
            o1_0 = fma(w1, v0.x, o1_0); o1_1 = fma(w1, v0.y, o1_1);
            o2_0 = fma(w2, v0.x, o2_0); o2_1 = fma(w2, v0.y, o2_1);

            let v1 = unpack2x16float(vr.y);
            o0_2 = fma(w0, v1.x, o0_2); o0_3 = fma(w0, v1.y, o0_3);
            o1_2 = fma(w1, v1.x, o1_2); o1_3 = fma(w1, v1.y, o1_3);
            o2_2 = fma(w2, v1.x, o2_2); o2_3 = fma(w2, v1.y, o2_3);

            let v2 = unpack2x16float(vr.z);
            o0_4 = fma(w0, v2.x, o0_4); o0_5 = fma(w0, v2.y, o0_5);
            o1_4 = fma(w1, v2.x, o1_4); o1_5 = fma(w1, v2.y, o1_5);
            o2_4 = fma(w2, v2.x, o2_4); o2_5 = fma(w2, v2.y, o2_5);

            let v3 = unpack2x16float(vr.w);
            o0_6 = fma(w0, v3.x, o0_6); o0_7 = fma(w0, v3.y, o0_7);
            o1_6 = fma(w1, v3.x, o1_6); o1_7 = fma(w1, v3.y, o1_7);
            o2_6 = fma(w2, v3.x, o2_6); o2_7 = fma(w2, v3.y, o2_7);
        }
        workgroupBarrier();
    }

    if (has_q0) {
        let inv = select(0.0, 1.0 / l0, l0 > 0.0);
        let dst = head_out_f4_base + q0_safe * ROW_OUT_F4 + lane * 2u;
        out_buf[dst] = vec4<f32>(o0_0 * inv, o0_1 * inv, o0_2 * inv, o0_3 * inv);
        out_buf[dst + 1u] = vec4<f32>(o0_4 * inv, o0_5 * inv, o0_6 * inv, o0_7 * inv);
    }
    if (has_q1) {
        let inv = select(0.0, 1.0 / l1, l1 > 0.0);
        let dst = head_out_f4_base + q1_idx * ROW_OUT_F4 + lane * 2u;
        out_buf[dst] = vec4<f32>(o1_0 * inv, o1_1 * inv, o1_2 * inv, o1_3 * inv);
        out_buf[dst + 1u] = vec4<f32>(o1_4 * inv, o1_5 * inv, o1_6 * inv, o1_7 * inv);
    }
    if (has_q2) {
        let inv = select(0.0, 1.0 / l2, l2 > 0.0);
        let dst = head_out_f4_base + q2_idx * ROW_OUT_F4 + lane * 2u;
        out_buf[dst] = vec4<f32>(o2_0 * inv, o2_1 * inv, o2_2 * inv, o2_3 * inv);
        out_buf[dst + 1u] = vec4<f32>(o2_4 * inv, o2_5 * inv, o2_6 * inv, o2_7 * inv);
    }
}
"#;

const CONV3X3_WGSL: &str = r#"
struct Params {
    c_in: u32,
    c_out: u32,
    h: u32,
    w: u32,
    has_bias: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> inp_f16: array<u32>;
@group(0) @binding(2) var<storage, read> weights_f16: array<u32>;
@group(0) @binding(3) var<storage, read> bias_f32: array<f32>;
@group(0) @binding(4) var<storage, read_write> out_f32: array<f32>;

fn load_inp_h(idx: u32) -> f32 {
    let pair = unpack2x16float(inp_f16[idx >> 1u]);
    return select(pair.x, pair.y, (idx & 1u) != 0u);
}

fn load_wt_h(idx: u32) -> f32 {
    let pair = unpack2x16float(weights_f16[idx >> 1u]);
    return select(pair.x, pair.y, (idx & 1u) != 0u);
}

@compute @workgroup_size(16, 1, 1)
fn flux_conv3x3_f16(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let lane = lid.x;
    let x = wg_id.x * 16u + lane;
    let y = wg_id.y;
    let oc0 = wg_id.z * 4u;

    let c_in = params.c_in;
    let c_out = params.c_out;
    let h = params.h;
    let w = params.w;
    let has_bias = params.has_bias;

    if (y >= h || oc0 >= c_out || c_in == 0u || h == 0u || w == 0u) {
        return;
    }

    let valid_x = x < w;
    let has_xm1 = valid_x && (x > 0u);
    let has_xp1 = valid_x && ((x + 1u) < w);
    let has_ym1 = y > 0u;
    let has_yp1 = (y + 1u) < h;

    let has_oc1 = (oc0 + 1u) < c_out;
    let has_oc2 = (oc0 + 2u) < c_out;
    let has_oc3 = (oc0 + 3u) < c_out;

    var acc0 = select(0.0, bias_f32[oc0], has_bias != 0u);
    var acc1 = select(0.0, bias_f32[oc0 + 1u], (has_bias != 0u) && has_oc1);
    var acc2 = select(0.0, bias_f32[oc0 + 2u], (has_bias != 0u) && has_oc2);
    var acc3 = select(0.0, bias_f32[oc0 + 3u], (has_bias != 0u) && has_oc3);

    let spatial = h * w;
    let k_stride = c_in * 9u;
    let w0_base = oc0 * k_stride;
    let w1_base = select(oc0, oc0 + 1u, has_oc1) * k_stride;
    let w2_base = select(oc0, oc0 + 2u, has_oc2) * k_stride;
    let w3_base = select(oc0, oc0 + 3u, has_oc3) * k_stride;

    let ym1 = select(0u, y - 1u, has_ym1);
    let yp1 = select(0u, y + 1u, has_yp1);
    let xm1 = select(0u, x - 1u, has_xm1);
    let xp1 = select(0u, x + 1u, has_xp1);

    for (var ic = 0u; ic < c_in; ic += 1u) {
        let plane = ic * spatial;
        let k_off = ic * 9u;

        let p00 = select(0.0, load_inp_h(plane + ym1 * w + xm1), has_ym1 && has_xm1);
        let p01 = select(0.0, load_inp_h(plane + ym1 * w + x), has_ym1 && valid_x);
        let p02 = select(0.0, load_inp_h(plane + ym1 * w + xp1), has_ym1 && has_xp1);

        let p10 = select(0.0, load_inp_h(plane + y * w + xm1), has_xm1);
        let p11 = select(0.0, load_inp_h(plane + y * w + x), valid_x);
        let p12 = select(0.0, load_inp_h(plane + y * w + xp1), has_xp1);

        let p20 = select(0.0, load_inp_h(plane + yp1 * w + xm1), has_yp1 && has_xm1);
        let p21 = select(0.0, load_inp_h(plane + yp1 * w + x), has_yp1 && valid_x);
        let p22 = select(0.0, load_inp_h(plane + yp1 * w + xp1), has_yp1 && has_xp1);

        let wo0 = w0_base + k_off;
        acc0 = fma(p00, load_wt_h(wo0 + 0u), acc0);
        acc0 = fma(p01, load_wt_h(wo0 + 1u), acc0);
        acc0 = fma(p02, load_wt_h(wo0 + 2u), acc0);
        acc0 = fma(p10, load_wt_h(wo0 + 3u), acc0);
        acc0 = fma(p11, load_wt_h(wo0 + 4u), acc0);
        acc0 = fma(p12, load_wt_h(wo0 + 5u), acc0);
        acc0 = fma(p20, load_wt_h(wo0 + 6u), acc0);
        acc0 = fma(p21, load_wt_h(wo0 + 7u), acc0);
        acc0 = fma(p22, load_wt_h(wo0 + 8u), acc0);

        let wo1 = w1_base + k_off;
        acc1 = fma(p00, load_wt_h(wo1 + 0u), acc1);
        acc1 = fma(p01, load_wt_h(wo1 + 1u), acc1);
        acc1 = fma(p02, load_wt_h(wo1 + 2u), acc1);
        acc1 = fma(p10, load_wt_h(wo1 + 3u), acc1);
        acc1 = fma(p11, load_wt_h(wo1 + 4u), acc1);
        acc1 = fma(p12, load_wt_h(wo1 + 5u), acc1);
        acc1 = fma(p20, load_wt_h(wo1 + 6u), acc1);
        acc1 = fma(p21, load_wt_h(wo1 + 7u), acc1);
        acc1 = fma(p22, load_wt_h(wo1 + 8u), acc1);

        let wo2 = w2_base + k_off;
        acc2 = fma(p00, load_wt_h(wo2 + 0u), acc2);
        acc2 = fma(p01, load_wt_h(wo2 + 1u), acc2);
        acc2 = fma(p02, load_wt_h(wo2 + 2u), acc2);
        acc2 = fma(p10, load_wt_h(wo2 + 3u), acc2);
        acc2 = fma(p11, load_wt_h(wo2 + 4u), acc2);
        acc2 = fma(p12, load_wt_h(wo2 + 5u), acc2);
        acc2 = fma(p20, load_wt_h(wo2 + 6u), acc2);
        acc2 = fma(p21, load_wt_h(wo2 + 7u), acc2);
        acc2 = fma(p22, load_wt_h(wo2 + 8u), acc2);

        let wo3 = w3_base + k_off;
        acc3 = fma(p00, load_wt_h(wo3 + 0u), acc3);
        acc3 = fma(p01, load_wt_h(wo3 + 1u), acc3);
        acc3 = fma(p02, load_wt_h(wo3 + 2u), acc3);
        acc3 = fma(p10, load_wt_h(wo3 + 3u), acc3);
        acc3 = fma(p11, load_wt_h(wo3 + 4u), acc3);
        acc3 = fma(p12, load_wt_h(wo3 + 5u), acc3);
        acc3 = fma(p20, load_wt_h(wo3 + 6u), acc3);
        acc3 = fma(p21, load_wt_h(wo3 + 7u), acc3);
        acc3 = fma(p22, load_wt_h(wo3 + 8u), acc3);
    }

    if (valid_x) {
        let pix = y * w + x;
        out_f32[oc0 * spatial + pix] = acc0;
        if (has_oc1) { out_f32[(oc0 + 1u) * spatial + pix] = acc1; }
        if (has_oc2) { out_f32[(oc0 + 2u) * spatial + pix] = acc2; }
        if (has_oc3) { out_f32[(oc0 + 3u) * spatial + pix] = acc3; }
    }
}
"#;

const Q8_MATMUL_WGSL: &str = r#"
struct Params {
    m: u32,
    kb: u32,
    n: u32,
    _pad: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> tiles_u32: array<u32>;
@group(0) @binding(2) var<storage, read> lhs_u32: array<u32>;
@group(0) @binding(3) var<storage, read_write> out_f32: array<f32>;

const TILE_N: u32 = 16u;
const TILE_WORDS: u32 = 136u;
const TILE_D_WORDS: u32 = 8u;
const ACT_WORDS: u32 = 10u;
const ROWS_PER_GROUP: u32 = 4u;

fn s8_from_u32(v: u32, shift: u32) -> i32 {
    return extractBits(bitcast<i32>(v), shift, 8u);
}

fn dp4a_u8_s8(wu: u32, ai: u32, acc: i32) -> i32 {
    let w0 = i32(wu & 0xffu);
    let w1 = i32((wu >> 8u) & 0xffu);
    let w2 = i32((wu >> 16u) & 0xffu);
    let w3 = i32((wu >> 24u) & 0xffu);
    let a0 = s8_from_u32(ai, 0u);
    let a1 = s8_from_u32(ai, 8u);
    let a2 = s8_from_u32(ai, 16u);
    let a3 = s8_from_u32(ai, 24u);
    return acc + w0 * a0 + w1 * a1 + w2 * a2 + w3 * a3;
}

fn load_tile_scale(tile_off: u32, lane: u32) -> f32 {
    let pair = unpack2x16float(tiles_u32[tile_off + (lane >> 1u)]);
    return select(pair.x, pair.y, (lane & 1u) != 0u);
}

@compute @workgroup_size(16, 1, 1)
fn flux_q8_matmul_dp4a(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let nt = wg_id.x;
    let m0 = wg_id.y * ROWS_PER_GROUP;
    let lane = lid.x;

    let m = params.m;
    let kb = params.kb;
    let n = params.n;

    if (m == 0u || kb == 0u || n == 0u || (nt * TILE_N) >= n || m0 >= m) {
        return;
    }

    let out_col = nt * TILE_N + lane;
    let valid_col = out_col < n;
    let has_r1 = (m0 + 1u) < m;
    let has_r2 = (m0 + 2u) < m;
    let has_r3 = (m0 + 3u) < m;

    let m1 = select(m0, m0 + 1u, has_r1);
    let m2 = select(m0, m0 + 2u, has_r2);
    let m3 = select(m0, m0 + 3u, has_r3);

    var acc0 = 0.0;
    var acc1 = 0.0;
    var acc2 = 0.0;
    var acc3 = 0.0;

    let tile_base = nt * kb * TILE_WORDS;
    let a0_base = m0 * kb * ACT_WORDS;
    let a1_base = m1 * kb * ACT_WORDS;
    let a2_base = m2 * kb * ACT_WORDS;
    let a3_base = m3 * kb * ACT_WORDS;

    for (var b = 0u; b < kb; b += 1u) {
        let t = tile_base + b * TILE_WORDS;
        let t_qs = t + TILE_D_WORDS;
        let a0 = a0_base + b * ACT_WORDS;
        let a1 = a1_base + b * ACT_WORDS;
        let a2 = a2_base + b * ACT_WORDS;
        let a3 = a3_base + b * ACT_WORDS;

        var isum0: i32 = 0;
        var isum1: i32 = 0;
        var isum2: i32 = 0;
        var isum3: i32 = 0;

        for (var g4 = 0u; g4 < 8u; g4 += 1u) {
            let w = tiles_u32[t_qs + g4 * TILE_N + lane];
            isum0 = dp4a_u8_s8(w, lhs_u32[a0 + 2u + g4], isum0);
            isum1 = dp4a_u8_s8(w, lhs_u32[a1 + 2u + g4], isum1);
            isum2 = dp4a_u8_s8(w, lhs_u32[a2 + 2u + g4], isum2);
            isum3 = dp4a_u8_s8(w, lhs_u32[a3 + 2u + g4], isum3);
        }

        let dw = load_tile_scale(t, lane);
        let d0 = bitcast<f32>(lhs_u32[a0 + 0u]);
        let bs0 = bitcast<f32>(lhs_u32[a0 + 1u]);
        let d1 = bitcast<f32>(lhs_u32[a1 + 0u]);
        let bs1 = bitcast<f32>(lhs_u32[a1 + 1u]);
        let d2 = bitcast<f32>(lhs_u32[a2 + 0u]);
        let bs2 = bitcast<f32>(lhs_u32[a2 + 1u]);
        let d3 = bitcast<f32>(lhs_u32[a3 + 0u]);
        let bs3 = bitcast<f32>(lhs_u32[a3 + 1u]);

        acc0 = fma(f32(isum0) - bs0, dw * d0, acc0);
        acc1 = fma(f32(isum1) - bs1, dw * d1, acc1);
        acc2 = fma(f32(isum2) - bs2, dw * d2, acc2);
        acc3 = fma(f32(isum3) - bs3, dw * d3, acc3);
    }

    if (valid_col) {
        out_f32[m0 * n + out_col] = acc0;
        if (has_r1) { out_f32[m1 * n + out_col] = acc1; }
        if (has_r2) { out_f32[m2 * n + out_col] = acc2; }
        if (has_r3) { out_f32[m3 * n + out_col] = acc3; }
    }
}
"#;

// ---------------------------------------------------------------------------
// Reusable wgpu context (explicitly targeting Intel UHD 770 IntegratedGpu)
// ---------------------------------------------------------------------------

struct GrowBuf {
    buf: Option<wgpu::Buffer>,
    cap: u64,
    usage: wgpu::BufferUsages,
    label: &'static str,
}

impl GrowBuf {
    fn new(label: &'static str, usage: wgpu::BufferUsages) -> Self {
        Self {
            buf: None,
            cap: 0,
            usage,
            label,
        }
    }

    fn ensure(&mut self, device: &wgpu::Device, bytes: u64) -> &wgpu::Buffer {
        let need = bytes.max(64).next_multiple_of(256);
        if self.cap < need || self.buf.is_none() {
            let alloc = need.next_power_of_two().max(4096);
            self.buf = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(self.label),
                size: alloc,
                usage: self.usage,
                mapped_at_creation: false,
            }));
            self.cap = alloc;
        }
        self.buf.as_ref().unwrap()
    }
}

struct WgpuContext {
    adapter_name: String,
    device: wgpu::Device,
    queue: wgpu::Queue,
    attn_pipe: wgpu::ComputePipeline,
    conv_pipe: wgpu::ComputePipeline,
    q8_pipe: wgpu::ComputePipeline,
    // Reusable GPU buffers to avoid per-dispatch allocation overhead
    params_buf: wgpu::Buffer,
    buf_a: GrowBuf,
    buf_b: GrowBuf,
    buf_c: GrowBuf,
    buf_out: GrowBuf,
    buf_readback: GrowBuf,
    pack_scratch: Vec<u8>,
}

impl WgpuContext {
    fn init() -> Result<Self, String> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(desc);

        let gpu_pref = std::env::var("FLUX_OFFLINE_GPU")
            .unwrap_or_else(|_| "igpu".to_owned())
            .to_ascii_lowercase();

        let adapters = block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        if adapters.is_empty() {
            return Err("no Vulkan adapters found".to_owned());
        }

        let chosen = if gpu_pref == "nvidia" || gpu_pref == "dgpu" {
            adapters
                .into_iter()
                .find(|a| a.get_info().device_type == wgpu::DeviceType::DiscreteGpu)
                .ok_or_else(|| "no DiscreteGpu Vulkan adapter found".to_owned())?
        } else {
            // Prefer Intel IntegratedGpu (UHD 770) so host UI on NVIDIA dGPU is untouched
            adapters
                .into_iter()
                .find(|a| {
                    let info = a.get_info();
                    info.device_type == wgpu::DeviceType::IntegratedGpu
                        || info.vendor == 0x8086
                        || info.name.to_ascii_lowercase().contains("intel")
                })
                .ok_or_else(|| "no Intel IntegratedGpu (UHD 770) Vulkan adapter found".to_owned())?
        };

        let info = chosen.get_info();
        let adapter_name = format!("{} ({:?}, {:?})", info.name, info.device_type, info.backend);

        let limits = chosen.limits();
        let (device, queue) = block_on(chosen.request_device(&wgpu::DeviceDescriptor {
            label: Some("flux-offline-igpu"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits {
                max_storage_buffer_binding_size: limits.max_storage_buffer_binding_size,
                max_buffer_size: limits.max_buffer_size,
                ..wgpu::Limits::downlevel_defaults()
            },
            ..Default::default()
        }))
        .map_err(|e| format!("wgpu request_device failed: {e}"))?;

        let attn_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("flux_flash_attn_f32"),
            source: wgpu::ShaderSource::Wgsl(FLASH_ATTN_WGSL.into()),
        });
        let attn_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("flux_flash_attn_pipe"),
            layout: None,
            module: &attn_shader,
            entry_point: Some("flux_flash_attn_f32"),
            compilation_options: Default::default(),
            cache: None,
        });

        let conv_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("flux_conv3x3_f16"),
            source: wgpu::ShaderSource::Wgsl(CONV3X3_WGSL.into()),
        });
        let conv_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("flux_conv3x3_pipe"),
            layout: None,
            module: &conv_shader,
            entry_point: Some("flux_conv3x3_f16"),
            compilation_options: Default::default(),
            cache: None,
        });

        let q8_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("flux_q8_matmul_dp4a"),
            source: wgpu::ShaderSource::Wgsl(Q8_MATMUL_WGSL.into()),
        });
        let q8_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("flux_q8_matmul_pipe"),
            layout: None,
            module: &q8_shader,
            entry_point: Some("flux_q8_matmul_dp4a"),
            compilation_options: Default::default(),
            cache: None,
        });

        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("params"),
            size: 64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let storage_in = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
        let storage_out = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC;
        let readback = wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST;

        Ok(Self {
            adapter_name,
            device,
            queue,
            attn_pipe,
            conv_pipe,
            q8_pipe,
            params_buf,
            buf_a: GrowBuf::new("buf_a", storage_in),
            buf_b: GrowBuf::new("buf_b", storage_in),
            buf_c: GrowBuf::new("buf_c", storage_in),
            buf_out: GrowBuf::new("buf_out", storage_out),
            buf_readback: GrowBuf::new("buf_readback", readback),
            pack_scratch: Vec::new(),
        })
    }

    fn readback_f32(&mut self, byte_len: u64, dst: &mut [f32]) -> bool {
        let rb = self.buf_readback.buf.as_ref().unwrap();
        let slice = rb.slice(..byte_len);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        if !matches!(rx.recv(), Ok(Ok(()))) {
            return false;
        }
        {
            let Ok(data) = slice.get_mapped_range() else {
                rb.unmap();
                return false;
            };
            let dst_bytes = bytemuck::cast_slice_mut::<f32, u8>(dst);
            dst_bytes.copy_from_slice(&data[..dst_bytes.len()]);
        }
        rb.unmap();
        true
    }

    fn execute_attn(
        &mut self,
        heads: usize,
        seq_len: usize,
        scale: f32,
        q: &[f32],
        k: &[f32],
        v: &[f32],
        out: &mut [f32],
    ) -> bool {
        let t0 = Instant::now();
        let n_elems = heads * seq_len * HEAD_DIM;
        let f16_bytes = (n_elems * 2).next_multiple_of(16);
        let out_bytes = (n_elems * 4) as u64;

        self.pack_scratch.resize(f16_bytes, 0);
        let q_buf = self.buf_a.ensure(&self.device, f16_bytes as u64);
        pack_f32_to_f16(q, &mut self.pack_scratch[..n_elems * 2]);
        self.queue.write_buffer(q_buf, 0, &self.pack_scratch);

        let k_buf = self.buf_b.ensure(&self.device, f16_bytes as u64);
        pack_f32_to_f16(k, &mut self.pack_scratch[..n_elems * 2]);
        self.queue.write_buffer(k_buf, 0, &self.pack_scratch);

        let v_buf = self.buf_c.ensure(&self.device, f16_bytes as u64);
        pack_f32_to_f16(v, &mut self.pack_scratch[..n_elems * 2]);
        self.queue.write_buffer(v_buf, 0, &self.pack_scratch);

        let out_buf = self.buf_out.ensure(&self.device, out_bytes);
        let rb_buf = self.buf_readback.ensure(&self.device, out_bytes);

        let params: [u32; 4] = [
            heads as u32,
            seq_len as u32,
            Q_TRIPLES_PER_GROUP as u32,
            scale.to_bits(),
        ];
        self.queue
            .write_buffer(&self.params_buf, 0, bytemuck::cast_slice(&params));

        let t_pack = t0.elapsed().as_nanos() as u64;
        let t1 = Instant::now();

        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("attn_bg"),
            layout: &self.attn_pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: q_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: k_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: v_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: out_buf.as_entire_binding(),
                },
            ],
        });

        let q_per_wg = Q_TRIPLES_PER_GROUP * 3;
        let groups_x = seq_len.div_ceil(q_per_wg) as u32;
        let groups_y = heads as u32;

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("attn_enc"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("attn_pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.attn_pipe);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(groups_x, groups_y, 1);
        }
        encoder.copy_buffer_to_buffer(out_buf, 0, rb_buf, 0, out_bytes);
        self.queue.submit(Some(encoder.finish()));

        let ok = self.readback_f32(out_bytes, out);
        let t_gpu = t1.elapsed().as_nanos() as u64;

        PROF_PACK_NS.fetch_add(t_pack, Ordering::Relaxed);
        PROF_GPU_NS.fetch_add(t_gpu, Ordering::Relaxed);
        PROF_CALLS.fetch_add(1, Ordering::Relaxed);
        ok
    }

    fn execute_conv3x3(
        &mut self,
        inp: &[f32],
        weight: &[f32],
        bias: Option<&[f32]>,
        c_in: usize,
        c_out: usize,
        h: usize,
        w: usize,
    ) -> Option<Vec<f32>> {
        let t0 = Instant::now();
        let inp_bytes = (inp.len() * 2).next_multiple_of(4);
        let wt_bytes = (weight.len() * 2).next_multiple_of(4);
        let bias_bytes = (c_out * 4).max(16);
        let out_elems = c_out * h * w;
        let out_bytes = (out_elems * 4) as u64;

        self.pack_scratch.resize(inp_bytes.max(wt_bytes), 0);

        let inp_buf = self.buf_a.ensure(&self.device, inp_bytes as u64);
        pack_f32_to_f16(inp, &mut self.pack_scratch[..inp.len() * 2]);
        self.queue
            .write_buffer(inp_buf, 0, &self.pack_scratch[..inp_bytes]);

        let wt_buf = self.buf_b.ensure(&self.device, wt_bytes as u64);
        pack_f32_to_f16(weight, &mut self.pack_scratch[..weight.len() * 2]);
        self.queue
            .write_buffer(wt_buf, 0, &self.pack_scratch[..wt_bytes]);

        let bias_buf = self.buf_c.ensure(&self.device, bias_bytes as u64);
        if let Some(b) = bias {
            self.queue
                .write_buffer(bias_buf, 0, bytemuck::cast_slice(b));
        }

        let out_buf = self.buf_out.ensure(&self.device, out_bytes);
        let rb_buf = self.buf_readback.ensure(&self.device, out_bytes);

        let params: [u32; 8] = [
            c_in as u32,
            c_out as u32,
            h as u32,
            w as u32,
            u32::from(bias.is_some()),
            0,
            0,
            0,
        ];
        self.queue
            .write_buffer(&self.params_buf, 0, bytemuck::cast_slice(&params));

        let t_pack = t0.elapsed().as_nanos() as u64;
        let t1 = Instant::now();

        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("conv_bg"),
            layout: &self.conv_pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: inp_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wt_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: bias_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: out_buf.as_entire_binding(),
                },
            ],
        });

        let gx = w.div_ceil(16) as u32;
        let gy = h as u32;
        let gz = c_out.div_ceil(4) as u32;

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("conv_enc"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("conv_pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.conv_pipe);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(gx, gy, gz);
        }
        encoder.copy_buffer_to_buffer(out_buf, 0, rb_buf, 0, out_bytes);
        self.queue.submit(Some(encoder.finish()));

        let mut out = vec![0f32; out_elems];
        let ok = self.readback_f32(out_bytes, &mut out);
        let t_gpu = t1.elapsed().as_nanos() as u64;

        CONV_CALLS.fetch_add(1, Ordering::Relaxed);
        CONV_DISPATCHES.fetch_add(1, Ordering::Relaxed);
        CONV_PACK_NS.fetch_add(t_pack, Ordering::Relaxed);
        CONV_GPU_NS.fetch_add(t_gpu, Ordering::Relaxed);

        if ok { Some(out) } else { None }
    }

    fn execute_q8_matmul(
        &mut self,
        tiles_bytes: &[u8],
        lhs_bytes: &[u8],
        m: usize,
        kb: usize,
        n_tiles_gpu: usize,
    ) -> Option<Vec<f32>> {
        let t0 = Instant::now();
        let n_gpu = n_tiles_gpu * 16;
        let out_elems = m * n_gpu;
        let out_bytes = (out_elems * 4) as u64;

        let tiles_buf = self.buf_a.ensure(&self.device, tiles_bytes.len() as u64);
        self.queue.write_buffer(tiles_buf, 0, tiles_bytes);

        let lhs_buf = self.buf_b.ensure(&self.device, lhs_bytes.len() as u64);
        self.queue.write_buffer(lhs_buf, 0, lhs_bytes);

        let out_buf = self.buf_out.ensure(&self.device, out_bytes);
        let rb_buf = self.buf_readback.ensure(&self.device, out_bytes);

        let params: [u32; 4] = [m as u32, kb as u32, n_gpu as u32, 0];
        self.queue
            .write_buffer(&self.params_buf, 0, bytemuck::cast_slice(&params));

        let t_pack = t0.elapsed().as_nanos() as u64;
        let t1 = Instant::now();

        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("q8_bg"),
            layout: &self.q8_pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: tiles_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: lhs_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: out_buf.as_entire_binding(),
                },
            ],
        });

        let gx = n_tiles_gpu as u32;
        let gy = m.div_ceil(4) as u32;

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("q8_enc"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("q8_pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.q8_pipe);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(gx, gy, 1);
        }
        encoder.copy_buffer_to_buffer(out_buf, 0, rb_buf, 0, out_bytes);
        self.queue.submit(Some(encoder.finish()));

        let mut out = vec![0f32; out_elems];
        let ok = self.readback_f32(out_bytes, &mut out);
        let t_gpu = t1.elapsed().as_nanos() as u64;

        Q8_GPU_CALLS.fetch_add(1, Ordering::Relaxed);
        Q8_GPU_TILES.fetch_add(n_tiles_gpu as u64, Ordering::Relaxed);
        Q8_PACK_NS.fetch_add(t_pack, Ordering::Relaxed);
        Q8_GPU_NS.fetch_add(t_gpu, Ordering::Relaxed);

        if ok { Some(out) } else { None }
    }
}

// ---------------------------------------------------------------------------
// Background GPU worker thread + Candle hook installation
// ---------------------------------------------------------------------------

enum GpuJob {
    SyncAttn {
        heads: usize,
        seq_len: usize,
        scale: f32,
        q_ptr: usize,
        k_ptr: usize,
        v_ptr: usize,
        out_ptr: usize,
        len: usize,
        reply: mpsc::Sender<bool>,
    },
    AsyncAttn {
        heads: usize,
        seq_len: usize,
        scale: f32,
        q: Tensor,
        k: Tensor,
        v: Tensor,
        reply: mpsc::Sender<Option<Vec<f32>>>,
    },
    Conv3x3 {
        inp_ptr: usize,
        wt_ptr: usize,
        bias_ptr: usize,
        has_bias: bool,
        c_in: usize,
        c_out: usize,
        h: usize,
        w: usize,
        reply: mpsc::Sender<Option<Vec<f32>>>,
    },
    Q8Matmul {
        tiles_ptr: usize,
        lhs_ptr: usize,
        m: usize,
        kb: usize,
        n_tiles_gpu: usize,
        reply: mpsc::Sender<Option<Vec<f32>>>,
    },
}

static CTX_CACHE: Mutex<Option<WgpuContext>> = Mutex::new(None);
static ADAPTER_NAME: Mutex<Option<String>> = Mutex::new(None);
static WORKER: Mutex<Option<mpsc::Sender<GpuJob>>> = Mutex::new(None);

static CONV_DISABLED: AtomicBool = AtomicBool::new(false);
static Q8_DISABLED: AtomicBool = AtomicBool::new(false);
static ATTN_INFLIGHT: AtomicUsize = AtomicUsize::new(0);
static Q8_INFLIGHT: AtomicBool = AtomicBool::new(false);

static PROF_PACK_NS: AtomicU64 = AtomicU64::new(0);
static PROF_GPU_NS: AtomicU64 = AtomicU64::new(0);
static PROF_COPY_NS: AtomicU64 = AtomicU64::new(0);
static PROF_WAIT_NS: AtomicU64 = AtomicU64::new(0);
static PROF_CALLS: AtomicU64 = AtomicU64::new(0);

static CONV_CALLS: AtomicU64 = AtomicU64::new(0);
static CONV_DISPATCHES: AtomicU64 = AtomicU64::new(0);
static CONV_PACK_NS: AtomicU64 = AtomicU64::new(0);
static CONV_GPU_NS: AtomicU64 = AtomicU64::new(0);
static CONV_COPY_NS: AtomicU64 = AtomicU64::new(0);

static Q8_GPU_CALLS: AtomicU64 = AtomicU64::new(0);
static Q8_GPU_TILES: AtomicU64 = AtomicU64::new(0);
static Q8_GPU_NS: AtomicU64 = AtomicU64::new(0);
static Q8_PACK_NS: AtomicU64 = AtomicU64::new(0);

pub fn adapter_label() -> String {
    if let Some(name) = ADAPTER_NAME.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return name;
    }
    // Probe once lazily
    match WgpuContext::init() {
        Ok(ctx) => {
            let name = ctx.adapter_name.clone();
            *ADAPTER_NAME.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.clone());
            *CTX_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx);
            name
        }
        Err(err) => format!("unavailable ({err})"),
    }
}

pub fn take_profile() -> (u64, u64, u64, u64, u64) {
    (
        PROF_PACK_NS.swap(0, Ordering::Relaxed),
        PROF_GPU_NS.swap(0, Ordering::Relaxed),
        PROF_COPY_NS.swap(0, Ordering::Relaxed),
        PROF_WAIT_NS.swap(0, Ordering::Relaxed),
        PROF_CALLS.swap(0, Ordering::Relaxed),
    )
}

pub fn take_conv_profile() -> (u64, u64, u64, u64, u64) {
    (
        CONV_CALLS.swap(0, Ordering::Relaxed),
        CONV_DISPATCHES.swap(0, Ordering::Relaxed),
        CONV_PACK_NS.swap(0, Ordering::Relaxed),
        CONV_GPU_NS.swap(0, Ordering::Relaxed),
        CONV_COPY_NS.swap(0, Ordering::Relaxed),
    )
}

pub fn take_q8_profile() -> (u64, u64, u64, u64) {
    (
        Q8_GPU_CALLS.swap(0, Ordering::Relaxed),
        Q8_GPU_TILES.swap(0, Ordering::Relaxed),
        Q8_GPU_NS.swap(0, Ordering::Relaxed),
        Q8_PACK_NS.swap(0, Ordering::Relaxed),
    )
}

fn clear_hooks() {
    candle_transformers::models::flux::model::set_external_flash_attn_runner(None);
    candle_transformers::models::flux::model::set_external_flash_attn_async_submit(None);
    candle_nn::conv::set_external_conv3x3_runner(None);
    candle_core::quantized::repack::set_external_q8_split_runner(None);
}

pub struct Guard {
    worker: Option<std::thread::JoinHandle<WgpuContext>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        clear_hooks();
        *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(handle) = self.worker.take()
            && let Ok(ctx) = handle.join()
        {
            *CTX_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx);
        }
    }
}

pub fn shutdown() {
    clear_hooks();
    *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *CTX_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub fn install(enabled: bool) -> Guard {
    ATTN_INFLIGHT.store(0, Ordering::Relaxed);
    Q8_INFLIGHT.store(false, Ordering::Relaxed);
    if !enabled {
        crate::engine::note_gpu_fallback(2);
        clear_hooks();
        return Guard { worker: None };
    }

    let env_no_vae = std::env::var("TRUEOS_FLUX_IGPU_VAE")
        .or_else(|_| std::env::var("FLUX_OFFLINE_IGPU_VAE"))
        .ok()
        .is_some_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("false"));
    let env_no_q8 = std::env::var("TRUEOS_FLUX_IGPU_Q8")
        .or_else(|_| std::env::var("FLUX_OFFLINE_IGPU_Q8"))
        .ok()
        .is_some_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("false"));
    CONV_DISABLED.store(env_no_vae, Ordering::Relaxed);
    Q8_DISABLED.store(env_no_q8, Ordering::Relaxed);

    let ctx = {
        let mut guard = CTX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            match WgpuContext::init() {
                Ok(ctx) => {
                    crate::engine::log_event(&format!(
                        "igpu-wgpu: initialized adapter {}",
                        ctx.adapter_name
                    ));
                    *ADAPTER_NAME.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(ctx.adapter_name.clone());
                    *guard = Some(ctx);
                }
                Err(err) => {
                    crate::engine::note_gpu_fallback(2);
                    crate::engine::log_event(&format!(
                        "igpu-wgpu: init failed ({err}); staying on CPU"
                    ));
                    return Guard { worker: None };
                }
            }
        }
        guard.take()
    };

    let Some(ctx) = ctx else {
        return Guard { worker: None };
    };

    let (tx, rx) = mpsc::channel::<GpuJob>();
    let handle = std::thread::Builder::new()
        .name("flux-igpu-wgpu".to_owned())
        .spawn(move || gpu_worker_loop(ctx, rx))
        .ok();

    let Some(handle) = handle else {
        crate::engine::note_gpu_fallback(2);
        return Guard { worker: None };
    };

    *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    candle_transformers::models::flux::model::set_external_flash_attn_runner(Some(run_attn));
    candle_transformers::models::flux::model::set_external_flash_attn_async_submit(Some(
        submit_attn_async,
    ));
    if !CONV_DISABLED.load(Ordering::Relaxed) {
        candle_nn::conv::set_external_conv3x3_runner(Some(run_conv3x3));
    }
    if !Q8_DISABLED.load(Ordering::Relaxed) {
        candle_core::quantized::repack::set_external_q8_split_runner(Some((
            submit_q8_split,
            finish_q8_split,
        )));
    }

    Guard {
        worker: Some(handle),
    }
}

fn gpu_worker_loop(mut ctx: WgpuContext, rx: mpsc::Receiver<GpuJob>) -> WgpuContext {
    while let Ok(job) = rx.recv() {
        match job {
            GpuJob::SyncAttn {
                heads,
                seq_len,
                scale,
                q_ptr,
                k_ptr,
                v_ptr,
                out_ptr,
                len,
                reply,
            } => {
                let q = unsafe { std::slice::from_raw_parts(q_ptr as *const f32, len) };
                let k = unsafe { std::slice::from_raw_parts(k_ptr as *const f32, len) };
                let v = unsafe { std::slice::from_raw_parts(v_ptr as *const f32, len) };
                let out = unsafe { std::slice::from_raw_parts_mut(out_ptr as *mut f32, len) };
                let ok = ctx.execute_attn(heads, seq_len, scale, q, k, v, out);
                let _ = reply.send(ok);
            }
            GpuJob::AsyncAttn {
                heads,
                seq_len,
                scale,
                q,
                k,
                v,
                reply,
            } => {
                let res = (|| -> Option<Vec<f32>> {
                    let qv = q.flatten_all().ok()?.to_vec1::<f32>().ok()?;
                    let kv = k.flatten_all().ok()?.to_vec1::<f32>().ok()?;
                    let vv = v.flatten_all().ok()?.to_vec1::<f32>().ok()?;
                    let mut out = vec![0f32; heads * seq_len * HEAD_DIM];
                    if ctx.execute_attn(heads, seq_len, scale, &qv, &kv, &vv, &mut out) {
                        Some(out)
                    } else {
                        None
                    }
                })();
                let _ = reply.send(res);
            }
            GpuJob::Conv3x3 {
                inp_ptr,
                wt_ptr,
                bias_ptr,
                has_bias,
                c_in,
                c_out,
                h,
                w,
                reply,
            } => {
                let inp = unsafe { std::slice::from_raw_parts(inp_ptr as *const f32, c_in * h * w) };
                let wt =
                    unsafe { std::slice::from_raw_parts(wt_ptr as *const f32, c_out * c_in * 9) };
                let bias = if has_bias {
                    Some(unsafe { std::slice::from_raw_parts(bias_ptr as *const f32, c_out) })
                } else {
                    None
                };
                let res = ctx.execute_conv3x3(inp, wt, bias, c_in, c_out, h, w);
                let _ = reply.send(res);
            }
            GpuJob::Q8Matmul {
                tiles_ptr,
                lhs_ptr,
                m,
                kb,
                n_tiles_gpu,
                reply,
            } => {
                let tiles_bytes =
                    unsafe { std::slice::from_raw_parts(tiles_ptr as *const u8, n_tiles_gpu * kb * 544) };
                let lhs_bytes =
                    unsafe { std::slice::from_raw_parts(lhs_ptr as *const u8, m * kb * 40) };
                let res = ctx.execute_q8_matmul(tiles_bytes, lhs_bytes, m, kb, n_tiles_gpu);
                let _ = reply.send(res);
            }
        }
    }
    ctx
}

fn attn_dims_supported(heads: usize, seq_len: usize, head_dim: usize) -> bool {
    head_dim == HEAD_DIM && heads > 0 && heads <= MAX_HEADS && seq_len > 0 && seq_len <= MAX_SEQ_LEN
}

fn run_conv3x3(
    inp: &[f32],
    weight: &[f32],
    bias: Option<&[f32]>,
    c_in: usize,
    c_out: usize,
    h: usize,
    w: usize,
) -> Option<Vec<f32>> {
    if CONV_DISABLED.load(Ordering::Relaxed) {
        return None;
    }
    let tx = WORKER.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let (reply_tx, reply_rx) = mpsc::channel();
    tx.send(GpuJob::Conv3x3 {
        inp_ptr: inp.as_ptr() as usize,
        wt_ptr: weight.as_ptr() as usize,
        bias_ptr: bias.map(|b| b.as_ptr() as usize).unwrap_or(0),
        has_bias: bias.is_some(),
        c_in,
        c_out,
        h,
        w,
        reply: reply_tx,
    })
    .ok()?;
    reply_rx.recv().ok().flatten()
}

fn submit_q8_split(
    tiles_ptr: usize,
    lhs_ptr: usize,
    m: usize,
    kb: usize,
    n_tiles_total: usize,
) -> Option<(usize, usize)> {
    if Q8_DISABLED.load(Ordering::Relaxed) || ATTN_INFLIGHT.load(Ordering::Acquire) != 0 {
        return None;
    }
    // Keep same 25% GPU split heuristic as TRUEOS (capped at ~64 MiB per dispatch)
    let lhs_bytes = m * kb * 40;
    let budget = (64 * 1024 * 1024usize).checked_sub(lhs_bytes)?;
    let per_tile = kb * 544 + m * 16 * 4;
    let max_tiles = budget / per_tile.max(1);
    let n_tiles_gpu = (n_tiles_total / 4).min(max_tiles);
    if n_tiles_gpu < 4 || n_tiles_gpu >= n_tiles_total {
        return None;
    }
    if Q8_INFLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return None;
    }
    let tx = match WORKER.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        Some(tx) => tx,
        None => {
            Q8_INFLIGHT.store(false, Ordering::Release);
            return None;
        }
    };
    let (reply_tx, reply_rx) = mpsc::channel();
    if tx
        .send(GpuJob::Q8Matmul {
            tiles_ptr,
            lhs_ptr,
            m,
            kb,
            n_tiles_gpu,
            reply: reply_tx,
        })
        .is_err()
    {
        Q8_INFLIGHT.store(false, Ordering::Release);
        return None;
    }
    let handle = Box::into_raw(Box::new(reply_rx)) as usize;
    Some((n_tiles_gpu, handle))
}

fn finish_q8_split(
    handle: usize,
    dst_ptr: usize,
    m: usize,
    n_tiles_gpu: usize,
    n_full: usize,
) -> bool {
    let reply_rx = unsafe { Box::from_raw(handle as *mut mpsc::Receiver<Option<Vec<f32>>>) };
    let res = reply_rx.recv().ok().flatten();
    Q8_INFLIGHT.store(false, Ordering::Release);
    let Some(gpu_out) = res else {
        return false;
    };
    let n_gpu = n_tiles_gpu * 16;
    if gpu_out.len() != m * n_gpu {
        return false;
    }
    let dst = dst_ptr as *mut f32;
    for row in 0..m {
        unsafe {
            std::ptr::copy_nonoverlapping(
                gpu_out.as_ptr().add(row * n_gpu),
                dst.add(row * n_full),
                n_gpu,
            );
        }
    }
    true
}

fn submit_attn_async(
    heads: usize,
    seq_len: usize,
    head_dim: usize,
    scale: f32,
    q: Tensor,
    k: Tensor,
    v: Tensor,
) -> Option<AsyncFlashAttnJob> {
    if !attn_dims_supported(heads, seq_len, head_dim) {
        return None;
    }
    let tx = WORKER.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let (reply_tx, reply_rx) = mpsc::channel();
    ATTN_INFLIGHT.fetch_add(1, Ordering::AcqRel);
    if tx
        .send(GpuJob::AsyncAttn {
            heads,
            seq_len,
            scale,
            q,
            k,
            v,
            reply: reply_tx,
        })
        .is_err()
    {
        ATTN_INFLIGHT.fetch_sub(1, Ordering::AcqRel);
        return None;
    }
    Some(AsyncFlashAttnJob(Box::new(move || {
        let t_wait = Instant::now();
        let res = reply_rx.recv().ok().flatten();
        ATTN_INFLIGHT.fetch_sub(1, Ordering::AcqRel);
        PROF_WAIT_NS.fetch_add(t_wait.elapsed().as_nanos() as u64, Ordering::Relaxed);
        res
    })))
}

fn run_attn(
    heads: usize,
    seq_len: usize,
    head_dim: usize,
    scale: f32,
    q: &[f32],
    k: &[f32],
    v: &[f32],
    out: &mut [f32],
) -> bool {
    if !attn_dims_supported(heads, seq_len, head_dim) {
        return false;
    }
    let expected = heads * seq_len * HEAD_DIM;
    if q.len() != expected || k.len() != expected || v.len() != expected || out.len() != expected {
        return false;
    }
    let Some(tx) = WORKER.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        return false;
    };
    let (reply_tx, reply_rx) = mpsc::channel();
    ATTN_INFLIGHT.fetch_add(1, Ordering::AcqRel);
    if tx
        .send(GpuJob::SyncAttn {
            heads,
            seq_len,
            scale,
            q_ptr: q.as_ptr() as usize,
            k_ptr: k.as_ptr() as usize,
            v_ptr: v.as_ptr() as usize,
            out_ptr: out.as_mut_ptr() as usize,
            len: expected,
            reply: reply_tx,
        })
        .is_err()
    {
        ATTN_INFLIGHT.fetch_sub(1, Ordering::AcqRel);
        return false;
    }
    let t_wait = Instant::now();
    let ok = reply_rx.recv().unwrap_or(false);
    ATTN_INFLIGHT.fetch_sub(1, Ordering::AcqRel);
    PROF_WAIT_NS.fetch_add(t_wait.elapsed().as_nanos() as u64, Ordering::Relaxed);
    ok
}

// ---------------------------------------------------------------------------
// Fast F16C / scalar FP32 -> FP16 packer
// ---------------------------------------------------------------------------

fn pack_f32_to_f16(src: &[f32], dst_bytes: &mut [u8]) {
    debug_assert_eq!(dst_bytes.len(), src.len() * 2);
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("f16c") && src.len().is_multiple_of(8) {
        unsafe { pack_f32_to_f16_f16c(src, dst_bytes) };
        return;
    }
    for (x, out) in src.iter().zip(dst_bytes.chunks_exact_mut(2)) {
        out.copy_from_slice(&f32_to_f16_bits(*x).to_le_bytes());
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx,f16c")]
unsafe fn pack_f32_to_f16_f16c(src: &[f32], dst_bytes: &mut [u8]) {
    use std::arch::x86_64::{_mm_storeu_si128, _mm256_cvtps_ph, _mm256_loadu_ps};
    let mut i = 0usize;
    let src_ptr = src.as_ptr();
    let dst_ptr = dst_bytes.as_mut_ptr();
    while i < src.len() {
        let v = unsafe { _mm256_loadu_ps(src_ptr.add(i)) };
        let h = _mm256_cvtps_ph::<0>(v);
        unsafe { _mm_storeu_si128(dst_ptr.add(i * 2) as *mut _, h) };
        i += 8;
    }
}

fn f32_to_f16_bits(x: f32) -> u16 {
    let bits = x.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 255 {
        if mant != 0 {
            return sign | 0x7e00;
        }
        return sign | 0x7c00;
    }
    let unbiased = exp - 127 + 15;
    if unbiased >= 31 {
        return sign | 0x7c00;
    }
    if unbiased <= 0 {
        if unbiased < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - unbiased);
        return sign | ((m + 0x0000_1000) >> 13) as u16;
    }
    let rounded = mant + 0x0000_1000;
    if rounded & 0x0080_0000 != 0 {
        sign | (((unbiased + 1) as u16) << 10)
    } else {
        sign | ((unbiased as u16) << 10) | ((rounded >> 13) as u16)
    }
}
