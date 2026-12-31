//! W3C Compositing Level 1 / PDF 1.7 の純整数 15 合成モードと Straight Alpha 合成式
//! （docs/editing.md §22.1・§23.2）。
//!
//! - `layer.blend` v2（M22）および `paint.actions` v2（M23）の柔らかいブラシ・グラデーション・コピースタンプで共有する。
//! - Aseprite 固有の `imaging/blend.rs`（`aseprite-kura-dec/1`）とは完全に分離し、1 ビットも干渉させない。
//! - すべて純整数（`u64` 非オーバーフロー、超越関数・浮動小数 0 回、`Numeric::Exact`）で計算し、
//!   フロントエンド `src/lib/paint.ts` と 1 ビット完全一致する。

use serde::{Deserialize, Serialize};

/// 柔らかいブラシ・グラデーション・修正ツールおよび `layer.blend` v2 が共有する純整数 15 合成モード
/// （docs/editing.md §22.1・§23.2・ADR-266 D1 案 B1）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SoftBlendMode {
    /// 通常（上書き重ね）。
    #[default]
    Normal,
    /// 比較（暗）。
    Darken,
    /// 乗算。
    Multiply,
    /// 焼き込みカラー。
    ColorBurn,
    /// 焼き込み（リニア）。
    LinearBurn,
    /// 比較（明）。
    Lighten,
    /// スクリーン。
    Screen,
    /// 覆い焼きカラー。
    ColorDodge,
    /// 覆い焼き（リニア）− 加算。
    LinearDodge,
    /// オーバーレイ。
    Overlay,
    /// ハードライト。
    HardLight,
    /// 差の絶対値。
    Difference,
    /// 除外。
    Exclusion,
    /// 減算。
    Subtract,
    /// 除算。
    Divide,
}

impl SoftBlendMode {
    /// 全 15 整数合成モードの定義順一覧。
    pub const ALL: &'static [Self] = &[
        Self::Normal,
        Self::Darken,
        Self::Multiply,
        Self::ColorBurn,
        Self::LinearBurn,
        Self::Lighten,
        Self::Screen,
        Self::ColorDodge,
        Self::LinearDodge,
        Self::Overlay,
        Self::HardLight,
        Self::Difference,
        Self::Exclusion,
        Self::Subtract,
        Self::Divide,
    ];
}

/// 整数丸め除算：`⌊(2n + d) / (2d)⌋`（`u64` 非オーバーフロー範囲専用）。
#[inline]
pub fn round_div(n: u64, d: u64) -> u64 {
    (2 * n + d) / (2 * d)
}

/// 純整数 15 モードのチャンネル独立合成式 $B(b, s) \in [0, M]$（docs/editing.md §22.1）。
/// `b`・`s` は `[0, max]`（8bit は `255`、16bit は `65535`）。
#[inline]
pub fn blend_channel_int(mode: SoftBlendMode, b: u64, s: u64, max: u64) -> u64 {
    match mode {
        SoftBlendMode::Normal => s,
        SoftBlendMode::Darken => b.min(s),
        SoftBlendMode::Multiply => round_div(b * s, max),
        SoftBlendMode::ColorBurn => {
            if b == max {
                max
            } else if s == 0 {
                0
            } else {
                max - max.min(round_div((max - b) * max, s))
            }
        }
        SoftBlendMode::LinearBurn => (b + s).saturating_sub(max),
        SoftBlendMode::Lighten => b.max(s),
        SoftBlendMode::Screen => b + s - round_div(b * s, max),
        SoftBlendMode::ColorDodge => {
            if b == 0 {
                0
            } else if s == max {
                max
            } else {
                max.min(round_div(b * max, max - s))
            }
        }
        SoftBlendMode::LinearDodge => max.min(b + s),
        SoftBlendMode::HardLight => {
            if 2 * s <= max {
                round_div(b * (2 * s), max)
            } else {
                let s2 = 2 * s - max;
                b + s2 - round_div(b * s2, max)
            }
        }
        SoftBlendMode::Overlay => {
            if 2 * b <= max {
                round_div(s * (2 * b), max)
            } else {
                let b2 = 2 * b - max;
                s + b2 - round_div(s * b2, max)
            }
        }
        SoftBlendMode::Difference => b.abs_diff(s),
        SoftBlendMode::Exclusion => b + s - round_div(2 * b * s, max),
        SoftBlendMode::Subtract => b.saturating_sub(s),
        SoftBlendMode::Divide => {
            if b == 0 {
                0
            } else if s == 0 {
                max
            } else {
                max.min(round_div(b * max, s))
            }
        }
    }
}

/// 既に算出済みの色混合結果 `bl = B(C_b, C_s)` を用いた W3C Straight Alpha `source-over` 合成
/// （`a_s > 0` かつ `b[3] > 0` の一般・不透明下地規則 3・4）。
#[inline]
pub fn composite_over_with_bl(
    b: [u32; 4],
    t_rgb: [u32; 3],
    bl: [u64; 3],
    a_s: u64,
    max: u64,
) -> [u32; 4] {
    let a_b = u64::from(b[3]);
    // 規則 3：不透明下地（a_b == M）
    if a_b == max {
        if a_s == max {
            return [bl[0] as u32, bl[1] as u32, bl[2] as u32, max as u32];
        }
        let inv = max - a_s;
        return [
            round_div(bl[0] * a_s + u64::from(b[0]) * inv, max) as u32,
            round_div(bl[1] * a_s + u64::from(b[1]) * inv, max) as u32,
            round_div(bl[2] * a_s + u64::from(b[2]) * inv, max) as u32,
            max as u32,
        ];
    }
    // 規則 4：一般（0 < a_b < M かつ 0 < a_s <= M）
    let w_src = a_s * (max - a_b);
    let w_both = a_s * a_b;
    let w_base = a_b * (max - a_s);
    let w_out = w_src + w_both + w_base;
    let a_out = round_div(w_out, max) as u32;
    [
        round_div(
            u64::from(t_rgb[0]) * w_src + bl[0] * w_both + u64::from(b[0]) * w_base,
            w_out,
        ) as u32,
        round_div(
            u64::from(t_rgb[1]) * w_src + bl[1] * w_both + u64::from(b[1]) * w_base,
            w_out,
        ) as u32,
        round_div(
            u64::from(t_rgb[2]) * w_src + bl[2] * w_both + u64::from(b[2]) * w_base,
            w_out,
        ) as u32,
        a_out,
    ]
}

/// 純整数 15 モードの 1 画素 Straight Alpha `source-over` 合成（`a_s ∈ [0, max]`）。
/// `b` は出力深さに揃えた `[r, g, b, a]`、`t_rgb` は前景の `[r, g, b]`。
#[inline]
pub fn composite_over_int(
    mode: SoftBlendMode,
    b: [u32; 4],
    t_rgb: [u32; 3],
    a_s: u64,
    max: u64,
) -> [u32; 4] {
    if a_s == 0 {
        return b;
    }
    if b[3] == 0 {
        return [t_rgb[0], t_rgb[1], t_rgb[2], a_s as u32];
    }
    let bl = [
        blend_channel_int(mode, u64::from(b[0]), u64::from(t_rgb[0]), max),
        blend_channel_int(mode, u64::from(b[1]), u64::from(t_rgb[1]), max),
        blend_channel_int(mode, u64::from(b[2]), u64::from(t_rgb[2]), max),
    ];
    composite_over_with_bl(b, t_rgb, bl, a_s, max)
}

/// グレー 1 チャンネル専用の純整数 15 モード `source-over` 合成（`[gray, alpha]`）。
/// 結果は `composite_over_int(mode, [b_g, b_g, b_g, b_a], [t_g, t_g, t_g], a_s, max)` の `[0]`・`[3]` と厳密に一致する。
#[inline]
pub fn composite_over_gray_int(
    mode: SoftBlendMode,
    b_g: u32,
    b_a: u32,
    t_g: u32,
    a_s: u64,
    max: u64,
) -> [u32; 2] {
    if a_s == 0 {
        return [b_g, b_a];
    }
    let a_b = u64::from(b_a);
    if a_b == 0 {
        return [t_g, a_s as u32];
    }
    let bl = blend_channel_int(mode, u64::from(b_g), u64::from(t_g), max);
    if a_b == max {
        if a_s == max {
            return [bl as u32, max as u32];
        }
        let inv = max - a_s;
        return [
            round_div(bl * a_s + u64::from(b_g) * inv, max) as u32,
            max as u32,
        ];
    }
    let w_src = a_s * (max - a_b);
    let w_both = a_s * a_b;
    let w_base = a_b * (max - a_s);
    let w_out = w_src + w_both + w_base;
    let a_out = round_div(w_out, max) as u32;
    let g_out = round_div(
        u64::from(t_g) * w_src + bl * w_both + u64::from(b_g) * w_base,
        w_out,
    ) as u32;
    [g_out, a_out]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gray_matches_rgb_across_all_15_modes() {
        for &mode in SoftBlendMode::ALL {
            for &max in &[255u64, 65_535u64] {
                let vals = [0u32, 1, (max / 3) as u32, (max / 2) as u32, max as u32];
                for &bg in &vals {
                    for &ba in &vals {
                        for &tg in &vals {
                            for &as_ in &[0u64, 1, max / 2, max] {
                                let rgb = composite_over_int(
                                    mode,
                                    [bg, bg, bg, ba],
                                    [tg, tg, tg],
                                    as_,
                                    max,
                                );
                                let gray = composite_over_gray_int(mode, bg, ba, tg, as_, max);
                                assert_eq!(rgb[0], rgb[1]);
                                assert_eq!(rgb[1], rgb[2]);
                                assert_eq!(gray, [rgb[0], rgb[3]], "{mode:?} max={max}");
                            }
                        }
                    }
                }
            }
        }
    }
}
