//! 画素の共通の計算（docs/editing.md §5.2）。コーデックと操作の両方が使う。
//!
//! - 整数か、f64 の四則演算と `sqrt` だけで計算し、どのターゲットでも同じ結果になる（超越関数を使わない）。
//!   例外は `resample` の平滑なフィルタと、`linear`（線形光の行き来）と、超越関数で表の項目を求める M19 の調整（露出・トーン・
//!   レベル・カーブ。`crate::math` の超越関数を使い、恒等でない引数の操作は `Numeric::Float`）。`lut` の表の適用方法と、
//!   整数だけで表を作る調整（反転・ポスタリゼーション・しきい値）は整数だけ（`Numeric::Exact`）。
//! - 結果の式は凍結する。変えるなら、使うコーデック・操作のバージョンを上げる（§8.4）。

pub mod blend;
pub mod blend_w3c;
pub mod bounds;
pub mod color;
pub mod composite;
pub mod convert;
pub mod dither;
pub mod icc;
pub mod linear;
pub mod lut;
pub mod orient;
pub mod pixels;
pub mod quantize;
pub mod resample;
pub mod warp;
