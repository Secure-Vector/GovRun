//! Secret detection and redaction: moved to [`govrun_core::secrets`] so
//! every crate can redact without depending on the tools; re-exported
//! here so existing callers keep working.

pub use govrun_core::secrets::*;
