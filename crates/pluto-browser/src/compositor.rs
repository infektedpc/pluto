//! The compositor holder moved to `pluto-embed` in record
//! 161 (the embed split): it is host-side state — the shell's
//! tabs and any embedding host hold one each. This shim keeps
//! the shell's `crate::compositor::Compositor` path working.

pub use pluto_embed::Compositor;
