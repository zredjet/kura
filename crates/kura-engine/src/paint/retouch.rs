//! 下の画素を読む修正ツール 6 種（M23 段 3。docs/editing.md §23.4）。
//!
//! 1. **指先（`Smudge`）**：状態なし位置間ピックアップ方式（Model S1）。`prev_dab`＋`carry_rem`＋`skip_first` で
//!    チャンク分割でも単一ストロークと 1 ビット完全一致する（E21）。純整数・`Numeric::Exact`。
//! 2. **コピースタンプ（`Clone`）**：相対ベクトル `delta` からの書込前スナップショット純整数バイリニア＋
//!    `cov * flow` 逐次ビルドアップ合成（整数 15 モード）。純整数・`Numeric::Exact`。
//! 3. **修復（`Heal`）**：動的深さ V-cycle 純 `f64` 四則 Poisson Seamless Cloning（[`crate::paint::heal`]）。
//!    非ストリーミング単一確定、`Numeric::Float`。
//! 4. **覆い焼き・焼き込み（`DodgeBurn`）**：3 帯域（シャドウ／中間調／ハイライト）純整数 16 ビット正規化。`Numeric::Exact`。
//! 5. **スポンジ（`Sponge`）**：RGB 形式専用、Rec.709 整数輝度に対する `i64` ゼロ方向切り捨て彩度増減。`Numeric::Exact`。
//! 6. **ぼかし・シャープのブラシ（`BlurSharpen`）**：書込前スナップショット `(w_dab+4)×(h_dab+4)` の
//!    分離 5×5 純整数ガウスカーネル `[1, 4, 6, 4, 1]/16`（乗算済み安全）。`Numeric::Exact`。

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::geom::{IPoint, fixed_coord_ok};
use crate::imaging::blend_w3c::{SoftBlendMode, composite_over_gray_int, composite_over_int};
use crate::imaging::pixels;
use crate::monitor::Monitor;
use crate::paint::FixedPointList;
use crate::paint::heal;
use crate::paint::points::MAX_PATH_VERTICES;
use crate::paint::soft_brush::{SoftBrush, dab_coverage, dab_step, for_each_dab, soft_stroke_work};
use crate::value::{PixelFormat, Raster, TILE};

/// 修復ブラシのガイダンス取得モード（docs/editing.md §23.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(
    tag = "mode",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum HealMode {
    /// Ω 外接矩形と重ならない最小近傍 8 方位から透明除外・境界帯 4px SSD 最小を決定論選択（全不可時は純 Laplace）。
    Spot,
    /// 明示ソース相対ベクトル `delta`（`1/256 px` 固定小数点、移動シフト対象外）。
    Source {
        /// ソースへの相対ベクトル `S - D`（`1/256 px`）。
        delta: IPoint,
    },
}

// serde の内部タグ enum は unit variant に対する `deny_unknown_fields` を無視するため、
// 空構造体 variant 経由でデシリアライズして `{"mode":"spot","extra":1}` を確実に拒否する。
impl<'de> Deserialize<'de> for HealMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(
            tag = "mode",
            rename_all = "camelCase",
            rename_all_fields = "camelCase",
            deny_unknown_fields
        )]
        enum Raw {
            Spot {},
            Source { delta: IPoint },
        }
        match Raw::deserialize(deserializer)? {
            Raw::Spot {} => Ok(Self::Spot),
            Raw::Source { delta } => Ok(Self::Source { delta }),
        }
    }
}

/// 覆い焼き・焼き込みの種別（docs/editing.md §23.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DodgeBurnKind {
    /// 覆い焼き（明るくする）。
    Dodge,
    /// 焼き込み（暗くする）。
    Burn,
}

/// 覆い焼き・焼き込みの対象トーン帯域（docs/editing.md §23.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToneRange {
    /// シャドウ帯域（$w = (M - Y)^2 / M$）。
    Shadows,
    /// 中間調帯域（$w = 4 Y (M - Y) / M$）。
    Midtones,
    /// ハイライト帯域（$w = Y^2 / M$）。
    Highlights,
}

/// スポンジの種別（docs/editing.md §23.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpongeMode {
    /// 彩度を上げる。
    Saturate,
    /// 彩度を下げる。
    Desaturate,
}

/// ぼかし・シャープのブラシの種別（docs/editing.md §23.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BlurSharpenKind {
    /// ぼかし（5×5 分離ガウス）。
    Blur,
    /// シャープ（アンシャープマスク相当）。
    Sharpen,
}

/// 下の画素を読む修正ツール 6 種（docs/editing.md §23.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "tool",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum RetouchKind {
    /// 指先（状態なし位置間ピックアップ Model S1）。
    Smudge {
        /// 強さ（`1..=100` %）。
        strength: u8,
    },
    /// コピースタンプ（相対ベクトル `delta` からの逐次 `flow` ビルドアップ）。
    Clone {
        /// ソースへの相対ベクトル `S - D`（`1/256 px` 固定小数点、移動シフト対象外）。
        delta: IPoint,
        /// 流量（`1..=100` %）。
        flow: u8,
        /// 合成モード（純整数 15 モード）。
        blend: SoftBlendMode,
    },
    /// 修復（動的深さ V-cycle 純 `f64` 四則 Poisson Seamless Cloning）。
    Heal {
        /// スポット自動探索またはソース指定。
        mode: HealMode,
    },
    /// 覆い焼き・焼き込み（純整数 3 帯域）。
    DodgeBurn {
        /// 覆い焼きまたは焼き込み。
        kind: DodgeBurnKind,
        /// 対象トーン帯域。
        range: ToneRange,
        /// 露光量（`1..=100` %）。
        exposure: u8,
    },
    /// スポンジ（RGB 形式専用、Rec.709 整数輝度に対する彩度増減）。
    Sponge {
        /// 彩度を上げる／下げる。
        mode: SpongeMode,
        /// 流量（`1..=100` %）。
        flow: u8,
    },
    /// ぼかし・シャープのブラシ（書込前スナップショット 5×5 分離ガウス）。
    BlurSharpen {
        /// ぼかしまたはシャープ。
        kind: BlurSharpenKind,
        /// 強さ（`1..=100` %）。
        strength: u8,
    },
}

impl RetouchKind {
    /// 非局所（他画素を参照する）修正か（`Reach::Global`・`param_change` 末尾保守拡大の判定に使う）。
    #[inline]
    pub const fn is_non_local(self) -> bool {
        matches!(
            self,
            Self::Smudge { .. } | Self::Clone { .. } | Self::Heal { .. } | Self::BlurSharpen { .. }
        )
    }

    /// 浮動小数演算を含むか（`Heal` のみ `true`、他 5 種は純整数）。
    #[inline]
    pub const fn uses_float(self) -> bool {
        matches!(self, Self::Heal { .. })
    }
}

/// `PaintAction::Retouch` の厳密な引数・画素形式検証（推論時・直接呼出の単一正本。docs/editing.md §23.4）。
#[allow(clippy::too_many_arguments)]
pub fn check_retouch(
    fmt: PixelFormat,
    kind: RetouchKind,
    brush: SoftBrush,
    points: &FixedPointList,
    carry_rem: u32,
    skip_first: bool,
    prev_dab: Option<IPoint>,
) -> Result<(), String> {
    check_retouch_slice(fmt, kind, brush, &points.0, carry_rem, skip_first, prev_dab)
}

#[allow(clippy::too_many_arguments)]
fn check_retouch_slice(
    fmt: PixelFormat,
    kind: RetouchKind,
    brush: SoftBrush,
    points: &[IPoint],
    carry_rem: u32,
    skip_first: bool,
    prev_dab: Option<IPoint>,
) -> Result<(), String> {
    if fmt == PixelFormat::Indexed8 {
        return Err(
            "パレットの画像（Indexed8）では修正ツールを使えません（先に RGBA8 等へ変換してください）"
                .into(),
        );
    }
    brush.check()?;
    if points.is_empty() {
        return Err("修正ストロークに点がありません".into());
    }
    if points.len() > MAX_PATH_VERTICES {
        return Err(format!("点の数が上限（{MAX_PATH_VERTICES}）を超えています"));
    }
    if points
        .iter()
        .any(|p| !fixed_coord_ok(p.x) || !fixed_coord_ok(p.y))
    {
        return Err("点の座標が範囲の外です（±2^31 · 256 まで）".into());
    }

    let step = dab_step(brush);
    if u64::from(carry_rem) >= step {
        return Err(format!(
            "carryRem（{carry_rem}）はダブ間隔（{step}）未満にしてください"
        ));
    }

    if !skip_first {
        if carry_rem != 0 {
            return Err("先頭チャンク（skipFirst: false）では carryRem は 0 にしてください".into());
        }
        if prev_dab.is_some() {
            return Err("先頭チャンク（skipFirst: false）では prevDab を指定できません".into());
        }
    } else {
        match kind {
            RetouchKind::Smudge { .. } => {
                let Some(pd) = prev_dab else {
                    return Err(
                        "指先（Smudge）の継続チャンク（skipFirst: true）には prevDab が必須です"
                            .into(),
                    );
                };
                if !fixed_coord_ok(pd.x) || !fixed_coord_ok(pd.y) {
                    return Err("prevDab の座標が範囲の外です（±2^31 · 256 まで）".into());
                }
            }
            RetouchKind::Heal { .. } => {
                return Err(
                    "修復ブラシ（Heal）は非ストリーミングのため skipFirst: true を指定できません"
                        .into(),
                );
            }
            RetouchKind::Clone { .. }
            | RetouchKind::DodgeBurn { .. }
            | RetouchKind::Sponge { .. }
            | RetouchKind::BlurSharpen { .. } => {
                if prev_dab.is_some() {
                    return Err("prevDab は指先（Smudge）の継続チャンク専用です".into());
                }
            }
        }
    }

    match kind {
        RetouchKind::Smudge { strength } => {
            if strength == 0 || strength > 100 {
                return Err("指先の強さは 1〜100 の範囲で指定してください".into());
            }
        }
        RetouchKind::Clone { delta, flow, .. } => {
            if !fixed_coord_ok(delta.x) || !fixed_coord_ok(delta.y) {
                return Err("コピースタンプの相対ベクトル delta が範囲の外です".into());
            }
            if flow == 0 || flow > 100 {
                return Err("コピースタンプの流量は 1〜100 の範囲で指定してください".into());
            }
        }
        RetouchKind::Heal { mode } => {
            if let HealMode::Source { delta } = mode
                && (!fixed_coord_ok(delta.x) || !fixed_coord_ok(delta.y))
            {
                return Err("修復ブラシのソース相対ベクトル delta が範囲の外です".into());
            }
        }
        RetouchKind::DodgeBurn { exposure, .. } => {
            if exposure == 0 || exposure > 100 {
                return Err("露光量は 1〜100 の範囲で指定してください".into());
            }
        }
        RetouchKind::Sponge { flow, .. } => {
            if matches!(
                fmt,
                PixelFormat::Gray8
                    | PixelFormat::Gray16
                    | PixelFormat::GrayA8
                    | PixelFormat::GrayA16
            ) {
                return Err("グレーの画像ではスポンジを使えません".into());
            }
            if flow == 0 || flow > 100 {
                return Err("スポンジの流量は 1〜100 の範囲で指定してください".into());
            }
        }
        RetouchKind::BlurSharpen { strength, .. } => {
            if strength == 0 || strength > 100 {
                return Err("ぼかし・シャープの強さは 1〜100 の範囲で指定してください".into());
            }
        }
    }
    Ok(())
}

/// 修正 1 動作の計算コスト見積もり（`MAX_PAINT_WORK` で検査）。
pub fn retouch_work(kind: RetouchKind, brush: SoftBrush, points: &[IPoint], w: u64, h: u64) -> u64 {
    match kind {
        RetouchKind::Heal { .. } => heal::heal_work(points, brush, w, h),
        RetouchKind::BlurSharpen { .. } => soft_stroke_work(points, brush, w, h).saturating_mul(2),
        RetouchKind::Smudge { .. }
        | RetouchKind::Clone { .. }
        | RetouchKind::DodgeBurn { .. }
        | RetouchKind::Sponge { .. } => soft_stroke_work(points, brush, w, h),
    }
}

/// 修正 1 動作の作業領域見積もり（E25・実確保量を必ず上回る保守値）。
pub fn retouch_work_bytes(
    kind: RetouchKind,
    brush: SoftBrush,
    points: &[IPoint],
    w: u64,
    h: u64,
) -> u64 {
    const POINT_BYTES: u64 = 16;
    let pts_bytes = (points.len() as u64).saturating_mul(POINT_BYTES);
    match kind {
        RetouchKind::Heal { .. } => heal::heal_work_bytes(points, brush, w, h),
        RetouchKind::Smudge { .. } | RetouchKind::Clone { .. } => {
            let side = u64::from(brush.size).saturating_add(3);
            let snap = side.saturating_mul(side).saturating_mul(8);
            // `touched_tiles: BTreeSet<(u32, u32)>`（再圧縮対象タイル集合）の上限を保守計上
            let tiles_x = w.div_ceil(u64::from(TILE));
            let tiles_y = h.div_ceil(u64::from(TILE));
            let touched_bytes = tiles_x
                .saturating_mul(tiles_y)
                .saturating_mul(32)
                .saturating_add(256);
            snap.saturating_add(touched_bytes).saturating_add(pts_bytes)
        }
        RetouchKind::BlurSharpen { .. } => {
            let side_pad = u64::from(brush.size).saturating_add(6);
            let side = u64::from(brush.size).saturating_add(2);
            let snap = side_pad.saturating_mul(side_pad).saturating_mul(8);
            let h_ring = side.saturating_mul(5).saturating_mul(32);
            snap.saturating_add(h_ring).saturating_add(pts_bytes)
        }
        RetouchKind::DodgeBurn { .. } | RetouchKind::Sponge { .. } => pts_bytes,
    }
}

#[inline]
fn percent_u16(pct: u8) -> u64 {
    (u64::from(pct) * 65_535 + 50) / 100
}

#[inline]
fn read_raw_native(fmt: PixelFormat, raw: &[u8]) -> [u16; 4] {
    match fmt {
        PixelFormat::Rgba8 => [
            u16::from(raw[0]),
            u16::from(raw[1]),
            u16::from(raw[2]),
            u16::from(raw[3]),
        ],
        PixelFormat::Rgb8 => [u16::from(raw[0]), u16::from(raw[1]), u16::from(raw[2]), 255],
        PixelFormat::GrayA8 => {
            let g = u16::from(raw[0]);
            [g, g, g, u16::from(raw[1])]
        }
        PixelFormat::Gray8 => {
            let g = u16::from(raw[0]);
            [g, g, g, 255]
        }
        PixelFormat::Rgba16 => [
            u16::from_le_bytes([raw[0], raw[1]]),
            u16::from_le_bytes([raw[2], raw[3]]),
            u16::from_le_bytes([raw[4], raw[5]]),
            u16::from_le_bytes([raw[6], raw[7]]),
        ],
        PixelFormat::Rgb16 => [
            u16::from_le_bytes([raw[0], raw[1]]),
            u16::from_le_bytes([raw[2], raw[3]]),
            u16::from_le_bytes([raw[4], raw[5]]),
            65_535,
        ],
        PixelFormat::GrayA16 => {
            let g = u16::from_le_bytes([raw[0], raw[1]]);
            let a = u16::from_le_bytes([raw[2], raw[3]]);
            [g, g, g, a]
        }
        PixelFormat::Gray16 => {
            let g = u16::from_le_bytes([raw[0], raw[1]]);
            [g, g, g, 65_535]
        }
        PixelFormat::Indexed8 => [0, 0, 0, 0],
    }
}

#[inline]
fn write_raw_native(fmt: PixelFormat, dst: &mut [u8], px: [u16; 4]) {
    match fmt {
        PixelFormat::Rgba8 => {
            if px[3] == 0 {
                dst[0..4].fill(0);
            } else {
                dst[0] = px[0] as u8;
                dst[1] = px[1] as u8;
                dst[2] = px[2] as u8;
                dst[3] = px[3] as u8;
            }
        }
        PixelFormat::Rgb8 => {
            dst[0] = px[0] as u8;
            dst[1] = px[1] as u8;
            dst[2] = px[2] as u8;
        }
        PixelFormat::GrayA8 => {
            if px[3] == 0 {
                dst[0] = 0;
                dst[1] = 0;
            } else {
                dst[0] = px[0] as u8;
                dst[1] = px[3] as u8;
            }
        }
        PixelFormat::Gray8 => {
            dst[0] = px[0] as u8;
        }
        PixelFormat::Rgba16 => {
            if px[3] == 0 {
                dst[0..8].fill(0);
            } else {
                dst[0..2].copy_from_slice(&px[0].to_le_bytes());
                dst[2..4].copy_from_slice(&px[1].to_le_bytes());
                dst[4..6].copy_from_slice(&px[2].to_le_bytes());
                dst[6..8].copy_from_slice(&px[3].to_le_bytes());
            }
        }
        PixelFormat::Rgb16 => {
            dst[0..2].copy_from_slice(&px[0].to_le_bytes());
            dst[2..4].copy_from_slice(&px[1].to_le_bytes());
            dst[4..6].copy_from_slice(&px[2].to_le_bytes());
        }
        PixelFormat::GrayA16 => {
            if px[3] == 0 {
                dst[0..4].fill(0);
            } else {
                dst[0..2].copy_from_slice(&px[0].to_le_bytes());
                dst[2..4].copy_from_slice(&px[3].to_le_bytes());
            }
        }
        PixelFormat::Gray16 => {
            dst[0..2].copy_from_slice(&px[0].to_le_bytes());
        }
        PixelFormat::Indexed8 => {}
    }
}

/// ラスタの矩形 `[x0..x0+w) × [y0..y0+h)`（すべて画像内）をネイティブ `[u16; 4]` バッファへタイル単位で読み込む。
fn read_rect_native(
    px: &Raster,
    fmt: PixelFormat,
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    buf: &mut Vec<[u16; 4]>,
) -> Result<(), EngineError> {
    let need = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| EngineError::Limit("スナップショット領域が大きすぎます".into()))?;
    buf.clear();
    if buf.capacity() < need {
        buf.try_reserve_exact(need - buf.capacity())
            .map_err(|_| EngineError::Limit("修正ブラシの作業領域を確保できません".into()))?;
    }
    let zero_px = if fmt.has_alpha() {
        [0u16, 0, 0, 0]
    } else {
        [0u16, 0, 0, pixels::channel_max(fmt) as u16]
    };
    buf.resize(need, zero_px);
    if w == 0 || h == 0 {
        return Ok(());
    }

    let bpp = px.bpp();
    let tx0 = x0 / TILE;
    let tx1 = (x0 + w - 1) / TILE;
    let ty0 = y0 / TILE;
    let ty1 = (y0 + h - 1) / TILE;

    for ty in ty0..=ty1 {
        let tr_y = ty * TILE;
        let tr_h = TILE.min(px.height() - tr_y);
        let ry0 = y0.max(tr_y);
        let ry1 = (y0 + h - 1).min(tr_y + tr_h - 1);
        for tx in tx0..=tx1 {
            if px.is_zero_tile(tx, ty) {
                continue;
            }
            let tile = px.tile(tx, ty);
            let tr_x = tx * TILE;
            let tr_w = TILE.min(px.width() - tr_x);
            let rx0 = x0.max(tr_x);
            let rx1 = (x0 + w - 1).min(tr_x + tr_w - 1);
            for py in ry0..=ry1 {
                let trow = (py - tr_y) as usize * tr_w as usize;
                let brow = (py - y0) as usize * w as usize;
                for pxx in rx0..=rx1 {
                    let off = (trow + (pxx - tr_x) as usize) * bpp;
                    buf[brow + (pxx - x0) as usize] = read_raw_native(fmt, &tile[off..off + bpp]);
                }
            }
        }
    }
    Ok(())
}

/// ラスタの任意矩形 `[x0..x0+w) × [y0..y0+h)` を画像端クランプでネイティブ `[u16; 4]` バッファへ読み込む（ぼかし・シャープ用）。
fn read_rect_clamped(
    px: &Raster,
    fmt: PixelFormat,
    x0: i64,
    y0: i64,
    w: usize,
    h: usize,
    buf: &mut Vec<[u16; 4]>,
) -> Result<(), EngineError> {
    let need = w
        .checked_mul(h)
        .ok_or_else(|| EngineError::Limit("スナップショット領域が大きすぎます".into()))?;
    buf.clear();
    if buf.capacity() < need {
        buf.try_reserve_exact(need - buf.capacity())
            .map_err(|_| EngineError::Limit("修正ブラシの作業領域を確保できません".into()))?;
    }
    buf.resize(need, [0; 4]);
    let img_w = i64::from(px.width());
    let img_h = i64::from(px.height());

    for ry in 0..h {
        let sy = (y0 + ry as i64).clamp(0, img_h - 1) as u32;
        let row = ry * w;
        for rx in 0..w {
            let sx = (x0 + rx as i64).clamp(0, img_w - 1) as u32;
            buf[row + rx] = px
                .pixel(sx, sy)
                .map_or([0; 4], |raw| read_raw_native(fmt, raw));
        }
    }
    Ok(())
}

/// スナップショット矩形 `[snap_x0..snap_x0+snap_w) × [snap_y0..snap_y0+snap_h)` から
/// ローカル `1/256 px` 座標 `(sx_fx, sy_fx)` を純整数・乗算済み安全バイリニア補間でサンプルする。
#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_bilinear_premul(
    snap: &[[u16; 4]],
    snap_x0: i64,
    snap_y0: i64,
    snap_w: usize,
    snap_h: usize,
    img_w: i64,
    img_h: i64,
    sx_fx: i128,
    sy_fx: i128,
) -> [u16; 4] {
    let u = sx_fx - 128;
    let v = sy_fx - 128;
    let ix0_raw = u.div_euclid(256);
    let iy0_raw = v.div_euclid(256);
    let fx = u.rem_euclid(256) as u64;
    let fy = v.rem_euclid(256) as u64;

    let max_x = i128::from(img_w - 1);
    let max_y = i128::from(img_h - 1);
    let sx0 = (ix0_raw.clamp(0, max_x) as i64 - snap_x0).clamp(0, snap_w as i64 - 1) as usize;
    let sx1 = ((ix0_raw + 1).clamp(0, max_x) as i64 - snap_x0).clamp(0, snap_w as i64 - 1) as usize;
    let sy0 = (iy0_raw.clamp(0, max_y) as i64 - snap_y0).clamp(0, snap_h as i64 - 1) as usize;
    let sy1 = ((iy0_raw + 1).clamp(0, max_y) as i64 - snap_y0).clamp(0, snap_h as i64 - 1) as usize;

    let c00 = snap[sy0 * snap_w + sx0];
    if fx == 0 && fy == 0 {
        return c00;
    }
    let c10 = snap[sy0 * snap_w + sx1];
    let c01 = snap[sy1 * snap_w + sx0];
    let c11 = snap[sy1 * snap_w + sx1];

    let w00 = (256 - fx) * (256 - fy);
    let w10 = fx * (256 - fy);
    let w01 = (256 - fx) * fy;
    let w11 = fx * fy;

    let a00 = u64::from(c00[3]);
    let a10 = u64::from(c10[3]);
    let a01 = u64::from(c01[3]);
    let a11 = u64::from(c11[3]);

    let a_num = w00 * a00 + w10 * a10 + w01 * a01 + w11 * a11;
    let a_out = (a_num + 32_768) / 65_536;
    if a_out == 0 {
        return [0, 0, 0, 0];
    }
    let half = a_num / 2;
    let mut out = [0u16; 4];
    for ch in 0..3 {
        let pm = w00 * a00 * u64::from(c00[ch])
            + w10 * a10 * u64::from(c10[ch])
            + w01 * a01 * u64::from(c01[ch])
            + w11 * a11 * u64::from(c11[ch]);
        out[ch] = ((pm + half) / a_num) as u16;
    }
    out[3] = a_out as u16;
    out
}

/// 1 ダブのローカル画素外接矩形 `[x0..=x1] × [y0..=y1]`（画像内に収まる部分）を求める。
#[inline]
fn dab_local_rect(
    lcx: i128,
    lcy: i128,
    r_out_i128: i128,
    width: u32,
    height: u32,
) -> Option<(u32, u32, u32, u32)> {
    let px_min = (lcx - r_out_i128 - 128).div_euclid(256) + 1;
    let px_max = (lcx + r_out_i128 - 129).div_euclid(256);
    let py_min = (lcy - r_out_i128 - 128).div_euclid(256) + 1;
    let py_max = (lcy + r_out_i128 - 129).div_euclid(256);
    let w_i = i128::from(width);
    let h_i = i128::from(height);
    if px_max < 0 || py_max < 0 || px_min >= w_i || py_min >= h_i {
        return None;
    }
    Some((
        px_min.max(0) as u32,
        px_max.min(w_i - 1) as u32,
        py_min.max(0) as u32,
        py_max.min(h_i - 1) as u32,
    ))
}

/// 指先（Model S1：状態なし位置間ピックアップ）1 動作を適用する。
#[allow(clippy::too_many_arguments)]
fn apply_smudge(
    px: &mut Raster,
    offset: IPoint,
    strength: u8,
    brush: SoftBrush,
    points: &[IPoint],
    carry_rem: u32,
    skip_first: bool,
    prev_dab: Option<IPoint>,
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    let fmt = px.format();
    let width = px.width();
    let height = px.height();
    let img_w = i64::from(width);
    let img_h = i64::from(height);
    let bpp = px.bpp();
    let (r_in, r_out, span) = brush.radii();
    let r_out_i128 = i128::from(r_out);
    let step = dab_step(brush);
    let s16 = percent_u16(strength);
    let off_fx = i128::from(offset.x) * 256;
    let off_fy = i128::from(offset.y) * 256;

    let mut prev: Option<IPoint> = if skip_first { prev_dab } else { None };
    let mut snap_buf: Vec<[u16; 4]> = Vec::new();
    let mut touched_tiles: BTreeSet<(u32, u32)> = BTreeSet::new();

    for_each_dab(points, step, carry_rem, skip_first, mon, |center| {
        let Some(prev_c) = prev else {
            // `!skip_first` のダブ 0：基準中心のみ記憶して無書込
            prev = Some(center);
            return Ok(());
        };
        prev = Some(center);
        let shift_x = i128::from(center.x) - i128::from(prev_c.x);
        let shift_y = i128::from(center.y) - i128::from(prev_c.y);
        if shift_x == 0 && shift_y == 0 {
            return Ok(());
        }
        let lcx = i128::from(center.x) - off_fx;
        let lcy = i128::from(center.y) - off_fy;
        let Some((x0, x1, y0, y1)) = dab_local_rect(lcx, lcy, r_out_i128, width, height) else {
            return Ok(());
        };

        // 書込前スナップショット矩形（このダブが参照する全バイリニアタップを覆う）
        let max_x = i128::from(img_w - 1);
        let max_y = i128::from(img_h - 1);
        let sx0 = (i128::from(x0) * 256 - shift_x)
            .div_euclid(256)
            .clamp(0, max_x) as u32;
        let sx1 = ((i128::from(x1) * 256 - shift_x).div_euclid(256) + 1).clamp(0, max_x) as u32;
        let sy0 = (i128::from(y0) * 256 - shift_y)
            .div_euclid(256)
            .clamp(0, max_y) as u32;
        let sy1 = ((i128::from(y1) * 256 - shift_y).div_euclid(256) + 1).clamp(0, max_y) as u32;
        let sw = sx1 - sx0 + 1;
        let sh = sy1 - sy0 + 1;
        read_rect_native(px, fmt, sx0, sy0, sw, sh, &mut snap_buf)?;

        let tx0 = x0 / TILE;
        let tx1 = x1 / TILE;
        let ty0 = y0 / TILE;
        let ty1 = y1 / TILE;

        for ty in ty0..=ty1 {
            let tr_y = ty * TILE;
            let tr_h = TILE.min(height - tr_y);
            let ly0 = y0.max(tr_y);
            let ly1 = y1.min(tr_y + tr_h - 1);
            for tx in tx0..=tx1 {
                let tr_x = tx * TILE;
                let tr_w = TILE.min(width - tr_x);
                let lx0 = x0.max(tr_x);
                let lx1 = x1.min(tr_x + tr_w - 1);
                let tile = px.try_tile_mut(tx, ty)?;
                touched_tiles.insert((tx, ty));
                for py in ly0..=ly1 {
                    let dy = (i128::from(py) * 256 + 128).abs_diff(lcy) as u64;
                    let sy_fx = i128::from(py) * 256 + 128 - shift_y;
                    let trow = (py - tr_y) as usize * tr_w as usize;
                    for pxx in lx0..=lx1 {
                        let dx = (i128::from(pxx) * 256 + 128).abs_diff(lcx) as u64;
                        let cov = dab_coverage(brush.shape, dx, dy, r_in, r_out, span);
                        if cov == 0 {
                            continue;
                        }
                        let t16 = (u64::from(cov) * s16 + 32_767) / 65_535;
                        if t16 == 0 {
                            continue;
                        }
                        let sx_fx = i128::from(pxx) * 256 + 128 - shift_x;
                        let src = sample_bilinear_premul(
                            &snap_buf,
                            i64::from(sx0),
                            i64::from(sy0),
                            sw as usize,
                            sh as usize,
                            img_w,
                            img_h,
                            sx_fx,
                            sy_fx,
                        );
                        let off = (trow + (pxx - tr_x) as usize) * bpp;
                        let dst = read_raw_native(fmt, &tile[off..off + bpp]);
                        let w0 = 65_535 - t16;
                        let w1 = t16;
                        let a_d = u64::from(dst[3]);
                        let a_s = u64::from(src[3]);
                        let a_num = a_d * w0 + a_s * w1;
                        let a_out = (a_num + 32_767) / 65_535;
                        if a_out == 0 {
                            write_raw_native(fmt, &mut tile[off..off + bpp], [0, 0, 0, 0]);
                            continue;
                        }
                        let half = a_num / 2;
                        let mut out = [0u16; 4];
                        for ch in 0..3 {
                            let pm = u64::from(dst[ch]) * a_d * w0 + u64::from(src[ch]) * a_s * w1;
                            out[ch] = ((pm + half) / a_num) as u16;
                        }
                        out[3] = a_out as u16;
                        write_raw_native(fmt, &mut tile[off..off + bpp], out);
                    }
                }
            }
        }
        Ok(())
    })?;

    for (tx, ty) in touched_tiles {
        px.compact_tile(tx, ty);
    }
    Ok(())
}

/// コピースタンプ 1 動作を適用する（ダブごと書込前スナップショット＋逐次 `cov * flow` ビルドアップ）。
#[allow(clippy::too_many_arguments)]
fn apply_clone(
    px: &mut Raster,
    offset: IPoint,
    delta: IPoint,
    flow: u8,
    blend: SoftBlendMode,
    brush: SoftBrush,
    points: &[IPoint],
    carry_rem: u32,
    skip_first: bool,
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    let fmt = px.format();
    let width = px.width();
    let height = px.height();
    let img_w = i64::from(width);
    let img_h = i64::from(height);
    let img_w_fx = i128::from(width) * 256;
    let img_h_fx = i128::from(height) * 256;
    let bpp = px.bpp();
    let is_16 = pixels::is_16(fmt);
    let is_gray = matches!(
        fmt,
        PixelFormat::Gray8 | PixelFormat::Gray16 | PixelFormat::GrayA8 | PixelFormat::GrayA16
    );
    let ch_max = pixels::channel_max(fmt);
    let (r_in, r_out, span) = brush.radii();
    let r_out_i128 = i128::from(r_out);
    let step = dab_step(brush);
    let f16 = percent_u16(flow);
    let off_fx = i128::from(offset.x) * 256;
    let off_fy = i128::from(offset.y) * 256;
    let dx_fx = i128::from(delta.x);
    let dy_fx = i128::from(delta.y);

    let mut snap_buf: Vec<[u16; 4]> = Vec::new();
    let mut touched_tiles: BTreeSet<(u32, u32)> = BTreeSet::new();

    for_each_dab(points, step, carry_rem, skip_first, mon, |center| {
        let lcx = i128::from(center.x) - off_fx;
        let lcy = i128::from(center.y) - off_fy;
        let Some((x0, x1, y0, y1)) = dab_local_rect(lcx, lcy, r_out_i128, width, height) else {
            return Ok(());
        };

        // ソース領域全体が画像外なら即スキップ（無描画）
        let src_fx_min = i128::from(x0) * 256 + 128 + dx_fx;
        let src_fx_max = i128::from(x1) * 256 + 128 + dx_fx;
        let src_fy_min = i128::from(y0) * 256 + 128 + dy_fx;
        let src_fy_max = i128::from(y1) * 256 + 128 + dy_fx;
        if src_fx_max < 0 || src_fx_min >= img_w_fx || src_fy_max < 0 || src_fy_min >= img_h_fx {
            return Ok(());
        }

        let max_x = i128::from(img_w - 1);
        let max_y = i128::from(img_h - 1);
        let sx0 = (i128::from(x0) * 256 + dx_fx)
            .div_euclid(256)
            .clamp(0, max_x) as u32;
        let sx1 = ((i128::from(x1) * 256 + dx_fx).div_euclid(256) + 1).clamp(0, max_x) as u32;
        let sy0 = (i128::from(y0) * 256 + dy_fx)
            .div_euclid(256)
            .clamp(0, max_y) as u32;
        let sy1 = ((i128::from(y1) * 256 + dy_fx).div_euclid(256) + 1).clamp(0, max_y) as u32;
        let sw = sx1 - sx0 + 1;
        let sh = sy1 - sy0 + 1;
        read_rect_native(px, fmt, sx0, sy0, sw, sh, &mut snap_buf)?;

        let tx0 = x0 / TILE;
        let tx1 = x1 / TILE;
        let ty0 = y0 / TILE;
        let ty1 = y1 / TILE;

        for ty in ty0..=ty1 {
            let tr_y = ty * TILE;
            let tr_h = TILE.min(height - tr_y);
            let ly0 = y0.max(tr_y);
            let ly1 = y1.min(tr_y + tr_h - 1);
            for tx in tx0..=tx1 {
                let tr_x = tx * TILE;
                let tr_w = TILE.min(width - tr_x);
                let lx0 = x0.max(tr_x);
                let lx1 = x1.min(tr_x + tr_w - 1);
                let tile = px.try_tile_mut(tx, ty)?;
                touched_tiles.insert((tx, ty));
                for py in ly0..=ly1 {
                    let sy_fx = i128::from(py) * 256 + 128 + dy_fx;
                    if sy_fx < 0 || sy_fx >= img_h_fx {
                        continue;
                    }
                    let dy = (i128::from(py) * 256 + 128).abs_diff(lcy) as u64;
                    let trow = (py - tr_y) as usize * tr_w as usize;
                    for pxx in lx0..=lx1 {
                        let sx_fx = i128::from(pxx) * 256 + 128 + dx_fx;
                        if sx_fx < 0 || sx_fx >= img_w_fx {
                            continue;
                        }
                        let dx = (i128::from(pxx) * 256 + 128).abs_diff(lcx) as u64;
                        let cov = dab_coverage(brush.shape, dx, dy, r_in, r_out, span);
                        if cov == 0 {
                            continue;
                        }
                        let a_dab_16 = (u64::from(cov) * f16 + 32_767) / 65_535;
                        if a_dab_16 == 0 {
                            continue;
                        }
                        let src = sample_bilinear_premul(
                            &snap_buf,
                            i64::from(sx0),
                            i64::from(sy0),
                            sw as usize,
                            sh as usize,
                            img_w,
                            img_h,
                            sx_fx,
                            sy_fx,
                        );
                        if src[3] == 0 {
                            continue;
                        }
                        let a_eff = if is_16 {
                            (u64::from(src[3]) * a_dab_16 + 32_767) / 65_535
                        } else {
                            let sa16 = u64::from(src[3]) * 257;
                            let ae16 = (sa16 * a_dab_16 + 32_767) / 65_535;
                            (ae16 + 128) / 257
                        };
                        if a_eff == 0 {
                            continue;
                        }
                        let off = (trow + (pxx - tr_x) as usize) * bpp;
                        let dst = read_raw_native(fmt, &tile[off..off + bpp]);
                        let out = if is_gray {
                            let res = composite_over_gray_int(
                                blend,
                                u32::from(dst[0]),
                                u32::from(dst[3]),
                                u32::from(src[0]),
                                a_eff,
                                u64::from(ch_max),
                            );
                            [res[0] as u16, res[0] as u16, res[0] as u16, res[1] as u16]
                        } else {
                            let res = composite_over_int(
                                blend,
                                [
                                    u32::from(dst[0]),
                                    u32::from(dst[1]),
                                    u32::from(dst[2]),
                                    u32::from(dst[3]),
                                ],
                                [u32::from(src[0]), u32::from(src[1]), u32::from(src[2])],
                                a_eff,
                                u64::from(ch_max),
                            );
                            [res[0] as u16, res[1] as u16, res[2] as u16, res[3] as u16]
                        };
                        write_raw_native(fmt, &mut tile[off..off + bpp], out);
                    }
                }
            }
        }
        Ok(())
    })?;

    for (tx, ty) in touched_tiles {
        px.compact_tile(tx, ty);
    }
    Ok(())
}

/// 覆い焼き・焼き込み 1 動作を適用する（純整数 16 ビット正規化・3 帯域・アルファ保存）。
#[allow(clippy::too_many_arguments)]
fn apply_dodge_burn(
    px: &mut Raster,
    offset: IPoint,
    kind: DodgeBurnKind,
    range: ToneRange,
    exposure: u8,
    brush: SoftBrush,
    points: &[IPoint],
    carry_rem: u32,
    skip_first: bool,
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    const M: u64 = 65_535;
    const DEN_S: u64 = 4 * M * M;
    let fmt = px.format();
    let width = px.width();
    let height = px.height();
    let bpp = px.bpp();
    let is_16 = pixels::is_16(fmt);
    let is_gray = matches!(
        fmt,
        PixelFormat::Gray8 | PixelFormat::Gray16 | PixelFormat::GrayA8 | PixelFormat::GrayA16
    );
    let has_alpha = fmt.has_alpha();
    let (r_in, r_out, span) = brush.radii();
    let r_out_i128 = i128::from(r_out);
    let step = dab_step(brush);
    let exp16 = percent_u16(exposure);
    let off_fx = i128::from(offset.x) * 256;
    let off_fy = i128::from(offset.y) * 256;

    for_each_dab(points, step, carry_rem, skip_first, mon, |center| {
        let lcx = i128::from(center.x) - off_fx;
        let lcy = i128::from(center.y) - off_fy;
        let Some((x0, x1, y0, y1)) = dab_local_rect(lcx, lcy, r_out_i128, width, height) else {
            return Ok(());
        };
        let tx0 = x0 / TILE;
        let tx1 = x1 / TILE;
        let ty0 = y0 / TILE;
        let ty1 = y1 / TILE;

        for ty in ty0..=ty1 {
            let tr_y = ty * TILE;
            let tr_h = TILE.min(height - tr_y);
            let ly0 = y0.max(tr_y);
            let ly1 = y1.min(tr_y + tr_h - 1);
            for tx in tx0..=tx1 {
                if has_alpha && px.is_zero_tile(tx, ty) {
                    continue;
                }
                let tr_x = tx * TILE;
                let tr_w = TILE.min(width - tr_x);
                let lx0 = x0.max(tr_x);
                let lx1 = x1.min(tr_x + tr_w - 1);
                let tile = px.try_tile_mut(tx, ty)?;
                for py in ly0..=ly1 {
                    let dy = (i128::from(py) * 256 + 128).abs_diff(lcy) as u64;
                    let trow = (py - tr_y) as usize * tr_w as usize;
                    for pxx in lx0..=lx1 {
                        let dx = (i128::from(pxx) * 256 + 128).abs_diff(lcx) as u64;
                        let cov = dab_coverage(brush.shape, dx, dy, r_in, r_out, span);
                        if cov == 0 {
                            continue;
                        }
                        let off = (trow + (pxx - tr_x) as usize) * bpp;
                        let dst = read_raw_native(fmt, &tile[off..off + bpp]);
                        if dst[3] == 0 {
                            continue;
                        }
                        let to16 = |v: u16| {
                            if is_16 {
                                u64::from(v)
                            } else {
                                u64::from(v) * 257
                            }
                        };
                        let from16 = |v: u64| {
                            if is_16 {
                                v as u16
                            } else {
                                ((v + 128) / 257) as u16
                            }
                        };
                        let r = to16(dst[0]);
                        let g = to16(dst[1]);
                        let b = to16(dst[2]);
                        let y = if is_gray {
                            r
                        } else {
                            (2126 * r + 7152 * g + 722 * b + 5000) / 10_000
                        };
                        let w_band = match range {
                            ToneRange::Shadows => (M - y) * (M - y) / M,
                            ToneRange::Midtones => 4 * y * (M - y) / M,
                            ToneRange::Highlights => y * y / M,
                        };
                        let s = u64::from(cov) * exp16 * w_band / DEN_S;
                        if s == 0 {
                            continue;
                        }
                        let adj = |v: u64| match kind {
                            DodgeBurnKind::Dodge => v + (M - v) * s / M,
                            DodgeBurnKind::Burn => v - v * s / M,
                        };
                        let out = if is_gray {
                            let ng = from16(adj(r));
                            [ng, ng, ng, dst[3]]
                        } else {
                            [from16(adj(r)), from16(adj(g)), from16(adj(b)), dst[3]]
                        };
                        write_raw_native(fmt, &mut tile[off..off + bpp], out);
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// スポンジ 1 動作を適用する（RGB 形式専用・Rec.709 整数輝度・`i64` ゼロ方向切り捨て・アルファ保存）。
#[allow(clippy::too_many_arguments)]
fn apply_sponge(
    px: &mut Raster,
    offset: IPoint,
    mode: SpongeMode,
    flow: u8,
    brush: SoftBrush,
    points: &[IPoint],
    carry_rem: u32,
    skip_first: bool,
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    const M: u64 = 65_535;
    const M_I64: i64 = 65_535;
    let fmt = px.format();
    let width = px.width();
    let height = px.height();
    let bpp = px.bpp();
    let is_16 = pixels::is_16(fmt);
    let has_alpha = fmt.has_alpha();
    let (r_in, r_out, span) = brush.radii();
    let r_out_i128 = i128::from(r_out);
    let step = dab_step(brush);
    let f16 = percent_u16(flow);
    let off_fx = i128::from(offset.x) * 256;
    let off_fy = i128::from(offset.y) * 256;

    for_each_dab(points, step, carry_rem, skip_first, mon, |center| {
        let lcx = i128::from(center.x) - off_fx;
        let lcy = i128::from(center.y) - off_fy;
        let Some((x0, x1, y0, y1)) = dab_local_rect(lcx, lcy, r_out_i128, width, height) else {
            return Ok(());
        };
        let tx0 = x0 / TILE;
        let tx1 = x1 / TILE;
        let ty0 = y0 / TILE;
        let ty1 = y1 / TILE;

        for ty in ty0..=ty1 {
            let tr_y = ty * TILE;
            let tr_h = TILE.min(height - tr_y);
            let ly0 = y0.max(tr_y);
            let ly1 = y1.min(tr_y + tr_h - 1);
            for tx in tx0..=tx1 {
                if has_alpha && px.is_zero_tile(tx, ty) {
                    continue;
                }
                let tr_x = tx * TILE;
                let tr_w = TILE.min(width - tr_x);
                let lx0 = x0.max(tr_x);
                let lx1 = x1.min(tr_x + tr_w - 1);
                let tile = px.try_tile_mut(tx, ty)?;
                for py in ly0..=ly1 {
                    let dy = (i128::from(py) * 256 + 128).abs_diff(lcy) as u64;
                    let trow = (py - tr_y) as usize * tr_w as usize;
                    for pxx in lx0..=lx1 {
                        let dx = (i128::from(pxx) * 256 + 128).abs_diff(lcx) as u64;
                        let cov = dab_coverage(brush.shape, dx, dy, r_in, r_out, span);
                        if cov == 0 {
                            continue;
                        }
                        let s = (u64::from(cov) * f16 / (4 * M)) as i64;
                        if s == 0 {
                            continue;
                        }
                        let off = (trow + (pxx - tr_x) as usize) * bpp;
                        let dst = read_raw_native(fmt, &tile[off..off + bpp]);
                        if dst[3] == 0 {
                            continue;
                        }
                        let to16 = |v: u16| {
                            if is_16 {
                                u64::from(v)
                            } else {
                                u64::from(v) * 257
                            }
                        };
                        let from16 = |v: i64| {
                            if is_16 {
                                v as u16
                            } else {
                                ((v as u64 + 128) / 257) as u16
                            }
                        };
                        let r = to16(dst[0]);
                        let g = to16(dst[1]);
                        let b = to16(dst[2]);
                        let y = ((2126 * r + 7152 * g + 722 * b + 5000) / 10_000) as i64;
                        let adj = |c: u64| -> u16 {
                            let ci = c as i64;
                            let next = match mode {
                                SpongeMode::Desaturate => ci + ((y - ci) * s) / M_I64,
                                SpongeMode::Saturate => {
                                    (ci + ((ci - y) * s) / M_I64).clamp(0, M_I64)
                                }
                            };
                            from16(next)
                        };
                        write_raw_native(
                            fmt,
                            &mut tile[off..off + bpp],
                            [adj(r), adj(g), adj(b), dst[3]],
                        );
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// ぼかし・シャープのブラシ 1 動作を適用する（書込前スナップショット 5×5 分離ガウス `[1,4,6,4,1]/16`・アルファ保存）。
#[allow(clippy::too_many_arguments)]
fn apply_blur_sharpen(
    px: &mut Raster,
    offset: IPoint,
    kind: BlurSharpenKind,
    strength: u8,
    brush: SoftBrush,
    points: &[IPoint],
    carry_rem: u32,
    skip_first: bool,
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    let fmt = px.format();
    let width = px.width();
    let height = px.height();
    let bpp = px.bpp();
    let ch_max_i64 = i64::from(pixels::channel_max(fmt));
    let (r_in, r_out, span) = brush.radii();
    let r_out_i128 = i128::from(r_out);
    let step = dab_step(brush);
    let s16 = percent_u16(strength);
    let off_fx = i128::from(offset.x) * 256;
    let off_fy = i128::from(offset.y) * 256;

    let mut snap_buf: Vec<[u16; 4]> = Vec::new();
    let mut h_ring: Vec<[u64; 4]> = Vec::new();

    for_each_dab(points, step, carry_rem, skip_first, mon, |center| {
        let lcx = i128::from(center.x) - off_fx;
        let lcy = i128::from(center.y) - off_fy;
        let Some((x0, x1, y0, y1)) = dab_local_rect(lcx, lcy, r_out_i128, width, height) else {
            return Ok(());
        };
        let bw = (x1 - x0 + 1) as usize;
        let bh = (y1 - y0 + 1) as usize;
        let sw = bw + 4;
        let sh = bh + 4;
        read_rect_clamped(
            px,
            fmt,
            i64::from(x0) - 2,
            i64::from(y0) - 2,
            sw,
            sh,
            &mut snap_buf,
        )?;

        let ring_need = 5 * bw;
        h_ring.clear();
        if h_ring.capacity() < ring_need {
            h_ring
                .try_reserve_exact(ring_need - h_ring.capacity())
                .map_err(|_| {
                    EngineError::Limit("ぼかし・シャープの作業領域を確保できません".into())
                })?;
        }
        h_ring.resize(ring_need, [0; 4]);

        // 水平 5 タップ `[1, 4, 6, 4, 1]` を 1 行ずつ乗算済み和（`[pm_r, pm_g, pm_b, a_sum]`）でリング計算
        let compute_h_row = |srow: usize, dst_slot: usize, h_ring: &mut [[u64; 4]]| {
            const K: [u64; 5] = [1, 4, 6, 4, 1];
            let sbase = srow * sw;
            let dbase = dst_slot * bw;
            for rx in 0..bw {
                let mut acc = [0u64; 4];
                for (k, &wk) in K.iter().enumerate() {
                    let c = snap_buf[sbase + rx + k];
                    let wa = wk * u64::from(c[3]);
                    acc[0] += wa * u64::from(c[0]);
                    acc[1] += wa * u64::from(c[1]);
                    acc[2] += wa * u64::from(c[2]);
                    acc[3] += wa;
                }
                h_ring[dbase + rx] = acc;
            }
        };

        // 最初の 4 行をプリロード（srow = 0..4）
        for r in 0..4 {
            compute_h_row(r, r % 5, &mut h_ring);
        }

        let tx0 = x0 / TILE;
        let tx1 = x1 / TILE;
        let has_alpha = fmt.has_alpha();

        for ry in 0..bh {
            // 新しい水平行 `ry + 4` をリングへ充填
            compute_h_row(ry + 4, (ry + 4) % 5, &mut h_ring);

            let py = y0 + ry as u32;
            let ty = py / TILE;
            let tr_y = ty * TILE;
            let dy = (i128::from(py) * 256 + 128).abs_diff(lcy) as u64;

            let r0 = (ry % 5) * bw;
            let r1 = ((ry + 1) % 5) * bw;
            let r2 = ((ry + 2) % 5) * bw;
            let r3 = ((ry + 3) % 5) * bw;
            let r4 = ((ry + 4) % 5) * bw;

            for tx in tx0..=tx1 {
                if has_alpha && px.is_zero_tile(tx, ty) {
                    continue;
                }
                let tr_x = tx * TILE;
                let tr_w = TILE.min(width - tr_x);
                let lx0 = x0.max(tr_x);
                let lx1 = x1.min(tr_x + tr_w - 1);
                let tile = px.try_tile_mut(tx, ty)?;
                let trow = (py - tr_y) as usize * tr_w as usize;
                for pxx in lx0..=lx1 {
                    let dx = (i128::from(pxx) * 256 + 128).abs_diff(lcx) as u64;
                    let cov = dab_coverage(brush.shape, dx, dy, r_in, r_out, span);
                    if cov == 0 {
                        continue;
                    }
                    let t16 = (u64::from(cov) * s16 + 32_767) / 65_535;
                    if t16 == 0 {
                        continue;
                    }
                    let off = (trow + (pxx - tr_x) as usize) * bpp;
                    let dst = read_raw_native(fmt, &tile[off..off + bpp]);
                    if dst[3] == 0 {
                        continue;
                    }
                    let rx = (pxx - x0) as usize;
                    let a0 = h_ring[r0 + rx];
                    let a1 = h_ring[r1 + rx];
                    let a2 = h_ring[r2 + rx];
                    let a3 = h_ring[r3 + rx];
                    let a4 = h_ring[r4 + rx];
                    let v_a = a0[3] + 4 * a1[3] + 6 * a2[3] + 4 * a3[3] + a4[3];
                    if v_a == 0 {
                        continue;
                    }
                    let half = v_a / 2;
                    let inv = 65_535 - t16;
                    let mut out = [0u16; 4];
                    for ch in 0..3 {
                        let v_pm = a0[ch] + 4 * a1[ch] + 6 * a2[ch] + 4 * a3[ch] + a4[ch];
                        let blur_c = (v_pm + half) / v_a;
                        let d = u64::from(dst[ch]);
                        let target = match kind {
                            BlurSharpenKind::Blur => blur_c,
                            BlurSharpenKind::Sharpen => {
                                (2 * d as i64 - blur_c as i64).clamp(0, ch_max_i64) as u64
                            }
                        };
                        out[ch] = ((d * inv + target * t16 + 32_767) / 65_535) as u16;
                    }
                    out[3] = dst[3];
                    write_raw_native(fmt, &mut tile[off..off + bpp], out);
                }
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// 下の画素を読む修正 1 動作を `Raster` へ適用する（docs/editing.md §23.4）。
#[allow(clippy::too_many_arguments)]
pub fn apply_retouch(
    px: &mut Raster,
    offset: IPoint,
    kind: RetouchKind,
    brush: SoftBrush,
    points: &[IPoint],
    carry_rem: u32,
    skip_first: bool,
    prev_dab: Option<IPoint>,
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    let fmt = px.format();
    if fmt == PixelFormat::Indexed8 {
        return Err(EngineError::Unsupported(
            "パレットの画像では修正ツールを使えません".into(),
        ));
    }
    if px.width() == 0 || px.height() == 0 || points.is_empty() {
        return Ok(());
    }
    // 推論時と同一の単一検証を通し、直接呼出でも全不変条件を保証する
    check_retouch_slice(fmt, kind, brush, points, carry_rem, skip_first, prev_dab)
        .map_err(|m| EngineError::Invalid(crate::ops::util::bad_param("actions", m)))?;
    match kind {
        RetouchKind::Smudge { strength } => apply_smudge(
            px, offset, strength, brush, points, carry_rem, skip_first, prev_dab, mon,
        ),
        RetouchKind::Clone { delta, flow, blend } => apply_clone(
            px, offset, delta, flow, blend, brush, points, carry_rem, skip_first, mon,
        ),
        RetouchKind::Heal { mode } => heal::apply_heal(px, offset, mode, brush, points, mon),
        RetouchKind::DodgeBurn {
            kind: db_kind,
            range,
            exposure,
        } => apply_dodge_burn(
            px, offset, db_kind, range, exposure, brush, points, carry_rem, skip_first, mon,
        ),
        RetouchKind::Sponge { mode, flow } => apply_sponge(
            px, offset, mode, flow, brush, points, carry_rem, skip_first, mon,
        ),
        RetouchKind::BlurSharpen {
            kind: bs_kind,
            strength,
        } => apply_blur_sharpen(
            px, offset, bs_kind, strength, brush, points, carry_rem, skip_first, mon,
        ),
    }
}
