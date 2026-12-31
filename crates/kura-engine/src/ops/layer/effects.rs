//! `layer.effects` v1：境界線（外側／中央／内側）・ドロップシャドウ・外側光彩・内側光彩を
//! 単一ノードで決定的に合成するレイヤー効果操作（M25 段 3。docs/editing.md §25.4・§17 E88・ADR-270）。
//!
//! - **100% 純整数 `Numeric::Exact`（全環境 `*` 1 ビット完全一致）**：浮動小数・超越関数・`blur_core.rs` を
//!   一切用いず、整数演算と `u64::isqrt` / `u128::isqrt` のみで実装する。
//! - **専用 1ch `u16` 分離ぼかしカーネル（`EdgePad::{Zero, Full}`）**：`blur == 1` は凍結 7 タップ整数ガウス重み
//!   `[26152, 15862, 3539, 291]`（和 `65536`）、`blur >= 2` は純整数 W3C ボックス幅 3 パス `BoxRing` 流し処理。
//! - **有界窓 2 パス Meijster 真円 EDT＋Gustavson `edtaa3` 3×3 サブピクセル境界オフセット（純整数 `Q8`・2 層分離）**：
//!   主輪郭パス（外側シード `a > 0 && max_3 >= 32768`・内側シード `a < 32768 || (a < 65535 && min_3 < 32768)`、
//!   Gustavson `edge_df_q8`）と孤立半透明コアパス（`0 < a < 32768 && a == max_3` 存在時のみ実行、内側シード `a == 0`）を
//!   `max(c_pri, c_iso)` で統合し、2px 以上のソフトエッジ遮蔽崩壊・緩やかな勾配の穴／二重輪郭／裾漏れを防止する。
//!   決定的タイブレーク（上端優先・左端優先）でタイル境界を跨いでも 1 ビット一致（E18・`REGION = true`・`fallbacks == 0`）を保証する。
//! - **凍結合成順（下→上、16 ビット内部乗算済み Straight Alpha `imaging::blend_w3c` 共有）**：
//!   1. ドロップシャドウ → 2. 外側光彩 → 3. 外側境界線 → 4. レイヤー本体 `(left, top)` → 5. 内側光彩 → 6. 内側／中央境界線。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::geom::{IPoint, IRect, Size, div_round_half_even};
use crate::imaging::blend_w3c::{
    SoftBlendMode, composite_over_gray_int, composite_over_int, round_div,
};
use crate::imaging::pixels::{down16, is_16, is_gray, read_rgba, up8, with_alpha};
use crate::imaging::resample::smooth_format;
use crate::mapping::{IntAffine, SpaceMap, TimeMap};
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::util::{image_of, param_issue};
use crate::render::preview::{Preview, scale_point};
use crate::render::region::{
    Area, FrameTiles, Reach, Tiles, base_image, exact_image_size, pick_of,
};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::raster::alloc_zeroed;
use crate::value::{Image, PixelFormat, Raster, TILE, TileChoice, Value};

/// 境界線幅の最小値（px）。
pub const MIN_STROKE_WIDTH: u16 = 1;
/// 境界線幅の最大値（px）。
pub const MAX_STROKE_WIDTH: u16 = 100;
/// ドロップシャドウのオフセット絶対値上限（px）。
pub const MAX_SHADOW_OFFSET: i32 = 500;
/// ぼかし半径の上限（px）。
pub const MAX_EFFECT_BLUR: u16 = 250;
/// スプレッド／チョークの上限（px）。
pub const MAX_EFFECT_SPREAD: u16 = 100;
/// 不透明度の上限（%）。
pub const MAX_EFFECT_OPACITY: u8 = 100;
/// 隠し引数 `previewPad` 各辺の上限（px。等倍最大 `effects_pad <= 1304` に対し十分な余裕を持たせ DoS を防ぐ）。
pub const MAX_PREVIEW_PAD: u32 = 4_096;

/// `blur == 1` の凍結 7 タップ対称整数ガウス重み（和 `26152 + 2*(15862 + 3539 + 291) = 65536`）。
const GAUSS1_WEIGHTS: [u64; 4] = [26_152, 15_862, 3_539, 291];

/// シードなしを表すセンチネル行番号。
const NO_SEED: u16 = u16::MAX;

/// 境界線の配置位置。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StrokePosition {
    /// 外側（本体の下へ描画、AA シーム 0%・半透明本体内部漏れ 0%）。
    #[default]
    Outside,
    /// 中央（対称半幅 `width * 128`、最前面へ描画）。
    Center,
    /// 内側（本体アルファでクリップし最前面へ描画）。
    Inside,
}

/// 境界線効果の設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StrokeEffect {
    /// 効果の有効／無効。
    pub enabled: bool,
    /// 配置（`outside` / `center` / `inside`）。
    pub position: StrokePosition,
    /// 太さ（`1..=100` px）。
    pub width: u16,
    /// ストレート RGBA8 色。
    pub color: [u8; 4],
    /// 不透明度（`0..=100` %）。
    pub opacity: u8,
}

impl StrokeEffect {
    /// 実際に画素へ寄与するか。
    #[inline]
    pub fn is_active(&self) -> bool {
        self.enabled && self.opacity > 0 && self.color[3] > 0 && self.width >= MIN_STROKE_WIDTH
    }
}

/// ドロップシャドウ効果の設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DropShadowEffect {
    /// 効果の有効／無効。
    pub enabled: bool,
    /// 水平オフセット（`-500..=500` px、正で右方向）。
    pub offset_x: i32,
    /// 垂直オフセット（`-500..=500` px、正で下方向）。
    pub offset_y: i32,
    /// ぼかし半径（`0..=250` px）。
    pub blur: u16,
    /// スプレッド（`0..=100` px）。
    pub spread: u16,
    /// ストレート RGBA8 色。
    pub color: [u8; 4],
    /// 不透明度（`0..=100` %）。
    pub opacity: u8,
}

impl DropShadowEffect {
    /// 実際に画素へ寄与するか。
    #[inline]
    pub fn is_active(&self) -> bool {
        self.enabled && self.opacity > 0 && self.color[3] > 0
    }
}

/// 外側光彩効果の設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OuterGlowEffect {
    /// 効果の有効／無効。
    pub enabled: bool,
    /// ぼかし半径（`0..=250` px）。
    pub blur: u16,
    /// スプレッド（`0..=100` px）。
    pub spread: u16,
    /// ストレート RGBA8 色。
    pub color: [u8; 4],
    /// 不透明度（`0..=100` %）。
    pub opacity: u8,
}

impl OuterGlowEffect {
    /// 実際に画素へ寄与するか。
    #[inline]
    pub fn is_active(&self) -> bool {
        self.enabled && self.opacity > 0 && self.color[3] > 0
    }
}

/// 内側光彩効果の設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InnerGlowEffect {
    /// 効果の有効／無効。
    pub enabled: bool,
    /// ぼかし半径（`0..=250` px）。
    pub blur: u16,
    /// チョーク（`0..=100` px）。
    pub choke: u16,
    /// ストレート RGBA8 色。
    pub color: [u8; 4],
    /// 不透明度（`0..=100` %）。
    pub opacity: u8,
}

impl InnerGlowEffect {
    /// 実際に画素へ寄与するか。
    #[inline]
    pub fn is_active(&self) -> bool {
        self.enabled && self.opacity > 0 && self.color[3] > 0
    }
}

/// `layer.effects` v1 の引数（docs/editing.md §25.4）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct LayerEffectsParams {
    /// 境界線（省略・`null` で無効）。
    pub stroke: Option<StrokeEffect>,
    /// ドロップシャドウ（省略・`null` で無効）。
    pub drop_shadow: Option<DropShadowEffect>,
    /// 外側光彩（省略・`null` で無効）。
    pub outer_glow: Option<OuterGlowEffect>,
    /// 内側光彩（省略・`null` で無効）。
    pub inner_glow: Option<InnerGlowEffect>,
    /// プレビュー縮小レベルでのパディング丸め整合用隠し引数 `[left, top, right, bottom]`。
    pub preview_pad: Option<[u32; 4]>,
}

impl LayerEffectsParams {
    /// 1 つ以上の実効効果があるか（全無効／全不透明度 0 なら `false` で恒等）。
    pub fn has_active(&self) -> bool {
        self.stroke.as_ref().is_some_and(StrokeEffect::is_active)
            || self
                .drop_shadow
                .as_ref()
                .is_some_and(DropShadowEffect::is_active)
            || self
                .outer_glow
                .as_ref()
                .is_some_and(OuterGlowEffect::is_active)
            || self
                .inner_glow
                .as_ref()
                .is_some_and(InnerGlowEffect::is_active)
    }

    /// 有効な効果色のいずれかが有彩色（`!(r == g && g == b)`）か。
    fn has_chromatic_active_color(&self) -> bool {
        let is_chr = |c: [u8; 4]| !(c[0] == c[1] && c[1] == c[2]);
        self.stroke
            .as_ref()
            .filter(|s| s.is_active())
            .is_some_and(|s| is_chr(s.color))
            || self
                .drop_shadow
                .as_ref()
                .filter(|d| d.is_active())
                .is_some_and(|d| is_chr(d.color))
            || self
                .outer_glow
                .as_ref()
                .filter(|g| g.is_active())
                .is_some_and(|g| is_chr(g.color))
            || self
                .inner_glow
                .as_ref()
                .filter(|g| g.is_active())
                .is_some_and(|g| is_chr(g.color))
    }

    /// 全フィールドの範囲を検証する（無効設定でも範囲外は拒否する）。
    pub fn validate(&self) -> Result<(), Issues> {
        if let Some(s) = &self.stroke {
            if s.width < MIN_STROKE_WIDTH || s.width > MAX_STROKE_WIDTH {
                return Err(param_issue(
                    "stroke",
                    IssueCode::OutOfRange,
                    format!(
                        "境界線の太さは {MIN_STROKE_WIDTH}〜{MAX_STROKE_WIDTH} px で指定します"
                    ),
                ));
            }
            if s.opacity > MAX_EFFECT_OPACITY {
                return Err(param_issue(
                    "stroke",
                    IssueCode::OutOfRange,
                    "境界線の不透明度は 0〜100% で指定します",
                ));
            }
        }
        if let Some(d) = &self.drop_shadow {
            if !(-MAX_SHADOW_OFFSET..=MAX_SHADOW_OFFSET).contains(&d.offset_x)
                || !(-MAX_SHADOW_OFFSET..=MAX_SHADOW_OFFSET).contains(&d.offset_y)
            {
                return Err(param_issue(
                    "dropShadow",
                    IssueCode::OutOfRange,
                    format!(
                        "ドロップシャドウのオフセットは -{MAX_SHADOW_OFFSET}〜{MAX_SHADOW_OFFSET} px で指定します"
                    ),
                ));
            }
            if d.blur > MAX_EFFECT_BLUR {
                return Err(param_issue(
                    "dropShadow",
                    IssueCode::OutOfRange,
                    format!("ドロップシャドウのぼかしは 0〜{MAX_EFFECT_BLUR} px で指定します"),
                ));
            }
            if d.spread > MAX_EFFECT_SPREAD {
                return Err(param_issue(
                    "dropShadow",
                    IssueCode::OutOfRange,
                    format!(
                        "ドロップシャドウのスプレッドは 0〜{MAX_EFFECT_SPREAD} px で指定します"
                    ),
                ));
            }
            if d.opacity > MAX_EFFECT_OPACITY {
                return Err(param_issue(
                    "dropShadow",
                    IssueCode::OutOfRange,
                    "ドロップシャドウの不透明度は 0〜100% で指定します",
                ));
            }
        }
        if let Some(g) = &self.outer_glow {
            if g.blur > MAX_EFFECT_BLUR {
                return Err(param_issue(
                    "outerGlow",
                    IssueCode::OutOfRange,
                    format!("外側光彩のぼかしは 0〜{MAX_EFFECT_BLUR} px で指定します"),
                ));
            }
            if g.spread > MAX_EFFECT_SPREAD {
                return Err(param_issue(
                    "outerGlow",
                    IssueCode::OutOfRange,
                    format!("外側光彩のスプレッドは 0〜{MAX_EFFECT_SPREAD} px で指定します"),
                ));
            }
            if g.opacity > MAX_EFFECT_OPACITY {
                return Err(param_issue(
                    "outerGlow",
                    IssueCode::OutOfRange,
                    "外側光彩の不透明度は 0〜100% で指定します",
                ));
            }
        }
        if let Some(g) = &self.inner_glow {
            if g.blur > MAX_EFFECT_BLUR {
                return Err(param_issue(
                    "innerGlow",
                    IssueCode::OutOfRange,
                    format!("内側光彩のぼかしは 0〜{MAX_EFFECT_BLUR} px で指定します"),
                ));
            }
            if g.choke > MAX_EFFECT_SPREAD {
                return Err(param_issue(
                    "innerGlow",
                    IssueCode::OutOfRange,
                    format!("内側光彩のチョークは 0〜{MAX_EFFECT_SPREAD} px で指定します"),
                ));
            }
            if g.opacity > MAX_EFFECT_OPACITY {
                return Err(param_issue(
                    "innerGlow",
                    IssueCode::OutOfRange,
                    "内側光彩の不透明度は 0〜100% で指定します",
                ));
            }
        }
        if let Some(pad) = self.preview_pad
            && pad.iter().any(|&v| v > MAX_PREVIEW_PAD)
        {
            return Err(param_issue(
                "previewPad",
                IssueCode::OutOfRange,
                format!("previewPad は各辺 0〜{MAX_PREVIEW_PAD} px で指定します"),
            ));
        }
        Ok(())
    }
}

/// JSON 値の範囲検査（`ParamSchema::check_ranges` 用、`ParamKind::LayerEffectSpec`）。
pub fn layer_effect_out_of_range(key: &str, v: &serde_json::Value) -> bool {
    if v.is_null() {
        return false;
    }
    let Some(obj) = v.as_object() else {
        return false;
    };
    let int_out = |field: &str, min: i64, max: i64| -> bool {
        obj.get(field).is_some_and(|x| match x.as_i64() {
            Some(n) => n < min || n > max,
            None => x.is_u64(),
        })
    };
    let color_out = obj
        .get("color")
        .and_then(|c| c.as_array())
        .is_some_and(|a| {
            a.len() == 4
                && a.iter().any(|x| match x.as_i64() {
                    Some(n) => !(0..=255).contains(&n),
                    None => x.is_u64(),
                })
        });
    if color_out || int_out("opacity", 0, i64::from(MAX_EFFECT_OPACITY)) {
        return true;
    }
    match key {
        "stroke" => {
            int_out(
                "width",
                i64::from(MIN_STROKE_WIDTH),
                i64::from(MAX_STROKE_WIDTH),
            ) || obj
                .get("position")
                .and_then(|p| p.as_str())
                .is_some_and(|s| !matches!(s, "outside" | "center" | "inside"))
        }
        "dropShadow" => {
            int_out(
                "offsetX",
                -i64::from(MAX_SHADOW_OFFSET),
                i64::from(MAX_SHADOW_OFFSET),
            ) || int_out(
                "offsetY",
                -i64::from(MAX_SHADOW_OFFSET),
                i64::from(MAX_SHADOW_OFFSET),
            ) || int_out("blur", 0, i64::from(MAX_EFFECT_BLUR))
                || int_out("spread", 0, i64::from(MAX_EFFECT_SPREAD))
        }
        "outerGlow" => {
            int_out("blur", 0, i64::from(MAX_EFFECT_BLUR))
                || int_out("spread", 0, i64::from(MAX_EFFECT_SPREAD))
        }
        "innerGlow" => {
            int_out("blur", 0, i64::from(MAX_EFFECT_BLUR))
                || int_out("choke", 0, i64::from(MAX_EFFECT_SPREAD))
        }
        _ => false,
    }
}

/// JSON 値の範囲検査（`ParamSchema::check_ranges` 用、`ParamKind::PreviewPad`）。
pub fn preview_pad_out_of_range(v: &serde_json::Value) -> bool {
    if v.is_null() {
        return false;
    }
    let Some(arr) = v.as_array() else {
        return false;
    };
    arr.len() == 4
        && arr.iter().any(|x| match x.as_i64() {
            Some(n) => n < 0 || n > i64::from(MAX_PREVIEW_PAD),
            None => x.is_u64(),
        })
}

// ── 純整数 1ch ぼかし計画とパディング・ハロー算出 ────────────────────────────

/// `blur` 値に対する 1 次元ぼかし計画（浮動小数・超越関数ゼロ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlurPlan1Ch {
    /// `blur == 0`：恒等。
    None,
    /// `blur == 1`：凍結 7 タップ対称整数ガウス（支持半径 `3`）。
    Gauss1,
    /// `blur >= 2`：純整数 W3C 3 パスボックスぼかし。
    Box3 {
        /// 各パスの窓幅 `w = l + r + 1`（偶数 `d` は `[d, d, d + 1]`、奇数 `d` は `[d, d, d]`）。
        widths: [u32; 3],
        /// 対称支持半径（奇数 `d = 2h + 1` は `3h`、偶数 `d = 2h` は `3h - 1`）。
        support: u32,
    },
}

impl BlurPlan1Ch {
    /// `blur`（`0..=250`）から純整数で計画を決める（docs/editing.md §25.4）。
    fn new(blur: u16) -> Self {
        match blur {
            0 => Self::None,
            1 => Self::Gauss1,
            b => {
                let d = ((u64::from(b) * 192_507 + 51_200) / 102_400) as u32;
                let d = d.max(1);
                if d % 2 == 1 {
                    let h = (d - 1) / 2;
                    Self::Box3 {
                        widths: [d, d, d],
                        support: 3 * h,
                    }
                } else {
                    let h = d / 2;
                    Self::Box3 {
                        widths: [d, d, d + 1],
                        support: 3 * h - 1,
                    }
                }
            }
        }
    }

    /// 1 軸あたりの支持半径 $r_{\text{blur}}$（px）。
    #[inline]
    fn support(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Gauss1 => 3,
            Self::Box3 { support, .. } => support,
        }
    }
}

/// ぼかし半径 `blur` の純整数支持半径 $r_{\text{blur}}(\text{blur})$（px、docs/editing.md §25.4）。
#[inline]
pub fn blur_radius(blur: u16) -> u32 {
    BlurPlan1Ch::new(blur).support()
}

/// `layer.effects` の基本拡張パディング `[left, top, right, bottom]`（px、docs/editing.md §25.4）。
///
/// 全効果が無効・不透明度 0 のときは `[0, 0, 0, 0]` を返す。
pub fn effects_pad(p: &LayerEffectsParams) -> [u32; 4] {
    if !p.has_active() {
        return [0, 0, 0, 0];
    }
    let p_stroke = p
        .stroke
        .as_ref()
        .filter(|s| s.is_active())
        .map_or(0u32, |s| match s.position {
            StrokePosition::Outside => u32::from(s.width),
            StrokePosition::Center => u32::from(s.width).div_ceil(2),
            StrokePosition::Inside => 0,
        });
    let p_og = p
        .outer_glow
        .as_ref()
        .filter(|g| g.is_active())
        .map_or(0u32, |g| u32::from(g.spread) + blur_radius(g.blur));
    let sym = p_stroke.max(p_og);

    let (ds_l, ds_t, ds_r, ds_b) =
        p.drop_shadow
            .as_ref()
            .filter(|d| d.is_active())
            .map_or((0u32, 0u32, 0u32, 0u32), |d| {
                let r_ds = i64::from(u32::from(d.spread) + blur_radius(d.blur));
                let dx = i64::from(d.offset_x);
                let dy = i64::from(d.offset_y);
                (
                    (r_ds - dx).max(0) as u32,
                    (r_ds - dy).max(0) as u32,
                    (r_ds + dx).max(0) as u32,
                    (r_ds + dy).max(0) as u32,
                )
            });

    [sym.max(ds_l), sym.max(ds_t), sym.max(ds_r), sym.max(ds_b)]
}

/// `previewPad` 適用後の実効パディング `[left, top, right, bottom]`（docs/editing.md §25.4）。
///
/// `effective_pad[i] = max(previewPad[i], effects_pad(p)[i])`（恒等時は常に `[0, 0, 0, 0]`）。
pub fn effective_pad(p: &LayerEffectsParams) -> [u32; 4] {
    if !p.has_active() {
        return [0, 0, 0, 0];
    }
    let base = effects_pad(p);
    match p.preview_pad {
        Some(pp) => [
            base[0].max(pp[0]),
            base[1].max(pp[1]),
            base[2].max(pp[2]),
            base[3].max(pp[3]),
        ],
        None => base,
    }
}

/// 各有効効果の入力ハロー和 `(halo_left, halo_top, halo_right, halo_bottom)`（docs/editing.md §25.4）。
///
/// 出力画素 `(ox, oy)`（本体座標 `bx = ox - pad_left, by = oy - pad_top`）が参照しうる入力座標の
/// 相対範囲 `[bx - halo_left, bx + halo_right] × [by - halo_top, by + halo_bottom]` を厳密に包む。
fn effect_halos(p: &LayerEffectsParams) -> (u32, u32, u32, u32) {
    if !p.has_active() {
        return (0, 0, 0, 0);
    }
    let h_stroke = p
        .stroke
        .as_ref()
        .filter(|s| s.is_active())
        .map_or(0u32, |s| {
            let w = u32::from(s.width);
            let r = match s.position {
                StrokePosition::Outside | StrokePosition::Inside => w.max(2),
                StrokePosition::Center => w.div_ceil(2),
            };
            r + 3
        });
    let h_og = p
        .outer_glow
        .as_ref()
        .filter(|g| g.is_active())
        .map_or(0u32, |g| {
            let rb = blur_radius(g.blur);
            if g.spread > 0 {
                rb + u32::from(g.spread) + 3
            } else {
                rb
            }
        });
    let h_ig = p
        .inner_glow
        .as_ref()
        .filter(|g| g.is_active())
        .map_or(0u32, |g| {
            let rb = blur_radius(g.blur);
            if g.choke > 0 {
                rb + u32::from(g.choke) + 3
            } else {
                rb
            }
        });
    let h_unshifted = h_stroke.max(h_og).max(h_ig);

    let (hl, ht, hr, hb) =
        p.drop_shadow
            .as_ref()
            .filter(|d| d.is_active())
            .map_or((0u32, 0u32, 0u32, 0u32), |d| {
                let rb = blur_radius(d.blur);
                let h_ds = if d.spread > 0 {
                    i64::from(rb + u32::from(d.spread) + 3)
                } else {
                    i64::from(rb)
                };
                let dx = i64::from(d.offset_x);
                let dy = i64::from(d.offset_y);
                // 出力 bx は入力 (bx - dx) ± h_ds を読む → 左拡張 (h_ds + dx)、右拡張 (h_ds - dx)
                (
                    (h_ds + dx).max(0) as u32,
                    (h_ds + dy).max(0) as u32,
                    (h_ds - dx).max(0) as u32,
                    (h_ds - dy).max(0) as u32,
                )
            });

    (
        h_unshifted.max(hl),
        h_unshifted.max(ht),
        h_unshifted.max(hr),
        h_unshifted.max(hb),
    )
}

/// 出力形式を推論する（docs/editing.md §25.4）。
fn infer_out_format(in_fmt: PixelFormat, p: &LayerEffectsParams) -> PixelFormat {
    if !p.has_active() {
        return in_fmt;
    }
    let base = with_alpha(smooth_format(in_fmt));
    if is_gray(base) && p.has_chromatic_active_color() {
        if is_16(base) {
            PixelFormat::Rgba16
        } else {
            PixelFormat::Rgba8
        }
    } else {
        base
    }
}

// ── 安全なバッファ確保補助 ────────────────────────────────────────────────────

fn try_vec_filled<T: Copy>(len: usize, val: T) -> Result<Vec<T>, EngineError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| {
        EngineError::Limit(format!(
            "レイヤー効果作業領域（{} バイト）を確保できません",
            len.saturating_mul(std::mem::size_of::<T>())
        ))
    })?;
    v.resize(len, val);
    Ok(v)
}

// ── 専用純整数 1ch `u16` 分離ぼかしカーネル（EdgePad::{Zero, Full}） ────────────────

/// 厳密商 `(x + w/2) / w` 用の乗算逆数（`x * (w - 1) < 2^64` で 1 ビット完全一致）。
#[inline]
fn div_recip(width: u64) -> u128 {
    (1u128 << 64).div_ceil(u128::from(width))
}

/// 1 パス分の 1ch 水平ボックスぼかし（`src` 長 `in_n` → `dst` 長 `in_n - (width - 1)`）。
#[inline]
fn box_pass_1d_1ch(src: &[u32], dst: &mut [u32], in_n: usize, width: usize) {
    let out_n = in_n - (width - 1);
    let recip = div_recip(width as u64);
    let half = (width / 2) as u64;
    let mut sum: u64 = 0;
    for &v in &src[..width] {
        sum += u64::from(v);
    }
    dst[0] = ((u128::from(sum + half) * recip) >> 64) as u32;
    for j in 1..out_n {
        sum = sum + u64::from(src[j + width - 1]) - u64::from(src[j - 1]);
        dst[j] = ((u128::from(sum + half) * recip) >> 64) as u32;
    }
}

/// 1 パス分の 1ch 縦方向スライディングボックスぼかしリング。
struct BoxRing1Ch {
    width: usize,
    stride: usize,
    ring: Vec<u32>,
    sums: Vec<u64>,
    head: usize,
    filled: usize,
    recip: u128,
    half: u64,
}

impl BoxRing1Ch {
    fn new(width: u32, stride: usize) -> Result<Self, EngineError> {
        let w = width as usize;
        let ring_len = w
            .checked_mul(stride)
            .ok_or_else(|| EngineError::Internal("1ch ぼかしリングの大きさが溢れました".into()))?;
        let ring = try_vec_filled::<u32>(ring_len, 0)?;
        let sums = try_vec_filled::<u64>(stride, 0)?;
        Ok(Self {
            width: w,
            stride,
            ring,
            sums,
            head: 0,
            filled: 0,
            recip: div_recip(u64::from(width)),
            half: u64::from(width / 2),
        })
    }

    #[inline]
    fn push(&mut self, row: &[u32], out: &mut [u32]) -> bool {
        let stride = self.stride;
        let recip = self.recip;
        let half = self.half;
        if self.filled < self.width {
            let start = self.filled * stride;
            self.ring[start..start + stride].copy_from_slice(row);
            for (s, &v) in self.sums.iter_mut().zip(row.iter()) {
                *s += u64::from(v);
            }
            self.filled += 1;
            if self.filled == self.width {
                for (o, &s) in out.iter_mut().zip(self.sums.iter()) {
                    *o = ((u128::from(s + half) * recip) >> 64) as u32;
                }
                self.head = 0;
                return true;
            }
            return false;
        }
        let start = self.head * stride;
        let slot = &mut self.ring[start..start + stride];
        for (((s, slot_v), &new_v), o) in self
            .sums
            .iter_mut()
            .zip(slot.iter_mut())
            .zip(row.iter())
            .zip(out.iter_mut())
        {
            let old_v = *slot_v;
            *slot_v = new_v;
            let next = *s + u64::from(new_v) - u64::from(old_v);
            *s = next;
            *o = ((u128::from(next + half) * recip) >> 64) as u32;
        }
        self.head += 1;
        if self.head == self.width {
            self.head = 0;
        }
        true
    }
}

/// `blur == 1` 用の 7 行縦方向ガウスリング。
struct Gauss1Ring1Ch {
    stride: usize,
    ring: Vec<u16>,
    head: usize,
    filled: usize,
}

impl Gauss1Ring1Ch {
    fn new(stride: usize) -> Result<Self, EngineError> {
        let ring_len = 7usize
            .checked_mul(stride)
            .ok_or_else(|| EngineError::Internal("1ch ガウスリングの大きさが溢れました".into()))?;
        Ok(Self {
            stride,
            ring: try_vec_filled::<u16>(ring_len, 0)?,
            head: 0,
            filled: 0,
        })
    }

    #[inline]
    fn push(&mut self, row: &[u16], out: &mut [u16]) -> bool {
        let stride = self.stride;
        if self.filled < 7 {
            let start = self.filled * stride;
            self.ring[start..start + stride].copy_from_slice(row);
            self.filled += 1;
            if self.filled == 7 {
                self.head = 0;
                self.emit(out);
                return true;
            }
            return false;
        }
        let start = self.head * stride;
        self.ring[start..start + stride].copy_from_slice(row);
        self.head = (self.head + 1) % 7;
        self.emit(out);
        true
    }

    #[inline]
    fn emit(&self, out: &mut [u16]) {
        let s = self.stride;
        let c = (self.head + 3) % 7;
        let r0 = &self.ring[c * s..(c + 1) * s];
        let r1a = &self.ring[((c + 6) % 7) * s..(((c + 6) % 7) + 1) * s];
        let r1b = &self.ring[((c + 1) % 7) * s..(((c + 1) % 7) + 1) * s];
        let r2a = &self.ring[((c + 5) % 7) * s..(((c + 5) % 7) + 1) * s];
        let r2b = &self.ring[((c + 2) % 7) * s..(((c + 2) % 7) + 1) * s];
        let r3a = &self.ring[((c + 4) % 7) * s..(((c + 4) % 7) + 1) * s];
        let r3b = &self.ring[((c + 3) % 7) * s..(((c + 3) % 7) + 1) * s];
        for i in 0..s {
            let sum = GAUSS1_WEIGHTS[0] * u64::from(r0[i])
                + GAUSS1_WEIGHTS[1] * (u64::from(r1a[i]) + u64::from(r1b[i]))
                + GAUSS1_WEIGHTS[2] * (u64::from(r2a[i]) + u64::from(r2b[i]))
                + GAUSS1_WEIGHTS[3] * (u64::from(r3a[i]) + u64::from(r3b[i]));
            out[i] = ((sum + 32_768) >> 16).min(65_535) as u16;
        }
    }
}

/// 1ch `u16` ストリーミング分離ぼかし器（`blur == 1` / `blur >= 2` 統一）。
enum BlurStream1Ch {
    Gauss1 {
        out_w: usize,
        h_row: Vec<u16>,
        v_ring: Gauss1Ring1Ch,
    },
    Box3 {
        out_w: usize,
        widths: [usize; 3],
        h_buf_a: Vec<u32>,
        h_buf_b: Vec<u32>,
        h_out: Vec<u32>,
        v_mid1: Vec<u32>,
        v_mid2: Vec<u32>,
        v_out: Vec<u32>,
        rings: Box<[BoxRing1Ch; 3]>,
    },
}

impl BlurStream1Ch {
    fn new(plan: BlurPlan1Ch, out_w: usize) -> Result<Option<Self>, EngineError> {
        match plan {
            BlurPlan1Ch::None => Ok(None),
            BlurPlan1Ch::Gauss1 => Ok(Some(Self::Gauss1 {
                out_w,
                h_row: try_vec_filled::<u16>(out_w, 0)?,
                v_ring: Gauss1Ring1Ch::new(out_w)?,
            })),
            BlurPlan1Ch::Box3 { widths, support } => {
                let in_w = out_w + 2 * (support as usize);
                let h_buf_a = try_vec_filled::<u32>(in_w, 0)?;
                let h_buf_b = try_vec_filled::<u32>(in_w, 0)?;
                let h_out = try_vec_filled::<u32>(out_w, 0)?;
                let v_mid1 = try_vec_filled::<u32>(out_w, 0)?;
                let v_mid2 = try_vec_filled::<u32>(out_w, 0)?;
                let v_out = try_vec_filled::<u32>(out_w, 0)?;
                let r0 = BoxRing1Ch::new(widths[0], out_w)?;
                let r1 = BoxRing1Ch::new(widths[1], out_w)?;
                let r2 = BoxRing1Ch::new(widths[2], out_w)?;
                Ok(Some(Self::Box3 {
                    out_w,
                    widths: [widths[0] as usize, widths[1] as usize, widths[2] as usize],
                    h_buf_a,
                    h_buf_b,
                    h_out,
                    v_mid1,
                    v_mid2,
                    v_out,
                    rings: Box::new([r0, r1, r2]),
                }))
            }
        }
    }

    /// 1 行の入力（長さ `out_w + 2 * support`）を投入し、出力行が準備できたら `out_row` へ書き `true` を返す。
    #[inline]
    fn push_row(&mut self, in_row: &[u16], out_row: &mut [u16]) -> bool {
        match self {
            Self::Gauss1 {
                out_w,
                h_row,
                v_ring,
            } => {
                let ow = *out_w;
                for (x, slot) in h_row.iter_mut().enumerate().take(ow) {
                    let c = x + 3;
                    let sum = GAUSS1_WEIGHTS[0] * u64::from(in_row[c])
                        + GAUSS1_WEIGHTS[1] * (u64::from(in_row[c - 1]) + u64::from(in_row[c + 1]))
                        + GAUSS1_WEIGHTS[2] * (u64::from(in_row[c - 2]) + u64::from(in_row[c + 2]))
                        + GAUSS1_WEIGHTS[3] * (u64::from(in_row[c - 3]) + u64::from(in_row[c + 3]));
                    *slot = ((sum + 32_768) >> 16).min(65_535) as u16;
                }
                v_ring.push(h_row, out_row)
            }
            Self::Box3 {
                out_w,
                widths,
                h_buf_a,
                h_buf_b,
                h_out,
                v_mid1,
                v_mid2,
                v_out,
                rings,
            } => {
                let in_n = in_row.len();
                for (dst, &v) in h_buf_a[..in_n].iter_mut().zip(in_row.iter()) {
                    *dst = u32::from(v) << 8;
                }
                let n1 = in_n - (widths[0] - 1);
                box_pass_1d_1ch(&h_buf_a[..in_n], &mut h_buf_b[..n1], in_n, widths[0]);
                let n2 = n1 - (widths[1] - 1);
                box_pass_1d_1ch(&h_buf_b[..n1], &mut h_buf_a[..n2], n1, widths[1]);
                box_pass_1d_1ch(&h_buf_a[..n2], &mut h_out[..*out_w], n2, widths[2]);

                if rings[0].push(h_out, v_mid1)
                    && rings[1].push(v_mid1, v_mid2)
                    && rings[2].push(v_mid2, v_out)
                {
                    for (o, &v) in out_row.iter_mut().zip(v_out.iter()) {
                        *o = ((v + 128) >> 8).min(65_535) as u16;
                    }
                    true
                } else {
                    false
                }
            }
        }
    }

    /// `work_bytes` 見積もり用のバイト数。
    fn estimate_bytes(plan: BlurPlan1Ch, out_w: u64) -> u64 {
        match plan {
            BlurPlan1Ch::None => 0,
            BlurPlan1Ch::Gauss1 => out_w.saturating_mul(16),
            BlurPlan1Ch::Box3 { widths, support } => {
                let in_w = out_w.saturating_add(u64::from(support).saturating_mul(2));
                let ring_rows = u64::from(widths[0]) + u64::from(widths[1]) + u64::from(widths[2]);
                // 水平一時 2 本 + 縦リング + 縦 sums 3 本 + 縦中継 4 本
                let h_bytes = in_w.saturating_mul(8);
                let ring_bytes = ring_rows.saturating_mul(out_w).saturating_mul(4);
                let sums_bytes = 3u64.saturating_mul(out_w).saturating_mul(8);
                let mid_bytes = 4u64.saturating_mul(out_w).saturating_mul(4);
                h_bytes
                    .saturating_add(ring_bytes)
                    .saturating_add(sums_bytes)
                    .saturating_add(mid_bytes)
            }
        }
    }
}

// ── 有界窓 2 パス Meijster 真円 EDT＋Gustavson `edtaa3` 純整数 `Q8` ───────────

/// 3×3 近傍アルファの Sobel 勾配 `(gx, gy)` と中央アルファ `a` から
/// Gustavson `edtaa3` 局所境界オフセット $\delta_{\text{out}} \in [-128, +128]$（単位 `1/256 px`）を
/// 純整数（`u64` / `u128::isqrt` のみ）で求める（docs/editing.md §25.4）。
///
/// - 8 方向対称（`min(|gx|, |gy|)`・`max(|gx|, |gy|)` で正規化）
/// - `a == 32768` で厳密に `0`、`a < 32768` で `>= 0`、`a > 32768` で `<= 0`
#[inline]
fn edge_df_q8(gx: i64, gy: i64, a: u16) -> i32 {
    if a == 32_768 {
        return 0;
    }
    let ax = gx.unsigned_abs();
    let ay = gy.unsigned_abs();
    let g_min = ax.min(ay);
    let g_max = ax.max(ay);
    if g_max == 0 {
        let diff = 32_768i64 - i64::from(a);
        let mag = ((diff.unsigned_abs() * 256 + 32_767) / 65_535).min(128) as i32;
        return if diff > 0 { mag } else { -mag };
    }
    // |g| <= 262_140 < 2^18 → g2_sum < 2^37 → (g2_sum << 24) < 2^61 < u64::MAX
    let g2_sum = g_max * g_max + g_min * g_min;
    let len_q12 = (g2_sum << 24).isqrt().max(1);
    let g1_q16 = (u128::from(g_min) << 28) / u128::from(len_q12);
    let g2_q16 = (u128::from(g_max) << 28) / u128::from(len_q12);

    let a64 = u64::from(a);
    let lhs_a = if a < 32_768 { a64 } else { 65_535 - a64 };
    let sign = if a < 32_768 { 1i32 } else { -1i32 };

    // 三角隅領域: a / 65535 < g_min / (2 * g_max)  <=>  2 * a * g_max < 65535 * g_min
    let mag = if 2 * lhs_a * g_max < 65_535 * g_min {
        let half_sum_q8 = ((g1_q16 + g2_q16) + 256) >> 9;
        let rad = (8u128 * g1_q16 * g2_q16 * u128::from(lhs_a)) / (65_536u128 * 65_535u128);
        let term_q8 = (rad.isqrt() + 1) >> 1;
        half_sum_q8.saturating_sub(term_q8).min(128) as i32
    } else {
        // 中央台形線形領域: 256 * |0.5 - a/65535| * g2
        let diff = (32_768i64 - i64::from(a)).unsigned_abs();
        let m = (u128::from(diff) * g2_q16 + 65_535u128 * 128) / (65_535u128 * 256);
        m.min(128) as i32
    };
    sign * mag
}

/// `alpha` 平面（幅 `aw`）の内側画素 `(ax, ay)`（`1 <= ax < aw - 1`, `1 <= ay < ah - 1`）の
/// 3×3 近傍統計 `(min_3, max_3, gx, gy)` を返す。
#[inline]
fn alpha_3x3(alpha: &[u16], aw: usize, ax: usize, ay: usize) -> (u16, u16, i64, i64) {
    let r0 = (ay - 1) * aw;
    let r1 = ay * aw;
    let r2 = (ay + 1) * aw;
    let a00 = alpha[r0 + ax - 1];
    let a01 = alpha[r0 + ax];
    let a02 = alpha[r0 + ax + 1];
    let a10 = alpha[r1 + ax - 1];
    let a11 = alpha[r1 + ax];
    let a12 = alpha[r1 + ax + 1];
    let a20 = alpha[r2 + ax - 1];
    let a21 = alpha[r2 + ax];
    let a22 = alpha[r2 + ax + 1];

    let min3 = a00
        .min(a01)
        .min(a02)
        .min(a10)
        .min(a11)
        .min(a12)
        .min(a20)
        .min(a21)
        .min(a22);
    let max3 = a00
        .max(a01)
        .max(a02)
        .max(a10)
        .max(a11)
        .max(a12)
        .max(a20)
        .max(a21)
        .max(a22);
    let gx = (i64::from(a02) + 2 * i64::from(a12) + i64::from(a22))
        - (i64::from(a00) + 2 * i64::from(a10) + i64::from(a20));
    let gy = (i64::from(a20) + 2 * i64::from(a21) + i64::from(a22))
        - (i64::from(a00) + 2 * i64::from(a01) + i64::from(a02));
    (min3, max3, gx, gy)
}

/// `alpha` 平面（幅 `aw`）の内側画素 `(ax, ay)` の 3×3 近傍最小アルファを返す。
#[inline]
fn alpha_min3(alpha: &[u16], aw: usize, ax: usize, ay: usize) -> u16 {
    let r0 = (ay - 1) * aw;
    let r1 = ay * aw;
    let r2 = (ay + 1) * aw;
    alpha[r0 + ax - 1]
        .min(alpha[r0 + ax])
        .min(alpha[r0 + ax + 1])
        .min(alpha[r1 + ax - 1])
        .min(alpha[r1 + ax])
        .min(alpha[r1 + ax + 1])
        .min(alpha[r2 + ax - 1])
        .min(alpha[r2 + ax])
        .min(alpha[r2 + ax + 1])
}

/// `alpha` 平面（幅 `aw`）の内側画素 `(ax, ay)` の 3×3 近傍最大アルファを返す。
#[inline]
fn alpha_max3(alpha: &[u16], aw: usize, ax: usize, ay: usize) -> u16 {
    let r0 = (ay - 1) * aw;
    let r1 = ay * aw;
    let r2 = (ay + 1) * aw;
    alpha[r0 + ax - 1]
        .max(alpha[r0 + ax])
        .max(alpha[r0 + ax + 1])
        .max(alpha[r1 + ax - 1])
        .max(alpha[r1 + ax])
        .max(alpha[r1 + ax + 1])
        .max(alpha[r2 + ax - 1])
        .max(alpha[r2 + ax])
        .max(alpha[r2 + ax + 1])
}

/// 主輪郭パスの外向きシード判定：`a > 0 && max_3 >= 32768`。
#[inline]
fn is_out_pri_seed(alpha: &[u16], aw: usize, ax: usize, ay: usize) -> bool {
    let a = alpha[ay * aw + ax];
    if a == 0 {
        false
    } else if a >= 32_768 {
        true
    } else {
        alpha_max3(alpha, aw, ax, ay) >= 32_768
    }
}

/// 主輪郭パスの内向きシード判定：`a < 32768 || (a < 65535 && min_3 < 32768)`。
#[inline]
fn is_in_pri_seed(alpha: &[u16], aw: usize, ax: usize, ay: usize) -> bool {
    let a = alpha[ay * aw + ax];
    if a < 32_768 {
        true
    } else if a == 65_535 {
        false
    } else {
        alpha_min3(alpha, aw, ax, ay) < 32_768
    }
}

/// 孤立半透明コア（50% 未満の局所極大／平坦核）シード判定：`0 < a < 32768 && a == max_3`。
///
/// 2px 以上のソフトエッジや緩やかなアルファ勾配の下り裾では常に `a < max_3` のためシード化されず、
/// 遮蔽崩壊・分離二重リングを生まない。一方、一様半透明図形（`alpha < 50%`）・薄塗りドット・
/// 低不透明度ブラシ芯では核画素が `a == max_3` を満たし連続性を保つ。
#[inline]
fn is_out_iso_seed(alpha: &[u16], aw: usize, ax: usize, ay: usize) -> bool {
    let a = alpha[ay * aw + ax];
    a > 0 && a < 32_768 && alpha_max3(alpha, aw, ax, ay) == a
}

/// EDT 領域内に孤立半透明コアシードが 1 画素以上存在するか（存在しない通常画像では孤立パスを完全スキップ）。
fn has_iso_core_seed(alpha: &[u16], aw: usize, ah: usize) -> bool {
    for ay in 1..ah.saturating_sub(1) {
        let row = ay * aw;
        for ax in 1..aw.saturating_sub(1) {
            let a = alpha[row + ax];
            if a > 0 && a < 32_768 && alpha_max3(alpha, aw, ax, ay) == a {
                return true;
            }
        }
    }
    false
}

/// 孤立半透明サイト（`max_3 < 32768`）の寄与重み $w_s \in [0, 256]$。
#[inline]
fn isolated_weight(a: u16) -> u32 {
    ((u32::from(a) * 256 + 16_384) / 32_768).min(256)
}

/// 2 パス Meijster EDT のパス 1（列方向上下走査、上端タイブレーク）の結果。
struct MeijsterPass1 {
    w: usize,
    #[cfg(test)]
    h: usize,
    v_inf: u16,
    g: Vec<u16>,
    ys: Vec<u16>,
}

impl MeijsterPass1 {
    /// `alpha` 平面（大きさ `aw × ah`、外側 1 px 余白付き）の内側 `(aw - 2) × (ah - 2)` に対し
    /// 行優先の 2 走査（上から下・下から上）で垂直距離と最近接シード行を求める。
    fn build<F>(aw: usize, ah: usize, r_edt: u32, is_seed: F) -> Result<Self, EngineError>
    where
        F: Fn(usize, usize) -> bool,
    {
        let w = aw - 2;
        let h = ah - 2;
        let v_inf = (r_edt + 3).min(u32::from(NO_SEED - 1)) as u16;
        let total = w
            .checked_mul(h)
            .ok_or_else(|| EngineError::Internal("EDT 窓の大きさが溢れました".into()))?;
        let mut g = try_vec_filled::<u16>(total, v_inf)?;
        let mut ys = try_vec_filled::<u16>(total, NO_SEED)?;

        // 上から下（同距離タイは上側を優先）
        for ey in 0..h {
            let ay = ey + 1;
            let row = ey * w;
            let ey_u16 = ey as u16;
            if ey == 0 {
                for ex in 0..w {
                    if is_seed(ex + 1, ay) {
                        g[row + ex] = 0;
                        ys[row + ex] = 0;
                    }
                }
            } else {
                let prev = (ey - 1) * w;
                for ex in 0..w {
                    if is_seed(ex + 1, ay) {
                        g[row + ex] = 0;
                        ys[row + ex] = ey_u16;
                    } else {
                        let pg = g[prev + ex];
                        if pg < v_inf {
                            let ng = pg + 1;
                            if ng < v_inf {
                                g[row + ex] = ng;
                                ys[row + ex] = ys[prev + ex];
                            }
                        }
                    }
                }
            }
        }

        // 下から上（厳密 `<` のみ更新し同距離は上側を厳守）
        let mut down_g = try_vec_filled::<u16>(w, v_inf)?;
        let mut down_ys = try_vec_filled::<u16>(w, NO_SEED)?;
        for ey in (0..h).rev() {
            let ay = ey + 1;
            let row = ey * w;
            let ey_u16 = ey as u16;
            for ex in 0..w {
                if is_seed(ex + 1, ay) {
                    down_g[ex] = 0;
                    down_ys[ex] = ey_u16;
                } else {
                    let dg = down_g[ex];
                    if dg < v_inf {
                        let ng = dg + 1;
                        if ng < v_inf {
                            down_g[ex] = ng;
                        } else {
                            down_g[ex] = v_inf;
                            down_ys[ex] = NO_SEED;
                        }
                    }
                }
                if down_g[ex] < g[row + ex] {
                    g[row + ex] = down_g[ex];
                    ys[row + ex] = down_ys[ex];
                }
            }
        }

        Ok(Self {
            w,
            #[cfg(test)]
            h,
            v_inf,
            g,
            ys,
        })
    }
}

/// Meijster パス 2（行単位 1D 放物線下側包絡線）の再利用作業領域。
struct MeijsterRowScratch {
    s: Vec<usize>,
    t: Vec<i64>,
}

impl MeijsterRowScratch {
    fn new(w: usize) -> Result<Self, EngineError> {
        Ok(Self {
            s: try_vec_filled::<usize>(w, 0)?,
            t: try_vec_filled::<i64>(w, 0)?,
        })
    }

    /// 放物線 `i < u` で `u` が `i` に厳密勝利し始める最小整数 `x`：`floor((u² - i² + g_u² - g_i²) / (2(u - i))) + 1`。
    #[inline]
    fn t_start(i: usize, u: usize, gi: u16, gu: u16) -> i64 {
        let i64_i = i as i64;
        let i64_u = u as i64;
        let gi64 = i64::from(gi);
        let gu64 = i64::from(gu);
        let num = (i64_u * i64_u - i64_i * i64_i) + (gu64 * gu64 - gi64 * gi64);
        let den = 2 * (i64_u - i64_i);
        num.div_euclid(den) + 1
    }

    /// 行 `ey` の `[ex_start..ex_start + out_len]` に対し最近接シード `(d2, xs, ys)` を出力する。
    /// 有効シードが 1 つもない行は `(u32::MAX, NO_SEED, NO_SEED)` を書く。
    fn scan_row(
        &mut self,
        p1: &MeijsterPass1,
        ey: usize,
        ex_start: usize,
        out: &mut [(u32, u16, u16)],
    ) {
        let w = p1.w;
        let v_inf = p1.v_inf;
        let g_row = &p1.g[ey * w..(ey + 1) * w];
        let ys_row = &p1.ys[ey * w..(ey + 1) * w];

        let mut q: isize = -1;
        for (u, &gu) in g_row.iter().enumerate() {
            if gu >= v_inf {
                continue;
            }
            while q >= 0 {
                let qi = q as usize;
                let i = self.s[qi];
                let w_sep = Self::t_start(i, u, g_row[i], gu);
                if w_sep <= self.t[qi] {
                    q -= 1;
                } else {
                    break;
                }
            }
            if q < 0 {
                q = 0;
                self.s[0] = u;
                self.t[0] = 0;
            } else {
                let qi = q as usize;
                let i = self.s[qi];
                let w_sep = Self::t_start(i, u, g_row[i], gu);
                if w_sep < w as i64 {
                    q += 1;
                    let nq = q as usize;
                    self.s[nq] = u;
                    self.t[nq] = w_sep;
                }
            }
        }

        if q < 0 {
            for slot in out.iter_mut() {
                *slot = (u32::MAX, NO_SEED, NO_SEED);
            }
            return;
        }

        let q_max = q as usize;
        let mut k = 0usize;
        for (idx, slot) in out.iter_mut().enumerate() {
            let ex = ex_start + idx;
            let ex_i = ex as i64;
            while k < q_max && ex_i >= self.t[k + 1] {
                k += 1;
            }
            let xs = self.s[k];
            let dx = ex.abs_diff(xs) as u32;
            let dy = u32::from(g_row[xs]);
            let d2 = dx * dx + dy * dy;
            *slot = (d2, xs as u16, ys_row[xs]);
        }
    }
}

/// 距離 2 乗 `d2` の純整数 `Q8` ユークリッド距離 `isqrt(d2 << 16)`。
#[inline]
fn dist_q8_from_d2(d2: u32) -> i32 {
    if d2 == 0 {
        0
    } else {
        (u64::from(d2) << 16).isqrt() as i32
    }
}

/// 0..=256 カバレッジを 16 ビット（`0..=65535`）へ厳密丸め変換する。
#[inline]
fn cov16_from_256(c: u32) -> u16 {
    ((u64::from(c.min(256)) * 65_535 + 128) / 256) as u16
}

/// 効果色の 8 ビットアルファと不透明度（`0..=100` %）から 16 ビット実効アルファを算出する。
#[inline]
fn effective_color_alpha(color_a: u8, opacity: u8) -> u64 {
    let a16 = u64::from(color_a) * 257;
    (a16 * u64::from(opacity) + 50) / 100
}

/// 16 ビットカバレッジと実効アルファの乗算（`round_div`）。
#[inline]
fn scale_alpha(cov16: u16, a_eff: u64) -> u64 {
    if cov16 == 0 || a_eff == 0 {
        return 0;
    }
    round_div(u64::from(cov16) * a_eff, 65_535)
}

// ── Raster からの高速・Reach 厳守アルファ抽出 ────────────────────────────────

/// `Tile::Zero` が完全透明（`a == 0`）を表す形式か。
#[inline]
fn zero_tile_is_transparent(src: &Raster) -> bool {
    match src.format() {
        PixelFormat::Rgba8 | PixelFormat::Rgba16 | PixelFormat::GrayA8 | PixelFormat::GrayA16 => {
            true
        }
        PixelFormat::Indexed8 => src
            .palette()
            .and_then(|p| p.colors.first())
            .is_some_and(|c| c[3] == 0),
        PixelFormat::Rgb8 | PixelFormat::Rgb16 | PixelFormat::Gray8 | PixelFormat::Gray16 => false,
    }
}

/// 要求入力矩形 `[wx0, wx0 + ww) × [wy0, wy0 + wh)` が全画素 `a == 0` であることを $O(1)$ タイル判定で検査する。
fn window_is_zero_tiles(src: &Raster, wx0: i64, wy0: i64, ww: usize, wh: usize) -> bool {
    let ix0 = wx0.max(0);
    let iy0 = wy0.max(0);
    let ix1 = wx0.saturating_add(ww as i64).min(i64::from(src.width()));
    let iy1 = wy0.saturating_add(wh as i64).min(i64::from(src.height()));
    if ix0 >= ix1 || iy0 >= iy1 {
        return true;
    }
    if !zero_tile_is_transparent(src) {
        return false;
    }
    let tx0 = (ix0 as u32) / TILE;
    let tx1 = ((ix1 - 1) as u32) / TILE;
    let ty0 = (iy0 as u32) / TILE;
    let ty1 = ((iy1 - 1) as u32) / TILE;
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            if !src.is_zero_tile(tx, ty) {
                return false;
            }
        }
    }
    true
}

/// 不透明形式（`Rgb*` / `Gray*`）かつ要求窓が入力画像内へ完全包含されるか（全画素 `a == 65535`）。
fn window_is_opaque_inside(src: &Raster, wx0: i64, wy0: i64, ww: usize, wh: usize) -> bool {
    if matches!(
        src.format(),
        PixelFormat::Rgba8
            | PixelFormat::Rgba16
            | PixelFormat::GrayA8
            | PixelFormat::GrayA16
            | PixelFormat::Indexed8
    ) {
        return false;
    }
    wx0 >= 0
        && wy0 >= 0
        && wx0.saturating_add(ww as i64) <= i64::from(src.width())
        && wy0.saturating_add(wh as i64) <= i64::from(src.height())
}

/// 入力画像から 1 行分の正規化アルファ `u16`（`invert == true` なら `65535 - a`）を `out[0..ww]` へ抽出する。
/// 画像外は `invert == false` で `0`、`invert == true` で `65535` を埋める。
fn extract_alpha_row(
    src: &Raster,
    wx0: i64,
    wy: i64,
    out: &mut [u16],
    invert: bool,
) -> Result<(), EngineError> {
    let ww = out.len();
    let outside = if invert { 65_535u16 } else { 0u16 };
    if wy < 0 || wy >= i64::from(src.height()) {
        out.fill(outside);
        return Ok(());
    }
    let ix0 = wx0.max(0);
    let ix1 = wx0.saturating_add(ww as i64).min(i64::from(src.width()));
    if ix0 >= ix1 {
        out.fill(outside);
        return Ok(());
    }
    let dst_start = (ix0 - wx0) as usize;
    let dst_end = (ix1 - wx0) as usize;
    if dst_start > 0 {
        out[..dst_start].fill(outside);
    }
    if dst_end < ww {
        out[dst_end..].fill(outside);
    }

    let y = wy as u32;
    let ty = y / TILE;
    let fmt = src.format();
    let bpp = fmt.bytes_per_pixel();
    let palette = src.palette().map(|p| p.colors.as_slice());

    let mut x = ix0 as u32;
    let x1 = ix1 as u32;
    while x < x1 {
        let tx = x / TILE;
        if src.is_hole(tx, ty) {
            let _ = src.tile(tx, ty);
            return Err(EngineError::Internal(
                "範囲の描画で無効なタイルを読みました".into(),
            ));
        }
        let tr = src.tile_rect(tx, ty);
        let tile_end = (tr.right() as u32).min(x1);
        let count = (tile_end - x) as usize;
        let d0 = (i64::from(x) - wx0) as usize;
        let dst = &mut out[d0..d0 + count];

        if src.is_zero_tile(tx, ty) {
            let a = match fmt {
                PixelFormat::Rgba8
                | PixelFormat::Rgba16
                | PixelFormat::GrayA8
                | PixelFormat::GrayA16 => 0u16,
                PixelFormat::Rgb8
                | PixelFormat::Rgb16
                | PixelFormat::Gray8
                | PixelFormat::Gray16 => 65_535u16,
                PixelFormat::Indexed8 => palette
                    .and_then(|p| p.first())
                    .map_or(0u16, |c| u16::from(c[3]) * 257),
            };
            dst.fill(if invert { 65_535 - a } else { a });
            x = tile_end;
            continue;
        }

        let tile = src.tile(tx, ty);
        let tile_stride = tr.w as usize * bpp;
        let off = (y - tr.y as u32) as usize * tile_stride + (x - tr.x as u32) as usize * bpp;

        match fmt {
            PixelFormat::Rgb8 | PixelFormat::Rgb16 | PixelFormat::Gray8 | PixelFormat::Gray16 => {
                dst.fill(if invert { 0 } else { 65_535 });
            }
            PixelFormat::Rgba8 => {
                if invert {
                    for (i, slot) in dst.iter_mut().enumerate() {
                        *slot = 65_535 - u16::from(tile[off + i * 4 + 3]) * 257;
                    }
                } else {
                    for (i, slot) in dst.iter_mut().enumerate() {
                        *slot = u16::from(tile[off + i * 4 + 3]) * 257;
                    }
                }
            }
            PixelFormat::Rgba16 => {
                if invert {
                    for (i, slot) in dst.iter_mut().enumerate() {
                        let p = off + i * 8 + 6;
                        *slot = 65_535 - u16::from_le_bytes([tile[p], tile[p + 1]]);
                    }
                } else {
                    for (i, slot) in dst.iter_mut().enumerate() {
                        let p = off + i * 8 + 6;
                        *slot = u16::from_le_bytes([tile[p], tile[p + 1]]);
                    }
                }
            }
            PixelFormat::GrayA8 => {
                if invert {
                    for (i, slot) in dst.iter_mut().enumerate() {
                        *slot = 65_535 - u16::from(tile[off + i * 2 + 1]) * 257;
                    }
                } else {
                    for (i, slot) in dst.iter_mut().enumerate() {
                        *slot = u16::from(tile[off + i * 2 + 1]) * 257;
                    }
                }
            }
            PixelFormat::GrayA16 => {
                if invert {
                    for (i, slot) in dst.iter_mut().enumerate() {
                        let p = off + i * 4 + 2;
                        *slot = 65_535 - u16::from_le_bytes([tile[p], tile[p + 1]]);
                    }
                } else {
                    for (i, slot) in dst.iter_mut().enumerate() {
                        let p = off + i * 4 + 2;
                        *slot = u16::from_le_bytes([tile[p], tile[p + 1]]);
                    }
                }
            }
            PixelFormat::Indexed8 => {
                let pal = palette.ok_or_else(|| {
                    EngineError::Internal("Indexed8 にパレットがありません".into())
                })?;
                for (i, slot) in dst.iter_mut().enumerate() {
                    let idx = usize::from(tile[off + i]);
                    let c = pal.get(idx).ok_or_else(|| {
                        EngineError::Internal("パレットにない番号の画素があります".into())
                    })?;
                    let a = u16::from(c[3]) * 257;
                    *slot = if invert { 65_535 - a } else { a };
                }
            }
        }
        x = tile_end;
    }
    Ok(())
}

/// 2D 窓 `[wx0, wx0 + ww) × [wy0, wy0 + wh)` の正規化アルファ平面と `(all_zero, all_full)` を抽出する。
fn extract_alpha_plane(
    src: &Raster,
    wx0: i64,
    wy0: i64,
    ww: usize,
    wh: usize,
    invert: bool,
) -> Result<(Vec<u16>, bool, bool), EngineError> {
    let total = ww
        .checked_mul(wh)
        .ok_or_else(|| EngineError::Internal("アルファ窓の大きさが溢れました".into()))?;
    let mut buf = try_vec_filled::<u16>(total, 0)?;
    let mut all_zero = true;
    let mut all_full = true;
    for row in 0..wh {
        let slice = &mut buf[row * ww..(row + 1) * ww];
        extract_alpha_row(src, wx0, wy0 + row as i64, slice, invert)?;
        for &v in slice.iter() {
            if v != 0 {
                all_zero = false;
            }
            if v != 65_535 {
                all_full = false;
            }
        }
    }
    Ok((buf, all_zero, all_full))
}

// ── タイル単位アキュムレータ（16 ビット Straight Alpha・`blend_w3c` 共有） ────

enum TileAcc {
    Rgba(Vec<[u32; 4]>),
    Gray(Vec<[u32; 2]>),
}

impl TileAcc {
    fn new(len: usize, gray: bool) -> Result<Self, EngineError> {
        if gray {
            Ok(Self::Gray(try_vec_filled::<[u32; 2]>(len, [0, 0])?))
        } else {
            Ok(Self::Rgba(try_vec_filled::<[u32; 4]>(len, [0, 0, 0, 0])?))
        }
    }

    #[inline]
    fn over_pixel(&mut self, idx: usize, rgb16: [u32; 3], a_s: u64) {
        if a_s == 0 {
            return;
        }
        match self {
            Self::Rgba(buf) => {
                buf[idx] = composite_over_int(SoftBlendMode::Normal, buf[idx], rgb16, a_s, 65_535);
            }
            Self::Gray(buf) => {
                let b = buf[idx];
                buf[idx] = composite_over_gray_int(
                    SoftBlendMode::Normal,
                    b[0],
                    b[1],
                    rgb16[0],
                    a_s,
                    65_535,
                );
            }
        }
    }

    fn write_out(&self, out_fmt: PixelFormat) -> Result<TileChoice, EngineError> {
        let bpp = out_fmt.bytes_per_pixel();
        let len = match self {
            Self::Rgba(v) => v.len(),
            Self::Gray(v) => v.len(),
        };
        let mut out = alloc_zeroed(len * bpp)?;
        let mut any = false;
        match (self, out_fmt) {
            (Self::Rgba(buf), PixelFormat::Rgba8) => {
                for (i, &[r, g, b, a]) in buf.iter().enumerate() {
                    let a8 = down16(a) as u8;
                    if a8 == 0 {
                        continue;
                    }
                    any = true;
                    let o = i * 4;
                    out[o] = down16(r) as u8;
                    out[o + 1] = down16(g) as u8;
                    out[o + 2] = down16(b) as u8;
                    out[o + 3] = a8;
                }
            }
            (Self::Rgba(buf), PixelFormat::Rgba16) => {
                for (i, &[r, g, b, a]) in buf.iter().enumerate() {
                    if a == 0 {
                        continue;
                    }
                    any = true;
                    let o = i * 8;
                    out[o..o + 2].copy_from_slice(&(r as u16).to_le_bytes());
                    out[o + 2..o + 4].copy_from_slice(&(g as u16).to_le_bytes());
                    out[o + 4..o + 6].copy_from_slice(&(b as u16).to_le_bytes());
                    out[o + 6..o + 8].copy_from_slice(&(a as u16).to_le_bytes());
                }
            }
            (Self::Gray(buf), PixelFormat::GrayA8) => {
                for (i, &[g, a]) in buf.iter().enumerate() {
                    let a8 = down16(a) as u8;
                    if a8 == 0 {
                        continue;
                    }
                    any = true;
                    let o = i * 2;
                    out[o] = down16(g) as u8;
                    out[o + 1] = a8;
                }
            }
            (Self::Gray(buf), PixelFormat::GrayA16) => {
                for (i, &[g, a]) in buf.iter().enumerate() {
                    if a == 0 {
                        continue;
                    }
                    any = true;
                    let o = i * 4;
                    out[o..o + 2].copy_from_slice(&(g as u16).to_le_bytes());
                    out[o + 2..o + 4].copy_from_slice(&(a as u16).to_le_bytes());
                }
            }
            _ => {
                return Err(EngineError::Internal(
                    "レイヤー効果の出力形式が内部アキュムレータと合いません".into(),
                ));
            }
        }
        if !any {
            Ok(TileChoice::Zero)
        } else {
            Ok(TileChoice::Data(out))
        }
    }
}

// ── 個別効果ステージ（DropShadow / OuterGlow / InnerGlow / Stroke） ───────────

/// 外向き真円 EDT 膨張＋分離ぼかし（ドロップシャドウ・外側光彩・内側光彩の共通核）。
///
/// - `invert == false`：入力アルファそのまま（画像外 `0`、`DropShadow` / `OuterGlow`）。
/// - `invert == true`：反転アルファ `65535 - a`（画像外 `65535`、`InnerGlow`）。
/// - `clip_alpha`：`Some(body_alpha)` のとき本体アルファでクリップしてから合成（`InnerGlow`）。
#[allow(clippy::too_many_arguments)]
fn apply_spread_blur_stage(
    src: &Raster,
    base_x0: i64,
    base_y0: i64,
    tw: usize,
    th: usize,
    spread: u16,
    blur: u16,
    invert: bool,
    color: [u8; 4],
    opacity: u8,
    clip_alpha: Option<&[u16]>,
    acc: &mut TileAcc,
) -> Result<(), EngineError> {
    let a_eff = effective_color_alpha(color[3], opacity);
    if a_eff == 0 {
        return Ok(());
    }
    let rgb16 = [
        up8(u32::from(color[0])),
        up8(u32::from(color[1])),
        up8(u32::from(color[2])),
    ];
    let plan = BlurPlan1Ch::new(blur);
    let r_blur = plan.support() as usize;
    let spread_u32 = u32::from(spread);

    let emit_row = |row_y: usize, cov_row: &[u16], acc: &mut TileAcc| {
        let row_off = row_y * tw;
        if let Some(body_a) = clip_alpha {
            for (x, &cov) in cov_row.iter().enumerate().take(tw) {
                let idx = row_off + x;
                let ba = body_a[idx];
                if ba == 0 || cov == 0 {
                    continue;
                }
                let clipped = round_div(u64::from(cov) * u64::from(ba), 65_535);
                let a_s = round_div(clipped * a_eff, 65_535);
                acc.over_pixel(idx, rgb16, a_s);
            }
        } else {
            for (x, &cov) in cov_row.iter().enumerate() {
                let a_s = scale_alpha(cov, a_eff);
                acc.over_pixel(row_off + x, rgb16, a_s);
            }
        }
    };

    // 1) spread == 0 かつ blur == 0：直接 1 行ずつ参照
    if spread == 0 && blur == 0 {
        if !invert && window_is_zero_tiles(src, base_x0, base_y0, tw, th) {
            return Ok(());
        }
        if invert && window_is_opaque_inside(src, base_x0, base_y0, tw, th) {
            return Ok(());
        }
        let mut row_buf = try_vec_filled::<u16>(tw, 0)?;
        for y in 0..th {
            extract_alpha_row(src, base_x0, base_y0 + y as i64, &mut row_buf, invert)?;
            emit_row(y, &row_buf, acc);
        }
        return Ok(());
    }

    // 2) spread == 0 かつ blur > 0：2D バッファなし 1 行ストリーミングぼかし
    if spread == 0 {
        let bx0 = base_x0 - r_blur as i64;
        let by0 = base_y0 - r_blur as i64;
        let bw = tw + 2 * r_blur;
        let bh = th + 2 * r_blur;
        if !invert && window_is_zero_tiles(src, bx0, by0, bw, bh) {
            return Ok(());
        }
        if invert && window_is_opaque_inside(src, bx0, by0, bw, bh) {
            return Ok(());
        }
        let Some(mut stream) = BlurStream1Ch::new(plan, tw)? else {
            return Ok(());
        };
        let mut in_row = try_vec_filled::<u16>(bw, 0)?;
        let mut out_row = try_vec_filled::<u16>(tw, 0)?;
        let mut out_y = 0usize;
        for ry in 0..bh {
            extract_alpha_row(src, bx0, by0 + ry as i64, &mut in_row, invert)?;
            if stream.push_row(&in_row, &mut out_row) {
                emit_row(out_y, &out_row, acc);
                out_y += 1;
            }
        }
        return Ok(());
    }

    // 3) spread > 0（blur == 0 または blur > 0）：外向き EDT 膨張 →（必要なら）流しぼかし
    let q_x0 = base_x0 - r_blur as i64;
    let q_y0 = base_y0 - r_blur as i64;
    let q_w = tw + 2 * r_blur;
    let q_h = th + 2 * r_blur;

    let edt_halo = (spread_u32 + 3) as usize;
    let ax0 = q_x0 - edt_halo as i64;
    let ay0 = q_y0 - edt_halo as i64;
    let aw = q_w + 2 * edt_halo;
    let ah = q_h + 2 * edt_halo;

    if !invert && window_is_zero_tiles(src, ax0, ay0, aw, ah) {
        return Ok(());
    }
    if invert && window_is_opaque_inside(src, ax0, ay0, aw, ah) {
        return Ok(());
    }

    let (alpha, all_zero, all_full) = extract_alpha_plane(src, ax0, ay0, aw, ah, invert)?;
    if all_zero {
        return Ok(());
    }
    if all_full {
        let full_row = try_vec_filled::<u16>(tw, 65_535)?;
        for y in 0..th {
            emit_row(y, &full_row, acc);
        }
        return Ok(());
    }

    // 2 層分離 EDT：主輪郭パス（a > 0 && max3 >= 32768）＋孤立半透明コアパス（存在時のみ）
    let has_pri = alpha.iter().any(|&a| a >= 32_768);
    let has_iso = has_iso_core_seed(&alpha, aw, ah);

    let p1_pri = if has_pri {
        Some(MeijsterPass1::build(aw, ah, spread_u32, |ax, ay| {
            is_out_pri_seed(&alpha, aw, ax, ay)
        })?)
    } else {
        None
    };
    let p1_iso = if has_iso {
        Some(MeijsterPass1::build(aw, ah, spread_u32, |ax, ay| {
            is_out_iso_seed(&alpha, aw, ax, ay)
        })?)
    } else {
        None
    };

    let mut scratch = MeijsterRowScratch::new(aw - 2)?;
    let mut row_pri = if p1_pri.is_some() {
        try_vec_filled::<(u32, u16, u16)>(q_w, (u32::MAX, NO_SEED, NO_SEED))?
    } else {
        Vec::new()
    };
    let mut row_iso = if p1_iso.is_some() {
        try_vec_filled::<(u32, u16, u16)>(q_w, (u32::MAX, NO_SEED, NO_SEED))?
    } else {
        Vec::new()
    };
    let mut dilated_row = try_vec_filled::<u16>(q_w, 0)?;

    let mut blur_stream = BlurStream1Ch::new(plan, tw)?;
    let mut blur_out = if blur_stream.is_some() {
        try_vec_filled::<u16>(tw, 0)?
    } else {
        Vec::new()
    };

    let ex_margin = (spread_u32 + 2) as usize;
    let spread_q8_plus_half = (spread_u32 * 256 + 128) as i32;
    let max_d2 = (spread_u32 + 1) * (spread_u32 + 1);
    let mut out_y = 0usize;

    for qy in 0..q_h {
        let ey = qy + ex_margin;
        if let Some(p1p) = &p1_pri {
            scratch.scan_row(p1p, ey, ex_margin, &mut row_pri);
        }
        if let Some(p1i) = &p1_iso {
            scratch.scan_row(p1i, ey, ex_margin, &mut row_iso);
        }
        let ay = ey + 1;
        for qx in 0..q_w {
            let ax = qx + ex_margin + 1;
            let a_here = alpha[ay * aw + ax];

            let cov_pri = if p1_pri.is_some() {
                let d_out = eval_d_out_pri_q8(&alpha, aw, ax, ay, a_here, row_pri[qx], max_d2);
                let c = (spread_q8_plus_half - d_out).clamp(0, 256) as u32;
                cov16_from_256(c)
            } else {
                0
            };

            let cov_iso = if p1_iso.is_some() {
                let (d2, xs, ys) = row_iso[qx];
                if d2 == 0 {
                    cov16_from_256(isolated_weight(a_here))
                } else if d2 >= max_d2 || xs == NO_SEED || ys == NO_SEED {
                    0
                } else {
                    let a_seed = alpha[(usize::from(ys) + 1) * aw + (usize::from(xs) + 1)];
                    let d_out = (dist_q8_from_d2(d2) - 128).max(0);
                    let c0 = (spread_q8_plus_half - d_out).clamp(0, 256) as u32;
                    let c = (c0 * isolated_weight(a_seed) + 128) / 256;
                    cov16_from_256(c)
                }
            } else {
                0
            };

            dilated_row[qx] = cov_pri.max(cov_iso).max(a_here);
        }

        if let Some(stream) = &mut blur_stream {
            if stream.push_row(&dilated_row, &mut blur_out) {
                emit_row(out_y, &blur_out, acc);
                out_y += 1;
            }
        } else {
            emit_row(qy, &dilated_row, acc);
        }
    }
    Ok(())
}

/// 境界線効果（外側／中央／内側）をタイルへ適用する（docs/editing.md §25.4）。
#[allow(clippy::too_many_arguments)]
fn apply_stroke_stage(
    src: &Raster,
    base_x0: i64,
    base_y0: i64,
    tw: usize,
    th: usize,
    stroke: &StrokeEffect,
    body_alpha: Option<&[u16]>,
    acc: &mut TileAcc,
) -> Result<(), EngineError> {
    let a_eff = effective_color_alpha(stroke.color[3], stroke.opacity);
    if a_eff == 0 {
        return Ok(());
    }
    let rgb16 = [
        up8(u32::from(stroke.color[0])),
        up8(u32::from(stroke.color[1])),
        up8(u32::from(stroke.color[2])),
    ];
    let w_u32 = u32::from(stroke.width);
    let r_edt = match stroke.position {
        StrokePosition::Outside | StrokePosition::Inside => w_u32.max(2),
        StrokePosition::Center => w_u32.div_ceil(2),
    };
    let halo = (r_edt + 3) as usize;
    let ax0 = base_x0 - halo as i64;
    let ay0 = base_y0 - halo as i64;
    let aw = tw + 2 * halo;
    let ah = th + 2 * halo;

    if window_is_zero_tiles(src, ax0, ay0, aw, ah) || window_is_opaque_inside(src, ax0, ay0, aw, ah)
    {
        return Ok(());
    }

    let (alpha, all_zero, all_full) = extract_alpha_plane(src, ax0, ay0, aw, ah, false)?;
    if all_zero || all_full {
        return Ok(());
    }

    let has_pri = alpha.iter().any(|&a| a >= 32_768);
    let has_iso = has_iso_core_seed(&alpha, aw, ah);
    if !has_pri && !has_iso {
        return Ok(());
    }

    let tile_px = tw * th;
    let mut c_cov = try_vec_filled::<u16>(tile_px, 0)?;
    let mut scratch = MeijsterRowScratch::new(aw - 2)?;
    let mut row_out = try_vec_filled::<(u32, u16, u16)>(tw, (u32::MAX, NO_SEED, NO_SEED))?;
    let mut row_in = try_vec_filled::<(u32, u16, u16)>(tw, (u32::MAX, NO_SEED, NO_SEED))?;

    let ex_margin = (r_edt + 2) as usize;
    let max_d2 = (r_edt + 1) * (r_edt + 1);
    let inf_q8 = ((max_d2.isqrt() + 1) * 256) as i32;
    let w_q8_plus_half = (w_u32 * 256 + 128) as i32;
    let w_half_q8_plus_half = (w_u32 * 128 + 128) as i32;

    // 1) 主輪郭パス（>= 50% 輪郭＋隣接 AA 境界、Gustavson サブピクセル補間）
    if has_pri {
        let p1_out =
            MeijsterPass1::build(aw, ah, r_edt, |ax, ay| is_out_pri_seed(&alpha, aw, ax, ay))?;
        let p1_in =
            MeijsterPass1::build(aw, ah, r_edt, |ax, ay| is_in_pri_seed(&alpha, aw, ax, ay))?;

        for qy in 0..th {
            let ey = qy + ex_margin;
            scratch.scan_row(&p1_out, ey, ex_margin, &mut row_out);
            scratch.scan_row(&p1_in, ey, ex_margin, &mut row_in);
            let ay = ey + 1;
            let row_off = qy * tw;

            for qx in 0..tw {
                let ax = qx + ex_margin + 1;
                let a_here = alpha[ay * aw + ax];
                let idx = row_off + qx;

                let c: u32 = match stroke.position {
                    StrokePosition::Inside => {
                        let ba = body_alpha.map_or(a_here, |b| b[idx]);
                        if ba == 0 {
                            0
                        } else {
                            let d_out =
                                eval_d_out_pri_q8(&alpha, aw, ax, ay, a_here, row_out[qx], max_d2);
                            let c_inside_outer = (384 - d_out).clamp(0, 256) as u32;
                            if c_inside_outer == 0 {
                                0
                            } else {
                                let d_in = eval_d_in_pri_q8(
                                    &alpha, aw, ax, ay, a_here, row_in[qx], max_d2,
                                );
                                let c_band = (w_q8_plus_half - d_in).clamp(0, 256) as u32;
                                (c_band * c_inside_outer + 128) / 256
                            }
                        }
                    }
                    StrokePosition::Outside => {
                        let d_in = eval_d_in_pri_q8(&alpha, aw, ax, ay, a_here, row_in[qx], max_d2);
                        let c_inner = (384 - d_in).clamp(0, 256) as u32;
                        if c_inner == 0 {
                            0
                        } else {
                            let d_out =
                                eval_d_out_pri_q8(&alpha, aw, ax, ay, a_here, row_out[qx], max_d2);
                            let c_outer = (w_q8_plus_half - d_out).clamp(0, 256) as u32;
                            (c_outer * c_inner + 128) / 256
                        }
                    }
                    StrokePosition::Center => {
                        let abs_sd = if a_here >= 32_768 {
                            eval_d_in_pri_q8(&alpha, aw, ax, ay, a_here, row_in[qx], max_d2)
                        } else {
                            eval_d_out_pri_q8(&alpha, aw, ax, ay, a_here, row_out[qx], max_d2)
                        };
                        (w_half_q8_plus_half - abs_sd).clamp(0, 256) as u32
                    }
                };
                c_cov[idx] = c as u16;
            }
        }
    }

    // 2) 孤立半透明コアパス（p1_out/p1_in を破棄済みのためピークメモリ非増大、通常画像では 0 コスト）
    if has_iso {
        let p1_out =
            MeijsterPass1::build(aw, ah, r_edt, |ax, ay| is_out_iso_seed(&alpha, aw, ax, ay))?;
        let p1_in = MeijsterPass1::build(aw, ah, r_edt, |ax, ay| alpha[ay * aw + ax] == 0)?;

        for qy in 0..th {
            let ey = qy + ex_margin;
            scratch.scan_row(&p1_out, ey, ex_margin, &mut row_out);
            scratch.scan_row(&p1_in, ey, ex_margin, &mut row_in);
            let ay = ey + 1;
            let row_off = qy * tw;

            for qx in 0..tw {
                let ax = qx + ex_margin + 1;
                let a_here = alpha[ay * aw + ax];
                let idx = row_off + qx;

                let c: u32 = match stroke.position {
                    StrokePosition::Inside => {
                        let ba = body_alpha.map_or(a_here, |b| b[idx]);
                        if ba == 0 {
                            0
                        } else {
                            let d_out = eval_iso_dist_q8(row_out[qx], max_d2, inf_q8);
                            let c_inside_outer = (384 - d_out).clamp(0, 256) as u32;
                            if c_inside_outer == 0 {
                                0
                            } else {
                                let d_in = eval_iso_dist_q8(row_in[qx], max_d2, inf_q8);
                                let c_band = (w_q8_plus_half - d_in).clamp(0, 256) as u32;
                                (c_band * c_inside_outer + 128) / 256
                            }
                        }
                    }
                    StrokePosition::Outside => {
                        let d_in = eval_iso_dist_q8(row_in[qx], max_d2, inf_q8);
                        let c_inner = (384 - d_in).clamp(0, 256) as u32;
                        if c_inner == 0 {
                            0
                        } else {
                            let (d2_o, xo, yo) = row_out[qx];
                            if d2_o == 0 {
                                let ws = isolated_weight(a_here);
                                let c_outer =
                                    ((w_q8_plus_half.clamp(0, 256) as u32) * ws + 128) / 256;
                                (c_outer * c_inner + 128) / 256
                            } else if d2_o >= max_d2 || xo == NO_SEED || yo == NO_SEED {
                                0
                            } else {
                                let a_seed =
                                    alpha[(usize::from(yo) + 1) * aw + (usize::from(xo) + 1)];
                                let d_out = (dist_q8_from_d2(d2_o) - 128).max(0);
                                let c0 = (w_q8_plus_half - d_out).clamp(0, 256) as u32;
                                let c_outer = (c0 * isolated_weight(a_seed) + 128) / 256;
                                (c_outer * c_inner + 128) / 256
                            }
                        }
                    }
                    StrokePosition::Center => {
                        let (d2_o, xo, yo) = row_out[qx];
                        let (abs_sd, ws) = if d2_o == 0 {
                            (
                                eval_iso_dist_q8(row_in[qx], max_d2, inf_q8),
                                isolated_weight(a_here),
                            )
                        } else if d2_o >= max_d2 || xo == NO_SEED || yo == NO_SEED {
                            (inf_q8, 0)
                        } else {
                            let a_seed = alpha[(usize::from(yo) + 1) * aw + (usize::from(xo) + 1)];
                            (
                                (dist_q8_from_d2(d2_o) - 128).max(0),
                                isolated_weight(a_seed),
                            )
                        };
                        let c0 = (w_half_q8_plus_half - abs_sd).clamp(0, 256) as u32;
                        (c0 * ws + 128) / 256
                    }
                };
                if c as u16 > c_cov[idx] {
                    c_cov[idx] = c as u16;
                }
            }
        }
    }

    // 3) 統合カバレッジをタイルアキュムレータへ合成
    if stroke.position == StrokePosition::Inside {
        for qy in 0..th {
            let ay = qy + ex_margin + 1;
            let row_off = qy * tw;
            for qx in 0..tw {
                let idx = row_off + qx;
                let c = c_cov[idx];
                if c == 0 {
                    continue;
                }
                let ba = body_alpha.map_or_else(|| alpha[ay * aw + qx + ex_margin + 1], |b| b[idx]);
                if ba == 0 {
                    continue;
                }
                let cov16 = cov16_from_256(u32::from(c));
                let clipped = round_div(u64::from(cov16) * u64::from(ba), 65_535);
                let a_s = round_div(clipped * a_eff, 65_535);
                acc.over_pixel(idx, rgb16, a_s);
            }
        }
    } else {
        for (idx, &c) in c_cov.iter().enumerate() {
            if c == 0 {
                continue;
            }
            let a_s = scale_alpha(cov16_from_256(u32::from(c)), a_eff);
            acc.over_pixel(idx, rgb16, a_s);
        }
    }

    Ok(())
}

/// 孤立半透明パス用の境界中心距離 `Q8`（非シード画素は 0.5px 画素中心補正 `dist - 128`）。
#[inline]
fn eval_iso_dist_q8(hit: (u32, u16, u16), max_d2: u32, inf_q8: i32) -> i32 {
    let (d2, xs, ys) = hit;
    if d2 == 0 {
        0
    } else if d2 >= max_d2 || xs == NO_SEED || ys == NO_SEED {
        inf_q8
    } else {
        (dist_q8_from_d2(d2) - 128).max(0)
    }
}

/// 主輪郭パスの内向き距離 `d_in_Q8 >= 0` を評価する（`S_in^pri = a < 32768 || (a < 65535 && min3 < 32768)`）。
#[inline]
fn eval_d_in_pri_q8(
    alpha: &[u16],
    aw: usize,
    ax: usize,
    ay: usize,
    a_here: u16,
    in_hit: (u32, u16, u16),
    max_d2: u32,
) -> i32 {
    if a_here < 32_768 {
        return 0;
    }
    let (d2, xi, yi) = in_hit;
    if d2 == 0 {
        // 自身が 50% 交差 AA 境界シード（32768 <= a_here < 65535 && min3 < 32768）
        let (_, _, gx, gy) = alpha_3x3(alpha, aw, ax, ay);
        return (-edge_df_q8(gx, gy, a_here)).max(0);
    }
    if d2 >= max_d2 || xi == NO_SEED || yi == NO_SEED {
        return ((max_d2.isqrt() + 1) * 256) as i32;
    }
    let six = usize::from(xi) + 1;
    let siy = usize::from(yi) + 1;
    let a_seed = alpha[siy * aw + six];
    let (_, max3, gx, gy) = alpha_3x3(alpha, aw, six, siy);
    let dist = dist_q8_from_d2(d2);
    if max3 >= 32_768 {
        let delta_in = -edge_df_q8(gx, gy, a_seed);
        (dist + delta_in).max(0)
    } else {
        (dist - 128).max(0)
    }
}

/// 主輪郭パスの外向き距離 `d_out_Q8 >= 0` を評価する（`S_out^pri = a > 0 && max3 >= 32768`）。
#[inline]
fn eval_d_out_pri_q8(
    alpha: &[u16],
    aw: usize,
    ax: usize,
    ay: usize,
    a_here: u16,
    out_hit: (u32, u16, u16),
    max_d2: u32,
) -> i32 {
    let (d2, xs, ys) = out_hit;
    if d2 == 0 {
        if a_here >= 32_768 {
            return 0;
        }
        // 自身が 50% 輪郭直外の AA 境界シード（0 < a_here < 32768 && max3 >= 32768）
        let (_, _, gx, gy) = alpha_3x3(alpha, aw, ax, ay);
        return edge_df_q8(gx, gy, a_here).max(0);
    }
    if d2 >= max_d2 || xs == NO_SEED || ys == NO_SEED {
        return ((max_d2.isqrt() + 1) * 256) as i32;
    }
    let sax = usize::from(xs) + 1;
    let say = usize::from(ys) + 1;
    let a_seed = alpha[say * aw + sax];
    let (_, _, gx, gy) = alpha_3x3(alpha, aw, sax, say);
    let dist = dist_q8_from_d2(d2);
    let delta = edge_df_q8(gx, gy, a_seed);
    (dist + delta).max(0)
}

/// ステージ 4：レイヤー本体をタイル `(ox0, oy0, tw, th)` へ合成し、必要なら `body_alpha` を記録する。
#[allow(clippy::too_many_arguments)]
fn apply_body_stage(
    src: &Raster,
    base_x0: i64,
    base_y0: i64,
    tw: usize,
    th: usize,
    mut body_alpha: Option<&mut [u16]>,
    acc: &mut TileAcc,
) -> Result<(), EngineError> {
    let ix0 = base_x0.max(0);
    let iy0 = base_y0.max(0);
    let ix1 = base_x0
        .saturating_add(tw as i64)
        .min(i64::from(src.width()));
    let iy1 = base_y0
        .saturating_add(th as i64)
        .min(i64::from(src.height()));
    if ix0 >= ix1 || iy0 >= iy1 {
        return Ok(());
    }

    let fmt = src.format();
    let bpp = fmt.bytes_per_pixel();
    let sixteen = is_16(fmt);
    let palette = src.palette().map(|p| p.colors.as_slice());

    for iy in iy0..iy1 {
        let y = iy as u32;
        let ty = y / TILE;
        let dy = (iy - base_y0) as usize;
        let row_off = dy * tw;
        let mut x = ix0 as u32;
        let x1 = ix1 as u32;

        while x < x1 {
            let tx = x / TILE;
            if src.is_hole(tx, ty) {
                let _ = src.tile(tx, ty);
                return Err(EngineError::Internal(
                    "範囲の描画で無効なタイルを読みました".into(),
                ));
            }
            let tr = src.tile_rect(tx, ty);
            let tile_end = (tr.right() as u32).min(x1);
            let count = (tile_end - x) as usize;
            let dx0 = (i64::from(x) - base_x0) as usize;

            if src.is_zero_tile(tx, ty) && zero_tile_is_transparent(src) {
                x = tile_end;
                continue;
            }

            let tile = src.tile(tx, ty);
            let tile_stride = tr.w as usize * bpp;
            let off = (y - tr.y as u32) as usize * tile_stride + (x - tr.x as u32) as usize * bpp;

            for i in 0..count {
                let px = &tile[off + i * bpp..off + (i + 1) * bpp];
                let mut c = read_rgba(fmt, palette, px)?;
                if !sixteen {
                    c = [up8(c[0]), up8(c[1]), up8(c[2]), up8(c[3])];
                }
                let idx = row_off + dx0 + i;
                if let Some(ba) = body_alpha.as_deref_mut() {
                    ba[idx] = c[3] as u16;
                }
                if c[3] > 0 {
                    acc.over_pixel(idx, [c[0], c[1], c[2]], u64::from(c[3]));
                }
            }
            x = tile_end;
        }
    }
    Ok(())
}

// ── 共通タイル描画カーネル（apply / apply_region 同一核） ────────────────────

#[allow(clippy::too_many_arguments)]
fn render_effects_raster(
    src: &Raster,
    p: &LayerEffectsParams,
    out_w: u32,
    out_h: u32,
    out_fmt: PixelFormat,
    pick: Option<&Tiles>,
    base: Option<&Raster>,
    mon: &dyn Monitor,
) -> Result<Raster, EngineError> {
    let [pad_l, pad_t, _, _] = effective_pad(p);
    let (halo_l, halo_t, halo_r, halo_b) = effect_halos(p);
    let gray = is_gray(out_fmt);
    let stroke_active = p.stroke.as_ref().filter(|s| s.is_active());
    let ds_active = p.drop_shadow.as_ref().filter(|d| d.is_active());
    let og_active = p.outer_glow.as_ref().filter(|g| g.is_active());
    let ig_active = p.inner_glow.as_ref().filter(|g| g.is_active());

    let need_body_alpha =
        ig_active.is_some() || stroke_active.is_some_and(|s| s.position == StrokePosition::Inside);

    Raster::from_tile_choices(
        out_w,
        out_h,
        out_fmt,
        None,
        mon,
        pick,
        base,
        None,
        |_tx, _ty, rect| {
            let tw = rect.w as usize;
            let th = rect.h as usize;
            let base_x0 = rect.x - i64::from(pad_l);
            let base_y0 = rect.y - i64::from(pad_t);

            // 要求入力窓全体が透明（画像外または透過形式の Tile::Zero のみ）なら O(1) 短絡
            let req_x0 = base_x0 - i64::from(halo_l);
            let req_y0 = base_y0 - i64::from(halo_t);
            let req_w = tw + halo_l as usize + halo_r as usize;
            let req_h = th + halo_t as usize + halo_b as usize;
            if window_is_zero_tiles(src, req_x0, req_y0, req_w, req_h) {
                return Ok(TileChoice::Zero);
            }

            let tile_px = tw * th;
            let mut acc = TileAcc::new(tile_px, gray)?;

            // 不透明形式の入力内へ要求窓が完全収容されるときは、全効果が本体裏側隠蔽／内側効果 0 のため本体のみ直接描画
            if window_is_opaque_inside(src, req_x0, req_y0, req_w, req_h) {
                apply_body_stage(src, base_x0, base_y0, tw, th, None, &mut acc)?;
                return acc.write_out(out_fmt);
            }

            // 1) ドロップシャドウ
            if let Some(ds) = ds_active {
                apply_spread_blur_stage(
                    src,
                    base_x0 - i64::from(ds.offset_x),
                    base_y0 - i64::from(ds.offset_y),
                    tw,
                    th,
                    ds.spread,
                    ds.blur,
                    false,
                    ds.color,
                    ds.opacity,
                    None,
                    &mut acc,
                )?;
            }

            // 2) 外側光彩
            if let Some(og) = og_active {
                apply_spread_blur_stage(
                    src, base_x0, base_y0, tw, th, og.spread, og.blur, false, og.color, og.opacity,
                    None, &mut acc,
                )?;
            }

            // 3) 外側境界線
            if let Some(st) = stroke_active
                && st.position == StrokePosition::Outside
            {
                apply_stroke_stage(src, base_x0, base_y0, tw, th, st, None, &mut acc)?;
            }

            // 4) レイヤー本体
            let mut body_alpha = if need_body_alpha {
                Some(try_vec_filled::<u16>(tile_px, 0)?)
            } else {
                None
            };
            apply_body_stage(
                src,
                base_x0,
                base_y0,
                tw,
                th,
                body_alpha.as_deref_mut(),
                &mut acc,
            )?;

            let overlaps_body = base_x0 < i64::from(src.width())
                && base_y0 < i64::from(src.height())
                && base_x0 + tw as i64 > 0
                && base_y0 + th as i64 > 0;

            // 5) 内側光彩（本体アルファでクリップ）
            if let Some(ig) = ig_active
                && overlaps_body
            {
                apply_spread_blur_stage(
                    src,
                    base_x0,
                    base_y0,
                    tw,
                    th,
                    ig.choke,
                    ig.blur,
                    true,
                    ig.color,
                    ig.opacity,
                    body_alpha.as_deref(),
                    &mut acc,
                )?;
            }

            // 6) 内側／中央境界線（最前面）
            if let Some(st) = stroke_active
                && matches!(st.position, StrokePosition::Inside | StrokePosition::Center)
                && (st.position == StrokePosition::Center || overlaps_body)
            {
                apply_stroke_stage(
                    src,
                    base_x0,
                    base_y0,
                    tw,
                    th,
                    st,
                    body_alpha.as_deref(),
                    &mut acc,
                )?;
            }

            acc.write_out(out_fmt)
        },
    )
}

// ── Op 実装：`layer.effects` v1 ───────────────────────────────────────────────

impl OpParams for LayerEffectsParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "stroke",
                    ParamKind::LayerEffectSpec,
                    Unit::None,
                    json!(null),
                ),
                spec(
                    "dropShadow",
                    ParamKind::LayerEffectSpec,
                    Unit::None,
                    json!(null),
                ),
                spec(
                    "outerGlow",
                    ParamKind::LayerEffectSpec,
                    Unit::None,
                    json!(null),
                ),
                spec(
                    "innerGlow",
                    ParamKind::LayerEffectSpec,
                    Unit::None,
                    json!(null),
                ),
                spec("previewPad", ParamKind::PreviewPad, Unit::None, json!(null))
                    .hidden()
                    .source()
                    .advanced(),
            ],
        }
    }
}

/// レイヤー効果（境界線・ドロップシャドウ・外側光彩・内側光彩）`layer.effects` v1 操作。
pub struct LayerEffects;

/// 縮小レベル `level` 用の `u32` 偶数丸め除算（`layer.blend::scale_point` と一貫丸め）。
#[inline]
fn scale_u32_even(v: u32, level: u8) -> u32 {
    let d = 1i128 << u32::from(level.min(62));
    div_round_half_even(i128::from(v), d)
        .unwrap_or(0)
        .clamp(0, i64::from(MAX_PREVIEW_PAD)) as u32
}

/// 非ゼロ維持（`min_nz`）付きの `u16` 偶数丸め縮小。
#[inline]
fn scale_u16_even(v: u16, level: u8, min_nz: u16, max: u16) -> u16 {
    if v == 0 {
        return 0;
    }
    let d = 1i128 << u32::from(level.min(62));
    let s = div_round_half_even(i128::from(v), d).unwrap_or(0);
    (s.clamp(i64::from(min_nz), i64::from(max))) as u16
}

/// ステージ別の正確な一時バッファ最大バイト数（`work_bytes` 見積もり用）。
fn estimate_spread_blur_stage_bytes(tw: u64, th: u64, spread: u16, blur: u16) -> u64 {
    let plan = BlurPlan1Ch::new(blur);
    let r_blur = u64::from(plan.support());
    let blur_bytes = BlurStream1Ch::estimate_bytes(plan, tw);
    if spread == 0 {
        let row_bytes = tw
            .saturating_add(r_blur.saturating_mul(2))
            .saturating_mul(2)
            .saturating_add(tw.saturating_mul(2));
        return blur_bytes.saturating_add(row_bytes);
    }
    let qw = tw.saturating_add(r_blur.saturating_mul(2));
    let qh = th.saturating_add(r_blur.saturating_mul(2));
    let edt_halo = u64::from(spread) + 3;
    let aw = qw.saturating_add(edt_halo.saturating_mul(2));
    let ah = qh.saturating_add(edt_halo.saturating_mul(2));
    // 混在タイル最悪時：alpha (2B) + p1_pri (4B) + p1_iso (4B) = 10B/px + 1D scratch + row_pri/row_iso/dilated + blur_bytes
    let plane_bytes = aw.saturating_mul(ah).saturating_mul(10);
    let scratch_bytes = aw
        .saturating_mul(20)
        .saturating_add(qw.saturating_mul(18))
        .saturating_add(tw.saturating_mul(2));
    plane_bytes
        .saturating_add(scratch_bytes)
        .saturating_add(blur_bytes)
}

fn estimate_stroke_stage_bytes(tw: u64, th: u64, stroke: &StrokeEffect) -> u64 {
    let w = u32::from(stroke.width);
    let r_edt = match stroke.position {
        StrokePosition::Outside | StrokePosition::Inside => w.max(2),
        StrokePosition::Center => w.div_ceil(2),
    };
    let halo = u64::from(r_edt + 3);
    let aw = tw.saturating_add(halo.saturating_mul(2));
    let ah = th.saturating_add(halo.saturating_mul(2));
    // alpha (2B) + 主輪郭/孤立パス直列実行の 2×(g+ys)=8B → 10B/px + c_cov (2B/px) + 1D scratch
    let plane_bytes = aw
        .saturating_mul(ah)
        .saturating_mul(10)
        .saturating_add(tw.saturating_mul(th).saturating_mul(2));
    let scratch_bytes = aw.saturating_mul(20).saturating_add(tw.saturating_mul(16));
    plane_bytes.saturating_add(scratch_bytes)
}

impl Op for LayerEffects {
    const ID: &'static str = "layer.effects";
    const VERSION: u16 = 1;
    type Params = LayerEffectsParams;

    fn signature() -> Signature {
        Signature {
            inputs: &[PortSpec {
                name: "image",
                accepts: &[ValueKind::Image],
                optional: false,
            }],
            lift: Lift::PerFrame,
            meta: MetaAccess::Map,
            numeric: Numeric::Exact,
        }
    }

    fn infer(
        p: &LayerEffectsParams,
        inputs: &[Shape],
        cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        p.validate()?;
        let Shape::Image { w, h, fmt } = inputs[0] else {
            return Err(Issues::none());
        };
        if !p.has_active() {
            return Ok(Inferred {
                shape: inputs[0],
                space: SpaceMap::Identity,
                time: TimeMap::Identity,
                cost: 1,
            });
        }
        let [l, t, r, b] = effective_pad(p);
        let pad_w = u64::from(l).saturating_add(u64::from(r));
        let pad_h = u64::from(t).saturating_add(u64::from(b));
        let ow = match w {
            Dim::Exact(iw) => Dim::Exact(iw.saturating_add(pad_w)),
            Dim::AtMost(bw) => Dim::AtMost(bw.saturating_add(pad_w)),
        };
        let oh = match h {
            Dim::Exact(ih) => Dim::Exact(ih.saturating_add(pad_h)),
            Dim::AtMost(bh) => Dim::AtMost(bh.saturating_add(pad_h)),
        };
        let out_fmt = infer_out_format(fmt, p);
        let out_shape = Shape::Image {
            w: ow,
            h: oh,
            fmt: out_fmt,
        };
        if let Err(msg) = cx.limits.check(&out_shape) {
            return Err(Issues::one(Issue::error(IssueCode::TooLarge, msg)));
        }
        let space = match (ow.exact(), oh.exact()) {
            (Some(w_u64), Some(h_u64)) => match (u32::try_from(w_u64), u32::try_from(h_u64)) {
                (Ok(out_w), Ok(out_h)) => SpaceMap::Affine {
                    m: IntAffine::translate(i64::from(l), i64::from(t)),
                    out: Size { w: out_w, h: out_h },
                },
                _ => {
                    return Err(Issues::one(Issue::error(
                        IssueCode::TooLarge,
                        "レイヤー効果の出力寸法が上限を超えました",
                    )));
                }
            },
            _ => SpaceMap::Unknown,
        };
        let cost = ow.max().saturating_mul(oh.max()).max(1);
        Ok(Inferred {
            shape: out_shape,
            space,
            time: TimeMap::Identity,
            cost,
        })
    }

    fn work_bytes(p: &LayerEffectsParams, _inputs: &[Shape], out: &Shape) -> Work {
        if !p.has_active() {
            return Work::ZERO;
        }
        let Some(Shape::Image { w, h, fmt }) = out.frame_image().or(Some(*out)) else {
            return Work::ZERO;
        };
        let tw = w.max().min(u64::from(TILE));
        let th = h.max().min(u64::from(TILE));
        if tw == 0 || th == 0 {
            return Work::ZERO;
        }
        let tile_px = tw.saturating_mul(th);
        let acc_bytes = tile_px.saturating_mul(if is_gray(fmt) { 8 } else { 16 });
        let out_bytes = tile_px.saturating_mul(fmt.bytes_per_pixel() as u64);
        let body_a_bytes = tile_px.saturating_mul(2);
        let base_tile = acc_bytes
            .saturating_add(out_bytes)
            .saturating_add(body_a_bytes);

        let mut stage_peak = 0u64;
        if let Some(ds) = p.drop_shadow.as_ref().filter(|d| d.is_active()) {
            stage_peak =
                stage_peak.max(estimate_spread_blur_stage_bytes(tw, th, ds.spread, ds.blur));
        }
        if let Some(og) = p.outer_glow.as_ref().filter(|g| g.is_active()) {
            stage_peak =
                stage_peak.max(estimate_spread_blur_stage_bytes(tw, th, og.spread, og.blur));
        }
        if let Some(ig) = p.inner_glow.as_ref().filter(|g| g.is_active()) {
            stage_peak =
                stage_peak.max(estimate_spread_blur_stage_bytes(tw, th, ig.choke, ig.blur));
        }
        if let Some(st) = p.stroke.as_ref().filter(|s| s.is_active()) {
            stage_peak = stage_peak.max(estimate_stroke_stage_bytes(tw, th, st));
        }

        Work {
            shared: 0,
            per_task: base_tile.saturating_add(stage_peak),
        }
    }

    fn apply(
        p: &LayerEffectsParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        p.validate().map_err(EngineError::Invalid)?;
        if !p.has_active() {
            return Ok(Applied::value(inputs[0].clone()));
        }
        let img = image_of(inputs[0], Self::ID)?;
        let [l, t, r, b] = effective_pad(p);
        let out_w_u64 = u64::from(img.px.width())
            .saturating_add(u64::from(l))
            .saturating_add(u64::from(r));
        let out_h_u64 = u64::from(img.px.height())
            .saturating_add(u64::from(t))
            .saturating_add(u64::from(b));
        let out_fmt = infer_out_format(img.px.format(), p);
        let out_shape = Shape::Image {
            w: Dim::Exact(out_w_u64),
            h: Dim::Exact(out_h_u64),
            fmt: out_fmt,
        };
        cx.limits.check(&out_shape).map_err(EngineError::Limit)?;
        let out_w = u32::try_from(out_w_u64)
            .map_err(|_| EngineError::Limit("レイヤー効果の出力幅が上限を超えました".into()))?;
        let out_h = u32::try_from(out_h_u64)
            .map_err(|_| EngineError::Limit("レイヤー効果の出力高さが上限を超えました".into()))?;

        let px = render_effects_raster(&img.px, p, out_w, out_h, out_fmt, None, None, cx.mon)?;
        Ok(Applied {
            value: Value::Image(Arc::new(Image {
                px,
                meta: img.meta.clone(),
            })),
            space: Some(SpaceMap::Affine {
                m: IntAffine::translate(i64::from(l), i64::from(t)),
                out: Size { w: out_w, h: out_h },
            }),
            time: None,
            state: None,
        })
    }

    const REGION: bool = true;

    fn reach(p: &LayerEffectsParams, inputs: &[Shape]) -> Reach {
        if !p.has_active() {
            return Reach::Same;
        }
        let Some(in_size) = inputs.first().and_then(exact_image_size) else {
            return Reach::Global;
        };
        let [l, t, r, b] = effective_pad(p);
        let (Ok(out_w), Ok(out_h)) = (
            u32::try_from(u64::from(in_size.w) + u64::from(l) + u64::from(r)),
            u32::try_from(u64::from(in_size.h) + u64::from(t) + u64::from(b)),
        ) else {
            return Reach::Global;
        };
        let (halo_left, halo_top, halo_right, halo_bottom) = effect_halos(p);
        Reach::Effects {
            pad_left: l,
            pad_top: t,
            halo_left,
            halo_top,
            halo_right,
            halo_bottom,
            in_size,
            out_size: Size { w: out_w, h: out_h },
        }
    }

    fn effect(p: &LayerEffectsParams, _inputs: &[Shape]) -> Area {
        if p.has_active() {
            Area::All
        } else {
            Area::Empty
        }
    }

    fn param_change(old: &LayerEffectsParams, new: &LayerEffectsParams, _inputs: &[Shape]) -> Area {
        if (!old.has_active() && !new.has_active()) || old == new {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn apply_region(
        p: &LayerEffectsParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        let run = || -> Result<Applied, EngineError> {
            cx.check()?;
            p.validate().map_err(EngineError::Invalid)?;
            if !p.has_active() {
                let img = image_of(inputs[0], Self::ID)?;
                let pick = pick_of(tiles, 0, img.px.width(), img.px.height());
                let prev = base_image(base)?;
                let px = Raster::splice(&img.px, &pick, prev)?;
                return Ok(Applied::value(Value::Image(Arc::new(Image {
                    px,
                    meta: img.meta.clone(),
                }))));
            }
            let img = image_of(inputs[0], Self::ID)?;
            let [l, t, r, b] = effective_pad(p);
            let out_w_u64 = u64::from(img.px.width())
                .saturating_add(u64::from(l))
                .saturating_add(u64::from(r));
            let out_h_u64 = u64::from(img.px.height())
                .saturating_add(u64::from(t))
                .saturating_add(u64::from(b));
            let out_fmt = infer_out_format(img.px.format(), p);
            let out_shape = Shape::Image {
                w: Dim::Exact(out_w_u64),
                h: Dim::Exact(out_h_u64),
                fmt: out_fmt,
            };
            cx.limits.check(&out_shape).map_err(EngineError::Limit)?;
            let out_w = u32::try_from(out_w_u64)
                .map_err(|_| EngineError::Limit("レイヤー効果の出力幅が上限を超えました".into()))?;
            let out_h = u32::try_from(out_h_u64).map_err(|_| {
                EngineError::Limit("レイヤー効果の出力高さが上限を超えました".into())
            })?;

            let pick = pick_of(tiles, 0, out_w, out_h);
            let prev = base_image(base)?;
            let px = render_effects_raster(
                &img.px,
                p,
                out_w,
                out_h,
                out_fmt,
                Some(&pick),
                prev,
                cx.mon,
            )?;
            Ok(Applied {
                value: Value::Image(Arc::new(Image {
                    px,
                    meta: img.meta.clone(),
                })),
                space: Some(SpaceMap::Affine {
                    m: IntAffine::translate(i64::from(l), i64::from(t)),
                    out: Size { w: out_w, h: out_h },
                }),
                time: None,
                state: None,
            })
        };
        Some(run())
    }

    fn preview(_p: &LayerEffectsParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &LayerEffectsParams,
        level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> LayerEffectsParams {
        if level == 0 || !p.has_active() {
            return p.clone();
        }
        let full_pad = effective_pad(p);
        let scaled_pad = [
            scale_u32_even(full_pad[0], level),
            scale_u32_even(full_pad[1], level),
            scale_u32_even(full_pad[2], level),
            scale_u32_even(full_pad[3], level),
        ];
        LayerEffectsParams {
            stroke: p.stroke.as_ref().map(|s| StrokeEffect {
                enabled: s.enabled,
                position: s.position,
                width: scale_u16_even(s.width, level, MIN_STROKE_WIDTH, MAX_STROKE_WIDTH),
                color: s.color,
                opacity: s.opacity,
            }),
            drop_shadow: p.drop_shadow.as_ref().map(|d| {
                let pt = scale_point(
                    IPoint {
                        x: i64::from(d.offset_x),
                        y: i64::from(d.offset_y),
                    },
                    level,
                );
                DropShadowEffect {
                    enabled: d.enabled,
                    offset_x: pt
                        .x
                        .clamp(-i64::from(MAX_SHADOW_OFFSET), i64::from(MAX_SHADOW_OFFSET))
                        as i32,
                    offset_y: pt
                        .y
                        .clamp(-i64::from(MAX_SHADOW_OFFSET), i64::from(MAX_SHADOW_OFFSET))
                        as i32,
                    blur: scale_u16_even(d.blur, level, 1, MAX_EFFECT_BLUR),
                    spread: scale_u16_even(d.spread, level, 0, MAX_EFFECT_SPREAD),
                    color: d.color,
                    opacity: d.opacity,
                }
            }),
            outer_glow: p.outer_glow.as_ref().map(|g| OuterGlowEffect {
                enabled: g.enabled,
                blur: scale_u16_even(g.blur, level, 1, MAX_EFFECT_BLUR),
                spread: scale_u16_even(g.spread, level, 0, MAX_EFFECT_SPREAD),
                color: g.color,
                opacity: g.opacity,
            }),
            inner_glow: p.inner_glow.as_ref().map(|g| InnerGlowEffect {
                enabled: g.enabled,
                blur: scale_u16_even(g.blur, level, 1, MAX_EFFECT_BLUR),
                choke: scale_u16_even(g.choke, level, 0, MAX_EFFECT_SPREAD),
                color: g.color,
                opacity: g.opacity,
            }),
            preview_pad: Some(scaled_pad),
        }
    }

    fn examples() -> Vec<Example<LayerEffectsParams>> {
        let sprite = InputGen::Sprite {
            w: 48,
            h: 40,
            rect: IRect::new(10, 8, 24, 20),
        };
        vec![
            Example {
                name: "identity-none",
                params: LayerEffectsParams::default(),
                inputs: vec![sprite.clone()],
            },
            Example {
                name: "stroke-outside-rgba8",
                params: LayerEffectsParams {
                    stroke: Some(StrokeEffect {
                        enabled: true,
                        position: StrokePosition::Outside,
                        width: 4,
                        color: [255, 70, 50, 255],
                        opacity: 100,
                    }),
                    ..LayerEffectsParams::default()
                },
                inputs: vec![sprite.clone()],
            },
            Example {
                name: "stroke-center-width1",
                params: LayerEffectsParams {
                    stroke: Some(StrokeEffect {
                        enabled: true,
                        position: StrokePosition::Center,
                        width: 1,
                        color: [30, 120, 255, 255],
                        opacity: 90,
                    }),
                    ..LayerEffectsParams::default()
                },
                inputs: vec![sprite.clone()],
            },
            Example {
                name: "stroke-inside-rgba8",
                params: LayerEffectsParams {
                    stroke: Some(StrokeEffect {
                        enabled: true,
                        position: StrokePosition::Inside,
                        width: 5,
                        color: [255, 220, 40, 255],
                        opacity: 85,
                    }),
                    ..LayerEffectsParams::default()
                },
                inputs: vec![sprite.clone()],
            },
            Example {
                name: "drop-shadow-blur1-neg-offset",
                params: LayerEffectsParams {
                    drop_shadow: Some(DropShadowEffect {
                        enabled: true,
                        offset_x: -6,
                        offset_y: 8,
                        blur: 1,
                        spread: 2,
                        color: [10, 20, 40, 220],
                        opacity: 75,
                    }),
                    ..LayerEffectsParams::default()
                },
                inputs: vec![sprite.clone()],
            },
            Example {
                name: "outer-glow-blur-spread",
                params: LayerEffectsParams {
                    outer_glow: Some(OuterGlowEffect {
                        enabled: true,
                        blur: 5,
                        spread: 3,
                        color: [100, 240, 255, 255],
                        opacity: 80,
                    }),
                    ..LayerEffectsParams::default()
                },
                inputs: vec![sprite.clone()],
            },
            Example {
                name: "inner-glow-opaque-rgb8",
                params: LayerEffectsParams {
                    inner_glow: Some(InnerGlowEffect {
                        enabled: true,
                        blur: 4,
                        choke: 2,
                        color: [255, 240, 160, 255],
                        opacity: 90,
                    }),
                    ..LayerEffectsParams::default()
                },
                inputs: vec![InputGen::Noise {
                    w: 36,
                    h: 28,
                    fmt: PixelFormat::Rgb8,
                    seed: 301,
                }],
            },
            Example {
                name: "all-four-effects-combined",
                params: LayerEffectsParams {
                    stroke: Some(StrokeEffect {
                        enabled: true,
                        position: StrokePosition::Outside,
                        width: 3,
                        color: [245, 245, 255, 255],
                        opacity: 100,
                    }),
                    drop_shadow: Some(DropShadowEffect {
                        enabled: true,
                        offset_x: 7,
                        offset_y: 9,
                        blur: 6,
                        spread: 2,
                        color: [0, 0, 0, 255],
                        opacity: 65,
                    }),
                    outer_glow: Some(OuterGlowEffect {
                        enabled: true,
                        blur: 4,
                        spread: 1,
                        color: [90, 180, 255, 255],
                        opacity: 50,
                    }),
                    inner_glow: Some(InnerGlowEffect {
                        enabled: true,
                        blur: 3,
                        choke: 1,
                        color: [255, 210, 120, 255],
                        opacity: 70,
                    }),
                    preview_pad: None,
                },
                inputs: vec![sprite],
            },
            Example {
                name: "gray8-chromatic-promotes-rgba8",
                params: LayerEffectsParams {
                    stroke: Some(StrokeEffect {
                        enabled: true,
                        position: StrokePosition::Outside,
                        width: 3,
                        color: [240, 80, 120, 255],
                        opacity: 100,
                    }),
                    ..LayerEffectsParams::default()
                },
                inputs: vec![InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Gray8,
                    seed: 302,
                }],
            },
            Example {
                name: "graya16-achromatic-stays-graya16",
                params: LayerEffectsParams {
                    drop_shadow: Some(DropShadowEffect {
                        enabled: true,
                        offset_x: 4,
                        offset_y: 4,
                        blur: 3,
                        spread: 1,
                        color: [40, 40, 40, 255],
                        opacity: 80,
                    }),
                    ..LayerEffectsParams::default()
                },
                inputs: vec![InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::GrayA16,
                    seed: 303,
                }],
            },
            Example {
                name: "indexed8-stroke-and-shadow",
                params: LayerEffectsParams {
                    stroke: Some(StrokeEffect {
                        enabled: true,
                        position: StrokePosition::Center,
                        width: 2,
                        color: [255, 160, 40, 255],
                        opacity: 100,
                    }),
                    drop_shadow: Some(DropShadowEffect {
                        enabled: true,
                        offset_x: 5,
                        offset_y: -4,
                        blur: 2,
                        spread: 0,
                        color: [20, 20, 30, 255],
                        opacity: 70,
                    }),
                    ..LayerEffectsParams::default()
                },
                inputs: vec![InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Indexed8,
                    seed: 304,
                }],
            },
        ]
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::determinism;
    use rand_chacha::rand_core::Rng;

    /// Meijster 2 パス EDT が全探索 O(N²) 真円 EDT（同距離タイ：左列優先・上行優先）と
    /// ランダムシード集合で 1 画素の誤差もなく一致すること。
    #[test]
    fn meijster_matches_brute_force_exact_with_ties() {
        let mut rng = determinism::rng(0xE88_0001);
        for case in 0..8 {
            let qw = 19usize + (case % 5) * 3;
            let qh = 17usize + (case % 3) * 4;
            let r_edt = 2u32 + (case as u32 % 5);
            let halo = (r_edt + 3) as usize;
            let aw = qw + 2 * halo;
            let ah = qh + 2 * halo;
            let mut alpha = vec![0u16; aw * ah];
            for slot in &mut alpha {
                if rng.next_u32().is_multiple_of(7) {
                    *slot = 65_535;
                }
            }

            let p1 = MeijsterPass1::build(aw, ah, r_edt, |ax, ay| alpha[ay * aw + ax] > 0).unwrap();
            let mut scratch = MeijsterRowScratch::new(p1.w).unwrap();
            let ex_margin = (r_edt + 2) as usize;
            let mut row = vec![(u32::MAX, NO_SEED, NO_SEED); qw];
            let r_limit_d2 = (r_edt + 1) * (r_edt + 1);

            for qy in 0..qh {
                let ey = qy + ex_margin;
                scratch.scan_row(&p1, ey, ex_margin, &mut row);
                for (qx, &(got_d2, got_xs, got_ys)) in row.iter().enumerate() {
                    let ex = qx + ex_margin;
                    // 全探索（厳密に (d2, xs, ys) 辞書順最小）
                    let mut best: Option<(u32, u16, u16)> = None;
                    for sy in 0..p1.h {
                        for sx in 0..p1.w {
                            if alpha[(sy + 1) * aw + (sx + 1)] == 0 {
                                continue;
                            }
                            let dx = ex.abs_diff(sx) as u32;
                            let dy = ey.abs_diff(sy) as u32;
                            if dy >= u32::from(p1.v_inf) {
                                continue;
                            }
                            let d2 = dx * dx + dy * dy;
                            let cand = (d2, sx as u16, sy as u16);
                            if best.is_none_or(|b| cand < b) {
                                best = Some(cand);
                            }
                        }
                    }
                    let want = best.unwrap_or((u32::MAX, NO_SEED, NO_SEED));
                    if want.0 <= r_limit_d2 || got_d2 <= r_limit_d2 {
                        assert_eq!(
                            (got_d2, got_xs, got_ys),
                            want,
                            "case={case} r={r_edt} q=({qx},{qy})"
                        );
                    }
                }
            }
        }
    }

    /// `edge_df_q8` の 8 方向対称性・`a == 32768 => 0`・単調性・範囲 `[-128, +128]` を検証する。
    #[test]
    fn edge_df_q8_symmetry_bounds_and_monotonicity() {
        for &(gx, gy) in &[
            (0i64, 0i64),
            (65_535, 0),
            (0, -131_070),
            (65_535, 65_535),
            (-100_000, 37_000),
            (262_140, -262_140),
        ] {
            assert_eq!(edge_df_q8(gx, gy, 32_768), 0);
            let mut prev = 128i32;
            for step in 0..=64u32 {
                let a = ((step * 65_535) / 64) as u16;
                let d = edge_df_q8(gx, gy, a);
                assert!((-128..=128).contains(&d), "({gx},{gy}) a={a} d={d}");
                assert!(d <= prev, "非単調 ({gx},{gy}) a={a}: {d} > {prev}");
                prev = d;
                // 8 方向対称
                for &(sx, sy) in &[
                    (gx, gy),
                    (-gx, gy),
                    (gx, -gy),
                    (-gx, -gy),
                    (gy, gx),
                    (-gy, gx),
                    (gy, -gx),
                    (-gy, -gx),
                ] {
                    assert_eq!(edge_df_q8(sx, sy, a), d);
                }
            }
        }
    }

    /// 1ch ぼかしカーネルが `0`・`65535` 定数平面を厳密保存し、かつ `BoxRing1Ch` 流し処理が
    /// 単純 2D 参照実装と 1 ビット完全一致することを検証する。
    #[test]
    fn blur_1ch_preserves_constants_and_matches_naive_2d() {
        // blur == 1 重み和 == 65536
        assert_eq!(
            GAUSS1_WEIGHTS[0] + 2 * (GAUSS1_WEIGHTS[1] + GAUSS1_WEIGHTS[2] + GAUSS1_WEIGHTS[3]),
            65_536
        );
        for blur in [1u16, 2, 3, 5, 10, 25] {
            let plan = BlurPlan1Ch::new(blur);
            let r = plan.support() as usize;
            let ow = 13usize;
            let oh = 11usize;
            let iw = ow + 2 * r;
            let ih = oh + 2 * r;

            // 定数保存（0 と 65535）
            for &c in &[0u16, 65_535u16] {
                let mut stream = BlurStream1Ch::new(plan, ow).unwrap().unwrap();
                let in_row = vec![c; iw];
                let mut out_row = vec![0u16; ow];
                let mut rows_out = 0usize;
                for _ in 0..ih {
                    if stream.push_row(&in_row, &mut out_row) {
                        assert!(out_row.iter().all(|&v| v == c), "blur={blur} c={c}");
                        rows_out += 1;
                    }
                }
                assert_eq!(rows_out, oh);
            }

            // ランダム入力での単純 2D 参照一致
            let mut rng = determinism::rng(0xE88_B100 + u64::from(blur));
            let grid: Vec<u16> = (0..iw * ih)
                .map(|_| (rng.next_u32() & 0xFFFF) as u16)
                .collect();
            let mut stream = BlurStream1Ch::new(plan, ow).unwrap().unwrap();
            let mut got = Vec::with_capacity(ow * oh);
            let mut out_row = vec![0u16; ow];
            for y in 0..ih {
                if stream.push_row(&grid[y * iw..(y + 1) * iw], &mut out_row) {
                    got.extend_from_slice(&out_row);
                }
            }
            assert_eq!(got.len(), ow * oh);

            // 参照 2D（横→縦を素直に別配列で計算）
            let want: Vec<u16> = match plan {
                BlurPlan1Ch::Gauss1 => {
                    let mut h = vec![0u16; ow * ih];
                    for y in 0..ih {
                        for x in 0..ow {
                            let c = x + 3;
                            let row = &grid[y * iw..(y + 1) * iw];
                            let sum = GAUSS1_WEIGHTS[0] * u64::from(row[c])
                                + GAUSS1_WEIGHTS[1]
                                    * (u64::from(row[c - 1]) + u64::from(row[c + 1]))
                                + GAUSS1_WEIGHTS[2]
                                    * (u64::from(row[c - 2]) + u64::from(row[c + 2]))
                                + GAUSS1_WEIGHTS[3]
                                    * (u64::from(row[c - 3]) + u64::from(row[c + 3]));
                            h[y * ow + x] = ((sum + 32_768) >> 16).min(65_535) as u16;
                        }
                    }
                    let mut out = vec![0u16; ow * oh];
                    for y in 0..oh {
                        let c = y + 3;
                        for x in 0..ow {
                            let sum = GAUSS1_WEIGHTS[0] * u64::from(h[c * ow + x])
                                + GAUSS1_WEIGHTS[1]
                                    * (u64::from(h[(c - 1) * ow + x])
                                        + u64::from(h[(c + 1) * ow + x]))
                                + GAUSS1_WEIGHTS[2]
                                    * (u64::from(h[(c - 2) * ow + x])
                                        + u64::from(h[(c + 2) * ow + x]))
                                + GAUSS1_WEIGHTS[3]
                                    * (u64::from(h[(c - 3) * ow + x])
                                        + u64::from(h[(c + 3) * ow + x]));
                            out[y * ow + x] = ((sum + 32_768) >> 16).min(65_535) as u16;
                        }
                    }
                    out
                }
                BlurPlan1Ch::Box3 { widths, .. } => {
                    let pass_h =
                        |src: &[u32], sw: usize, sh: usize, w: usize| -> (Vec<u32>, usize) {
                            let nw = sw - (w - 1);
                            let mut dst = vec![0u32; nw * sh];
                            for y in 0..sh {
                                for x in 0..nw {
                                    let sum: u64 =
                                        (0..w).map(|k| u64::from(src[y * sw + x + k])).sum();
                                    dst[y * nw + x] = ((sum + (w / 2) as u64) / w as u64) as u32;
                                }
                            }
                            (dst, nw)
                        };
                    let pass_v =
                        |src: &[u32], sw: usize, sh: usize, w: usize| -> (Vec<u32>, usize) {
                            let nh = sh - (w - 1);
                            let mut dst = vec![0u32; sw * nh];
                            for y in 0..nh {
                                for x in 0..sw {
                                    let sum: u64 =
                                        (0..w).map(|k| u64::from(src[(y + k) * sw + x])).sum();
                                    dst[y * sw + x] = ((sum + (w / 2) as u64) / w as u64) as u32;
                                }
                            }
                            (dst, nh)
                        };
                    let mut buf: Vec<u32> = grid.iter().map(|&v| u32::from(v) << 8).collect();
                    let mut cur_w = iw;
                    let mut cur_h = ih;
                    for &w in &widths {
                        let (next, nw) = pass_h(&buf, cur_w, cur_h, w as usize);
                        buf = next;
                        cur_w = nw;
                    }
                    for &w in &widths {
                        let (next, nh) = pass_v(&buf, cur_w, cur_h, w as usize);
                        buf = next;
                        cur_h = nh;
                    }
                    assert_eq!((cur_w, cur_h), (ow, oh));
                    buf.into_iter()
                        .map(|v| ((v + 128) >> 8).min(65_535) as u16)
                        .collect()
                }
                BlurPlan1Ch::None => unreachable!(),
            };
            assert_eq!(got, want, "blur={blur} 流し結果が 2D 参照と不一致");
        }
    }
}
