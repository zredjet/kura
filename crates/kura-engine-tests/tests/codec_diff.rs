//! PNG・GIF 自作コーデックと旧クレート（`png`・`gif`）の差分化テスト（ADR-297 で `kura-engine-tests` へ移設）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod gif_old;
pub mod gif_read;
pub mod gif_write;
pub mod png_old;
pub mod png_read;
pub mod png_write;
