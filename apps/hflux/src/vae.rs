//! Full 32-channel AutoEncoderKLFlux2 (encoder + decoder) loaded from `flux2-vae.safetensors`.
//! Reuses `AutoEncoderFlux2` from `candle_transformers` for decoding and adds the exact
//! inverse encoder + patchify + channel-wise batch-norm normalization for 3D-to-latent init.

use candle_core::{DType, Module, Result, Tensor};
use candle_nn::{Conv2d, Conv2dConfig, GroupNorm, VarBuilder};
use candle_transformers::models::flux::klein::AutoEncoderFlux2;
use candle_transformers::models::stable_diffusion::unet_2d_blocks::{
    DownEncoderBlock2D, DownEncoderBlock2DConfig, UNetMidBlock2D, UNetMidBlock2DConfig,
};

/// Exact inverse of `flux::klein::unpatchify_latents`:
/// `(B, C, H*2, W*2)` -> `(B, C*4, H, W)`.
pub fn patchify_latents(z: &Tensor) -> Result<Tensor> {
    let (b, c, lh, lw) = z.dims4()?;
    if lh % 2 != 0 || lw % 2 != 0 {
        candle_core::bail!("latent spatial dims must be even for patchify, got {lh}x{lw}");
    }
    let ph = lh / 2;
    let pw = lw / 2;
    z.reshape((b, c, ph, 2, pw, 2))?
        .permute((0, 1, 3, 5, 2, 4))?
        .contiguous()?
        .reshape((b, c * 4, ph, pw))
}

/// Exact inverse of `flux::klein::unpack_latents`:
/// `(B, 128, ph, pw)` -> `(B, ph*pw, 128)`.
pub fn pack_latents(normed: &Tensor) -> Result<Tensor> {
    let (b, c, ph, pw) = normed.dims4()?;
    if c != 128 {
        candle_core::bail!("expected 128 patchified latent channels, got {c}");
    }
    normed
        .permute((0, 2, 3, 1))?
        .contiguous()?
        .reshape((b, ph * pw, 128))
}

#[derive(Debug)]
pub struct Flux2Vae {
    bn_mean: Tensor,
    bn_std: Tensor,
    conv_in: Conv2d,
    down_blocks: Vec<DownEncoderBlock2D>,
    mid_block: UNetMidBlock2D,
    conv_norm_out: GroupNorm,
    conv_out: Conv2d,
    quant_conv: Conv2d,
    decoder: AutoEncoderFlux2,
}

impl Flux2Vae {
    pub fn new(vb: VarBuilder) -> Result<Self> {
        let bn_mean = vb
            .get(128, "bn.running_mean")?
            .to_dtype(DType::F32)?
            .reshape((1, 128, 1, 1))?;
        let bn_var = vb.get(128, "bn.running_var")?.to_dtype(DType::F32)?;
        let bn_std = (bn_var + 1e-4)?.sqrt()?.reshape((1, 128, 1, 1))?;

        let enc = vb.pp("encoder");
        let pad1 = Conv2dConfig {
            padding: 1,
            ..Default::default()
        };
        let conv_in = candle_nn::conv2d(3, 128, 3, pad1, enc.pp("conv_in"))?;

        let block_out_channels = [128usize, 256, 512, 512];
        let mut down_blocks = Vec::with_capacity(block_out_channels.len());
        let vs_down = enc.pp("down_blocks");
        for (index, &out_ch) in block_out_channels.iter().enumerate() {
            let in_ch = if index == 0 {
                128
            } else {
                block_out_channels[index - 1]
            };
            let is_final = index + 1 == block_out_channels.len();
            let cfg = DownEncoderBlock2DConfig {
                num_layers: 2,
                resnet_eps: 1e-6,
                resnet_groups: 32,
                output_scale_factor: 1.0,
                add_downsample: !is_final,
                downsample_padding: 0,
            };
            down_blocks.push(DownEncoderBlock2D::new(
                vs_down.pp(index.to_string()),
                in_ch,
                out_ch,
                cfg,
            )?);
        }

        let mid_cfg = UNetMidBlock2DConfig {
            num_layers: 1,
            resnet_eps: 1e-6,
            resnet_groups: Some(32),
            attn_num_head_channels: None,
            output_scale_factor: 1.0,
        };
        let mid_block = UNetMidBlock2D::new(enc.pp("mid_block"), 512, None, mid_cfg)?;
        let conv_norm_out = candle_nn::group_norm(32, 512, 1e-6, enc.pp("conv_norm_out"))?;
        let conv_out = candle_nn::conv2d(512, 64, 3, pad1, enc.pp("conv_out"))?;
        let quant_conv = candle_nn::conv2d(64, 64, 1, Conv2dConfig::default(), vb.pp("quant_conv"))?;

        let decoder = AutoEncoderFlux2::new(vb)?;

        Ok(Self {
            bn_mean,
            bn_std,
            conv_in,
            down_blocks,
            mid_block,
            conv_norm_out,
            conv_out,
            quant_conv,
            decoder,
        })
    }

    /// Encode an RGB image tensor `(1, 3, H, W)` in `[-1.0, 1.0]` directly into
    /// packed, batch-norm-normalized FLUX.2 DiT latents `(1, (H/16)*(W/16), 128)`.
    pub fn encode_packed(&self, xs: &Tensor) -> Result<Tensor> {
        let mut h = self.conv_in.forward(xs)?;
        for down in &self.down_blocks {
            h = down.forward(&h)?;
        }
        let h = self.mid_block.forward(&h, None)?;
        let h = self.conv_norm_out.forward_silu(&h)?;
        let h = self.conv_out.forward(&h)?;
        let moments = self.quant_conv.forward(&h)?;
        // Deterministic posterior mode (mean of the diagonal Gaussian).
        let z = moments.narrow(1, 0, 32)?.contiguous()?;
        let patched = patchify_latents(&z)?;
        let normed = patched
            .broadcast_sub(&self.bn_mean)?
            .broadcast_div(&self.bn_std)?;
        pack_latents(&normed)
    }

    /// Decode packed normalized latents back into RGB `(1, 3, H, W)` (unclamped `[-1, 1]` range).
    pub fn decode_packed(&self, packed: &Tensor, height: usize, width: usize) -> Result<Tensor> {
        self.decoder.decode_packed(packed, height, width)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patchify_pack_roundtrip_matches_klein_unpack_unpatchify() {
        let dev = candle_core::Device::Cpu;
        let data: Vec<f32> = (0..(32 * 32 * 32)).map(|i| (i as f32) * 0.001 - 1.0).collect();
        let z = Tensor::from_vec(data.clone(), (1, 32, 32, 32), &dev).unwrap();
        let patched = patchify_latents(&z).unwrap();
        assert_eq!(patched.dims4().unwrap(), (1, 128, 16, 16));
        let packed = pack_latents(&patched).unwrap();
        assert_eq!(packed.dims3().unwrap(), (1, 256, 128));

        let unpacked = candle_transformers::models::flux::klein::unpack_latents(&packed, 256, 256).unwrap();
        let z_rt = candle_transformers::models::flux::klein::unpatchify_latents(&unpacked).unwrap();
        assert_eq!(z_rt.dims4().unwrap(), (1, 32, 32, 32));
        let rt_vals = z_rt.flatten_all().unwrap().to_vec1::<f32>().unwrap();
        for (a, b) in data.iter().zip(rt_vals.iter()) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn real_flux2_vae_encode_decode_roundtrip_256() {
        let vae_path = "/run/media/t4ce/Data 1,0 TB/TrueOSSeedFs/flux/models/klein4b/flux2-vae.safetensors";
        if !std::path::Path::new(vae_path).is_file() {
            eprintln!("skipping VAE roundtrip: {vae_path} not present");
            return;
        }
        let dev = candle_core::Device::Cpu;
        let vb = unsafe {
            VarBuilder::from_mmaped_safetensors(&[vae_path], DType::F32, &dev).unwrap()
        };
        let vae = Flux2Vae::new(vb).expect("load Flux2Vae enc+dec");

        // Use a realistic 256x256 smooth shaded test pattern in [-1, 1]
        let (w, h) = (256usize, 256usize);
        let mut chw = vec![0f32; 3 * h * w];
        let plane = h * w;
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / (w - 1) as f32;
                let fy = y as f32 / (h - 1) as f32;
                let cx = fx - 0.5;
                let cy = fy - 0.5;
                let in_blob = cx * cx + cy * cy < 0.12;
                let (r, g, b) = if in_blob {
                    let nz = (0.12 - cx * cx - cy * cy).sqrt() / 0.346;
                    (0.75 * nz + 0.1, 0.68 * nz + 0.1, 0.60 * nz + 0.1)
                } else {
                    (0.45, 0.49, 0.55)
                };
                let i = y * w + x;
                chw[i] = r * 2.0 - 1.0;
                chw[plane + i] = g * 2.0 - 1.0;
                chw[2 * plane + i] = b * 2.0 - 1.0;
            }
        }
        let img = Tensor::from_vec(chw.clone(), (1, 3, h, w), &dev).unwrap();
        let z_packed = vae.encode_packed(&img).expect("encode_packed");
        assert_eq!(z_packed.dims3().unwrap(), (1, 256, 128));
        let recon = vae.decode_packed(&z_packed, h, w).expect("decode_packed");
        assert_eq!(recon.dims4().unwrap(), (1, 3, h, w));
        let out = recon.flatten_all().unwrap().to_vec1::<f32>().unwrap();
        let mut mse = 0.0f64;
        for (&a, &b) in chw.iter().zip(out.iter()) {
            assert!(b.is_finite(), "non-finite VAE output");
            let d = (a - b.clamp(-1.0, 1.0)) as f64;
            mse += d * d;
        }
        mse /= chw.len() as f64;
        eprintln!("FLUX.2 32-ch VAE 256x256 encode->decode roundtrip MSE = {mse:.6}");
        assert!(mse < 0.015, "VAE roundtrip MSE too high: {mse}");
    }
}
