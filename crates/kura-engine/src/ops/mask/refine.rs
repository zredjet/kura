//! `mask.refine` v1：マスクを整える（広げる・狭める・境界のぼかし・反転。M21 段 1。docs/editing.md §21.2）。
//!
//! - 適用順序は **`morph` → `feather` → `invert`** で凍結する。
//! - `morph`（`±100 px`）：多値グレースケールでも半径非依存 $O(1)/\text{px}$ の正 8 角形 4 パス分離
//!   Van Herk–Gil–Werman（$r_{\text{hv}} \ge 1,\; r_{\text{hv}} + 2 r_{\text{diag}} = r$）。
//!   `clamp-to-edge` はパス 1 前の $(w_T + 2r) \times (h_T + 2r)$ 入力窓読み込み時の 1 回のみとし、
//!   `apply` と `apply_region` の両方で完全に同一のタイル窓カーネルを実行する（純整数 `Numeric::Exact`）。
//! - `feather`（`0..=250 px`）：`ops::filter::blur_core` を `BlurSpace::Encoded` で共有し、
//!   近傍支持領域がすべて `Tile::Zero` のタイルは短絡する。
//! - `morph != 0 && feather > 0.0` の `apply_region` では、中間 `morph` ラスタを要求 `pick` から
//!   `blur_reach(feather)` 広げたタイル群で計算して `PassError::Hole` を起こさない。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::geom::IRect;
use crate::mapping::{SpaceMap, TimeMap};
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::filter::blur_core::{BlurPlan, BlurSpace, SCALE, apply_blur, blur_work_bytes};
use crate::ops::filter::scale_positive;
use crate::ops::mask::expect_mask_shape;
use crate::ops::util::image_of;
use crate::render::preview::{Preview, scale_len};
use crate::render::region::{FrameTiles, Reach, Tiles, base_image, pick_of};
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::raster::alloc_zeroed;
use crate::value::{Image, ImageMeta, PixelFormat, Raster, TILE, TileChoice, Value};

/// 引数。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RefineParams {
    /// 広げる／狭める半径（`-100..=100` px、既定 `0`）。正＝膨張、負＝収縮。
    pub morph: i32,
    /// 境界のぼかし半径 σ（`0.0..=250.0` px、既定 `0.0`）。
    pub feather: f64,
    /// 反転（既定 `false`）。
    pub invert: bool,
}

impl RefineParams {
    fn is_identity(&self) -> bool {
        self.morph == 0 && self.feather <= 0.0 && !self.invert
    }
}

impl OpParams for RefineParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "morph",
                    ParamKind::Int {
                        min: -100,
                        max: 100,
                        step: 1,
                    },
                    Unit::Px,
                    json!(0),
                ),
                spec(
                    "feather",
                    ParamKind::Float {
                        min: 0.0,
                        max: 250.0,
                        step: 0.5,
                    },
                    Unit::Px,
                    json!(0.0),
                ),
                spec("invert", ParamKind::Bool, Unit::None, json!(false)),
            ],
        }
    }
}

/// マスクを整える（広げる・狭める・境界のぼかし・反転）。
pub struct MaskRefine;

const INPUTS: &[PortSpec] = &[PortSpec::required("mask", &[ValueKind::Image])];

/// 正 8 角形 4 パス分離モルフォロジーのステップ組 `(r_hv, r_diag)`（凍結式）。
/// `r == 0` は `(0, 0)`、`r >= 1` は常に `r_hv >= 1` かつ `r_hv + 2 * r_diag == r` を満たす。
pub const fn morph_steps(r: u32) -> (u32, u32) {
    if r <= 2 {
        return (r, 0);
    }
    let approx = (r * 293 + 500) / 1000;
    let cap = (r - 1) / 2;
    let r_diag = if approx < cap { approx } else { cap };
    let r_hv = r - 2 * r_diag;
    (r_hv, r_diag)
}

/// 失敗時に `Limit` を返す `Vec<u16>` 確保。
fn try_vec_u16(len: usize) -> Result<Vec<u16>, EngineError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| {
        EngineError::Limit(format!("{} バイトを確保できません", len.saturating_mul(2)))
    })?;
    v.resize(len, 0);
    Ok(v)
}

/// 1 次元固定窓 Van Herk–Gil–Werman（1 出力画素あたり比較 3 回、半径非依存 $O(1)/\text{px}$）。
/// `src.len() == dst.len() + 2 * rad` かつ `rad >= 1` を前提とする。
fn vhgw_1d(src: &[u16], dst: &mut [u16], rad: usize, dilate: bool, g: &mut [u16], h: &mut [u16]) {
    let n = src.len();
    let out_len = dst.len();
    let k = 2 * rad + 1;
    debug_assert!(rad >= 1 && n == out_len + 2 * rad);

    let mut start = 0;
    if dilate {
        while start < n {
            let end = (start + k).min(n);
            let mut acc = src[start];
            g[start] = acc;
            for i in (start + 1)..end {
                acc = acc.max(src[i]);
                g[i] = acc;
            }
            let mut acc = src[end - 1];
            h[end - 1] = acc;
            for i in (start..(end - 1)).rev() {
                acc = acc.max(src[i]);
                h[i] = acc;
            }
            start = end;
        }
        for j in 0..out_len {
            dst[j] = h[j].max(g[j + k - 1]);
        }
    } else {
        while start < n {
            let end = (start + k).min(n);
            let mut acc = src[start];
            g[start] = acc;
            for i in (start + 1)..end {
                acc = acc.min(src[i]);
                g[i] = acc;
            }
            let mut acc = src[end - 1];
            h[end - 1] = acc;
            for i in (start..(end - 1)).rev() {
                acc = acc.min(src[i]);
                h[i] = acc;
            }
            start = end;
        }
        for j in 0..out_len {
            dst[j] = h[j].min(g[j + k - 1]);
        }
    }
}

/// タイル `rect` から半径 `radius` 広げた入力支持領域がすべて `Tile::Zero` か。
/// `is_zero_tile` は無効タイルに触れると `holes_read` を立て `false` を返すため、`reach_is_sound` を壊さない。
fn support_all_zero(src: &Raster, rect: IRect, radius: u32) -> bool {
    let r = i64::from(radius);
    let w = i64::from(src.width());
    let h = i64::from(src.height());
    let x0 = (rect.x - r).clamp(0, w - 1) as u32;
    let x1 = (rect.right() - 1 + r).clamp(0, w - 1) as u32;
    let y0 = (rect.y - r).clamp(0, h - 1) as u32;
    let y1 = (rect.bottom() - 1 + r).clamp(0, h - 1) as u32;
    let tx0 = x0 / TILE;
    let tx1 = x1 / TILE;
    let ty0 = y0 / TILE;
    let ty1 = y1 / TILE;
    (ty0..=ty1).all(|ty| (tx0..=tx1).all(|tx| src.is_zero_tile(tx, ty)))
}

/// 単一入力窓 `(tw + 2r) × (th + 2r)` へ端延長（`clamp-to-edge`）で読み込む。
fn load_morph_window(src: &Raster, rect: IRect, r: u32, dst: &mut [u16]) {
    let img_w = src.width() as i64;
    let img_h = src.height() as i64;
    let is_16 = src.format() == PixelFormat::Gray16;
    let r_i = i64::from(r);
    let win_w = rect.w as usize + 2 * r as usize;
    let win_h = rect.h as usize + 2 * r as usize;
    let x_origin = rect.x - r_i;
    let y_origin = rect.y - r_i;

    for wy in 0..win_h {
        let sy = (y_origin + wy as i64).clamp(0, img_h - 1) as u32;
        let ty = sy / TILE;
        let ly = (sy - ty * TILE) as usize;
        let row = &mut dst[wy * win_w..(wy + 1) * win_w];

        // 左クランプ区間・本体タイル跨ぎ・右クランプ区間を順に埋める
        let mut wx = 0usize;
        while wx < win_w {
            let sx_raw = x_origin + wx as i64;
            if sx_raw < 0 {
                let count = ((-sx_raw) as usize).min(win_w - wx);
                let tile = src.tile(0, ty);
                let tr_w = src.tile_rect(0, ty).w as usize;
                let v = if is_16 {
                    let off = (ly * tr_w) * 2;
                    u16::from_le_bytes([tile[off], tile[off + 1]])
                } else {
                    u16::from(tile[ly * tr_w])
                };
                row[wx..wx + count].fill(v);
                wx += count;
            } else if sx_raw >= img_w {
                let last_x = (img_w - 1) as u32;
                let tx = last_x / TILE;
                let lx = (last_x - tx * TILE) as usize;
                let tile = src.tile(tx, ty);
                let tr_w = src.tile_rect(tx, ty).w as usize;
                let v = if is_16 {
                    let off = (ly * tr_w + lx) * 2;
                    u16::from_le_bytes([tile[off], tile[off + 1]])
                } else {
                    u16::from(tile[ly * tr_w + lx])
                };
                row[wx..].fill(v);
                break;
            } else {
                let sx = sx_raw as u32;
                let tx = sx / TILE;
                let tr = src.tile_rect(tx, ty);
                let tr_w = tr.w as usize;
                let lx = (sx - tr.x as u32) as usize;
                let avail = (tr_w - lx).min(win_w - wx);
                let tile = src.tile(tx, ty);
                let base = ly * tr_w + lx;
                if is_16 {
                    for i in 0..avail {
                        let off = (base + i) * 2;
                        row[wx + i] = u16::from_le_bytes([tile[off], tile[off + 1]]);
                    }
                } else {
                    for i in 0..avail {
                        row[wx + i] = u16::from(tile[base + i]);
                    }
                }
                wx += avail;
            }
        }
    }
}

/// 1 タイル分の正 8 角形 4 パス VHGW を実行する（`apply`・`apply_region` 同一カーネル）。
fn morph_tile(
    src: &Raster,
    rect: IRect,
    morph: i32,
    invert: bool,
) -> Result<TileChoice, EngineError> {
    let r = morph.unsigned_abs();
    let is_16 = src.format() == PixelFormat::Gray16;
    let bpp = if is_16 { 2 } else { 1 };
    let tw = rect.w as usize;
    let th = rect.h as usize;

    if support_all_zero(src, rect, r) {
        if !invert {
            return Ok(TileChoice::Zero);
        }
        let mut buf = alloc_zeroed(tw * th * bpp)?;
        buf.fill(0xFF);
        return Ok(TileChoice::Data(buf));
    }

    let dilate = morph > 0;
    let (r_hv, r_diag) = morph_steps(r);
    let r_u = r as usize;
    let hv = r_hv as usize;
    let diag = r_diag as usize;

    // パス 1 前の単一入力窓読み込み（ここでのみ clamp-to-edge）
    let w0 = tw + 2 * r_u;
    let h0 = th + 2 * r_u;
    let mut buf_a = try_vec_u16(w0 * h0)?;
    load_morph_window(src, rect, r, &mut buf_a);

    let max_line = w0.max(h0);
    let mut g = try_vec_u16(max_line)?;
    let mut h = try_vec_u16(max_line)?;
    let mut line_in = try_vec_u16(max_line)?;
    let mut line_out = try_vec_u16(max_line)?;

    // パス 1：水平 [-r_hv, +r_hv]（横マージン r → 2*r_diag、縦マージン r 維持）
    let w1 = w0 - 2 * hv;
    let h1 = h0;
    let mut buf_b = try_vec_u16(w1 * h1)?;
    for y in 0..h0 {
        vhgw_1d(
            &buf_a[y * w0..(y + 1) * w0],
            &mut buf_b[y * w1..(y + 1) * w1],
            hv,
            dilate,
            &mut g,
            &mut h,
        );
    }

    // パス 2：垂直 [-r_hv, +r_hv]（横マージン 2*r_diag 維持、縦マージン r → 2*r_diag）
    let w2 = w1;
    let h2 = h1 - 2 * hv;
    buf_a.resize(w2 * h2, 0);
    for x in 0..w1 {
        for y in 0..h1 {
            line_in[y] = buf_b[y * w1 + x];
        }
        vhgw_1d(
            &line_in[..h1],
            &mut line_out[..h2],
            hv,
            dilate,
            &mut g,
            &mut h,
        );
        for y in 0..h2 {
            buf_a[y * w2 + x] = line_out[y];
        }
    }

    let final_slice: &[u16] = if diag == 0 {
        &buf_a[..tw * th]
    } else {
        // パス 3：+45° 対角 (k, k)（縦横マージン 2*r_diag → r_diag）
        let w3 = tw + 2 * diag;
        let h3 = th + 2 * diag;
        buf_b.resize(w3 * h3, 0);
        for d in -(h3 as isize - 1)..=(w3 as isize - 1) {
            let (ox0, oy0) = if d >= 0 {
                (d as usize, 0usize)
            } else {
                (0usize, (-d) as usize)
            };
            let len = (w3 - ox0).min(h3 - oy0);
            let in_len = len + 2 * diag;
            for i in 0..in_len {
                line_in[i] = buf_a[(oy0 + i) * w2 + (ox0 + i)];
            }
            vhgw_1d(
                &line_in[..in_len],
                &mut line_out[..len],
                diag,
                dilate,
                &mut g,
                &mut h,
            );
            for j in 0..len {
                buf_b[(oy0 + j) * w3 + (ox0 + j)] = line_out[j];
            }
        }

        // パス 4：-45° 対角 (k, -k)（縦横マージン r_diag → 0）
        buf_a.resize(tw * th, 0);
        for s in 0..=(tw + th - 2) {
            let oy0 = s.min(th - 1);
            let ox0 = s - oy0;
            let len = (tw - ox0).min(oy0 + 1);
            let in_len = len + 2 * diag;
            for i in 0..in_len {
                line_in[i] = buf_b[(oy0 + 2 * diag - i) * w3 + (ox0 + i)];
            }
            vhgw_1d(
                &line_in[..in_len],
                &mut line_out[..len],
                diag,
                dilate,
                &mut g,
                &mut h,
            );
            for j in 0..len {
                buf_a[(oy0 - j) * tw + (ox0 + j)] = line_out[j];
            }
        }
        &buf_a[..tw * th]
    };

    let mut out = alloc_zeroed(tw * th * bpp)?;
    if is_16 {
        for (i, &v) in final_slice.iter().enumerate() {
            let v = if invert { !v } else { v };
            let bytes = v.to_le_bytes();
            out[i * 2] = bytes[0];
            out[i * 2 + 1] = bytes[1];
        }
    } else {
        for (i, &v) in final_slice.iter().enumerate() {
            let b = v as u8;
            out[i] = if invert { !b } else { b };
        }
    }
    Ok(TileChoice::Data(out))
}

fn run_morph(
    src: &Raster,
    morph: i32,
    invert: bool,
    mon: &dyn Monitor,
    pick: Option<&Tiles>,
    prev_base: Option<&Raster>,
) -> Result<Raster, EngineError> {
    Raster::from_tile_choices(
        src.width(),
        src.height(),
        src.format(),
        None,
        mon,
        pick,
        prev_base,
        None,
        |_, _, rect| morph_tile(src, rect, morph, invert),
    )
}

#[derive(Debug, PartialEq, Eq)]
enum HaloPlan {
    Empty,
    Full,
    Subs(Vec<IRect>),
}

#[inline]
fn rect_contains(outer: IRect, inner: IRect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.right() >= inner.right()
        && outer.bottom() >= inner.bottom()
}

/// ハロータイル上で近傍 `pick` タイルから集めた重なり部分矩形群を正規化する：
/// 1 つでもタイル全面に達していれば `Full`（`morph_tile` 1 回で完了）、そうでなければ
/// 他の部分矩形へ完全包含される重複矩形を除いた最小集合だけを返す。
fn prune_halo_subs(tile_rect: IRect, raw: &[IRect]) -> HaloPlan {
    if raw.is_empty() {
        return HaloPlan::Empty;
    }
    if raw.contains(&tile_rect) {
        return HaloPlan::Full;
    }
    let mut kept = Vec::with_capacity(raw.len());
    for (i, &r) in raw.iter().enumerate() {
        let redundant = raw
            .iter()
            .enumerate()
            .any(|(j, &other)| j != i && rect_contains(other, r) && (other != r || j < i));
        if !redundant {
            kept.push(r);
        }
    }
    if kept.is_empty() {
        HaloPlan::Empty
    } else {
        HaloPlan::Subs(kept)
    }
}

fn run_morph_for_feather(
    src: &Raster,
    morph: i32,
    blur_support: u32,
    pick: &Tiles,
    mon: &dyn Monitor,
) -> Result<Raster, EngineError> {
    let w = src.width();
    let h = src.height();
    let fmt = src.format();
    let bpp = fmt.bytes_per_pixel();
    let morph_pick = expand_tiles(pick, w, h, blur_support);
    let tile_rad = blur_support.div_ceil(TILE);
    let s = i64::from(blur_support);
    let tx_n = src.tiles_x();
    let ty_n = src.tiles_y();

    Raster::from_tile_choices(
        w,
        h,
        fmt,
        None,
        mon,
        Some(&morph_pick),
        None,
        None,
        |tx, ty, tile_rect| {
            if pick.contains(tx, ty) {
                return morph_tile(src, tile_rect, morph, false);
            }
            // 境界外周タイルは `blur_core` が実際に読む `pick` の `blur_support` 拡張重なり部分だけ計算し、
            // 申告 `Reach = |morph| + blur_reach` の外の無効タイル（穴）へ決して踏み込まない。
            let ptx0 = tx.saturating_sub(tile_rad);
            let ptx1 = tx.saturating_add(tile_rad).min(tx_n - 1);
            let pty0 = ty.saturating_sub(tile_rad);
            let pty1 = ty.saturating_add(tile_rad).min(ty_n - 1);
            let mut raw = Vec::new();

            for pty in pty0..=pty1 {
                for ptx in ptx0..=ptx1 {
                    if !pick.contains(ptx, pty) {
                        continue;
                    }
                    let pr = src.tile_rect(ptx, pty);
                    let ex0 = (pr.x - s).max(tile_rect.x);
                    let ey0 = (pr.y - s).max(tile_rect.y);
                    let ex1 = (pr.right() + s).min(tile_rect.right());
                    let ey1 = (pr.bottom() + s).min(tile_rect.bottom());
                    if ex0 >= ex1 || ey0 >= ey1 {
                        continue;
                    }
                    let sub = IRect::new(ex0, ey0, (ex1 - ex0) as u32, (ey1 - ey0) as u32);
                    if sub == tile_rect {
                        return morph_tile(src, tile_rect, morph, false);
                    }
                    raw.push(sub);
                }
            }

            let subs = match prune_halo_subs(tile_rect, &raw) {
                HaloPlan::Empty => return Ok(TileChoice::Zero),
                HaloPlan::Full => return morph_tile(src, tile_rect, morph, false),
                HaloPlan::Subs(s) => s,
            };

            let tw = tile_rect.w as usize;
            let th = tile_rect.h as usize;
            let mut out_buf: Option<Vec<u8>> = None;
            for sub in subs {
                if let TileChoice::Data(sub_buf) = morph_tile(src, sub, morph, false)? {
                    let dst = match &mut out_buf {
                        Some(b) => b,
                        None => out_buf.insert(alloc_zeroed(tw * th * bpp)?),
                    };
                    let sw = sub.w as usize;
                    let sh = sub.h as usize;
                    let ox = (sub.x - tile_rect.x) as usize;
                    let oy = (sub.y - tile_rect.y) as usize;
                    let row_bytes = sw * bpp;
                    for r in 0..sh {
                        let s_off = r * row_bytes;
                        let d_off = ((oy + r) * tw + ox) * bpp;
                        dst[d_off..d_off + row_bytes]
                            .copy_from_slice(&sub_buf[s_off..s_off + row_bytes]);
                    }
                }
            }
            Ok(match out_buf {
                Some(buf) => TileChoice::Data(buf),
                None => TileChoice::Zero,
            })
        },
    )
}

fn expand_tiles(pick: &Tiles, w: u32, h: u32, radius: u32) -> Tiles {
    let mut out = Tiles::none(w, h, TILE);
    let r = i64::from(radius);
    let wi = i64::from(w);
    let hi = i64::from(h);
    for (tx, ty) in pick.iter() {
        let rx0 = (i64::from(tx * TILE) - r).clamp(0, wi - 1) as u32;
        let ry0 = (i64::from(ty * TILE) - r).clamp(0, hi - 1) as u32;
        let rx1 = ((i64::from((tx + 1) * TILE).min(wi) - 1) + r).clamp(0, wi - 1) as u32;
        let ry1 = ((i64::from((ty + 1) * TILE).min(hi) - 1) + r).clamp(0, hi - 1) as u32;
        for ity in (ry0 / TILE)..=(ry1 / TILE) {
            for itx in (rx0 / TILE)..=(rx1 / TILE) {
                out.insert(itx, ity);
            }
        }
    }
    out
}

fn write_feathered_row(
    is_16: bool,
    invert: bool,
    blurred: &[u32],
    dst: &mut [u8],
) -> Result<(), EngineError> {
    if is_16 {
        let (chunks, _) = dst.as_chunks_mut::<2>();
        for (&v, chunk) in blurred.iter().zip(chunks) {
            let mut c = ((u64::from(v.min(SCALE)) * 65_535 + (1 << 23)) >> 24) as u16;
            if invert {
                c = !c;
            }
            *chunk = c.to_le_bytes();
        }
    } else {
        for (&v, out) in blurred.iter().zip(dst.iter_mut()) {
            let mut c = ((u64::from(v.min(SCALE)) * 255 + (1 << 23)) >> 24) as u8;
            if invert {
                c = !c;
            }
            *out = c;
        }
    }
    Ok(())
}

fn run_feather(
    src: &Raster,
    plan: &BlurPlan,
    invert: bool,
    mon: &dyn Monitor,
    pick: Option<&Tiles>,
    prev_base: Option<&Raster>,
) -> Result<Raster, EngineError> {
    let w = src.width();
    let h = src.height();
    let fmt = src.format();
    let is_16 = fmt == PixelFormat::Gray16;
    let bpp = fmt.bytes_per_pixel();
    let support = plan.support();

    // 近傍支持領域がすべて Tile::Zero のタイルは blur_core をスキップする
    let mut active = Tiles::none(w, h, TILE);
    let mut requested_count = 0usize;
    match pick {
        Some(p) => {
            for (tx, ty) in p.iter() {
                requested_count += 1;
                if !support_all_zero(src, src.tile_rect(tx, ty), support) {
                    active.insert(tx, ty);
                }
            }
        }
        None => {
            for ty in 0..src.tiles_y() {
                for tx in 0..src.tiles_x() {
                    requested_count += 1;
                    if !support_all_zero(src, src.tile_rect(tx, ty), support) {
                        active.insert(tx, ty);
                    }
                }
            }
        }
    }

    if active.is_empty() {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        return Raster::from_tile_choices(
            w,
            h,
            fmt,
            None,
            mon,
            pick,
            prev_base,
            None,
            |_, _, rect| {
                if !invert {
                    Ok(TileChoice::Zero)
                } else {
                    let mut buf = alloc_zeroed(rect.w as usize * rect.h as usize * bpp)?;
                    buf.fill(0xFF);
                    Ok(TileChoice::Data(buf))
                }
            },
        );
    }

    let write_row = move |_tx: u32, _ty: u32, _y: u32, blurred: &[u32], dst: &mut [u8]| {
        write_feathered_row(is_16, invert, blurred, dst)
    };

    if active.count() == requested_count {
        return apply_blur(
            src,
            plan,
            BlurSpace::Encoded,
            mon,
            pick.map(|p| (p, prev_base)),
            write_row,
        );
    }

    let blurred = apply_blur(
        src,
        plan,
        BlurSpace::Encoded,
        mon,
        Some((&active, None)),
        write_row,
    )?;
    Raster::from_tile_choices(
        w,
        h,
        fmt,
        None,
        mon,
        pick,
        prev_base,
        Some(&blurred),
        |tx, ty, rect| {
            if active.contains(tx, ty) {
                Ok(TileChoice::Share)
            } else if !invert {
                Ok(TileChoice::Zero)
            } else {
                let mut buf = alloc_zeroed(rect.w as usize * rect.h as usize * bpp)?;
                buf.fill(0xFF);
                Ok(TileChoice::Data(buf))
            }
        },
    )
}

fn run_invert(
    src: &Raster,
    mon: &dyn Monitor,
    pick: Option<&Tiles>,
    prev_base: Option<&Raster>,
) -> Result<Raster, EngineError> {
    let bpp = src.bpp();
    Raster::from_tile_choices(
        src.width(),
        src.height(),
        src.format(),
        None,
        mon,
        pick,
        prev_base,
        None,
        |tx, ty, rect| {
            let len = rect.w as usize * rect.h as usize * bpp;
            if src.is_zero_tile(tx, ty) {
                let mut buf = alloc_zeroed(len)?;
                buf.fill(0xFF);
                return Ok(TileChoice::Data(buf));
            }
            let tile = src.tile(tx, ty);
            let mut buf = alloc_zeroed(len)?;
            for (d, &s) in buf.iter_mut().zip(tile.iter()) {
                *d = !s;
            }
            Ok(TileChoice::Data(buf))
        },
    )
}

fn apply_refine(
    p: &RefineParams,
    src: &Raster,
    mon: &dyn Monitor,
    pick: Option<&Tiles>,
    prev_base: Option<&Raster>,
) -> Result<Raster, EngineError> {
    if p.is_identity() {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        return match pick {
            None => Ok(src.clone()),
            Some(t) => Raster::from_tile_choices(
                src.width(),
                src.height(),
                src.format(),
                None,
                mon,
                Some(t),
                prev_base,
                Some(src),
                |_, _, _| Ok(TileChoice::Share),
            ),
        };
    }

    let blur_plan = BlurPlan::new(p.feather);
    match (p.morph != 0, blur_plan) {
        (false, None) => run_invert(src, mon, pick, prev_base),
        (true, None) => run_morph(src, p.morph, p.invert, mon, pick, prev_base),
        (false, Some(plan)) => run_feather(src, &plan, p.invert, mon, pick, prev_base),
        (true, Some(plan)) => {
            let morphed = match pick {
                None => run_morph(src, p.morph, false, mon, None, None)?,
                Some(t) => run_morph_for_feather(src, p.morph, plan.support(), t, mon)?,
            };
            run_feather(&morphed, &plan, p.invert, mon, pick, prev_base)
        }
    }
}

impl Op for MaskRefine {
    const ID: &'static str = "mask.refine";
    const VERSION: u16 = 1;
    type Params = RefineParams;

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Write,
        }
    }

    fn numeric_for(p: &RefineParams) -> Numeric {
        if p.feather > 0.0 {
            Numeric::Float
        } else {
            Numeric::Exact
        }
    }

    fn infer(p: &RefineParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        expect_mask_shape(inputs[0], "mask")?;
        let Shape::Image { w, h, .. } = inputs[0] else {
            return Err(Issues::none());
        };
        let px = w.max().saturating_mul(h.max()).max(1);
        let mult = 1u64 + u64::from(p.morph != 0) * 2 + u64::from(p.feather > 0.0) * 3;
        Ok(Inferred {
            shape: inputs[0],
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: if p.is_identity() {
                1
            } else {
                px.saturating_mul(mult)
            },
        })
    }

    fn work_bytes(p: &RefineParams, inputs: &[Shape], out: &Shape) -> Work {
        let mut shared = 0u64;
        let mut per_task = 0u64;
        let has_morph = p.morph != 0;
        let has_feather = BlurPlan::new(p.feather).is_some();
        if has_morph {
            let r = u64::from(p.morph.unsigned_abs());
            let side = u64::from(TILE).saturating_add(r.saturating_mul(2));
            // 2 枚の作業窓（u16）＋ 1 次元ライン作業列 4 本
            let morph_task = side
                .saturating_mul(side)
                .saturating_mul(4)
                .saturating_add(side.saturating_mul(8));
            per_task = per_task.saturating_add(morph_task);
        }
        if has_feather {
            let bw = blur_work_bytes(p.feather, inputs, out);
            shared = shared.saturating_add(bw.shared);
            per_task = per_task.saturating_add(bw.per_task);
        }
        if has_morph && has_feather {
            shared = shared.saturating_add(out.value_bytes());
        }
        Work { shared, per_task }
    }

    fn apply(
        p: &RefineParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let img = image_of(inputs[0], Self::ID)?;
        let px = apply_refine(p, &img.px, cx.mon, None, None)?;
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }))))
    }

    const REGION: bool = true;

    fn reach(p: &RefineParams, _inputs: &[Shape]) -> Reach {
        let r_morph = p.morph.unsigned_abs();
        let r_blur = BlurPlan::new(p.feather).map_or(0, |b| b.reach_radius());
        let r = r_morph.saturating_add(r_blur);
        if r == 0 {
            Reach::Same
        } else {
            Reach::Neighborhood { rx: r, ry: r }
        }
    }

    fn apply_region(
        p: &RefineParams,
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
            let px = apply_refine(p, &img.px, cx.mon, Some(&pick), prev)?;
            Ok(Applied::value(Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }))))
        })())
    }

    fn preview(_p: &RefineParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &RefineParams,
        level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> RefineParams {
        let morph = if p.morph == 0 {
            0
        } else {
            let scaled = (scale_len(p.morph.unsigned_abs(), level) as i32).clamp(1, 100);
            p.morph.signum() * scaled
        };
        RefineParams {
            morph,
            feather: scale_positive(p.feather, level),
            invert: p.invert,
        }
    }

    fn examples() -> Vec<Example<RefineParams>> {
        vec![
            Example {
                name: "identity-gray8",
                params: RefineParams::default(),
                inputs: vec![InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Gray8,
                    seed: 331,
                }],
            },
            Example {
                name: "dilate-octagon-gray8-across-tiles",
                params: RefineParams {
                    morph: 7,
                    feather: 0.0,
                    invert: false,
                },
                inputs: vec![InputGen::Noise {
                    w: 300,
                    h: 270,
                    fmt: PixelFormat::Gray8,
                    seed: 332,
                }],
            },
            Example {
                name: "erode-invert-gray16",
                params: RefineParams {
                    morph: -4,
                    feather: 0.0,
                    invert: true,
                },
                inputs: vec![InputGen::Noise {
                    w: 36,
                    h: 28,
                    fmt: PixelFormat::Gray16,
                    seed: 333,
                }],
            },
            Example {
                name: "morph-feather-invert-gray8",
                params: RefineParams {
                    morph: 5,
                    feather: 3.5,
                    invert: true,
                },
                inputs: vec![InputGen::Noise {
                    w: 64,
                    h: 48,
                    fmt: PixelFormat::Gray8,
                    seed: 334,
                }],
            },
            Example {
                name: "feather-small-gaussian-gray16",
                params: RefineParams {
                    morph: 0,
                    feather: 1.5,
                    invert: false,
                },
                inputs: vec![InputGen::Noise {
                    w: 40,
                    h: 32,
                    fmt: PixelFormat::Gray16,
                    seed: 335,
                }],
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_halo_subs_detects_full_and_removes_redundant_subrects() {
        let tile = IRect::new(256, 256, 256, 256);
        assert_eq!(prune_halo_subs(tile, &[]), HaloPlan::Empty);
        assert_eq!(
            prune_halo_subs(tile, &[IRect::new(256, 256, 40, 256), tile]),
            HaloPlan::Full
        );
        // 完全包含と同一重複を除去し、独立な角・辺のみ残す
        let left_strip = IRect::new(256, 256, 60, 256);
        let contained = IRect::new(256, 256, 40, 120);
        let top_strip = IRect::new(256, 256, 256, 50);
        let plan = prune_halo_subs(tile, &[contained, left_strip, left_strip, top_strip]);
        assert_eq!(plan, HaloPlan::Subs(vec![left_strip, top_strip]));
    }
}
