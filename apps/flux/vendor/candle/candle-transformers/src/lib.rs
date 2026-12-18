//! Vendored, scope-reduced subset of `candle-transformers` for the TRUEOS flux
//! Blueprint: FLUX.1/FLUX.2 [klein] models plus the quantized building blocks
//! they need. See `../README.vendor.md`.
pub mod models;
pub mod quantized_nn;
pub mod quantized_var_builder;
pub mod utils;
