//! Thin `tracing` subscriber backed by `v::vtrace` / the TRUEOS structured-log ABI.
//!
//! `KernelSubscriber` and `emitted_events` live in `v::vtrace` (`no_std`).
//! `with_default` stays here because `tracing::subscriber::with_default` requires `std`.

pub use v::vtrace::{KernelSubscriber, emitted_events};

/// Runs `f` with TRUEOS's kernel-backed tracing subscriber as the local default.
#[inline]
pub fn with_default<T>(f: impl FnOnce() -> T) -> T {
    tracing::subscriber::with_default(KernelSubscriber, f)
}
