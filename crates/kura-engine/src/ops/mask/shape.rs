//! `mask.shape` v1：空・矩形・楕円・パスから `Gray8` / `Gray16` マスクを生成する（M21 段 1。docs/editing.md §21.2）。
//!
//! - 入力 0 `ref: Image` は出力の寸法の基準のみを参照し、画素値・メタデータには一切依らない。
//!   `Dim::Exact` 確定寸法の画像では `Reach::Empty`、`Dim::AtMost` を含むときは `Reach::Global` を返す。
//! - 座標は単位 `1/256 px` の固定小数点整数（`FixedRect` / `FixedPointList`）。
//! - `Numeric::Exact`（全ターゲットでゴールデン `*`）：
//!   - `antialias == false` は矩形・楕円・パスすべてで画素中心点包含。
//!   - 矩形 AA は正確な重なり面積、楕円 AA は `1/512 px` 8×8 サブスキャンライン（256 ビット整数乗除＋整数平方根）、
//!     パス AA は `1/256 px` 8×8 サブスキャンライン（`i128` `div_round_half_even` 交点）で凍結する。
//! - 外接矩形外のタイルは O(1) で `Tile::Zero`（`kind == "empty"` は全面 `Tile::Zero`・ヒープ 0 B）。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::geom::{
    FIXED_COORD_LIMIT, FixedRect, IPoint, IRect, div_round_half_even, fixed_coord_ok, fixed_len_ok,
};
use crate::mapping::{SpaceMap, TimeMap};
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::mask::{MaskFormat, round_div_u64};
use crate::ops::util::{bad_param, image_of};
use crate::paint::{FixedPointList, MAX_PATH_SUBPATHS, MAX_PATH_VERTICES};
use crate::render::preview::Preview;
use crate::render::region::{FrameTiles, Reach, Tiles, base_image, pick_of};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::raster::alloc_zeroed;
use crate::value::{Image, ImageMeta, PixelFormat, Raster, TILE, TileChoice, Value};

/// 図形の種類。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShapeKind {
    Empty,
    #[default]
    Rect,
    Ellipse,
    Path,
}

/// パスの塗りつぶし規則。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FillRule {
    #[default]
    Nonzero,
    Evenodd,
}

fn default_true() -> bool {
    true
}

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShapeParams {
    /// 図形の種類（既定 `"rect"`）。
    #[serde(default)]
    pub kind: ShapeKind,
    /// 矩形／楕円の外接矩形（単位 `1/256 px`）。
    #[serde(default)]
    pub rect: FixedRect,
    /// 閉じたサブパスの列（単位 `1/256 px`）。
    #[serde(default)]
    pub path: Vec<FixedPointList>,
    /// パスの塗りつぶし規則（既定 `"nonzero"`）。
    #[serde(default, rename = "fillRule")]
    pub fill_rule: FillRule,
    /// アンチエイリアス（既定 `true`）。
    #[serde(default = "default_true")]
    pub antialias: bool,
    /// 出力マスクの形式（既定 `"gray8"`）。
    #[serde(default)]
    pub format: MaskFormat,
}

impl Default for ShapeParams {
    fn default() -> Self {
        Self {
            kind: ShapeKind::Rect,
            rect: FixedRect::default(),
            path: Vec::new(),
            fill_rule: FillRule::Nonzero,
            antialias: true,
            format: MaskFormat::Gray8,
        }
    }
}

impl OpParams for ShapeParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "kind",
                    ParamKind::Enum {
                        values: &["empty", "rect", "ellipse", "path"],
                    },
                    Unit::None,
                    json!("rect"),
                ),
                spec(
                    "rect",
                    ParamKind::FixedRect,
                    Unit::None,
                    json!({ "x": 0, "y": 0, "w": 0, "h": 0 }),
                )
                .when("kind", &["rect", "ellipse"])
                .source(),
                spec("path", ParamKind::FixedPath, Unit::None, json!([]))
                    .when("kind", &["path"])
                    .source(),
                spec(
                    "fillRule",
                    ParamKind::Enum {
                        values: &["nonzero", "evenodd"],
                    },
                    Unit::None,
                    json!("nonzero"),
                )
                .when("kind", &["path"]),
                spec("antialias", ParamKind::Bool, Unit::None, json!(true)),
                spec(
                    "format",
                    ParamKind::Enum {
                        values: &["gray8", "gray16"],
                    },
                    Unit::None,
                    json!("gray8"),
                )
                .advanced(),
            ],
        }
    }
}

/// 図形・パスからマスク画像を生成する。
pub struct MaskShape;

const INPUTS: &[PortSpec] = &[PortSpec::required("ref", &[ValueKind::Image])];

/// 256 ビット乗除：`⌊(a * b) / d⌋`（`d > 0` かつ商が `u128` に収まること）。
/// 通常の画像寸法（`< 4M px`）では単一 `u128` 乗算の高速経路を通り、巨大座標のみ 4 リム乗算＋128 段除算へ降りる。
pub(crate) fn mul_div_u128(a: u128, b: u128, d: u128) -> u128 {
    if let Some(prod) = a.checked_mul(b) {
        return prod / d;
    }
    let mask = u128::from(u64::MAX);
    let (a0, a1) = (a & mask, a >> 64);
    let (b0, b1) = (b & mask, b >> 64);
    let p00 = a0 * b0;
    let p01 = a0 * b1;
    let p10 = a1 * b0;
    let p11 = a1 * b1;
    let mid = (p00 >> 64) + (p01 & mask) + (p10 & mask);
    let lo = (p00 & mask) | (mid << 64);
    let hi = p11 + (p01 >> 64) + (p10 >> 64) + (mid >> 64);

    let mut rem = hi;
    let mut q = 0u128;
    for i in (0..128).rev() {
        let carry = (rem >> 127) != 0;
        let bit = (lo >> i) & 1;
        rem = (rem << 1) | bit;
        if carry || rem >= d {
            rem = rem.wrapping_sub(d);
            q |= 1u128 << i;
        }
    }
    q
}

fn validate_params(p: &ShapeParams) -> Result<(), Issues> {
    if !fixed_coord_ok(p.rect.x)
        || !fixed_coord_ok(p.rect.y)
        || !fixed_len_ok(p.rect.w)
        || !fixed_len_ok(p.rect.h)
    {
        return Err(Issues::one(
            Issue::error(IssueCode::OutOfRange, "rect が範囲の外です").param("rect"),
        ));
    }
    if p.path.len() > MAX_PATH_SUBPATHS {
        return Err(Issues::one(
            Issue::error(
                IssueCode::OutOfRange,
                format!("サブパスの数が上限（{MAX_PATH_SUBPATHS}）を超えています"),
            )
            .param("path"),
        ));
    }
    let mut total_verts = 0usize;
    for sp in &p.path {
        total_verts = total_verts.saturating_add(sp.0.len());
        if total_verts > MAX_PATH_VERTICES {
            return Err(Issues::one(
                Issue::error(
                    IssueCode::TooLarge,
                    format!("パスの総頂点数が上限（{MAX_PATH_VERTICES}）を超えています"),
                )
                .param("path"),
            ));
        }
        if sp
            .0
            .iter()
            .any(|pt| !fixed_coord_ok(pt.x) || !fixed_coord_ok(pt.y))
        {
            return Err(bad_param("path", "パスの座標が範囲の外です"));
        }
    }
    Ok(())
}

fn is_trivially_empty(p: &ShapeParams) -> bool {
    match p.kind {
        ShapeKind::Empty => true,
        ShapeKind::Rect | ShapeKind::Ellipse => p.rect.w == 0 || p.rect.h == 0,
        ShapeKind::Path => !p.path.iter().any(|sp| sp.0.len() >= 3),
    }
}

/// 1 画素のマスク値をタイルバッファへ書く。
#[inline]
fn write_mask_px(buf: &mut [u8], idx: usize, val: u32, is_16: bool) {
    if is_16 {
        let bytes = (val as u16).to_le_bytes();
        buf[idx * 2] = bytes[0];
        buf[idx * 2 + 1] = bytes[1];
    } else {
        buf[idx] = val as u8;
    }
}

/// 矩形の 1 タイルをラスタライズする。
fn rasterize_rect_tile(
    r: FixedRect,
    aa: bool,
    is_16: bool,
    rect: IRect,
) -> Result<TileChoice, EngineError> {
    if r.w == 0 || r.h == 0 {
        return Ok(TileChoice::Zero);
    }
    let rx0 = i128::from(r.x);
    let ry0 = i128::from(r.y);
    let rx1 = rx0 + i128::from(r.w);
    let ry1 = ry0 + i128::from(r.h);
    let tx0 = 256 * i128::from(rect.x);
    let ty0 = 256 * i128::from(rect.y);
    let tx1 = 256 * i128::from(rect.right());
    let ty1 = 256 * i128::from(rect.bottom());
    if rx1 <= tx0 || rx0 >= tx1 || ry1 <= ty0 || ry0 >= ty1 {
        return Ok(TileChoice::Zero);
    }

    let bpp = if is_16 { 2 } else { 1 };
    let max_val: u64 = if is_16 { 65_535 } else { 255 };
    let tw = rect.w as usize;
    let th = rect.h as usize;

    if !aa {
        // 画素中心 (256x + 128, 256y + 128) ∈ [rx0, rx1) × [ry0, ry1)
        let x_start = ((rx0 + 127).div_euclid(256)).max(i128::from(rect.x));
        let x_end = ((rx1 - 129).div_euclid(256) + 1).min(i128::from(rect.right()));
        let y_start = ((ry0 + 127).div_euclid(256)).max(i128::from(rect.y));
        let y_end = ((ry1 - 129).div_euclid(256) + 1).min(i128::from(rect.bottom()));
        if x_start >= x_end || y_start >= y_end {
            return Ok(TileChoice::Zero);
        }
        let mut buf = alloc_zeroed(tw * th * bpp)?;
        let lx0 = (x_start - i128::from(rect.x)) as usize;
        let lx1 = (x_end - i128::from(rect.x)) as usize;
        let ly0 = (y_start - i128::from(rect.y)) as usize;
        let ly1 = (y_end - i128::from(rect.y)) as usize;
        for ly in ly0..ly1 {
            let row_off = ly * tw;
            for lx in lx0..lx1 {
                write_mask_px(&mut buf, row_off + lx, max_val as u32, is_16);
            }
        }
        return Ok(TileChoice::Data(buf));
    }

    let x_start = rx0.div_euclid(256).max(i128::from(rect.x));
    let x_end = (rx1 + 255).div_euclid(256).min(i128::from(rect.right()));
    let y_start = ry0.div_euclid(256).max(i128::from(rect.y));
    let y_end = (ry1 + 255).div_euclid(256).min(i128::from(rect.bottom()));
    if x_start >= x_end || y_start >= y_end {
        return Ok(TileChoice::Zero);
    }
    let mut buf = alloc_zeroed(tw * th * bpp)?;

    for y in y_start..y_end {
        let py0 = 256 * y;
        let py1 = py0 + 256;
        let oy = (ry1.min(py1) - ry0.max(py0)).max(0) as u64;
        if oy == 0 {
            continue;
        }
        let ly = (y - i128::from(rect.y)) as usize;
        let row_off = ly * tw;
        for x in x_start..x_end {
            let px0 = 256 * x;
            let px1 = px0 + 256;
            let ox = (rx1.min(px1) - rx0.max(px0)).max(0) as u64;
            if ox == 0 {
                continue;
            }
            let val = round_div_u64(ox * oy * max_val, 65_536) as u32;
            let lx = (x - i128::from(rect.x)) as usize;
            write_mask_px(&mut buf, row_off + lx, val, is_16);
        }
    }
    Ok(TileChoice::Data(buf))
}

/// `1/512 px` 水平区間 `[left, right]` とタイル内の画素列 `[512x, 512(x+1))` との重なりを `cov` へ加算する。
#[inline]
fn add_span_512(cov: &mut [u16], tile_x: i128, tw: usize, left: i128, right: i128) {
    let tile_l = 512 * tile_x;
    let tile_r = 512 * (tile_x + tw as i128);
    let cl = left.max(tile_l);
    let cr = right.min(tile_r);
    if cl >= cr {
        return;
    }
    let first_x = (cl - tile_l).div_euclid(512) as usize;
    let last_x = (cr - 1 - tile_l).div_euclid(512) as usize;
    if first_x == last_x {
        cov[first_x] += (cr - cl) as u16;
        return;
    }
    let first_end = tile_l + 512 * (first_x as i128 + 1);
    cov[first_x] += (first_end - cl) as u16;
    for slot in &mut cov[(first_x + 1)..last_x] {
        *slot += 512;
    }
    let last_start = tile_l + 512 * (last_x as i128);
    cov[last_x] += (cr - last_start) as u16;
}

/// 楕円の 1 タイルを `1/512 px` 整数座標でラスタライズする。
fn rasterize_ellipse_tile(
    r: FixedRect,
    aa: bool,
    is_16: bool,
    rect: IRect,
) -> Result<TileChoice, EngineError> {
    if r.w == 0 || r.h == 0 {
        return Ok(TileChoice::Zero);
    }
    let rx0 = i128::from(r.x);
    let ry0 = i128::from(r.y);
    let rx1 = rx0 + i128::from(r.w);
    let ry1 = ry0 + i128::from(r.h);
    let tx0 = 256 * i128::from(rect.x);
    let ty0 = 256 * i128::from(rect.y);
    let tx1 = 256 * i128::from(rect.right());
    let ty1 = 256 * i128::from(rect.bottom());
    if rx1 <= tx0 || rx0 >= tx1 || ry1 <= ty0 || ry0 >= ty1 {
        return Ok(TileChoice::Zero);
    }

    let rw = u128::from(r.w);
    let rh = u128::from(r.h);
    let rw2 = rw * rw;
    let rh2 = rh * rh;
    let cx2 = 2 * rx0 + i128::from(r.w);
    let cy2 = 2 * ry0 + i128::from(r.h);
    let bpp = if is_16 { 2 } else { 1 };
    let max_val: u64 = if is_16 { 65_535 } else { 255 };
    let tw = rect.w as usize;
    let th = rect.h as usize;
    let tile_x = i128::from(rect.x);
    let tile_y = i128::from(rect.y);

    let y_start = ry0.div_euclid(256).max(tile_y);
    let y_end = (ry1 + 255).div_euclid(256).min(tile_y + th as i128);
    if y_start >= y_end {
        return Ok(TileChoice::Zero);
    }
    let mut buf = alloc_zeroed(tw * th * bpp)?;

    let ellipse_span = |ys: i128| -> Option<(i128, i128)> {
        let dy = (2 * ys - cy2).unsigned_abs();
        if dy >= rh {
            return None;
        }
        let rem = rh2 - dy * dy;
        let q = mul_div_u128(rw2, rem, rh2);
        let dx = q.isqrt() as i128;
        Some((cx2 - dx, cx2 + dx))
    };

    if !aa {
        for y in y_start..y_end {
            let yc = 256 * y + 128;
            let Some((left, right)) = ellipse_span(yc) else {
                continue;
            };
            // 中心 512x + 256 ∈ [left, right]
            let x0 = (left + 255).div_euclid(512).max(tile_x);
            let x1 = ((right - 256).div_euclid(512) + 1).min(tile_x + tw as i128);
            if x0 >= x1 {
                continue;
            }
            let ly = (y - tile_y) as usize;
            let row_off = ly * tw;
            for x in x0..x1 {
                let lx = (x - tile_x) as usize;
                write_mask_px(&mut buf, row_off + lx, max_val as u32, is_16);
            }
        }
        return Ok(TileChoice::Data(buf));
    }

    let mut cov = [0u16; TILE as usize];
    for y in y_start..y_end {
        cov[..tw].fill(0);
        let mut any = false;
        for s in 0..8i128 {
            let ys = 256 * y + 32 * s + 16;
            if let Some((left, right)) = ellipse_span(ys) {
                any = true;
                add_span_512(&mut cov[..tw], tile_x, tw, left, right);
            }
        }
        if !any {
            continue;
        }
        let ly = (y - tile_y) as usize;
        let row_off = ly * tw;
        for (lx, &c) in cov[..tw].iter().enumerate() {
            if c != 0 {
                let val = round_div_u64(u64::from(c) * max_val, 4096) as u32;
                write_mask_px(&mut buf, row_off + lx, val, is_16);
            }
        }
    }
    Ok(TileChoice::Data(buf))
}

/// 正規化済みパス辺（常に `y0 < y1`、元の向きが下向きなら `dir = +1`・上向きなら `-1`）。
#[derive(Debug, Clone, Copy)]
struct PathEdge {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
    dir: i32,
}

/// 閉じたサブパス列から非水平辺と外接矩形を集める。
struct PreparedPath {
    edges: Vec<PathEdge>,
    min_x: i64,
    max_x: i64,
    min_y: i64,
    max_y: i64,
}

impl PreparedPath {
    fn build(subpaths: &[FixedPointList]) -> Result<Option<Self>, EngineError> {
        let mut edge_count = 0usize;
        for sp in subpaths {
            let pts = &sp.0;
            if pts.len() < 3 {
                continue;
            }
            for i in 0..pts.len() {
                if pts[i].y != pts[(i + 1) % pts.len()].y {
                    edge_count += 1;
                }
            }
        }
        if edge_count == 0 {
            return Ok(None);
        }
        let mut edges = Vec::new();
        edges
            .try_reserve_exact(edge_count)
            .map_err(|_| EngineError::Limit("mask.shape のパス辺領域を確保できません".into()))?;
        let mut min_x = i64::MAX;
        let mut max_x = i64::MIN;
        let mut min_y = i64::MAX;
        let mut max_y = i64::MIN;
        for sp in subpaths {
            let pts = &sp.0;
            if pts.len() < 3 {
                continue;
            }
            for i in 0..pts.len() {
                let a = pts[i];
                let b = pts[(i + 1) % pts.len()];
                if a.y == b.y {
                    continue;
                }
                let (e, x_lo, x_hi) = if a.y < b.y {
                    (
                        PathEdge {
                            x0: a.x,
                            y0: a.y,
                            x1: b.x,
                            y1: b.y,
                            dir: 1,
                        },
                        a.x.min(b.x),
                        a.x.max(b.x),
                    )
                } else {
                    (
                        PathEdge {
                            x0: b.x,
                            y0: b.y,
                            x1: a.x,
                            y1: a.y,
                            dir: -1,
                        },
                        a.x.min(b.x),
                        a.x.max(b.x),
                    )
                };
                min_x = min_x.min(x_lo);
                max_x = max_x.max(x_hi);
                min_y = min_y.min(e.y0);
                max_y = max_y.max(e.y1);
                edges.push(e);
            }
        }
        Ok(Some(Self {
            edges,
            min_x,
            max_x,
            min_y,
            max_y,
        }))
    }
}

/// `1/256 px` 水平区間 `[left, right)` とタイル内の画素列 `[256x, 256(x+1))` との重なりを `cov` へ加算する。
#[inline]
fn add_span_256(cov: &mut [u16], tile_x: i128, tw: usize, left: i128, right: i128) {
    let tile_l = 256 * tile_x;
    let tile_r = 256 * (tile_x + tw as i128);
    let cl = left.max(tile_l);
    let cr = right.min(tile_r);
    if cl >= cr {
        return;
    }
    let first_x = (cl - tile_l).div_euclid(256) as usize;
    let last_x = (cr - 1 - tile_l).div_euclid(256) as usize;
    if first_x == last_x {
        cov[first_x] += (cr - cl) as u16;
        return;
    }
    let first_end = tile_l + 256 * (first_x as i128 + 1);
    cov[first_x] += (first_end - cl) as u16;
    for slot in &mut cov[(first_x + 1)..last_x] {
        *slot += 256;
    }
    let last_start = tile_l + 256 * (last_x as i128);
    cov[last_x] += (cr - last_start) as u16;
}

/// 走査線 `ys` と辺群との交点を集め、塗りつぶし規則に従う内側区間 `[x_l, x_r)` ごとに `on_span` を呼ぶ。
fn scan_path_line(
    edges: &[PathEdge],
    tile_edges: &[u32],
    ys: i64,
    even_odd: bool,
    xs: &mut Vec<(i64, i32)>,
    mut on_span: impl FnMut(i128, i128),
) -> Result<(), EngineError> {
    let cross_count = tile_edges
        .iter()
        .filter(|&&idx| {
            let e = &edges[idx as usize];
            e.y0 <= ys && ys < e.y1
        })
        .count();
    if cross_count < 2 {
        return Ok(());
    }
    xs.clear();
    if xs.capacity() < cross_count {
        xs.try_reserve_exact(cross_count)
            .map_err(|_| EngineError::Limit("mask.shape の交点作業領域を確保できません".into()))?;
    }
    for &idx in tile_edges {
        let e = &edges[idx as usize];
        if e.y0 <= ys && ys < e.y1 {
            let num = (i128::from(e.x1) - i128::from(e.x0)) * (i128::from(ys) - i128::from(e.y0));
            let den = i128::from(e.y1) - i128::from(e.y0);
            if let Some(dx) = div_round_half_even(num, den)
                && let Some(x) = e.x0.checked_add(dx)
            {
                xs.push((x, e.dir));
            }
        }
    }
    if xs.len() < 2 {
        return Ok(());
    }
    xs.sort_by_key(|&(x, _)| x);
    let mut winding = 0i32;
    let mut parity = false;
    let mut start: Option<i64> = None;
    for &(x, dir) in xs.iter() {
        let was_in = if even_odd { parity } else { winding != 0 };
        if even_odd {
            parity = !parity;
        } else {
            winding += dir;
        }
        let now_in = if even_odd { parity } else { winding != 0 };
        match (was_in, now_in) {
            (false, true) => start = Some(x),
            (true, false) => {
                if let Some(s) = start.take()
                    && s < x
                {
                    on_span(i128::from(s), i128::from(x));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// パスの 1 タイルを `1/256 px` 整数スキャンラインでラスタライズする。
fn rasterize_path_tile(
    path: &PreparedPath,
    even_odd: bool,
    aa: bool,
    is_16: bool,
    rect: IRect,
) -> Result<TileChoice, EngineError> {
    let tx0 = 256 * i128::from(rect.x);
    let ty0 = 256 * i128::from(rect.y);
    let tx1 = 256 * i128::from(rect.right());
    let ty1 = 256 * i128::from(rect.bottom());
    if i128::from(path.max_x) <= tx0
        || i128::from(path.min_x) >= tx1
        || i128::from(path.max_y) <= ty0
        || i128::from(path.min_y) >= ty1
    {
        return Ok(TileChoice::Zero);
    }

    let tw = rect.w as usize;
    let th = rect.h as usize;
    let tile_x = i128::from(rect.x);
    let tile_y = i128::from(rect.y);
    let y_start = i128::from(path.min_y).div_euclid(256).max(tile_y);
    let y_end = (i128::from(path.max_y) + 255)
        .div_euclid(256)
        .min(tile_y + th as i128);
    if y_start >= y_end {
        return Ok(TileChoice::Zero);
    }

    let tile_edge_count = path
        .edges
        .iter()
        .filter(|e| i128::from(e.y1) > ty0 && i128::from(e.y0) < ty1)
        .count();
    if tile_edge_count == 0 {
        return Ok(TileChoice::Zero);
    }
    let mut tile_edges: Vec<u32> = Vec::new();
    tile_edges
        .try_reserve_exact(tile_edge_count)
        .map_err(|_| EngineError::Limit("mask.shape のタイル辺添字を確保できません".into()))?;
    for (idx, e) in path.edges.iter().enumerate() {
        if i128::from(e.y1) > ty0 && i128::from(e.y0) < ty1 {
            tile_edges.push(idx as u32);
        }
    }

    let bpp = if is_16 { 2 } else { 1 };
    let max_val: u64 = if is_16 { 65_535 } else { 255 };
    let mut buf = alloc_zeroed(tw * th * bpp)?;
    let mut xs: Vec<(i64, i32)> = Vec::new();

    if !aa {
        for y in y_start..y_end {
            let yc = (256 * y + 128) as i64;
            let ly = (y - tile_y) as usize;
            let row_off = ly * tw;
            scan_path_line(
                &path.edges,
                &tile_edges,
                yc,
                even_odd,
                &mut xs,
                |left, right| {
                    // 中心 256x + 128 ∈ [left, right)
                    let x0 = (left + 127).div_euclid(256).max(tile_x);
                    let x1 = ((right - 129).div_euclid(256) + 1).min(tile_x + tw as i128);
                    for x in x0..x1 {
                        let lx = (x - tile_x) as usize;
                        write_mask_px(&mut buf, row_off + lx, max_val as u32, is_16);
                    }
                },
            )?;
        }
        return Ok(TileChoice::Data(buf));
    }

    let mut cov = [0u16; TILE as usize];
    for y in y_start..y_end {
        cov[..tw].fill(0);
        let mut any = false;
        for s in 0..8i128 {
            let ys = (256 * y + 32 * s + 16) as i64;
            scan_path_line(
                &path.edges,
                &tile_edges,
                ys,
                even_odd,
                &mut xs,
                |left, right| {
                    any = true;
                    add_span_256(&mut cov[..tw], tile_x, tw, left, right);
                },
            )?;
        }
        if !any {
            continue;
        }
        let ly = (y - tile_y) as usize;
        let row_off = ly * tw;
        for (lx, &c) in cov[..tw].iter().enumerate() {
            if c != 0 {
                let val = round_div_u64(u64::from(c) * max_val, 2048) as u32;
                write_mask_px(&mut buf, row_off + lx, val, is_16);
            }
        }
    }
    Ok(TileChoice::Data(buf))
}

fn render_shape(
    p: &ShapeParams,
    w: u32,
    h: u32,
    mon: &dyn Monitor,
    pick: Option<&Tiles>,
    prev_base: Option<&Raster>,
) -> Result<Raster, EngineError> {
    let out_fmt = p.format.pixel_format();
    let is_16 = out_fmt == PixelFormat::Gray16;
    if p.kind == ShapeKind::Empty || is_trivially_empty(p) {
        if pick.is_none() {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            return Raster::zeroed(w, h, out_fmt, None);
        }
        return Raster::from_tile_choices(
            w,
            h,
            out_fmt,
            None,
            mon,
            pick,
            prev_base,
            None,
            |_, _, _| Ok(TileChoice::Zero),
        );
    }
    match p.kind {
        ShapeKind::Empty => Raster::zeroed(w, h, out_fmt, None),
        ShapeKind::Rect => Raster::from_tile_choices(
            w,
            h,
            out_fmt,
            None,
            mon,
            pick,
            prev_base,
            None,
            |_, _, rect| rasterize_rect_tile(p.rect, p.antialias, is_16, rect),
        ),
        ShapeKind::Ellipse => Raster::from_tile_choices(
            w,
            h,
            out_fmt,
            None,
            mon,
            pick,
            prev_base,
            None,
            |_, _, rect| rasterize_ellipse_tile(p.rect, p.antialias, is_16, rect),
        ),
        ShapeKind::Path => {
            let Some(prepared) = PreparedPath::build(&p.path)? else {
                if pick.is_none() {
                    if mon.canceled() {
                        return Err(EngineError::Canceled);
                    }
                    return Raster::zeroed(w, h, out_fmt, None);
                }
                return Raster::from_tile_choices(
                    w,
                    h,
                    out_fmt,
                    None,
                    mon,
                    pick,
                    prev_base,
                    None,
                    |_, _, _| Ok(TileChoice::Zero),
                );
            };
            let even_odd = p.fill_rule == FillRule::Evenodd;
            Raster::from_tile_choices(
                w,
                h,
                out_fmt,
                None,
                mon,
                pick,
                prev_base,
                None,
                |_, _, rect| rasterize_path_tile(&prepared, even_odd, p.antialias, is_16, rect),
            )
        }
    }
}

fn scale_fixed_coord(v: i64, level: u8) -> i64 {
    let d = 1i128 << u32::from(level.min(62));
    div_round_half_even(i128::from(v), d)
        .unwrap_or(v >> u32::from(level.min(62)))
        .clamp(-FIXED_COORD_LIMIT, FIXED_COORD_LIMIT)
}

fn scale_fixed_len(v: u64, level: u8) -> u64 {
    let d = 1i128 << u32::from(level.min(62));
    let s = div_round_half_even(i128::from(v), d).unwrap_or(0).max(0) as u64;
    s.min(FIXED_COORD_LIMIT as u64)
}

impl Op for MaskShape {
    const ID: &'static str = "mask.shape";
    const VERSION: u16 = 1;
    type Params = ShapeParams;

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Exact,
            meta: MetaAccess::Write,
        }
    }

    fn infer(p: &ShapeParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        validate_params(p)?;
        let Shape::Image { w, h, .. } = inputs[0] else {
            return Err(Issues::none());
        };
        let cost = if is_trivially_empty(p) {
            1
        } else {
            w.max().saturating_mul(h.max()).max(1)
        };
        Ok(Inferred {
            shape: Shape::Image {
                w,
                h,
                fmt: p.format.pixel_format(),
            },
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost,
        })
    }

    fn output_bytes(p: &ShapeParams, _inputs: &[Shape], out: &Shape) -> u64 {
        if is_trivially_empty(p) {
            0
        } else {
            out.value_bytes()
        }
    }

    fn work_bytes(p: &ShapeParams, _inputs: &[Shape], _out: &Shape) -> Work {
        if p.kind != ShapeKind::Path {
            return Work::ZERO;
        }
        let edges: u64 = p
            .path
            .iter()
            .filter(|sp| sp.0.len() >= 3)
            .map(|sp| sp.0.len() as u64)
            .sum();
        if edges == 0 {
            return Work::ZERO;
        }
        let shared = edges.saturating_mul(std::mem::size_of::<PathEdge>() as u64);
        // 並列タスクごとの作業領域：tile_edges (Vec<u32>) ＋ 交点列 xs (Vec<(i64, i32)>) ＋ 安定ソート一時領域 (len / 2)
        let xs_unit = std::mem::size_of::<(i64, i32)>() as u64;
        let per_edge = (std::mem::size_of::<u32>() as u64)
            .saturating_add(xs_unit)
            .saturating_add(xs_unit / 2);
        let per_task = edges.saturating_mul(per_edge);
        Work { shared, per_task }
    }

    fn apply(
        p: &ShapeParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let img = image_of(inputs[0], Self::ID)?;
        let px = render_shape(p, img.px.width(), img.px.height(), cx.mon, None, None)?;
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }))))
    }

    const REGION: bool = true;

    fn reach(_p: &ShapeParams, inputs: &[Shape]) -> Reach {
        match inputs.first() {
            Some(Shape::Image {
                w: Dim::Exact(_),
                h: Dim::Exact(_),
                ..
            }) => Reach::Empty,
            _ => Reach::Global,
        }
    }

    fn apply_region(
        p: &ShapeParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some((|| {
            cx.check()?;
            let img = image_of(inputs[0], Self::ID)?;
            let pick = pick_of(tiles, 0, img.px.width(), img.px.height());
            let prev = base_image(base)?;
            let px = render_shape(
                p,
                img.px.width(),
                img.px.height(),
                cx.mon,
                Some(&pick),
                prev,
            )?;
            Ok(Applied::value(Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }))))
        })())
    }

    fn preview(_p: &ShapeParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &ShapeParams,
        level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> ShapeParams {
        ShapeParams {
            kind: p.kind,
            rect: FixedRect {
                x: scale_fixed_coord(p.rect.x, level),
                y: scale_fixed_coord(p.rect.y, level),
                w: scale_fixed_len(p.rect.w, level),
                h: scale_fixed_len(p.rect.h, level),
            },
            path: p
                .path
                .iter()
                .map(|sp| {
                    FixedPointList(
                        sp.0.iter()
                            .map(|pt| IPoint {
                                x: scale_fixed_coord(pt.x, level),
                                y: scale_fixed_coord(pt.y, level),
                            })
                            .collect(),
                    )
                })
                .collect(),
            fill_rule: p.fill_rule,
            antialias: p.antialias,
            format: p.format,
        }
    }

    fn examples() -> Vec<Example<ShapeParams>> {
        let star = FixedPointList(vec![
            IPoint {
                x: 24 * 256,
                y: 2 * 256 + 64,
            },
            IPoint {
                x: 34 * 256 + 128,
                y: 36 * 256 + 32,
            },
            IPoint {
                x: 4 * 256 + 96,
                y: 14 * 256 + 192,
            },
            IPoint {
                x: 43 * 256 + 160,
                y: 14 * 256 + 192,
            },
            IPoint {
                x: 13 * 256 + 128,
                y: 36 * 256 + 32,
            },
        ]);
        vec![
            Example {
                name: "empty-gray8",
                params: ShapeParams {
                    kind: ShapeKind::Empty,
                    ..ShapeParams::default()
                },
                inputs: vec![InputGen::Noise {
                    w: 32,
                    h: 24,
                    fmt: PixelFormat::Rgb8,
                    seed: 301,
                }],
            },
            Example {
                name: "rect-subpixel-gray8",
                params: ShapeParams {
                    kind: ShapeKind::Rect,
                    rect: FixedRect {
                        x: 4 * 256 + 64,
                        y: 3 * 256 + 192,
                        w: 270 * 256 + 128,
                        h: 18 * 256 + 96,
                    },
                    antialias: true,
                    format: MaskFormat::Gray8,
                    ..ShapeParams::default()
                },
                inputs: vec![InputGen::Noise {
                    w: 300,
                    h: 40,
                    fmt: PixelFormat::Rgba8,
                    seed: 302,
                }],
            },
            Example {
                name: "ellipse-odd-gray16",
                params: ShapeParams {
                    kind: ShapeKind::Ellipse,
                    rect: FixedRect {
                        x: 5 * 256 + 37,
                        y: 4 * 256 + 11,
                        w: 31 * 256 + 113,
                        h: 23 * 256 + 5,
                    },
                    antialias: true,
                    format: MaskFormat::Gray16,
                    ..ShapeParams::default()
                },
                inputs: vec![InputGen::Noise {
                    w: 48,
                    h: 36,
                    fmt: PixelFormat::Rgb16,
                    seed: 303,
                }],
            },
            Example {
                name: "path-star-evenodd",
                params: ShapeParams {
                    kind: ShapeKind::Path,
                    path: vec![star.clone()],
                    fill_rule: FillRule::Evenodd,
                    antialias: true,
                    format: MaskFormat::Gray8,
                    ..ShapeParams::default()
                },
                inputs: vec![InputGen::Noise {
                    w: 48,
                    h: 40,
                    fmt: PixelFormat::Rgb8,
                    seed: 304,
                }],
            },
            Example {
                name: "path-star-nonzero-noaa",
                params: ShapeParams {
                    kind: ShapeKind::Path,
                    path: vec![star],
                    fill_rule: FillRule::Nonzero,
                    antialias: false,
                    format: MaskFormat::Gray8,
                    ..ShapeParams::default()
                },
                inputs: vec![InputGen::Noise {
                    w: 48,
                    h: 40,
                    fmt: PixelFormat::Gray8,
                    seed: 305,
                }],
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mul_div_u128_matches_exact_including_256bit_path() {
        // 小さい値：通常の u128 乗除と一致
        for &(a, b, d) in &[
            (0u128, 123, 7),
            (1_000_000, 999_999, 1_000_000),
            (
                u128::from(u64::MAX),
                u128::from(u64::MAX),
                u128::from(u64::MAX),
            ),
        ] {
            assert_eq!(mul_div_u128(a, b, d), (a * b) / d);
        }
        // 巨大値（a * b > u128::MAX、256 ビット経路を確実に通す）
        let rw = u128::from(FIXED_COORD_LIMIT as u64); // 2^39
        let rw2 = rw * rw; // 2^78
        assert!(rw2.checked_mul(rw2).is_none());
        // (rw2 * (rw2 - 1)) / rw2 == rw2 - 1
        assert_eq!(mul_div_u128(rw2, rw2 - 1, rw2), rw2 - 1);
        // (rw2 * (rw2 / 4)) / rw2 == rw2 / 4
        assert_eq!(mul_div_u128(rw2, rw2 / 4, rw2), rw2 / 4);
        // (rw2 * (3 * rw2 / 4)) / rw2 == 3 * rw2 / 4
        assert_eq!(mul_div_u128(rw2, (rw2 / 4) * 3, rw2), (rw2 / 4) * 3);
    }
}
