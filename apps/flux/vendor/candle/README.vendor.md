# Vendored Candle subset (flux Blueprint)

Scope-reduced copy of the TRUEOS Candle fork, owned by the flux Blueprint so the
pack builds without `~/Repositories/candle`.

- Upstream: https://github.com/huggingface/candle (MIT OR Apache-2.0, see
  `LICENSE-MIT`, `LICENSE-APACHE`; `candle-core/LICENSE` kept as shipped)
- Copied from fork commit `c6472f6bd9f1496d92aba37c94237ff033d8c298` **plus its
  uncommitted working tree** on 2026-12-18 (staged `quantized/repack_x86.rs`
  change, FLUX.2 klein `prepare_context`/`forward_prepared` step-invariant hoist).
- From now on this copy is the source of truth for flux; edits are not synced back.

## What was kept / dropped

| Crate | Kept | Dropped |
|---|---|---|
| candle-core | all CPU sources, quantized (incl. x86 repack) | `cuda_backend/`, `metal_backend/`, `mkl.rs`, `accelerate.rs`, benches, examples, tests, GPU/BLAS features |
| candle-nn | `src/` | benches, examples, tests, GPU/BLAS features |
| candle-transformers | `models/flux/*`, `models/with_tracing.rs`, `models/stable_diffusion/{attention,resnet,unet_2d_blocks}.rs` (VAE blocks), `quantized_nn.rs`, `quantized_var_builder.rs`, `utils.rs` | every other model (~120), generation, pipelines, object_detection, fused_moe |

Manifests are standalone (no `workspace = true`); versions mirror the fork's
`[workspace.dependencies]`. `cfg(feature = "cuda" | "metal" | ...)` blocks remain
in source but are dead code (features are not declared).
