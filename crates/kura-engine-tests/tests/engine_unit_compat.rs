//! `kura-engine` から `kura-test-support` 依存のブラックボックス単体テストを移設したモジュール群（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod audio_state;
pub mod codec_aseprite;
pub mod codec_caps;
pub mod codec_gif;
pub mod codec_mod;
pub mod codec_platform_aac;
pub mod codec_platform_audio;
pub mod codec_platform_image;
pub mod codec_png;
pub mod codec_psd;
pub mod codec_recorded;
pub mod codec_wav;
pub mod ops_audio_compress;
pub mod ops_audio_eq;
pub mod ops_audio_limit;
