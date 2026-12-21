//! Read-only OS display assets, copied from the kernel's single image registry.
//!
//! Canonical definitions live in `v::os_assets`.

pub use v::os_assets::{
    Asset, Data, EMBEDDED, FORMAT_JPEG, FORMAT_PNG, FORMAT_RGBA8, Info, bgrt, logo_jpeg, read,
};
