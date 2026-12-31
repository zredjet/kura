//! 柔らかいブラシ・柔らかい消しゴムの純整数規則（M23 段 1。docs/editing.md §23.2・ADR-266）。
//!
//! - 座標系は `1/256 px` 固定小数点（[`crate::paint::FixedPointList`]）。
//! - ダブ配置・形（円／四角）・硬さ smoothstep・疎な `256×256` `u16` 累積マスク `acc`・
//!   不透明度 1 回合成・整数 15 合成モード・柔らかい消しゴムのすべてを純整数（`Numeric::Exact`）で計算し、
//!   フロントエンド `src/lib/paint.ts` と共有テストベクタで 1 ビット完全一致する。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::geom::{IPoint, IRect, div_round_half_even, fixed_coord_ok};
use crate::imaging::blend_w3c::{SoftBlendMode, composite_over_gray_int, composite_over_int};
use crate::imaging::pixels::{self, color_bytes, up8, with_alpha};
use crate::monitor::Monitor;
use crate::paint::points::MAX_PATH_VERTICES;
use crate::paint::stroke::BrushShape;
use crate::paint::{FixedPointList, PaintColor};
use crate::value::{PixelFormat, Raster, TILE};

/// 柔らかいブラシの大きさの最大値（px）。
pub const MAX_SOFT_BRUSH_SIZE: u16 = 512;

/// 柔らかいブラシの間隔の最大値（%）。
pub const MAX_SOFT_BRUSH_SPACING: u16 = 500;

/// 柔らかいブラシのダブ間隔の下限（`1/256 px`、`= 0.25 px`）。
pub const MIN_DAB_STEP: u64 = 64;

/// 柔らかいブラシのツールの種類（docs/editing.md §23.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SoftTool {
    /// 柔らかいブラシ（整数 15 合成モード対応）。
    Brush,
    /// 柔らかい消しゴム（アルファ減衰＋完全透明化画素 `[0, 0, 0, 0]` 正規化）。
    Eraser,
}

/// 柔らかいブラシの形状と間隔の設定（docs/editing.md §23.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SoftBrush {
    /// ブラシの形（円・四角）。
    pub shape: BrushShape,
    /// ブラシの直径（`1..=512` px）。
    pub size: u16,
    /// ブラシの硬さ（`0..=100` %。`100` でも幅 `1.0 px` の滑らかな AA 縁を持つ）。
    pub hardness: u8,
    /// ダブ間隔（`1..=500` %。`size` に対する割合）。
    pub spacing: u16,
}

impl SoftBrush {
    /// ブラシの設定が許容範囲内かを確認する。
    pub fn check(self) -> Result<(), String> {
        if self.size == 0 || self.size > MAX_SOFT_BRUSH_SIZE {
            return Err(format!(
                "柔らかいブラシの大きさは 1〜{MAX_SOFT_BRUSH_SIZE} にします"
            ));
        }
        if self.hardness > 100 {
            return Err("柔らかいブラシの硬さは 0〜100 にします".into());
        }
        if self.spacing == 0 || self.spacing > MAX_SOFT_BRUSH_SPACING {
            return Err(format!(
                "柔らかいブラシの間隔は 1〜{MAX_SOFT_BRUSH_SPACING} にします"
            ));
        }
        Ok(())
    }

    /// 半径 $R$・内側核半径 $R_{\text{in}}$・外縁半径 $R_{\text{out}}$・遷移幅 $\text{span}$（すべて単位 `1/256 px`）。
    #[inline]
    pub fn radii(self) -> (u64, u64, u64) {
        let r = u64::from(self.size) * 128;
        let r_out = r + 128;
        let r_in = ((r * u64::from(self.hardness)) / 100).min(r.saturating_sub(128));
        let span = r_out - r_in;
        (r_in, r_out, span)
    }
}

/// ダブ間隔 `step`（単位 `1/256 px`、`>= 64`）。
#[inline]
pub fn dab_step(brush: SoftBrush) -> u64 {
    ((u64::from(brush.size) * 256 * u64::from(brush.spacing)) / 100).max(MIN_DAB_STEP)
}

/// 折れ線 `points`（単位 `1/256 px`）上のダブ中心列を純整数で生成する（docs/editing.md §23.2）。
///
/// - `!skip_first` のとき `points[0]` に最初のダブを打ち、`rem = 0` から始める。
/// - `skip_first` のとき `points[0]` では打たず `rem = carry_rem` から始める（段 3 の `Retouch` 継続チャンク共用）。
/// - CPU DoS 防止のため 4,096 ダブごとに `mon.canceled()` を確認する。
/// - 戻り値は終端での余り距離 `rem`（`0 <= rem < step`）。
pub fn for_each_dab(
    points: &[IPoint],
    step: u64,
    carry_rem: u32,
    skip_first: bool,
    mon: &dyn Monitor,
    mut visit: impl FnMut(IPoint) -> Result<(), EngineError>,
) -> Result<u32, EngineError> {
    if step == 0 {
        return Err(EngineError::Internal("ダブ間隔が 0 です".into()));
    }
    if skip_first && u64::from(carry_rem) >= step {
        return Err(EngineError::Internal(
            "引き継ぎ余り距離がダブ間隔以上です".into(),
        ));
    }
    if points.is_empty() {
        return Ok(carry_rem);
    }
    let step128 = u128::from(step);
    let mut rem: u128 = if skip_first { u128::from(carry_rem) } else { 0 };
    let mut dabs: u64 = 0;

    if !skip_first {
        dabs += 1;
        visit(points[0])?;
    }

    for pair in points.windows(2) {
        let a = pair[0];
        let b = pair[1];
        let dx = i128::from(b.x) - i128::from(a.x);
        let dy = i128::from(b.y) - i128::from(a.y);
        let ux = dx.unsigned_abs();
        let uy = dy.unsigned_abs();
        let seg_len = (ux * ux + uy * uy).isqrt();
        if seg_len == 0 {
            continue;
        }
        let mut d = step128 - rem;
        if d > seg_len {
            rem += seg_len;
            continue;
        }
        let mut last_d = d;
        while d <= seg_len {
            dabs += 1;
            if (dabs & 4_095) == 0 && mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let ox = div_round_half_even(dx * (d as i128), seg_len as i128)
                .ok_or_else(|| EngineError::Internal("ダブ X 座標の計算があふれました".into()))?;
            let oy = div_round_half_even(dy * (d as i128), seg_len as i128)
                .ok_or_else(|| EngineError::Internal("ダブ Y 座標の計算があふれました".into()))?;
            visit(IPoint {
                x: a.x.wrapping_add(ox),
                y: a.y.wrapping_add(oy),
            })?;
            last_d = d;
            d += step128;
        }
        rem = seg_len - last_d;
    }

    Ok(rem as u32)
}

/// 1 画素のダブカバレッジ `cov: u16`（`0..=65535`）を求める純整数 3 次 smoothstep 式（docs/editing.md §23.2）。
/// `dx`・`dy` は画素中心 `(256*px + 128, 256*py + 128)` とダブ中心 `(cx, cy)` の絶対差（単位 `1/256 px`）。
#[inline]
pub fn dab_coverage(shape: BrushShape, dx: u64, dy: u64, r_in: u64, r_out: u64, span: u64) -> u16 {
    let dist = match shape {
        BrushShape::Circle => (dx * dx + dy * dy).isqrt(),
        BrushShape::Square => dx.max(dy),
    };
    coverage_from_dist(dist, r_in, r_out, span)
}

#[inline]
fn coverage_from_dist(dist: u64, r_in: u64, r_out: u64, span: u64) -> u16 {
    if dist <= r_in {
        return 65_535;
    }
    if dist >= r_out {
        return 0;
    }
    const M: u64 = 65_535;
    const M2: u64 = M * M;
    const HALF_M2: u64 = M2 / 2;
    let t = (r_out - dist) * M / span;
    ((t * t * (3 * M - 2 * t) + HALF_M2) / M2) as u16
}

/// 柔らかいブラシストロークのダブ総数の厳密上限（`!skip_first` 時の正確なダブ数）。
pub fn dabs_bound(points: &[IPoint], step: u64) -> u64 {
    if points.is_empty() || step == 0 {
        return 0;
    }
    let mut total_len: u128 = 0;
    for pair in points.windows(2) {
        let ux = (i128::from(pair[1].x) - i128::from(pair[0].x)).unsigned_abs();
        let uy = (i128::from(pair[1].y) - i128::from(pair[0].y)).unsigned_abs();
        total_len = total_len.saturating_add((ux * ux + uy * uy).isqrt());
    }
    let extra = total_len / u128::from(step);
    1u64.saturating_add(u64::try_from(extra).unwrap_or(u64::MAX))
}

/// 柔らかいブラシの点列が触れうる画素の厳密外接矩形（`clip` で切る。画像の外だけなら `None`）。
pub fn soft_stroke_bounds(points: &[IPoint], brush: SoftBrush, clip: IRect) -> Option<IRect> {
    if points.is_empty() || clip.w == 0 || clip.h == 0 {
        return None;
    }
    let (mut min_x, mut max_x) = (points[0].x, points[0].x);
    let (mut min_y, mut max_y) = (points[0].y, points[0].y);
    for p in &points[1..] {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }
    let r_out = i128::from(brush.size) * 128 + 128;
    let px_min = (i128::from(min_x) - r_out - 128).div_euclid(256) + 1;
    let px_max = (i128::from(max_x) + r_out - 129).div_euclid(256);
    let py_min = (i128::from(min_y) - r_out - 128).div_euclid(256) + 1;
    let py_max = (i128::from(max_y) + r_out - 129).div_euclid(256);
    let x0 = px_min.max(i128::from(clip.x));
    let x1 = (px_max + 1).min(i128::from(clip.right()));
    let y0 = py_min.max(i128::from(clip.y));
    let y1 = (py_max + 1).min(i128::from(clip.bottom()));
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    Some(IRect::new(
        x0 as i64,
        y0 as i64,
        (x1 - x0) as u32,
        (y1 - y0) as u32,
    ))
}

/// 柔らかいストローク 1 本の計算コスト見積もり（ダブ単価下限 `max((size + 2)^2, 64)`。docs/editing.md §23.2）。
pub fn soft_stroke_work(points: &[IPoint], brush: SoftBrush, w: u64, h: u64) -> u64 {
    let step = dab_step(brush);
    let dabs = dabs_bound(points, step);
    let side = u64::from(brush.size).saturating_add(2);
    let unit = side.saturating_mul(side).max(64);
    let stamp = dabs.saturating_mul(unit);
    let clip = IRect::new(
        0,
        0,
        u32::try_from(w).unwrap_or(u32::MAX),
        u32::try_from(h).unwrap_or(u32::MAX),
    );
    let bbox_area = soft_stroke_bounds(points, brush, clip)
        .map_or(0, |r| u64::from(r.w).saturating_mul(u64::from(r.h)));
    let tiles = w.div_ceil(256).saturating_mul(h.div_ceil(256));
    stamp.saturating_add(bbox_area / 4).saturating_add(tiles)
}

/// 柔らかいストローク 1 本の作業領域見積もり（疎 `u16` 累積タイル上限＋点列バイト。docs/editing.md §23.2・E25）。
pub fn soft_stroke_work_bytes(points: &[IPoint], brush: SoftBrush, w: u64, h: u64) -> u64 {
    const POINT_BYTES: u64 = 16;
    const TILE_U16_BYTES: u64 = 256 * 256 * 2; // 131_072 B
    let clip = IRect::new(
        0,
        0,
        u32::try_from(w).unwrap_or(u32::MAX),
        u32::try_from(h).unwrap_or(u32::MAX),
    );
    let acc_bytes = soft_stroke_bounds(points, brush, clip).map_or(0, |r| {
        // フレームのオフセットずれによるタイル境界跨ぎ +1 も含めて保守的に上限を申告する
        let tx = u64::from(r.w)
            .div_ceil(256)
            .saturating_add(1)
            .min(w.div_ceil(256));
        let ty = u64::from(r.h)
            .div_ceil(256)
            .saturating_add(1)
            .min(h.div_ceil(256));
        let by_tiles = tx.saturating_mul(ty).saturating_mul(TILE_U16_BYTES);
        let by_img = w.saturating_mul(h).saturating_mul(2);
        by_tiles.min(by_img)
    });
    acc_bytes.saturating_add((points.len() as u64).saturating_mul(POINT_BYTES))
}

/// `PaintAction::SoftStroke` の引数・画素形式の検証（推論時に呼ぶ）。
#[allow(clippy::too_many_arguments)]
pub fn check_soft_stroke(
    fmt: PixelFormat,
    tool: SoftTool,
    color: Option<PaintColor>,
    blend: SoftBlendMode,
    brush: SoftBrush,
    flow: u8,
    opacity: u8,
    points: &FixedPointList,
) -> Result<(), String> {
    if fmt == PixelFormat::Indexed8 {
        return Err(
            "パレットの画像では柔らかいブラシを使えません（先に RGBA8 へ変換するか、ペンを使ってください）"
                .into(),
        );
    }
    brush.check()?;
    if flow == 0 || flow > 100 {
        return Err("流量は 1〜100 にします".into());
    }
    if opacity == 0 || opacity > 100 {
        return Err("不透明度は 1〜100 にします".into());
    }
    if points.0.is_empty() {
        return Err("ストロークに点がありません".into());
    }
    if points.0.len() > MAX_PATH_VERTICES {
        return Err(format!("点の数が上限（{MAX_PATH_VERTICES}）を超えています"));
    }
    if points
        .0
        .iter()
        .any(|p| !fixed_coord_ok(p.x) || !fixed_coord_ok(p.y))
    {
        return Err("点の座標が範囲の外です（±2^31 · 256 まで）".into());
    }
    match (tool, color) {
        (SoftTool::Brush, Some(PaintColor::Rgba(c))) => {
            // グレー形式では R == G == B を検証（アルファ値は不透明画像上でも任意）
            color_bytes(with_alpha(fmt), c).map(|_| ())
        }
        (SoftTool::Brush, Some(PaintColor::Index(_))) => {
            Err("柔らかいブラシの色は RGBA で指定します".into())
        }
        (SoftTool::Brush, None) => Err("柔らかいブラシには色が要ります".into()),
        (SoftTool::Eraser, Some(_)) => Err("柔らかい消しゴムに色は指定しません".into()),
        (SoftTool::Eraser, None) if blend != SoftBlendMode::Normal => {
            Err("柔らかい消しゴムの合成モードは normal のみです".into())
        }
        (SoftTool::Eraser, None) if !fmt.has_alpha() => Err(
            "アルファのない画像では柔らかい消しゴムを使えません（先にアルファ付きに変換してください）"
                .into(),
        ),
        (SoftTool::Eraser, None) => Ok(()),
    }
}

#[inline]
fn percent_u16(pct: u8) -> u64 {
    (u64::from(pct) * 65_535 + 50) / 100
}

#[inline]
fn effective_alpha_for_depth(acc: u16, o16: u64, color_a: u8, is_16: bool) -> u64 {
    let mut a16 = (u64::from(acc) * o16 + 32_767) / 65_535;
    if color_a < 255 {
        a16 = (a16 * (u64::from(color_a) * 257) + 32_767) / 65_535;
    }
    if is_16 { a16 } else { (a16 + 128) / 257 }
}

fn alloc_acc_tile(len: usize) -> Result<Vec<u16>, EngineError> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(len)
        .map_err(|_| EngineError::Limit("柔らかいブラシの作業領域を確保できません".into()))?;
    buf.resize(len, 0u16);
    Ok(buf)
}

/// 柔らかいブラシ／柔らかい消しゴム 1 動作を `Raster` へ適用する（docs/editing.md §23.2）。
#[allow(clippy::too_many_arguments)]
pub fn apply_soft_stroke(
    px: &mut Raster,
    offset: IPoint,
    tool: SoftTool,
    color: Option<PaintColor>,
    blend: SoftBlendMode,
    brush: SoftBrush,
    flow: u8,
    opacity: u8,
    points: &[IPoint],
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    let fmt = px.format();
    if fmt == PixelFormat::Indexed8 {
        return Err(EngineError::Unsupported(
            "パレットの画像では柔らかいブラシを使えません".into(),
        ));
    }
    let rgba = match (tool, color) {
        (SoftTool::Brush, Some(PaintColor::Rgba(c))) => {
            // 色アルファ 0 は全画素で実効アルファ 0 のため無描画
            if c[3] == 0 {
                return Ok(());
            }
            c
        }
        (SoftTool::Eraser, None) => {
            if !fmt.has_alpha() {
                return Err(EngineError::Internal(
                    "アルファのない形式に柔らかい消しゴムを適用しようとしました".into(),
                ));
            }
            [0, 0, 0, 255]
        }
        _ => {
            return Err(EngineError::Internal(
                "柔らかいブラシのツールと色の組が不正です".into(),
            ));
        }
    };

    let width = px.width();
    let height = px.height();
    if width == 0 || height == 0 || points.is_empty() {
        return Ok(());
    }

    let (r_in, r_out, span) = brush.radii();
    let r_out_i128 = i128::from(r_out);
    let r_out_sq = r_out * r_out;
    let r_in_plus1_sq = (r_in + 1) * (r_in + 1);
    let f16 = percent_u16(flow);
    let o16 = percent_u16(opacity);
    let step = dab_step(brush);
    let off_fx = i128::from(offset.x) * 256;
    let off_fy = i128::from(offset.y) * 256;
    let is_eraser = tool == SoftTool::Eraser;

    // 段 1：疎な 256×256 `u16` 累積マスク `acc`（触れたタイルだけ遅延確保）
    let mut acc: BTreeMap<(u32, u32), Vec<u16>> = BTreeMap::new();
    let w_i128 = i128::from(width);
    let h_i128 = i128::from(height);

    for_each_dab(points, step, 0, false, mon, |center| {
        let lcx = i128::from(center.x) - off_fx;
        let lcy = i128::from(center.y) - off_fy;
        let px_min = (lcx - r_out_i128 - 128).div_euclid(256) + 1;
        let px_max = (lcx + r_out_i128 - 129).div_euclid(256);
        let py_min = (lcy - r_out_i128 - 128).div_euclid(256) + 1;
        let py_max = (lcy + r_out_i128 - 129).div_euclid(256);

        if px_max < 0 || py_max < 0 || px_min >= w_i128 || py_min >= h_i128 {
            return Ok(());
        }
        let x0 = px_min.max(0) as u32;
        let x1 = px_max.min(w_i128 - 1) as u32;
        let y0 = py_min.max(0) as u32;
        let y1 = py_max.min(h_i128 - 1) as u32;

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
                // 柔らかい消しゴムは既に全ゼロ（透明）のタイルを触らずにスキップする
                if is_eraser && px.is_zero_tile(tx, ty) {
                    continue;
                }
                let tr_x = tx * TILE;
                let tr_w = TILE.min(width - tr_x);
                let lx0 = x0.max(tr_x);
                let lx1 = x1.min(tr_x + tr_w - 1);

                // 円の角で 1 画素も該当しないタイルは遅延確保を避ける
                let mut tile_buf = acc.get_mut(&(tx, ty));
                for py in ly0..=ly1 {
                    let dy = (i128::from(py) * 256 + 128).abs_diff(lcy) as u64;
                    let dy_sq = dy * dy;
                    let row_off = (py - tr_y) as usize * tr_w as usize;
                    for pxx in lx0..=lx1 {
                        let dx = (i128::from(pxx) * 256 + 128).abs_diff(lcx) as u64;
                        let cov = match brush.shape {
                            BrushShape::Circle => {
                                let d2 = dx * dx + dy_sq;
                                if d2 >= r_out_sq {
                                    continue;
                                }
                                if d2 < r_in_plus1_sq {
                                    65_535
                                } else {
                                    coverage_from_dist(d2.isqrt(), r_in, r_out, span)
                                }
                            }
                            BrushShape::Square => {
                                let dist = dx.max(dy);
                                if dist <= r_in {
                                    65_535
                                } else if dist >= r_out {
                                    continue;
                                } else {
                                    coverage_from_dist(dist, r_in, r_out, span)
                                }
                            }
                        };
                        if cov == 0 {
                            continue;
                        }
                        let a_dab = (u64::from(cov) * f16 + 32_767) / 65_535;
                        if a_dab == 0 {
                            continue;
                        }
                        let buf = match tile_buf {
                            Some(ref mut b) => b,
                            None => {
                                let created = alloc_acc_tile(tr_w as usize * tr_h as usize)?;
                                acc.insert((tx, ty), created);
                                tile_buf = acc.get_mut(&(tx, ty));
                                match tile_buf {
                                    Some(ref mut b) => b,
                                    None => {
                                        return Err(EngineError::Internal(
                                            "累積タイルの取得に失敗しました".into(),
                                        ));
                                    }
                                }
                            }
                        };
                        let idx = row_off + (pxx - tr_x) as usize;
                        let prev = u64::from(buf[idx]);
                        buf[idx] = (prev + ((65_535 - prev) * a_dab + 32_767) / 65_535) as u16;
                    }
                }
            }
        }
        Ok(())
    })?;

    if acc.is_empty() {
        return Ok(());
    }

    // 段 2：触れたタイルを 1 回だけ CoW 取得して合成（9 タイル以上はタイル並列）
    const PARALLEL_TILES: usize = 8;
    let is_16 = pixels::is_16(fmt);
    let color_a = rgba[3];
    // 実効アルファが全画素 0 に丸まるタイルは CoW しない
    acc.retain(|_, buf| {
        buf.iter()
            .any(|&v| v > 0 && effective_alpha_for_depth(v, o16, color_a, is_16) > 0)
    });
    if acc.is_empty() {
        return Ok(());
    }

    if acc.len() > PARALLEL_TILES {
        let acc_ref = &acc;
        return px.update_tiles(
            mon,
            |tr| acc_ref.contains_key(&(tr.x as u32 / TILE, tr.y as u32 / TILE)),
            |tr, tile| {
                let key = (tr.x as u32 / TILE, tr.y as u32 / TILE);
                if let Some(tile_acc) = acc_ref.get(&key) {
                    composite_tile(fmt, tool, rgba, blend, o16, tile_acc, tile)?;
                }
                Ok(())
            },
        );
    }

    for ((tx, ty), tile_acc) in &acc {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        composite_tile(
            fmt,
            tool,
            rgba,
            blend,
            o16,
            tile_acc,
            px.try_tile_mut(*tx, *ty)?,
        )?;
        px.compact_tile(*tx, *ty);
    }
    Ok(())
}

/// 累積マスク `tile_acc` を 1 タイル分のキャンバス画素へ 1 回合成する。
fn composite_tile(
    fmt: PixelFormat,
    tool: SoftTool,
    rgba: [u8; 4],
    blend: SoftBlendMode,
    o16: u64,
    tile_acc: &[u16],
    tile: &mut [u8],
) -> Result<(), EngineError> {
    let bpp = fmt.bytes_per_pixel();
    if tile.len() != tile_acc.len() * bpp {
        return Err(EngineError::Internal(
            "累積タイルと画像タイルの大きさが一致しません".into(),
        ));
    }
    let is_16 = pixels::is_16(fmt);
    let color_a = rgba[3];

    match tool {
        SoftTool::Eraser => match fmt {
            PixelFormat::Rgba8 => {
                for (i, &acc_v) in tile_acc.iter().enumerate() {
                    if acc_v == 0 {
                        continue;
                    }
                    let a_eff = effective_alpha_for_depth(acc_v, o16, 255, false);
                    if a_eff == 0 {
                        continue;
                    }
                    let off = i * 4;
                    let da = u64::from(tile[off + 3]);
                    let da_new = da - (da * a_eff + 127) / 255;
                    if da_new == 0 {
                        tile[off..off + 4].fill(0);
                    } else {
                        tile[off + 3] = da_new as u8;
                    }
                }
            }
            PixelFormat::GrayA8 => {
                for (i, &acc_v) in tile_acc.iter().enumerate() {
                    if acc_v == 0 {
                        continue;
                    }
                    let a_eff = effective_alpha_for_depth(acc_v, o16, 255, false);
                    if a_eff == 0 {
                        continue;
                    }
                    let off = i * 2;
                    let da = u64::from(tile[off + 1]);
                    let da_new = da - (da * a_eff + 127) / 255;
                    if da_new == 0 {
                        tile[off] = 0;
                        tile[off + 1] = 0;
                    } else {
                        tile[off + 1] = da_new as u8;
                    }
                }
            }
            PixelFormat::Rgba16 => {
                for (i, &acc_v) in tile_acc.iter().enumerate() {
                    if acc_v == 0 {
                        continue;
                    }
                    let a_eff = effective_alpha_for_depth(acc_v, o16, 255, true);
                    if a_eff == 0 {
                        continue;
                    }
                    let off = i * 8;
                    let da = u64::from(u16::from_le_bytes([tile[off + 6], tile[off + 7]]));
                    let da_new = da - (da * a_eff + 32_767) / 65_535;
                    if da_new == 0 {
                        tile[off..off + 8].fill(0);
                    } else {
                        tile[off + 6..off + 8].copy_from_slice(&(da_new as u16).to_le_bytes());
                    }
                }
            }
            PixelFormat::GrayA16 => {
                for (i, &acc_v) in tile_acc.iter().enumerate() {
                    if acc_v == 0 {
                        continue;
                    }
                    let a_eff = effective_alpha_for_depth(acc_v, o16, 255, true);
                    if a_eff == 0 {
                        continue;
                    }
                    let off = i * 4;
                    let da = u64::from(u16::from_le_bytes([tile[off + 2], tile[off + 3]]));
                    let da_new = da - (da * a_eff + 32_767) / 65_535;
                    if da_new == 0 {
                        tile[off..off + 4].fill(0);
                    } else {
                        tile[off + 2..off + 4].copy_from_slice(&(da_new as u16).to_le_bytes());
                    }
                }
            }
            _ => {
                return Err(EngineError::Internal(
                    "アルファのない形式に柔らかい消しゴムを適用しようとしました".into(),
                ));
            }
        },
        SoftTool::Brush => {
            let s8 = [u32::from(rgba[0]), u32::from(rgba[1]), u32::from(rgba[2])];
            let s16 = [up8(s8[0]), up8(s8[1]), up8(s8[2])];
            match fmt {
                PixelFormat::Rgba8 => {
                    for (i, &acc_v) in tile_acc.iter().enumerate() {
                        if acc_v == 0 {
                            continue;
                        }
                        let a_eff = effective_alpha_for_depth(acc_v, o16, color_a, false);
                        if a_eff == 0 {
                            continue;
                        }
                        let off = i * 4;
                        let b = [
                            u32::from(tile[off]),
                            u32::from(tile[off + 1]),
                            u32::from(tile[off + 2]),
                            u32::from(tile[off + 3]),
                        ];
                        let out = composite_over_int(blend, b, s8, a_eff, 255);
                        tile[off] = out[0] as u8;
                        tile[off + 1] = out[1] as u8;
                        tile[off + 2] = out[2] as u8;
                        tile[off + 3] = out[3] as u8;
                    }
                }
                PixelFormat::Rgb8 => {
                    for (i, &acc_v) in tile_acc.iter().enumerate() {
                        if acc_v == 0 {
                            continue;
                        }
                        let a_eff = effective_alpha_for_depth(acc_v, o16, color_a, false);
                        if a_eff == 0 {
                            continue;
                        }
                        let off = i * 3;
                        let b = [
                            u32::from(tile[off]),
                            u32::from(tile[off + 1]),
                            u32::from(tile[off + 2]),
                            255,
                        ];
                        let out = composite_over_int(blend, b, s8, a_eff, 255);
                        tile[off] = out[0] as u8;
                        tile[off + 1] = out[1] as u8;
                        tile[off + 2] = out[2] as u8;
                    }
                }
                PixelFormat::GrayA8 => {
                    for (i, &acc_v) in tile_acc.iter().enumerate() {
                        if acc_v == 0 {
                            continue;
                        }
                        let a_eff = effective_alpha_for_depth(acc_v, o16, color_a, false);
                        if a_eff == 0 {
                            continue;
                        }
                        let off = i * 2;
                        let out = composite_over_gray_int(
                            blend,
                            u32::from(tile[off]),
                            u32::from(tile[off + 1]),
                            s8[0],
                            a_eff,
                            255,
                        );
                        tile[off] = out[0] as u8;
                        tile[off + 1] = out[1] as u8;
                    }
                }
                PixelFormat::Gray8 => {
                    for (i, &acc_v) in tile_acc.iter().enumerate() {
                        if acc_v == 0 {
                            continue;
                        }
                        let a_eff = effective_alpha_for_depth(acc_v, o16, color_a, false);
                        if a_eff == 0 {
                            continue;
                        }
                        let out = composite_over_gray_int(
                            blend,
                            u32::from(tile[i]),
                            255,
                            s8[0],
                            a_eff,
                            255,
                        );
                        tile[i] = out[0] as u8;
                    }
                }
                PixelFormat::Rgba16 => {
                    for (i, &acc_v) in tile_acc.iter().enumerate() {
                        if acc_v == 0 {
                            continue;
                        }
                        let a_eff = effective_alpha_for_depth(acc_v, o16, color_a, is_16);
                        if a_eff == 0 {
                            continue;
                        }
                        let off = i * 8;
                        let b = [
                            u32::from(u16::from_le_bytes([tile[off], tile[off + 1]])),
                            u32::from(u16::from_le_bytes([tile[off + 2], tile[off + 3]])),
                            u32::from(u16::from_le_bytes([tile[off + 4], tile[off + 5]])),
                            u32::from(u16::from_le_bytes([tile[off + 6], tile[off + 7]])),
                        ];
                        let out = composite_over_int(blend, b, s16, a_eff, 65_535);
                        tile[off..off + 2].copy_from_slice(&(out[0] as u16).to_le_bytes());
                        tile[off + 2..off + 4].copy_from_slice(&(out[1] as u16).to_le_bytes());
                        tile[off + 4..off + 6].copy_from_slice(&(out[2] as u16).to_le_bytes());
                        tile[off + 6..off + 8].copy_from_slice(&(out[3] as u16).to_le_bytes());
                    }
                }
                PixelFormat::Rgb16 => {
                    for (i, &acc_v) in tile_acc.iter().enumerate() {
                        if acc_v == 0 {
                            continue;
                        }
                        let a_eff = effective_alpha_for_depth(acc_v, o16, color_a, is_16);
                        if a_eff == 0 {
                            continue;
                        }
                        let off = i * 6;
                        let b = [
                            u32::from(u16::from_le_bytes([tile[off], tile[off + 1]])),
                            u32::from(u16::from_le_bytes([tile[off + 2], tile[off + 3]])),
                            u32::from(u16::from_le_bytes([tile[off + 4], tile[off + 5]])),
                            65_535,
                        ];
                        let out = composite_over_int(blend, b, s16, a_eff, 65_535);
                        tile[off..off + 2].copy_from_slice(&(out[0] as u16).to_le_bytes());
                        tile[off + 2..off + 4].copy_from_slice(&(out[1] as u16).to_le_bytes());
                        tile[off + 4..off + 6].copy_from_slice(&(out[2] as u16).to_le_bytes());
                    }
                }
                PixelFormat::GrayA16 => {
                    for (i, &acc_v) in tile_acc.iter().enumerate() {
                        if acc_v == 0 {
                            continue;
                        }
                        let a_eff = effective_alpha_for_depth(acc_v, o16, color_a, is_16);
                        if a_eff == 0 {
                            continue;
                        }
                        let off = i * 4;
                        let bg = u32::from(u16::from_le_bytes([tile[off], tile[off + 1]]));
                        let ba = u32::from(u16::from_le_bytes([tile[off + 2], tile[off + 3]]));
                        let out = composite_over_gray_int(blend, bg, ba, s16[0], a_eff, 65_535);
                        tile[off..off + 2].copy_from_slice(&(out[0] as u16).to_le_bytes());
                        tile[off + 2..off + 4].copy_from_slice(&(out[1] as u16).to_le_bytes());
                    }
                }
                PixelFormat::Gray16 => {
                    for (i, &acc_v) in tile_acc.iter().enumerate() {
                        if acc_v == 0 {
                            continue;
                        }
                        let a_eff = effective_alpha_for_depth(acc_v, o16, color_a, is_16);
                        if a_eff == 0 {
                            continue;
                        }
                        let off = i * 2;
                        let bg = u32::from(u16::from_le_bytes([tile[off], tile[off + 1]]));
                        let out = composite_over_gray_int(blend, bg, 65_535, s16[0], a_eff, 65_535);
                        tile[off..off + 2].copy_from_slice(&(out[0] as u16).to_le_bytes());
                    }
                }
                PixelFormat::Indexed8 => {
                    return Err(EngineError::Unsupported(
                        "パレットの画像では柔らかいブラシを使えません".into(),
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::NoMonitor;

    #[test]
    fn fast_circle_path_matches_dab_coverage_everywhere() {
        for &size in &[1u16, 2, 5, 16, 33] {
            for &hardness in &[0u8, 50, 99, 100] {
                let b = SoftBrush {
                    shape: BrushShape::Circle,
                    size,
                    hardness,
                    spacing: 25,
                };
                let (r_in, r_out, span) = b.radii();
                let r_out_sq = r_out * r_out;
                let r_in_plus1_sq = (r_in + 1) * (r_in + 1);
                // r_in 付近・r_out 付近・原点付近を網羅
                let mut samples = vec![0u64, 1, 127, 128, 129, 255, 256];
                for &edge in &[r_in, r_out] {
                    for d in -3i64..=3 {
                        if let Ok(v) = u64::try_from(edge as i64 + d) {
                            samples.push(v);
                        }
                    }
                }
                for &dx in &samples {
                    for &dy in &samples {
                        let ref_cov = dab_coverage(BrushShape::Circle, dx, dy, r_in, r_out, span);
                        let d2 = dx * dx + dy * dy;
                        let fast_cov = if d2 >= r_out_sq {
                            0
                        } else if d2 < r_in_plus1_sq {
                            65_535
                        } else {
                            coverage_from_dist(d2.isqrt(), r_in, r_out, span)
                        };
                        assert_eq!(
                            fast_cov, ref_cov,
                            "size={size} hardness={hardness} dx={dx} dy={dy}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn dab_chunk_boundary_matches_single_polyline() {
        let pts = vec![
            IPoint { x: 100, y: 200 },
            IPoint { x: 450, y: 310 },
            IPoint { x: 520, y: 330 }, // 短い区間（0 ダブ発火しうる）
            IPoint { x: 1900, y: -400 },
            IPoint { x: -500, y: 800 },
        ];
        for &step in &[64u64, 150, 512, 2000] {
            let mut whole = Vec::new();
            let whole_rem = for_each_dab(&pts, step, 0, false, &NoMonitor, |p| {
                whole.push(p);
                Ok(())
            })
            .unwrap();
            assert_eq!(whole.len() as u64, dabs_bound(&pts, step));
            // 任意の頂点分割でチャンク継続しても 1 ビット一致
            for split in 1..pts.len() {
                let mut combined = Vec::new();
                let rem1 = for_each_dab(&pts[..=split], step, 0, false, &NoMonitor, |p| {
                    combined.push(p);
                    Ok(())
                })
                .unwrap();
                let rem2 = for_each_dab(&pts[split..], step, rem1, true, &NoMonitor, |p| {
                    combined.push(p);
                    Ok(())
                })
                .unwrap();
                assert_eq!(combined, whole, "step={step} split={split}");
                assert_eq!(rem2, whole_rem, "step={step} split={split}");
            }
        }
    }
}
