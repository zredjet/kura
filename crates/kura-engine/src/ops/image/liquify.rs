//! `image.liquify` v1：疎な CoW 変位場に基づく 5 ツール 6 モードのゆがみ（M24 段 3。docs/editing.md §24.4・ADR-268）。
//!
//! - ツール：`push`（押し出し）・`bloat`（膨張）・`pinch`（収縮）・`twirlCw`（渦・時計回り）・
//!   `twirlCcw`（渦・反時計回り）・`reconstruct`（復元）。
//! - 内部表現は `256×256` タイル単位の疎な Copy-on-Write 変位場 [`SparseDispField`]（`OpState` として
//!   `NodeCache` へ随伴保持）。未接触タイルは `None`（0 B）、接触タイルのみ 512 KiB を `try_reserve_exact` 確保し、
//!   ストリーミング追記（`Op::apply_appended_with_inputs`）時は触れたタイルだけを複製・更新して
//!   元画像 `inputs[0]` から 1 回だけ線形光補間（`imaging::warp` 共有核）で再サンプリングする（累積ボケ 0%）。
//! - プレビュー縮小レベル（`Preview::Scaled`）では隠し引数 `scaleLevel`（`0..=3`）だけを設定し、
//!   `strokes` の `Arc` チャンクを一切書き換えずに $O(1)$ で共有する。

use std::collections::BTreeSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::geom::{IPoint, IRect, fixed_coord_ok};
use crate::imaging::convert::convert_pixel;
use crate::imaging::linear;
use crate::imaging::pixels::{channel_max, is_16, is_gray, with_alpha};
use crate::imaging::resample::smooth_format;
use crate::imaging::warp::{
    MAX_WINDOW_PIXELS, WarpFilter, alloc_vec, bilinear_inner_2, bilinear_inner_4, bilinear_weights,
    convolve_direct, convolve_window, decode_to_linear, lanczos3_inner_2, lanczos3_inner_4,
    lanczos3_weights, write_linear_pixel,
};
use crate::mapping::{SpaceMap, TimeMap};
use crate::math;
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams, OpState,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
    unreadable_params,
};
use crate::ops::util::{bad_param, image_of, warn_assumed_linear};
use crate::paint::FixedPointList;
use crate::paint::list::ChunkedList;
use crate::paint::points::MAX_PATH_VERTICES;
use crate::paint::soft_brush::{
    MAX_SOFT_BRUSH_SIZE, MAX_SOFT_BRUSH_SPACING, MIN_DAB_STEP, dabs_bound, for_each_dab,
};
use crate::render::preview::{MAX_LEVEL, Preview};
use crate::render::region::{Area, Rects, Tiles};
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{Image, PixelFormat, Raster, TILE, Value};

/// `image.liquify` のノード 1 つあたりの最大ダブ処理量（CPU DoS 事前拒否の上限）。
pub const MAX_LIQUIFY_WORK: u64 = 1 << 30;

/// ゆがみストロークの既定ダブ間隔（%）。
pub const DEFAULT_LIQUIFY_SPACING: u16 = 15;

/// 1 タイルあたりの変位ベクトル要素数（`256 × 256`）。
const DISP_TILE_LEN: usize = (TILE as usize) * (TILE as usize);

/// 1 タイルあたりの変位場ヒープ占有量（`65,536 × 8 = 524,288 B = 512 KiB`）。
const DISP_TILE_BYTES: u64 = (DISP_TILE_LEN * std::mem::size_of::<[f32; 2]>()) as u64;

/// 復元ブラシで 0 へ丸める微小変位しきい値（px）。
const RECONSTRUCT_ZERO_EPS: f64 = 1e-4;

fn default_liquify_spacing() -> u16 {
    DEFAULT_LIQUIFY_SPACING
}

/// ゆがみのツール・モード（5 ツール 6 モード。docs/editing.md §24.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LiquifyTool {
    /// 押し出し（ブラシ進行方向へ画素を押し流す）。
    Push,
    /// 膨張（ブラシ中心から外へ膨らませる）。
    Bloat,
    /// 収縮（ブラシ中心へ引き寄せる）。
    Pinch,
    /// 渦（時計回り）。
    TwirlCw,
    /// 渦（反時計回り）。
    TwirlCcw,
    /// 復元（変位場を 0 へ戻して元画像へ復元する）。
    Reconstruct,
}

/// ゆがみのキャンバス外参照の扱い（docs/editing.md §24.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LiquifyEdge {
    /// 端の画素を延長（clamp-to-edge。不透明形式を維持する既定）。
    #[default]
    Clamp,
    /// キャンバス外を透明 `[0, 0, 0, 0]` とみなし、出力形式をアルファ付きへ昇格する。
    Transparent,
}

/// ゆがみストローク 1 本（`Lift::PerFrame` 統一のため `frame` フィールドは持たない）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LiquifyStroke {
    /// ゆがみツール・モード。
    pub tool: LiquifyTool,
    /// ブラシ直径（`1..=512` px、等倍座標基準）。
    pub size: u16,
    /// 硬さ（`0..=100` %）。
    pub hardness: u8,
    /// 強さ（`1..=100` %）。
    pub strength: u8,
    /// ダブ間隔（`1..=500` %、既定 `15`）。
    #[serde(default = "default_liquify_spacing")]
    pub spacing: u16,
    /// 折れ線頂点列（`1/256 px` 固定小数点、等倍座標基準、上限 262,144 頂点）。
    pub points: FixedPointList,
    /// ストリーミング継続チャンクの引き継ぎ余り距離（`1/256 px`、`!skipFirst` なら 0）。
    #[serde(default)]
    pub carry_rem: u64,
    /// 継続チャンクで先頭頂点 `points[0]` のダブを省略するか。
    #[serde(default)]
    pub skip_first: bool,
    /// `push` 継続チャンクの直前ダブ中心（`1/256 px`、`tool == Push && skipFirst` のみ必須）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_dab: Option<IPoint>,
}

/// ゆがみストロークの追記共有列（64 要素チャンク `Arc` 共有）。
pub type LiquifyStrokeList = ChunkedList<LiquifyStroke>;

/// 等倍座標基準のゆがみダブ間隔 `step`（単位 `1/256 px`、`>= 64`）。
#[inline]
pub fn liquify_dab_step(size: u16, spacing: u16) -> u64 {
    ((u64::from(size) * 256 * u64::from(spacing)) / 100).max(MIN_DAB_STEP)
}

impl LiquifyStroke {
    /// ストローク 1 本の引数・継続チャンク契約を厳密検証する（docs/editing.md §24.4）。
    pub fn check(&self) -> Result<(), String> {
        if self.size == 0 || self.size > MAX_SOFT_BRUSH_SIZE {
            return Err(format!(
                "ゆがみブラシの大きさは 1〜{MAX_SOFT_BRUSH_SIZE} にします"
            ));
        }
        if self.hardness > 100 {
            return Err("ゆがみブラシの硬さは 0〜100 にします".into());
        }
        if self.strength == 0 || self.strength > 100 {
            return Err("ゆがみブラシの強さは 1〜100 にします".into());
        }
        if self.spacing == 0 || self.spacing > MAX_SOFT_BRUSH_SPACING {
            return Err(format!(
                "ゆがみブラシの間隔は 1〜{MAX_SOFT_BRUSH_SPACING} にします"
            ));
        }
        if self.points.0.is_empty() {
            return Err("ゆがみストロークに点がありません".into());
        }
        if self.points.0.len() > MAX_PATH_VERTICES {
            return Err(format!(
                "ゆがみストロークの点の数が上限（{MAX_PATH_VERTICES}）を超えています"
            ));
        }
        if self
            .points
            .0
            .iter()
            .any(|p| !fixed_coord_ok(p.x) || !fixed_coord_ok(p.y))
        {
            return Err("ゆがみストロークの座標が範囲の外です（±2^31 · 256 まで）".into());
        }
        if !self.skip_first {
            if self.carry_rem != 0 {
                return Err("先頭チャンク（skipFirst = false）では carryRem を 0 にします".into());
            }
            if self.prev_dab.is_some() {
                return Err(
                    "先頭チャンク（skipFirst = false）では prevDab を指定できません".into(),
                );
            }
        } else {
            let step = liquify_dab_step(self.size, self.spacing);
            if self.carry_rem >= step {
                return Err(format!(
                    "継続チャンクの carryRem（{}）がダブ間隔（{step}）以上です",
                    self.carry_rem
                ));
            }
            match (self.tool, self.prev_dab) {
                (LiquifyTool::Push, Some(prev)) => {
                    if !fixed_coord_ok(prev.x) || !fixed_coord_ok(prev.y) {
                        return Err("prevDab の座標が範囲の外です（±2^31 · 256 まで）".into());
                    }
                }
                (LiquifyTool::Push, None) => {
                    return Err(
                        "push の継続チャンク（skipFirst = true）には prevDab が要ります".into(),
                    );
                }
                (_, Some(_)) => {
                    return Err("push 以外のツールでは prevDab を指定できません".into());
                }
                (_, None) => {}
            }
        }
        Ok(())
    }
}

/// `image.liquify` v1 の引数（docs/editing.md §24.4）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct LiquifyParams {
    /// ゆがみストロークの追記列（既定は空：恒等）。
    pub strokes: LiquifyStrokeList,
    /// 補間フィルタ（`nearest | bilinear | lanczos3`、既定 `lanczos3`）。
    pub filter: WarpFilter,
    /// キャンバス外参照の扱い（`clamp | transparent`、既定 `clamp`）。
    pub edge: LiquifyEdge,
    /// プレビュー縮小レベル（`0..=3`、既定 `0`。隠し引数：`preview_params` が `strokes` を共有したまま設定する）。
    pub scale_level: u8,
}

impl Default for LiquifyParams {
    fn default() -> Self {
        Self {
            strokes: LiquifyStrokeList::new(),
            filter: WarpFilter::Lanczos3,
            edge: LiquifyEdge::Clamp,
            scale_level: 0,
        }
    }
}

impl OpParams for LiquifyParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec("strokes", ParamKind::LiquifyStrokes, Unit::None, json!([])).source(),
                spec(
                    "filter",
                    ParamKind::Enum {
                        values: &["nearest", "bilinear", "lanczos3"],
                    },
                    Unit::None,
                    json!("lanczos3"),
                ),
                spec(
                    "edge",
                    ParamKind::Enum {
                        values: &["clamp", "transparent"],
                    },
                    Unit::None,
                    json!("clamp"),
                ),
                spec(
                    "scaleLevel",
                    ParamKind::Int {
                        min: 0,
                        max: i64::from(MAX_LEVEL),
                        step: 1,
                    },
                    Unit::None,
                    json!(0),
                )
                .hidden()
                .source()
                .advanced(),
            ],
        }
    }
}

/// 疎な Copy-on-Write 変位場（`256×256` タイル単位 `[f32; 2]`、`None` は全ゼロ・0 B）。
///
/// [`OpState`] として `NodeCache` に随伴保持され、追記ストリーミング時に未接触タイルを
/// 0 コピー・0 追加バイトで共有し続ける。
#[derive(Debug, Clone)]
pub struct SparseDispField {
    w: u32,
    h: u32,
    tiles_x: u32,
    tiles_y: u32,
    tiles: Vec<Option<Arc<Vec<[f32; 2]>>>>,
}

impl SparseDispField {
    /// 全タイル `None`（変位 `(0, 0)`・ヒープ 0 B）の変位場を作る。
    pub fn new(w: u32, h: u32) -> Result<Self, EngineError> {
        let tiles_x = w.div_ceil(TILE);
        let tiles_y = h.div_ceil(TILE);
        let count = (tiles_x as usize)
            .checked_mul(tiles_y as usize)
            .ok_or_else(|| EngineError::Limit("ゆがみ変位場のタイル数があふれました".into()))?;
        let tiles = alloc_vec(count, None)?;
        Ok(Self {
            w,
            h,
            tiles_x,
            tiles_y,
            tiles,
        })
    }

    /// 変位場が現在実体化している非空タイルの枚数（テスト・計測用）。
    pub fn allocated_tiles(&self) -> usize {
        self.tiles.iter().filter(|t| t.is_some()).count()
    }

    /// タイル `(tx, ty)` の不変スライス（`None` は全ゼロ）。
    #[inline]
    fn tile(&self, tx: u32, ty: u32) -> Option<&[[f32; 2]]> {
        if tx >= self.tiles_x || ty >= self.tiles_y {
            return None;
        }
        let idx = (ty * self.tiles_x + tx) as usize;
        self.tiles.get(idx)?.as_deref().map(Vec::as_slice)
    }

    /// タイル `(tx, ty)` を Copy-on-Write で排他確保し、可変スライスを返す（OOM は `EngineError::Limit`）。
    fn try_tile_mut(&mut self, tx: u32, ty: u32) -> Result<&mut [[f32; 2]], EngineError> {
        if tx >= self.tiles_x || ty >= self.tiles_y {
            return Err(EngineError::Internal("変位場タイルの範囲外参照です".into()));
        }
        let idx = (ty * self.tiles_x + tx) as usize;
        let slot = self
            .tiles
            .get_mut(idx)
            .ok_or_else(|| EngineError::Internal("変位場タイルの範囲外参照です".into()))?;
        match slot {
            None => {
                let buf = alloc_vec(DISP_TILE_LEN, [0.0f32; 2])?;
                *slot = Some(Arc::new(buf));
            }
            Some(arc) if Arc::strong_count(arc) > 1 => {
                let mut copy = Vec::new();
                copy.try_reserve_exact(arc.len())
                    .map_err(|_| EngineError::Limit("ゆがみ変位場タイルを複製できません".into()))?;
                copy.extend_from_slice(arc.as_slice());
                *arc = Arc::new(copy);
            }
            Some(_) => {}
        }
        match slot.as_mut().and_then(Arc::get_mut) {
            Some(v) => Ok(v.as_mut_slice()),
            None => Err(EngineError::Internal(
                "変位場タイルの排他参照を取れません".into(),
            )),
        }
    }

    /// タイル `(tx, ty)` が全ゼロなら `None` へ再圧縮する（`reconstruct` 後のメモリ回収）。
    fn compact_if_zero(&mut self, tx: u32, ty: u32) {
        let idx = (ty * self.tiles_x + tx) as usize;
        if let Some(slot @ Some(_)) = self.tiles.get_mut(idx)
            && let Some(arc) = slot.as_ref()
            && arc.iter().all(|d| d[0] == 0.0 && d[1] == 0.0)
        {
            *slot = None;
        }
    }
}

impl OpState for SparseDispField {
    fn chunks(&self) -> Vec<(usize, u64)> {
        let mut out = Vec::new();
        for arc in self.tiles.iter().flatten() {
            out.push((Arc::as_ptr(arc) as usize, DISP_TILE_BYTES));
        }
        out
    }

    fn own_bytes(&self) -> u64 {
        (self.tiles.len() * std::mem::size_of::<Option<Arc<Vec<[f32; 2]>>>>()) as u64
    }
}

/// ゆがみ（`image.liquify` v1）。
pub struct Liquify;

const INPUTS: &[PortSpec] = &[PortSpec {
    name: "image",
    accepts: &[ValueKind::Image],
    optional: false,
}];

/// 非空ゆがみの出力画素形式（§24.4 一意凍結規則）。
#[inline]
pub fn liquify_output_format(in_fmt: PixelFormat, edge: LiquifyEdge) -> PixelFormat {
    let base = smooth_format(in_fmt);
    match edge {
        LiquifyEdge::Clamp => base,
        LiquifyEdge::Transparent => with_alpha(base),
    }
}

#[inline]
fn f64_min(a: f64, b: f64) -> f64 {
    if a < b { a } else { b }
}

#[inline]
fn f64_max(a: f64, b: f64) -> f64 {
    if a > b { a } else { b }
}

#[inline]
fn f64_clamp(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

/// レベル `scale_level` での座標縮小係数 $2^{-k}$（IEEE-754 厳密 2 進浮動小数）。
#[inline]
fn level_scale(scale_level: u8) -> f64 {
    1.0 / f64::from(1u32 << u32::from(scale_level.min(MAX_LEVEL)))
}

/// レベル `scale_level` でのブラシ半径 $R = \max((\text{size}/2) \cdot 2^{-k}, 0.5)$。
#[inline]
fn scaled_radius(size: u16, scale_level: u8) -> f64 {
    let r = (f64::from(size) * 0.5) * level_scale(scale_level);
    if r < 0.5 { 0.5 } else { r }
}

/// 書込前スナップショット切り出し半径 $R_{\text{snap}} = \lceil 1.25 R \rceil + 2$。
#[inline]
fn snap_radius(radius: f64) -> i64 {
    (1.25 * radius).ceil() as i64 + 2
}

/// ストローク 1 本の計算コスト見積もり（常に `>= 1`、レベル `scale_level` に関して単調非増加）。
fn stroke_work(stroke: &LiquifyStroke, scale_level: u8, w: u64, h: u64) -> u64 {
    let step = liquify_dab_step(stroke.size, stroke.spacing);
    let dabs = dabs_bound(&stroke.points.0, step);
    let r = scaled_radius(stroke.size, scale_level);
    let side = (2.0 * r).ceil() as u64 + 2;
    let unit = side.saturating_mul(side).max(64);
    let stamp = dabs.saturating_mul(unit);
    let tiles = w
        .div_ceil(u64::from(TILE))
        .saturating_mul(h.div_ceil(u64::from(TILE)));
    stamp.saturating_add(tiles).max(1)
}

/// ストローク 1 本がレベル `scale_level` のキャンバス `[0, w) × [0, h)` 内で触れうる外接矩形（半径 `radius + extra_pad` 拡張）。
fn stroke_bounds_rect(
    stroke: &LiquifyStroke,
    scale_level: u8,
    extra_pad: u32,
    w: u64,
    h: u64,
) -> Option<IRect> {
    if stroke.points.0.is_empty() || w == 0 || h == 0 {
        return None;
    }
    let (mut min_x, mut max_x) = (stroke.points.0[0].x, stroke.points.0[0].x);
    let (mut min_y, mut max_y) = (stroke.points.0[0].y, stroke.points.0[0].y);
    for p in &stroke.points.0[1..] {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }
    let scale = level_scale(scale_level);
    let pad = scaled_radius(stroke.size, scale_level) + f64::from(extra_pad) + 1.0;
    let x0_f = ((min_x as f64 / 256.0) * scale - pad).floor();
    let x1_f = ((max_x as f64 / 256.0) * scale + pad).ceil();
    let y0_f = ((min_y as f64 / 256.0) * scale - pad).floor();
    let y1_f = ((max_y as f64 / 256.0) * scale + pad).ceil();
    let w_i = i64::try_from(w).unwrap_or(i64::MAX);
    let h_i = i64::try_from(h).unwrap_or(i64::MAX);
    let x0 = (x0_f as i64).max(0);
    let x1 = (x1_f as i64).min(w_i);
    let y0 = (y0_f as i64).max(0);
    let y1 = (y1_f as i64).min(h_i);
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    Some(IRect::new(
        x0,
        y0,
        u32::try_from(x1 - x0).unwrap_or(u32::MAX),
        u32::try_from(y1 - y0).unwrap_or(u32::MAX),
    ))
}

/// ストローク列を順に検証し、合計計算コストを返す。
fn check_strokes<'a>(
    strokes: impl Iterator<Item = (usize, &'a LiquifyStroke)>,
    scale_level: u8,
    w: u64,
    h: u64,
    mut work: u64,
) -> Result<u64, Issues> {
    for (i, s) in strokes {
        s.check()
            .map_err(|m| bad_param("strokes", format!("ストローク {i}：{m}")))?;
        work = work.saturating_add(stroke_work(s, scale_level, w, h));
        if work > MAX_LIQUIFY_WORK {
            return Err(Issues::one(
                Issue::error(
                    IssueCode::TooLarge,
                    format!(
                        "ゆがみの計算コストが大きすぎます（ストローク {i} まで。点が遠すぎるか、ストロークが多すぎます）"
                    ),
                )
                .param("strokes"),
            ));
        }
    }
    Ok(work)
}

/// 硬さ $h \in [0, 1]$・強さ $s \in (0, 1]$・正規化距離 $t = r / R \in [0, 1)$ に対するダブ減衰重み（§24.4 凍結式）。
#[inline]
fn dab_weight(t: f64, hardness: f64, strength: f64) -> f64 {
    if hardness >= 1.0 {
        return strength;
    }
    let u = f64_clamp((t - hardness) / (1.0 - hardness), 0.0, 1.0);
    let smooth = 1.0 - u * u * (3.0 - 2.0 * u);
    smooth * strength
}

/// 書込前変位場スナップショット `snap` を矩形 `[sx0, sx1) × [sy0, sy1)` へ切り出す。
/// 範囲内の全タイルが `None` のときは `snap` の確保・コピーを省き `false` を返す。
#[allow(clippy::too_many_arguments)]
fn extract_snap(
    field: &SparseDispField,
    sx0: i64,
    sy0: i64,
    sw: usize,
    sh: usize,
    snap: &mut Vec<[f32; 2]>,
) -> Result<bool, EngineError> {
    let tx0 = (sx0 as u32) / TILE;
    let tx1 = ((sx0 as u32) + (sw as u32) - 1) / TILE;
    let ty0 = (sy0 as u32) / TILE;
    let ty1 = ((sy0 as u32) + (sh as u32) - 1) / TILE;
    let mut any_allocated = false;
    'scan: for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            if field.tile(tx, ty).is_some() {
                any_allocated = true;
                break 'scan;
            }
        }
    }
    if !any_allocated {
        return Ok(false);
    }

    let len = sw
        .checked_mul(sh)
        .ok_or_else(|| EngineError::Limit("ゆがみスナップショットの寸法があふれました".into()))?;
    snap.clear();
    if snap.capacity() < len {
        snap.try_reserve_exact(len)
            .map_err(|_| EngineError::Limit("ゆがみスナップショット領域を確保できません".into()))?;
    }
    snap.resize(len, [0.0f32; 2]);

    let tile_stride = TILE as usize;
    let mut any_nonzero = false;
    for ty in ty0..=ty1 {
        let tile_y0 = i64::from(ty * TILE);
        let tile_y1 = tile_y0 + i64::from(TILE);
        let iy0 = sy0.max(tile_y0);
        let iy1 = (sy0 + sh as i64).min(tile_y1);
        for tx in tx0..=tx1 {
            let Some(src_tile) = field.tile(tx, ty) else {
                continue;
            };
            let tile_x0 = i64::from(tx * TILE);
            let tile_x1 = tile_x0 + i64::from(TILE);
            let ix0 = sx0.max(tile_x0);
            let ix1 = (sx0 + sw as i64).min(tile_x1);
            let copy_w = (ix1 - ix0) as usize;
            let src_lx0 = (ix0 - tile_x0) as usize;
            let dst_lx0 = (ix0 - sx0) as usize;
            for iy in iy0..iy1 {
                let src_row = ((iy - tile_y0) as usize) * tile_stride + src_lx0;
                let dst_row = ((iy - sy0) as usize) * sw + dst_lx0;
                let src_slice = &src_tile[src_row..src_row + copy_w];
                let dst_slice = &mut snap[dst_row..dst_row + copy_w];
                dst_slice.copy_from_slice(src_slice);
                if !any_nonzero && src_slice.iter().any(|d| d[0] != 0.0 || d[1] != 0.0) {
                    any_nonzero = true;
                }
            }
        }
    }
    Ok(any_nonzero)
}

/// スナップショット `snap` から画素添字座標 `(qx_idx, qy_idx)` の変位を双線形補間する（キャンバス外は `(0, 0)`）。
#[inline]
fn sample_snap(
    snap: &[[f32; 2]],
    sx0: i64,
    sy0: i64,
    sw: usize,
    sh: usize,
    qx_idx: f64,
    qy_idx: f64,
) -> [f64; 2] {
    let mut bx_f = qx_idx.floor();
    let mut fx = qx_idx - bx_f;
    if fx >= 1.0 {
        bx_f += 1.0;
        fx = 0.0;
    }
    let mut by_f = qy_idx.floor();
    let mut fy = qy_idx - by_f;
    if fy >= 1.0 {
        by_f += 1.0;
        fy = 0.0;
    }
    let bx = bx_f as i64;
    let by = by_f as i64;
    let fetch = |x: i64, y: i64| -> [f64; 2] {
        if x < sx0 || y < sy0 {
            return [0.0, 0.0];
        }
        let lx = (x - sx0) as usize;
        let ly = (y - sy0) as usize;
        if lx >= sw || ly >= sh {
            return [0.0, 0.0];
        }
        let d = snap[ly * sw + lx];
        [f64::from(d[0]), f64::from(d[1])]
    };
    let d00 = fetch(bx, by);
    let d10 = fetch(bx.saturating_add(1), by);
    let d01 = fetch(bx, by.saturating_add(1));
    let d11 = fetch(bx.saturating_add(1), by.saturating_add(1));
    let wx0 = 1.0 - fx;
    let wy0 = 1.0 - fy;
    let rx0 = wx0 * d00[0] + fx * d10[0];
    let rx1 = wx0 * d01[0] + fx * d11[0];
    let ry0 = wx0 * d00[1] + fx * d10[1];
    let ry1 = wx0 * d01[1] + fx * d11[1];
    [wy0 * rx0 + fy * rx1, wy0 * ry0 + fy * ry1]
}

/// 1 ダブの変位場更新を `field` へ適用し、変更があったタイルを `dirty`（復元時は `reconstruct_tiles` も）へ記録する。
#[allow(clippy::too_many_arguments)]
fn apply_dab(
    field: &mut SparseDispField,
    tool: LiquifyTool,
    cx: f64,
    cy: f64,
    push_v: Option<(f64, f64)>,
    radius: f64,
    hardness: f64,
    strength: f64,
    max_disp: f64,
    snap: &mut Vec<[f32; 2]>,
    dirty: &mut Tiles,
    reconstruct_tiles: &mut BTreeSet<(u32, u32)>,
) -> Result<(), EngineError> {
    let w_i = i64::from(field.w);
    let h_i = i64::from(field.h);
    if w_i == 0 || h_i == 0 {
        return Ok(());
    }
    let x0 = ((cx - radius).floor() as i64).max(0);
    let x1 = ((cx + radius).ceil() as i64).min(w_i);
    let y0 = ((cy - radius).floor() as i64).max(0);
    let y1 = ((cy + radius).ceil() as i64).min(h_i);
    if x0 >= x1 || y0 >= y1 {
        return Ok(());
    }
    let r_sq = radius * radius;
    let tx0 = (x0 as u32) / TILE;
    let tx1 = ((x1 - 1) as u32) / TILE;
    let ty0 = (y0 as u32) / TILE;
    let ty1 = ((y1 - 1) as u32) / TILE;
    let tile_stride = TILE as usize;

    if tool == LiquifyTool::Reconstruct {
        for ty in ty0..=ty1 {
            let tile_y0 = i64::from(ty * TILE);
            let iy0 = y0.max(tile_y0);
            let iy1 = y1.min(tile_y0 + i64::from(TILE));
            for tx in tx0..=tx1 {
                if field.tile(tx, ty).is_none() {
                    continue;
                }
                let tile_x0 = i64::from(tx * TILE);
                let ix0 = x0.max(tile_x0);
                let ix1 = x1.min(tile_x0 + i64::from(TILE));
                let mut mutated = false;
                // 実際に変位が非ゼロの画素へ該当するときだけ CoW 複製する
                let mut has_hit = false;
                if let Some(ro) = field.tile(tx, ty) {
                    'probe: for iy in iy0..iy1 {
                        let dy = iy as f64 + 0.5 - cy;
                        let dy_sq = dy * dy;
                        let row_off = ((iy - tile_y0) as usize) * tile_stride;
                        for ix in ix0..ix1 {
                            let dx = ix as f64 + 0.5 - cx;
                            if dx * dx + dy_sq < r_sq {
                                let cur = ro[row_off + (ix - tile_x0) as usize];
                                if cur[0] != 0.0 || cur[1] != 0.0 {
                                    has_hit = true;
                                    break 'probe;
                                }
                            }
                        }
                    }
                }
                if !has_hit {
                    continue;
                }
                let tile_mut = field.try_tile_mut(tx, ty)?;
                for iy in iy0..iy1 {
                    let dy = iy as f64 + 0.5 - cy;
                    let dy_sq = dy * dy;
                    let row_off = ((iy - tile_y0) as usize) * tile_stride;
                    for ix in ix0..ix1 {
                        let dx = ix as f64 + 0.5 - cx;
                        let r2 = dx * dx + dy_sq;
                        if r2 >= r_sq {
                            continue;
                        }
                        let idx = row_off + (ix - tile_x0) as usize;
                        let cur = tile_mut[idx];
                        if cur[0] == 0.0 && cur[1] == 0.0 {
                            continue;
                        }
                        let t = r2.sqrt() / radius;
                        let w = dab_weight(t, hardness, strength);
                        if w == 0.0 {
                            continue;
                        }
                        let decay = 1.0 - 0.5 * w;
                        let rx = f64::from(cur[0]) * decay;
                        let ry = f64::from(cur[1]) * decay;
                        let nx = if rx.abs() < RECONSTRUCT_ZERO_EPS {
                            0.0f32
                        } else {
                            rx as f32
                        };
                        let ny = if ry.abs() < RECONSTRUCT_ZERO_EPS {
                            0.0f32
                        } else {
                            ry as f32
                        };
                        if nx != cur[0] || ny != cur[1] {
                            tile_mut[idx] = [nx, ny];
                            mutated = true;
                        }
                    }
                }
                if mutated {
                    dirty.insert(tx, ty);
                    reconstruct_tiles.insert((tx, ty));
                }
            }
        }
        return Ok(());
    }

    // 押し出し・膨張・収縮・渦：書込前変位場スナップショット（半径 R_snap = ceil(1.25 R) + 2）を切り出す
    let r_snap = snap_radius(radius);
    let sx0 = ((cx.floor() as i64).saturating_sub(r_snap)).max(0);
    let sx1 = ((cx.ceil() as i64).saturating_add(r_snap)).min(w_i);
    let sy0 = ((cy.floor() as i64).saturating_sub(r_snap)).max(0);
    let sy1 = ((cy.ceil() as i64).saturating_add(r_snap)).min(h_i);
    let sw = (sx1 - sx0) as usize;
    let sh = (sy1 - sy0) as usize;
    let snap_nonzero = if sw > 0 && sh > 0 {
        extract_snap(field, sx0, sy0, sw, sh, snap)?
    } else {
        false
    };

    for ty in ty0..=ty1 {
        let tile_y0 = i64::from(ty * TILE);
        let iy0 = y0.max(tile_y0);
        let iy1 = y1.min(tile_y0 + i64::from(TILE));
        for tx in tx0..=tx1 {
            let tile_x0 = i64::from(tx * TILE);
            let ix0 = x0.max(tile_x0);
            let ix1 = x1.min(tile_x0 + i64::from(TILE));
            // タイル矩形内の最近傍画素中心がダブ円外ならタイルを確保しない
            let nearest_x = f64_clamp(cx, ix0 as f64 + 0.5, (ix1 - 1) as f64 + 0.5);
            let nearest_y = f64_clamp(cy, iy0 as f64 + 0.5, (iy1 - 1) as f64 + 0.5);
            let ndx = nearest_x - cx;
            let ndy = nearest_y - cy;
            if ndx * ndx + ndy * ndy >= r_sq {
                continue;
            }
            let had_tile = field.tile(tx, ty).is_some();
            let buf = field.try_tile_mut(tx, ty)?;
            let mut tile_dirty = false;
            for iy in iy0..iy1 {
                let dy = iy as f64 + 0.5 - cy;
                let dy_sq = dy * dy;
                let row_off = ((iy - tile_y0) as usize) * tile_stride;
                for ix in ix0..ix1 {
                    let dx = ix as f64 + 0.5 - cx;
                    let r2 = dx * dx + dy_sq;
                    if r2 >= r_sq {
                        continue;
                    }
                    let t = r2.sqrt() / radius;
                    let w = dab_weight(t, hardness, strength);
                    if w == 0.0 {
                        continue;
                    }
                    let (ldx, ldy) = match tool {
                        LiquifyTool::Push => {
                            let Some((vx, vy)) = push_v else {
                                continue;
                            };
                            (-0.5 * w * vx, -0.5 * w * vy)
                        }
                        LiquifyTool::Bloat => (-0.25 * w * dx, -0.25 * w * dy),
                        LiquifyTool::Pinch => (0.25 * w * dx, 0.25 * w * dy),
                        LiquifyTool::TwirlCw => {
                            let theta = 0.35 * w;
                            let ct = math::cos(theta);
                            let st = math::sin(theta);
                            (dx * ct + dy * st - dx, -dx * st + dy * ct - dy)
                        }
                        LiquifyTool::TwirlCcw => {
                            let theta = -0.35 * w;
                            let ct = math::cos(theta);
                            let st = math::sin(theta);
                            (dx * ct + dy * st - dx, -dx * st + dy * ct - dy)
                        }
                        LiquifyTool::Reconstruct => continue,
                    };
                    let base = if snap_nonzero {
                        sample_snap(snap, sx0, sy0, sw, sh, ix as f64 + ldx, iy as f64 + ldy)
                    } else {
                        [0.0, 0.0]
                    };
                    let nx = f64_clamp(base[0] + ldx, -max_disp, max_disp) as f32;
                    let ny = f64_clamp(base[1] + ldy, -max_disp, max_disp) as f32;
                    let idx = row_off + (ix - tile_x0) as usize;
                    if buf[idx] != [nx, ny] {
                        buf[idx] = [nx, ny];
                        tile_dirty = true;
                    }
                }
            }
            if tile_dirty {
                dirty.insert(tx, ty);
            } else if !had_tile {
                field.compact_if_zero(tx, ty);
            }
        }
    }
    Ok(())
}

/// ストローク列を `field` へ適用し、変更があったタイル集合 `Tiles` を返す。
fn apply_strokes_to_field<'a>(
    field: &mut SparseDispField,
    strokes: impl Iterator<Item = &'a LiquifyStroke>,
    scale_level: u8,
    mon: &dyn Monitor,
) -> Result<Tiles, EngineError> {
    let mut dirty = Tiles::none(field.w, field.h, TILE);
    let mut reconstruct_tiles: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut snap: Vec<[f32; 2]> = Vec::new();
    let scale = level_scale(scale_level);
    let max_disp = 2.0 * f64::from(field.w.max(field.h));

    for stroke in strokes {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let step = liquify_dab_step(stroke.size, stroke.spacing);
        let radius = scaled_radius(stroke.size, scale_level);
        let hardness = f64::from(stroke.hardness) / 100.0;
        let strength = f64::from(stroke.strength) / 100.0;
        let carry_u32 = u32::try_from(stroke.carry_rem).map_err(|_| {
            EngineError::Internal("carryRem が u32 範囲を超えています（事前検証漏れ）".into())
        })?;
        let mut prev_fixed: Option<IPoint> = if stroke.skip_first {
            stroke.prev_dab
        } else {
            None
        };

        for_each_dab(
            &stroke.points.0,
            step,
            carry_u32,
            stroke.skip_first,
            mon,
            |dab| {
                let cx = (dab.x as f64 / 256.0) * scale;
                let cy = (dab.y as f64 / 256.0) * scale;
                let push_v = if stroke.tool == LiquifyTool::Push {
                    let prev = prev_fixed;
                    prev_fixed = Some(dab);
                    let Some(p) = prev else {
                        return Ok(());
                    };
                    let px = (p.x as f64 / 256.0) * scale;
                    let py = (p.y as f64 / 256.0) * scale;
                    let vx = cx - px;
                    let vy = cy - py;
                    let v_len = (vx * vx + vy * vy).sqrt();
                    if v_len == 0.0 || !v_len.is_finite() {
                        return Ok(());
                    }
                    let max_v = 0.5 * radius;
                    if v_len > max_v {
                        let k = max_v / v_len;
                        Some((vx * k, vy * k))
                    } else {
                        Some((vx, vy))
                    }
                } else {
                    None
                };
                apply_dab(
                    field,
                    stroke.tool,
                    cx,
                    cy,
                    push_v,
                    radius,
                    hardness,
                    strength,
                    max_disp,
                    &mut snap,
                    &mut dirty,
                    &mut reconstruct_tiles,
                )
            },
        )?;
    }

    // 復元ブラシで全画素 0 になったタイルを `None` へ再圧縮する（出力タイルは `dirty` のまま元画素へ復元）
    for (tx, ty) in reconstruct_tiles {
        field.compact_if_zero(tx, ty);
    }

    Ok(dirty)
}

/// 変位なしのタイルを元画像 `src` から直接複製／形式変換して `out` へ書く。
fn write_unmodified_tile(
    src: &Raster,
    in_fmt: PixelFormat,
    palette: Option<&[[u8; 4]]>,
    out_fmt: PixelFormat,
    tx: u32,
    ty: u32,
    out: &mut [u8],
) -> Result<(), EngineError> {
    let src_tile = src.tile(tx, ty);
    if in_fmt == out_fmt {
        out.copy_from_slice(src_tile);
        return Ok(());
    }
    let in_bpp = in_fmt.bytes_per_pixel();
    let out_bpp = out_fmt.bytes_per_pixel();
    let px_count = out.len() / out_bpp;
    for i in 0..px_count {
        convert_pixel(
            in_fmt,
            palette,
            &src_tile[i * in_bpp..(i + 1) * in_bpp],
            out_fmt,
            [0, 0, 0],
            &mut out[i * out_bpp..(i + 1) * out_bpp],
        )?;
    }
    Ok(())
}

/// 1 タイルを疎変位場 `field` に従って元画像 `src` から 1 回だけ線形光補間（または最近傍）で描く。
///
/// 変位が `[0.0, 0.0]` の画素は補間を通さず元画素を直接複製／形式変換するため、
/// 累積ボケゼロ・復元時の 1 ビット完全復元・高効率な部分更新を同時に満たす。
#[allow(clippy::too_many_arguments)]
fn resample_liquify_tile(
    src: &Raster,
    field: &SparseDispField,
    filter: WarpFilter,
    edge: LiquifyEdge,
    out_fmt: PixelFormat,
    t: IRect,
    out: &mut [u8],
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    resample_liquify_tile_inner(src, field, filter, edge, out_fmt, t, out, mon, false)
}

#[allow(clippy::too_many_arguments)]
fn resample_liquify_tile_inner(
    src: &Raster,
    field: &SparseDispField,
    filter: WarpFilter,
    edge: LiquifyEdge,
    out_fmt: PixelFormat,
    t: IRect,
    out: &mut [u8],
    mon: &dyn Monitor,
    force_direct: bool,
) -> Result<(), EngineError> {
    let tx = (t.x as u32) / TILE;
    let ty = (t.y as u32) / TILE;
    let in_fmt = src.format();
    let palette = src.palette().map(|p| p.colors.as_slice());

    let Some(disp) = field.tile(tx, ty) else {
        return write_unmodified_tile(src, in_fmt, palette, out_fmt, tx, ty, out);
    };

    let tw = t.w as usize;
    let th = t.h as usize;
    let tile_stride = TILE as usize;
    let iw_i = i64::from(src.width());
    let ih_i = i64::from(src.height());
    let iw_f = iw_i as f64;
    let ih_f = ih_i as f64;
    let clamp_edge = edge == LiquifyEdge::Clamp;

    // 実際に変位を持つ画素だけの厳密な参照窓を求める
    let mut any_moved = false;
    let mut min_sx = f64::INFINITY;
    let mut max_sx = f64::NEG_INFINITY;
    let mut min_sy = f64::INFINITY;
    let mut max_sy = f64::NEG_INFINITY;
    for oy in 0..th {
        let row_off = oy * tile_stride;
        let gy_f = t.y as f64 + oy as f64 + 0.5;
        for ox in 0..tw {
            let d = disp[row_off + ox];
            if d[0] == 0.0 && d[1] == 0.0 {
                continue;
            }
            let sx = t.x as f64 + ox as f64 + 0.5 + f64::from(d[0]);
            let sy = gy_f + f64::from(d[1]);
            if !any_moved {
                min_sx = sx;
                max_sx = sx;
                min_sy = sy;
                max_sy = sy;
                any_moved = true;
            } else {
                min_sx = f64_min(min_sx, sx);
                max_sx = f64_max(max_sx, sx);
                min_sy = f64_min(min_sy, sy);
                max_sy = f64_max(max_sy, sy);
            }
        }
    }
    if !any_moved {
        return write_unmodified_tile(src, in_fmt, palette, out_fmt, tx, ty, out);
    }

    // まず元タイルをそのまま複製／変換しておき、変位のある画素だけを上書きする
    write_unmodified_tile(src, in_fmt, palette, out_fmt, tx, ty, out)?;

    let out_bpp = out_fmt.bytes_per_pixel();
    let out_row = tw * out_bpp;

    if filter == WarpFilter::Nearest {
        for oy in 0..th {
            if oy % 32 == 31 && mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let row_off = oy * tile_stride;
            let gy_f = t.y as f64 + oy as f64 + 0.5;
            let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
            for ox in 0..tw {
                let d = disp[row_off + ox];
                if d[0] == 0.0 && d[1] == 0.0 {
                    continue;
                }
                let sx = t.x as f64 + ox as f64 + 0.5 + f64::from(d[0]);
                let sy = gy_f + f64::from(d[1]);
                let ix = sx.floor() as i64;
                let iy = sy.floor() as i64;
                let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
                let (cx, cy) = if clamp_edge {
                    (ix.clamp(0, iw_i - 1), iy.clamp(0, ih_i - 1))
                } else if ix < 0 || ix >= iw_i || iy < 0 || iy >= ih_i {
                    dst_px.fill(0);
                    continue;
                } else {
                    (ix, iy)
                };
                let Some(src_px) = src.pixel(cx as u32, cy as u32) else {
                    dst_px.fill(0);
                    continue;
                };
                if in_fmt == out_fmt {
                    dst_px.copy_from_slice(src_px);
                } else {
                    convert_pixel(in_fmt, palette, src_px, out_fmt, [0, 0, 0], dst_px)?;
                }
            }
        }
        return Ok(());
    }

    // Bilinear / Lanczos3：線形光乗算済み f32 畳み込み（imaging::warp 共有核）
    let ch: usize = if is_gray(out_fmt) { 2 } else { 4 };
    let src_t = linear::tables(is_16(in_fmt));
    let dst_t = linear::tables(is_16(out_fmt));
    let dec = &src_t.dec;
    let src_max = channel_max(in_fmt) as f32;
    let dst_max = channel_max(out_fmt);
    let pad = i64::from(filter.radius()) + 2;

    let (rx0, rx_end, ry0, ry_end) = if clamp_edge {
        let x0 = (min_sx.floor() as i64)
            .saturating_sub(pad)
            .clamp(0, iw_i - 1);
        let xm = (max_sx.ceil() as i64)
            .saturating_add(pad)
            .clamp(0, iw_i - 1);
        let y0 = (min_sy.floor() as i64)
            .saturating_sub(pad)
            .clamp(0, ih_i - 1);
        let ym = (max_sy.ceil() as i64)
            .saturating_add(pad)
            .clamp(0, ih_i - 1);
        (x0, xm + 1, y0, ym + 1)
    } else {
        let x0 = (min_sx.floor() as i64).saturating_sub(pad).max(0);
        let x1 = (max_sx.ceil() as i64).saturating_add(pad + 1).min(iw_i);
        let y0 = (min_sy.floor() as i64).saturating_sub(pad).max(0);
        let y1 = (max_sy.ceil() as i64).saturating_add(pad + 1).min(ih_i);
        (x0, x1, y0, y1)
    };

    if rx0 >= rx_end || ry0 >= ry_end {
        // `edge == Transparent` で全変位先がキャンバス外：変位画素のみ透明 0 埋め
        for oy in 0..th {
            let row_off = oy * tile_stride;
            let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
            for ox in 0..tw {
                let d = disp[row_off + ox];
                if d[0] != 0.0 || d[1] != 0.0 {
                    dst_line[ox * out_bpp..(ox + 1) * out_bpp].fill(0);
                }
            }
        }
        return Ok(());
    }

    let rw = (rx_end - rx0) as usize;
    let rh = (ry_end - ry0) as usize;
    let win_pixels = rw.saturating_mul(rh);

    if !force_direct && win_pixels <= MAX_WINDOW_PIXELS {
        let read_rect = IRect::new(rx0, ry0, rw as u32, rh as u32);
        let in_bpp = in_fmt.bytes_per_pixel();
        let mut raw = alloc_vec(win_pixels.saturating_mul(in_bpp), 0u8)?;
        src.read_rect(read_rect, &mut raw)?;
        let mut lin = alloc_vec(win_pixels.saturating_mul(ch), 0.0f32)?;
        decode_to_linear(in_fmt, palette, dec, src_max, &raw, &mut lin)?;
        drop(raw);

        let rx_max = rx_end - 1;
        let ry_max = ry_end - 1;
        let lin_row = rw * ch;

        for oy in 0..th {
            if oy % 32 == 31 && mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let row_off = oy * tile_stride;
            let gy_f = t.y as f64 + oy as f64 + 0.5;
            let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
            for ox in 0..tw {
                let d = disp[row_off + ox];
                if d[0] == 0.0 && d[1] == 0.0 {
                    continue;
                }
                let sx = t.x as f64 + ox as f64 + 0.5 + f64::from(d[0]);
                let sy = gy_f + f64::from(d[1]);
                let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
                let acc = match filter {
                    WarpFilter::Bilinear => {
                        if !clamp_edge
                            && (sx < -1.5 || sx > iw_f + 1.5 || sy < -1.5 || sy > ih_f + 1.5)
                        {
                            dst_px.fill(0);
                            continue;
                        }
                        let (bx, wx0, wx1) = bilinear_weights(sx);
                        let (by, wy0, wy1) = bilinear_weights(sy);
                        if !clamp_edge
                            && (bx.saturating_add(1) < 0
                                || bx >= iw_i
                                || by.saturating_add(1) < 0
                                || by >= ih_i)
                        {
                            dst_px.fill(0);
                            continue;
                        }
                        if bx >= rx0
                            && bx.saturating_add(1) <= rx_max
                            && by >= ry0
                            && by.saturating_add(1) <= ry_max
                        {
                            let lx0 = (bx - rx0) as usize * ch;
                            let ly0 = (by - ry0) as usize;
                            let r0 = &lin[ly0 * lin_row..(ly0 + 1) * lin_row];
                            let r1 = &lin[(ly0 + 1) * lin_row..(ly0 + 2) * lin_row];
                            if ch == 4 {
                                bilinear_inner_4(r0, r1, lx0, wx0, wx1, wy0, wy1)
                            } else {
                                bilinear_inner_2(r0, r1, lx0, wx0, wx1, wy0, wy1)
                            }
                        } else {
                            convolve_window(
                                &lin,
                                lin_row,
                                ch,
                                rx0,
                                ry0,
                                rx_max,
                                ry_max,
                                iw_i,
                                ih_i,
                                clamp_edge,
                                bx,
                                by,
                                &[wx0, wx1],
                                &[wy0, wy1],
                            )
                        }
                    }
                    WarpFilter::Lanczos3 => {
                        if !clamp_edge
                            && (sx < -3.5 || sx > iw_f + 3.5 || sy < -3.5 || sy > ih_f + 3.5)
                        {
                            dst_px.fill(0);
                            continue;
                        }
                        let (bx, wx) = lanczos3_weights(sx);
                        let (by, wy) = lanczos3_weights(sy);
                        if !clamp_edge
                            && (bx.saturating_add(3) < 0
                                || bx.saturating_sub(2) >= iw_i
                                || by.saturating_add(3) < 0
                                || by.saturating_sub(2) >= ih_i)
                        {
                            dst_px.fill(0);
                            continue;
                        }
                        if bx.saturating_sub(2) >= rx0
                            && bx.saturating_add(3) <= rx_max
                            && by.saturating_sub(2) >= ry0
                            && by.saturating_add(3) <= ry_max
                        {
                            let lx_start = (bx - 2 - rx0) as usize * ch;
                            let ly_start = (by - 2 - ry0) as usize;
                            if ch == 4 {
                                lanczos3_inner_4(&lin, lin_row, lx_start, ly_start, &wx, &wy)
                            } else {
                                lanczos3_inner_2(&lin, lin_row, lx_start, ly_start, &wx, &wy)
                            }
                        } else {
                            convolve_window(
                                &lin,
                                lin_row,
                                ch,
                                rx0,
                                ry0,
                                rx_max,
                                ry_max,
                                iw_i,
                                ih_i,
                                clamp_edge,
                                bx.saturating_sub(2),
                                by.saturating_sub(2),
                                &wx,
                                &wy,
                            )
                        }
                    }
                    WarpFilter::Nearest => continue,
                };
                write_linear_pixel(out_fmt, dst_t, dst_max, acc, dst_px);
            }
        }
        return Ok(());
    }

    // 巨大参照窓フォールバック（0 バイト確保直接参照経路・窓経路と 1 ビット完全一致）
    for oy in 0..th {
        if oy % 32 == 31 && mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let row_off = oy * tile_stride;
        let gy_f = t.y as f64 + oy as f64 + 0.5;
        let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
        for ox in 0..tw {
            let d = disp[row_off + ox];
            if d[0] == 0.0 && d[1] == 0.0 {
                continue;
            }
            let sx = t.x as f64 + ox as f64 + 0.5 + f64::from(d[0]);
            let sy = gy_f + f64::from(d[1]);
            let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
            let acc = match filter {
                WarpFilter::Bilinear => {
                    if !clamp_edge && (sx < -1.5 || sx > iw_f + 1.5 || sy < -1.5 || sy > ih_f + 1.5)
                    {
                        dst_px.fill(0);
                        continue;
                    }
                    let (bx, wx0, wx1) = bilinear_weights(sx);
                    let (by, wy0, wy1) = bilinear_weights(sy);
                    if !clamp_edge
                        && (bx.saturating_add(1) < 0
                            || bx >= iw_i
                            || by.saturating_add(1) < 0
                            || by >= ih_i)
                    {
                        dst_px.fill(0);
                        continue;
                    }
                    convolve_direct(
                        src,
                        in_fmt,
                        palette,
                        dec,
                        src_max,
                        false,
                        ch,
                        iw_i,
                        ih_i,
                        clamp_edge,
                        bx,
                        by,
                        &[wx0, wx1],
                        &[wy0, wy1],
                    )?
                }
                WarpFilter::Lanczos3 => {
                    if !clamp_edge && (sx < -3.5 || sx > iw_f + 3.5 || sy < -3.5 || sy > ih_f + 3.5)
                    {
                        dst_px.fill(0);
                        continue;
                    }
                    let (bx, wx) = lanczos3_weights(sx);
                    let (by, wy) = lanczos3_weights(sy);
                    if !clamp_edge
                        && (bx.saturating_add(3) < 0
                            || bx.saturating_sub(2) >= iw_i
                            || by.saturating_add(3) < 0
                            || by.saturating_sub(2) >= ih_i)
                    {
                        dst_px.fill(0);
                        continue;
                    }
                    convolve_direct(
                        src,
                        in_fmt,
                        palette,
                        dec,
                        src_max,
                        false,
                        ch,
                        iw_i,
                        ih_i,
                        clamp_edge,
                        bx.saturating_sub(2),
                        by.saturating_sub(2),
                        &wx,
                        &wy,
                    )?
                }
                WarpFilter::Nearest => continue,
            };
            write_linear_pixel(out_fmt, dst_t, dst_max, acc, dst_px);
        }
    }
    Ok(())
}

impl Op for Liquify {
    const ID: &'static str = "image.liquify";
    const VERSION: u16 = 1;
    type Params = LiquifyParams;

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::PerFrame,
            numeric: Numeric::Float,
            meta: MetaAccess::Map,
        }
    }

    fn numeric_for(p: &LiquifyParams) -> Numeric {
        if p.strokes.is_empty() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(p: &LiquifyParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let Shape::Image { w, h, fmt } = inputs[0] else {
            return Err(Issues::none());
        };
        if p.scale_level > MAX_LEVEL {
            return Err(Issues::one(
                Issue::error(
                    IssueCode::OutOfRange,
                    format!("scaleLevel は 0〜{MAX_LEVEL} にします"),
                )
                .param("scaleLevel"),
            ));
        }
        if p.strokes.is_empty() {
            return Ok(Inferred {
                shape: inputs[0],
                space: SpaceMap::Identity,
                time: TimeMap::Identity,
                cost: 1,
            });
        }
        let work = check_strokes(
            p.strokes.iter().enumerate(),
            p.scale_level,
            w.max(),
            h.max(),
            0,
        )?;
        Ok(Inferred {
            shape: Shape::Image {
                w,
                h,
                fmt: liquify_output_format(fmt, p.edge),
            },
            space: SpaceMap::Reset,
            time: TimeMap::Identity,
            cost: work.max(1),
        })
    }

    fn work_bytes(p: &LiquifyParams, inputs: &[Shape], out: &Shape) -> Work {
        if p.strokes.is_empty() {
            return Work::ZERO;
        }
        let Shape::Image { w, h, fmt: out_fmt } = *out else {
            return Work::ZERO;
        };
        let w_u = w.max();
        let h_u = h.max();
        let total_tiles = w_u
            .div_ceil(u64::from(TILE))
            .saturating_mul(h_u.div_ceil(u64::from(TILE)));
        let mut touched_bound: u64 = 0;
        let mut max_r_snap: u64 = 0;
        for s in p.strokes.iter() {
            let r = scaled_radius(s.size, p.scale_level);
            let rs = snap_radius(r).max(0) as u64;
            max_r_snap = max_r_snap.max(rs);
            if let Some(rect) = stroke_bounds_rect(s, p.scale_level, 0, w_u, h_u) {
                let tx0 = u64::try_from(rect.x).unwrap_or(0) / u64::from(TILE);
                let tx1 =
                    u64::try_from(rect.right().saturating_sub(1)).unwrap_or(0) / u64::from(TILE);
                let ty0 = u64::try_from(rect.y).unwrap_or(0) / u64::from(TILE);
                let ty1 =
                    u64::try_from(rect.bottom().saturating_sub(1)).unwrap_or(0) / u64::from(TILE);
                let count = tx1
                    .saturating_sub(tx0)
                    .saturating_add(1)
                    .saturating_mul(ty1.saturating_sub(ty0).saturating_add(1));
                touched_bound = touched_bound.saturating_add(count).min(total_tiles);
            }
        }
        let index_bytes =
            total_tiles.saturating_mul(std::mem::size_of::<Option<Arc<Vec<[f32; 2]>>>>() as u64);
        let shared = touched_bound
            .saturating_mul(DISP_TILE_BYTES)
            .saturating_add(index_bytes);
        let snap_side = max_r_snap.saturating_mul(2).saturating_add(1);
        let snap_w = snap_side.min(w_u);
        let snap_h = snap_side.min(h_u);
        let snap_bytes = snap_w.saturating_mul(snap_h).saturating_mul(8);
        let tile_lin_bytes = if p.filter == WarpFilter::Nearest {
            0
        } else {
            let in_bpp = match inputs.first() {
                Some(Shape::Image { fmt, .. }) => fmt.bytes_per_pixel() as u64,
                _ => out_fmt.bytes_per_pixel() as u64,
            };
            let ch = if is_gray(out_fmt) { 2u64 } else { 4u64 };
            let px_cap = (MAX_WINDOW_PIXELS as u64).min(w_u.saturating_mul(h_u));
            px_cap.saturating_mul(ch.saturating_mul(4).saturating_add(in_bpp))
        };
        Work {
            shared,
            per_task: snap_bytes.max(tile_lin_bytes),
        }
    }

    fn apply(
        p: &LiquifyParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let img = image_of(inputs[0], Self::ID)?;
        if p.strokes.is_empty() {
            return Ok(Applied::value(inputs[0].clone()));
        }
        if p.filter != WarpFilter::Nearest {
            warn_assumed_linear(cx, &img.meta, None);
        }
        let w = img.px.width();
        let h = img.px.height();
        let in_fmt = img.px.format();
        let out_fmt = liquify_output_format(in_fmt, p.edge);
        let mut field = SparseDispField::new(w, h)?;
        let dirty = apply_strokes_to_field(&mut field, p.strokes.iter(), p.scale_level, cx.mon)?;

        let px = if in_fmt == out_fmt {
            if dirty.is_empty() {
                img.px.clone()
            } else {
                Raster::from_tiles_picked(
                    w,
                    h,
                    out_fmt,
                    None,
                    cx.mon,
                    &dirty,
                    Some(&img.px),
                    |t, out| {
                        resample_liquify_tile(
                            &img.px, &field, p.filter, p.edge, out_fmt, t, out, cx.mon,
                        )
                    },
                )?
            }
        } else {
            Raster::from_tile_fn(w, h, out_fmt, None, cx.mon, |t, out| {
                resample_liquify_tile(&img.px, &field, p.filter, p.edge, out_fmt, t, out, cx.mon)
            })?
        };

        Ok(Applied {
            value: Value::Image(Arc::new(Image {
                px,
                meta: img.meta.clone(),
            })),
            space: None,
            time: None,
            state: Some(Arc::new(field)),
        })
    }

    fn apply_appended_with_inputs(
        prev: &LiquifyParams,
        prev_out: &Value,
        inputs: &[&Value],
        prev_state: Option<&dyn OpState>,
        p: &LiquifyParams,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        // 空→非空遷移・設定変更・OpState 脱落・形式不一致は `apply` へ一本化フォールバック（C1）
        if prev.strokes.is_empty()
            || prev.filter != p.filter
            || prev.edge != p.edge
            || prev.scale_level != p.scale_level
        {
            return None;
        }
        let from = p.strokes.appended_since(&prev.strokes)?;
        let prev_field = prev_state?.downcast_ref::<SparseDispField>()?;
        let (Value::Image(src_img), Value::Image(prev_img)) = (inputs.first()?, prev_out) else {
            return None;
        };
        let w = src_img.px.width();
        let h = src_img.px.height();
        let out_fmt = liquify_output_format(src_img.px.format(), p.edge);
        if prev_img.px.format() != out_fmt
            || prev_img.px.width() != w
            || prev_img.px.height() != h
            || prev_field.w != w
            || prev_field.h != h
        {
            return None;
        }
        Some((|| {
            cx.check()?;
            if from == p.strokes.len() {
                return Ok(Applied {
                    value: prev_out.clone(),
                    space: None,
                    time: None,
                    state: Some(Arc::new(prev_field.clone())),
                });
            }
            let mut field = prev_field.clone();
            let dirty = apply_strokes_to_field(
                &mut field,
                p.strokes.iter_from(from),
                p.scale_level,
                cx.mon,
            )?;
            let value = if dirty.is_empty() {
                prev_out.clone()
            } else {
                let px = Raster::from_tiles_picked(
                    w,
                    h,
                    out_fmt,
                    None,
                    cx.mon,
                    &dirty,
                    Some(&prev_img.px),
                    |t, out| {
                        resample_liquify_tile(
                            &src_img.px,
                            &field,
                            p.filter,
                            p.edge,
                            out_fmt,
                            t,
                            out,
                            cx.mon,
                        )
                    },
                )?;
                Value::Image(Arc::new(Image {
                    px,
                    meta: src_img.meta.clone(),
                }))
            };
            Ok(Applied {
                value,
                space: None,
                time: None,
                state: Some(Arc::new(field)),
            })
        })())
    }

    fn parse_appended(
        prev: &LiquifyParams,
        field: &str,
        items: &[&serde_json::Value],
    ) -> Option<Result<LiquifyParams, Issues>> {
        if field != "strokes" {
            return None;
        }
        let mut strokes = prev.strokes.clone();
        for item in items {
            match serde_json::from_value::<LiquifyStroke>((*item).clone()) {
                Ok(s) => strokes.push(s),
                Err(e) => return Some(Err(unreadable_params(Self::ID, &e))),
            }
        }
        Some(Ok(LiquifyParams {
            strokes,
            filter: prev.filter,
            edge: prev.edge,
            scale_level: prev.scale_level,
        }))
    }

    fn infer_appended(
        prev: &LiquifyParams,
        prev_inferred: &Inferred,
        p: &LiquifyParams,
        inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Option<Result<Inferred, Issues>> {
        if prev.filter != p.filter
            || prev.edge != p.edge
            || prev.scale_level != p.scale_level
            || p.scale_level > MAX_LEVEL
        {
            return None;
        }
        let from = p.strokes.appended_since(&prev.strokes)?;
        let Some(Shape::Image { w, h, fmt }) = inputs.first().copied() else {
            return None;
        };
        let expected_prev_shape = Shape::Image {
            w,
            h,
            fmt: if prev.strokes.is_empty() {
                fmt
            } else {
                liquify_output_format(fmt, prev.edge)
            },
        };
        if prev_inferred.shape != expected_prev_shape || prev_inferred.cost > MAX_LIQUIFY_WORK {
            return None;
        }
        let base_work = if prev.strokes.is_empty() {
            0
        } else {
            prev_inferred.cost
        };
        Some((|| {
            expect_inputs(inputs, &Self::signature())?;
            if p.strokes.is_empty() {
                return Ok(Inferred {
                    shape: inputs[0],
                    space: SpaceMap::Identity,
                    time: TimeMap::Identity,
                    cost: 1,
                });
            }
            let added = p
                .strokes
                .iter_from(from)
                .enumerate()
                .map(|(k, s)| (from + k, s));
            let work = check_strokes(added, p.scale_level, w.max(), h.max(), base_work)?;
            Ok(Inferred {
                shape: Shape::Image {
                    w,
                    h,
                    fmt: liquify_output_format(fmt, p.edge),
                },
                space: SpaceMap::Reset,
                time: TimeMap::Identity,
                cost: work.max(1),
            })
        })())
    }

    fn preview(_p: &LiquifyParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &LiquifyParams,
        level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> LiquifyParams {
        let filter = match p.filter {
            WarpFilter::Lanczos3 => WarpFilter::Bilinear,
            other => other,
        };
        let scale_level = if p.strokes.is_empty() {
            0
        } else {
            level.min(MAX_LEVEL)
        };
        LiquifyParams {
            strokes: p.strokes.clone(),
            filter,
            edge: p.edge,
            scale_level,
        }
    }

    fn param_change(old: &LiquifyParams, new: &LiquifyParams, inputs: &[Shape]) -> Area {
        if old.scale_level != new.scale_level || old.filter != new.filter || old.edge != new.edge {
            return Area::All;
        }
        if old.strokes.is_empty() && new.strokes.is_empty() {
            return Area::Empty;
        }
        if old.strokes.is_empty() {
            return Area::All;
        }
        let Some(from) = new.strokes.appended_since(&old.strokes) else {
            return Area::All;
        };
        let Some(Shape::Image { w, h, .. }) = inputs.first().copied() else {
            return Area::All;
        };
        let (w_u, h_u) = (w.max(), h.max());
        let extra_pad = new.filter.radius();
        let mut rects = Rects::new();
        for s in new.strokes.iter_from(from) {
            if let Some(r) = stroke_bounds_rect(s, new.scale_level, extra_pad, w_u, h_u) {
                rects.push(r);
            }
        }
        if rects.is_empty() {
            Area::Empty
        } else {
            Area::frame(0, rects)
        }
    }

    fn examples() -> Vec<Example<LiquifyParams>> {
        let fpts = |coords: &[(i64, i64)]| {
            FixedPointList(
                coords
                    .iter()
                    .map(|&(x, y)| IPoint {
                        x: x * 256 + 128,
                        y: y * 256 + 128,
                    })
                    .collect(),
            )
        };
        let make = |tool, size, hardness, strength, spacing, coords: &[(i64, i64)]| LiquifyStroke {
            tool,
            size,
            hardness,
            strength,
            spacing,
            points: fpts(coords),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        };

        // 継続チャンク例（Push の skipFirst + carryRem + prevDab をゴールデンに固定する）
        let p0 = IPoint {
            x: 8 * 256 + 128,
            y: 12 * 256 + 128,
        };
        let p1 = IPoint {
            x: 16 * 256 + 128,
            y: 14 * 256 + 128,
        };
        let p2 = IPoint {
            x: 34 * 256 + 128,
            y: 22 * 256 + 128,
        };
        let step = liquify_dab_step(20, 20);
        let mut last_dab = p0;
        let carry = for_each_dab(&[p0, p1], step, 0, false, &crate::monitor::NoMonitor, |d| {
            last_dab = d;
            Ok(())
        })
        .unwrap_or(0);

        vec![
            Example {
                name: "empty-identity",
                params: LiquifyParams::default(),
                inputs: vec![InputGen::Checker {
                    w: 16,
                    h: 12,
                    fmt: PixelFormat::Rgb8,
                    cell: 4,
                }],
            },
            Example {
                name: "all-six-tools-across-tiles",
                params: LiquifyParams {
                    strokes: LiquifyStrokeList::from(vec![
                        make(
                            LiquifyTool::Push,
                            64,
                            50,
                            80,
                            15,
                            &[(220, 140), (260, 160), (295, 190)],
                        ),
                        make(
                            LiquifyTool::Bloat,
                            48,
                            30,
                            75,
                            20,
                            &[(256, 256), (270, 250)],
                        ),
                        make(
                            LiquifyTool::Pinch,
                            40,
                            70,
                            85,
                            20,
                            &[(120, 100), (150, 110)],
                        ),
                        make(
                            LiquifyTool::TwirlCw,
                            52,
                            40,
                            90,
                            20,
                            &[(360, 120), (380, 130)],
                        ),
                        make(LiquifyTool::TwirlCcw, 44, 60, 80, 25, &[(140, 230)]),
                        make(
                            LiquifyTool::Reconstruct,
                            36,
                            50,
                            100,
                            15,
                            &[(250, 155), (275, 175)],
                        ),
                    ]),
                    filter: WarpFilter::Lanczos3,
                    edge: LiquifyEdge::Clamp,
                    scale_level: 0,
                },
                inputs: vec![InputGen::Noise {
                    w: 520,
                    h: 300,
                    fmt: PixelFormat::Rgba8,
                    seed: 2431,
                }],
            },
            Example {
                name: "chunked-push-and-transparent-edge-rgb8",
                params: LiquifyParams {
                    strokes: LiquifyStrokeList::from(vec![
                        LiquifyStroke {
                            tool: LiquifyTool::Push,
                            size: 20,
                            hardness: 100,
                            strength: 90,
                            spacing: 20,
                            points: FixedPointList(vec![p0, p1]),
                            carry_rem: 0,
                            skip_first: false,
                            prev_dab: None,
                        },
                        LiquifyStroke {
                            tool: LiquifyTool::Push,
                            size: 20,
                            hardness: 100,
                            strength: 90,
                            spacing: 20,
                            points: FixedPointList(vec![p1, p2]),
                            carry_rem: u64::from(carry),
                            skip_first: true,
                            prev_dab: Some(last_dab),
                        },
                        make(LiquifyTool::Push, 24, 0, 100, 15, &[(0, 4), (10, 4)]),
                    ]),
                    filter: WarpFilter::Bilinear,
                    edge: LiquifyEdge::Transparent,
                    scale_level: 0,
                },
                inputs: vec![InputGen::Noise {
                    w: 48,
                    h: 36,
                    fmt: PixelFormat::Rgb8,
                    seed: 2432,
                }],
            },
            Example {
                name: "nearest-and-indexed8-promote",
                params: LiquifyParams {
                    strokes: LiquifyStrokeList::from(vec![
                        make(LiquifyTool::Bloat, 18, 40, 80, 20, &[(18, 14), (24, 16)]),
                        make(LiquifyTool::TwirlCcw, 16, 80, 75, 25, &[(12, 18)]),
                    ]),
                    filter: WarpFilter::Nearest,
                    edge: LiquifyEdge::Clamp,
                    scale_level: 0,
                },
                inputs: vec![InputGen::Noise {
                    w: 36,
                    h: 28,
                    fmt: PixelFormat::Indexed8,
                    seed: 2433,
                }],
            },
            Example {
                name: "gray16-scale-level1-reconstruct",
                params: LiquifyParams {
                    strokes: LiquifyStrokeList::from(vec![
                        make(LiquifyTool::Pinch, 32, 50, 90, 15, &[(28, 24), (44, 30)]),
                        make(LiquifyTool::Reconstruct, 24, 100, 100, 15, &[(36, 27)]),
                    ]),
                    filter: WarpFilter::Bilinear,
                    edge: LiquifyEdge::Clamp,
                    scale_level: 1,
                },
                inputs: vec![InputGen::Noise {
                    w: 40,
                    h: 32,
                    fmt: PixelFormat::Gray16,
                    seed: 2434,
                }],
            },
            Example {
                name: "rgba16-transparent-edge-lanczos3",
                params: LiquifyParams {
                    strokes: LiquifyStrokeList::from(vec![
                        make(LiquifyTool::Push, 22, 45, 85, 15, &[(2, 2), (16, 12)]),
                        make(LiquifyTool::TwirlCw, 20, 35, 95, 20, &[(26, 20)]),
                    ]),
                    filter: WarpFilter::Lanczos3,
                    edge: LiquifyEdge::Transparent,
                    scale_level: 0,
                },
                inputs: vec![InputGen::Noise {
                    w: 36,
                    h: 28,
                    fmt: PixelFormat::Rgba16,
                    seed: 2435,
                }],
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::NoMonitor;

    /// 窓展開経路と `MAX_WINDOW_PIXELS` 超過時の 0 バイト直接参照フォールバック経路が 1 ビット完全一致する。
    #[test]
    fn window_and_direct_resample_paths_match_bit_for_bit() {
        let formats = [
            PixelFormat::Rgb8,
            PixelFormat::Rgba8,
            PixelFormat::Rgba16,
            PixelFormat::Gray8,
            PixelFormat::GrayA16,
            PixelFormat::Indexed8,
        ];
        let strokes = [
            LiquifyStroke {
                tool: LiquifyTool::Push,
                size: 24,
                hardness: 45,
                strength: 90,
                spacing: 15,
                points: FixedPointList(vec![
                    IPoint {
                        x: 2 * 256 + 128,
                        y: 4 * 256 + 128,
                    },
                    IPoint {
                        x: 22 * 256 + 128,
                        y: 16 * 256 + 128,
                    },
                ]),
                carry_rem: 0,
                skip_first: false,
                prev_dab: None,
            },
            LiquifyStroke {
                tool: LiquifyTool::TwirlCw,
                size: 20,
                hardness: 30,
                strength: 85,
                spacing: 20,
                points: FixedPointList(vec![IPoint {
                    x: 28 * 256 + 128,
                    y: 20 * 256 + 128,
                }]),
                carry_rem: 0,
                skip_first: false,
                prev_dab: None,
            },
        ];
        let mut field = SparseDispField::new(36, 28).unwrap();
        let _ = apply_strokes_to_field(&mut field, strokes.iter(), 0, &NoMonitor).unwrap();
        let t = IRect::new(0, 0, 36, 28);

        for &fmt in &formats {
            let Value::Image(img) = InputGen::Noise {
                w: 36,
                h: 28,
                fmt,
                seed: 24377,
            }
            .generate()
            .unwrap() else {
                panic!("image");
            };
            for edge in [LiquifyEdge::Clamp, LiquifyEdge::Transparent] {
                let out_fmt = liquify_output_format(fmt, edge);
                let byte_len = 36 * 28 * out_fmt.bytes_per_pixel();
                for filter in [WarpFilter::Bilinear, WarpFilter::Lanczos3] {
                    let mut buf_win = vec![0u8; byte_len];
                    let mut buf_dir = vec![0u8; byte_len];
                    resample_liquify_tile_inner(
                        &img.px,
                        &field,
                        filter,
                        edge,
                        out_fmt,
                        t,
                        &mut buf_win,
                        &NoMonitor,
                        false,
                    )
                    .unwrap();
                    resample_liquify_tile_inner(
                        &img.px,
                        &field,
                        filter,
                        edge,
                        out_fmt,
                        t,
                        &mut buf_dir,
                        &NoMonitor,
                        true,
                    )
                    .unwrap();
                    assert_eq!(
                        buf_win, buf_dir,
                        "窓経路と直接参照経路が一致すること ({fmt:?} {edge:?} {filter:?})"
                    );
                }
            }
        }
    }
}
