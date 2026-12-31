//! `image.dehaze_atmos` v1：1 枚の画像から決定的な大気光 `A = [Ar, Ag, Ab]` を推定する内部解析（M33a）。
//!
//! 定義（v1 に凍結）：
//! - 画像を 8×8 画素ブロックへ分割する（タイル幅 `TILE = 256` は 8 の倍数のため、全ブロックが単一タイル内に閉じる）。
//! - 8 ビット形式は `up8(v) = v * 257` で 16 ビット整数尺度（`0..=65,535`）へ揃える。グレーは `R = G = B`、
//!   `Indexed8` はパレット色（8 ビット RGBA → `up8`）を読む。
//! - アルファ 0 の画素（16 ビットは元の 16 ビット値 `a == 0`）は無視する。非透明画素が 1 つもないブロックはスキップする。
//! - 各有効ブロックについて、非透明画素の最小チャンネル `dark = min(r, g, b)` とブロック平均 RGB（四捨五入 `u16`）・
//!   平均 RGB の整数 Rec. 709 輝度 `luma` を求める。
//! - 有効ブロックの上位 0.1%（`top_k = max(1, ⌈valid_blocks / 1000⌉)`）を全順序
//!   `(dark DESC, luma DESC, by ASC, bx ASC)` で一意に選び（座標 `(by, bx)` が一意のため同点なし）、
//!   選ばれたブロックの平均 RGB を厳密 `u64` 整数和で平均して `[0.05, 1.0]` へクランプする。
//! - 有効ブロックが 0 個（全面透明）のときは `[1.0, 1.0, 1.0]` を返す。
//! - タイルは固定バッチ（64 タイル）ごとに `par_blocks` で並列走査して上限 `cap_k` の最小ヒープへ畳むため、
//!   スレッド数に一切依らず（E1）、16384² でも作業メモリは 2 MiB 未満に収まる。

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use serde::{Deserialize, Serialize};

use crate::analysis::image::{shape_pixels, tile_at, tile_count};
use crate::analysis::{Analysis, AnalysisExample, AnalyzeCx, Estimate, NoParams};
use crate::error::EngineError;
use crate::geom::IRect;
use crate::imaging::pixels::{luma, up8};
use crate::op::Numeric;
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, Value};

/// ブロック 1 辺の画素数（`TILE = 256` の約数）。
const BLOCK: u32 = 8;
/// 1 タイル内の最大ブロック数（`(256 / 8)^2 = 1,024`）。
const MAX_BLOCKS_PER_TILE: usize = 1024;
/// 並列走査の 1 バッチあたりのタイル数（作業メモリを約 1.5 MiB 以内に抑える）。
const BATCH_TILES: usize = 64;
/// 大気光の下限（純黒画像でのゼロ除算・発散を防ぐ）。
pub const AIRLIGHT_MIN: f64 = 0.05;

/// 大気光推定の結果（各チャンネル `[0.05, 1.0]` の有限値）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DehazeAtmosOutput {
    pub airlight: [f64; 3],
}
crate::json_output!(DehazeAtmosOutput);

impl Default for DehazeAtmosOutput {
    fn default() -> Self {
        Self {
            airlight: [1.0, 1.0, 1.0],
        }
    }
}

/// 8×8 ブロックの候補。全順序 `(dark DESC, luma DESC, by ASC, bx ASC)` で一意に並べる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BlockCand {
    dark: u16,
    luma: u16,
    r: u16,
    g: u16,
    b: u16,
    bx: u32,
    by: u32,
}

impl BlockCand {
    /// 上位候補ほど `Less` になる全順序（昇順ソートで先頭 `top_k` が最上位になる）。
    #[inline]
    fn cmp_best_first(&self, other: &Self) -> Ordering {
        other
            .dark
            .cmp(&self.dark)
            .then_with(|| other.luma.cmp(&self.luma))
            .then_with(|| self.by.cmp(&other.by))
            .then_with(|| self.bx.cmp(&other.bx))
    }

    #[inline]
    fn is_better_than(&self, other: &Self) -> bool {
        self.cmp_best_first(other) == Ordering::Less
    }
}

/// `BinaryHeap`（最大ヒープ）のルートに「上位集合の中で最も弱い候補」を置く包み。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WorstFirst(BlockCand);

impl Ord for WorstFirst {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        // 強い候補ほど小さく、弱い候補ほど大きくする → peek() が最弱候補になる
        self.0.cmp_best_first(&other.0)
    }
}

impl PartialOrd for WorstFirst {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[inline]
fn push_top_k(heap: &mut BinaryHeap<WorstFirst>, cand: BlockCand, cap: usize) {
    if heap.len() < cap {
        heap.push(WorstFirst(cand));
    } else if let Some(&WorstFirst(worst)) = heap.peek()
        && cand.is_better_than(&worst)
    {
        heap.pop();
        heap.push(WorstFirst(cand));
    }
}

/// 1 タイル内の全 8×8 ブロックを走査し、有効ブロック数と上位 `tile_cap` 候補を返す。
fn scan_tile(
    fmt: PixelFormat,
    pal: Option<&[[u8; 4]]>,
    rect: IRect,
    tile: &[u8],
    tile_cap: usize,
) -> Result<(u64, Vec<BlockCand>), EngineError> {
    let tw = rect.w;
    let th = rect.h;
    let bpp = fmt.bytes_per_pixel();
    let row_stride = tw as usize * bpp;
    let base_bx = (rect.x as u32) / BLOCK;
    let base_by = (rect.y as u32) / BLOCK;

    let mut heap = BinaryHeap::with_capacity(tile_cap.min(MAX_BLOCKS_PER_TILE));
    let mut valid_blocks = 0u64;

    let mut ly0 = 0u32;
    while ly0 < th {
        let ly1 = (ly0 + BLOCK).min(th);
        let by = base_by + ly0 / BLOCK;
        let mut lx0 = 0u32;
        while lx0 < tw {
            let lx1 = (lx0 + BLOCK).min(tw);
            let bx = base_bx + lx0 / BLOCK;

            let mut dark = u16::MAX;
            let mut sum_r = 0u64;
            let mut sum_g = 0u64;
            let mut sum_b = 0u64;
            let mut count = 0u64;

            for ly in ly0..ly1 {
                let row_off = ly as usize * row_stride;
                for lx in lx0..lx1 {
                    let off = row_off + lx as usize * bpp;
                    let p = &tile[off..off + bpp];
                    let (r, g, b) = match fmt {
                        PixelFormat::Gray8 => {
                            let v = up8(u32::from(p[0])) as u16;
                            (v, v, v)
                        }
                        PixelFormat::GrayA8 => {
                            if p[1] == 0 {
                                continue;
                            }
                            let v = up8(u32::from(p[0])) as u16;
                            (v, v, v)
                        }
                        PixelFormat::Rgb8 => (
                            up8(u32::from(p[0])) as u16,
                            up8(u32::from(p[1])) as u16,
                            up8(u32::from(p[2])) as u16,
                        ),
                        PixelFormat::Rgba8 => {
                            if p[3] == 0 {
                                continue;
                            }
                            (
                                up8(u32::from(p[0])) as u16,
                                up8(u32::from(p[1])) as u16,
                                up8(u32::from(p[2])) as u16,
                            )
                        }
                        PixelFormat::Gray16 => {
                            let v = u16::from_le_bytes([p[0], p[1]]);
                            (v, v, v)
                        }
                        PixelFormat::GrayA16 => {
                            if u16::from_le_bytes([p[2], p[3]]) == 0 {
                                continue;
                            }
                            let v = u16::from_le_bytes([p[0], p[1]]);
                            (v, v, v)
                        }
                        PixelFormat::Rgb16 => (
                            u16::from_le_bytes([p[0], p[1]]),
                            u16::from_le_bytes([p[2], p[3]]),
                            u16::from_le_bytes([p[4], p[5]]),
                        ),
                        PixelFormat::Rgba16 => {
                            if u16::from_le_bytes([p[6], p[7]]) == 0 {
                                continue;
                            }
                            (
                                u16::from_le_bytes([p[0], p[1]]),
                                u16::from_le_bytes([p[2], p[3]]),
                                u16::from_le_bytes([p[4], p[5]]),
                            )
                        }
                        PixelFormat::Indexed8 => {
                            let c = pal
                                .and_then(|colors| colors.get(usize::from(p[0])))
                                .ok_or_else(|| {
                                    EngineError::Internal(
                                        "パレットにない番号の画素があります".into(),
                                    )
                                })?;
                            if c[3] == 0 {
                                continue;
                            }
                            (
                                up8(u32::from(c[0])) as u16,
                                up8(u32::from(c[1])) as u16,
                                up8(u32::from(c[2])) as u16,
                            )
                        }
                    };
                    let mn = r.min(g).min(b);
                    if mn < dark {
                        dark = mn;
                    }
                    sum_r += u64::from(r);
                    sum_g += u64::from(g);
                    sum_b += u64::from(b);
                    count += 1;
                }
            }

            if count > 0 {
                let half = count / 2;
                let mr = ((sum_r + half) / count) as u16;
                let mg = ((sum_g + half) / count) as u16;
                let mb = ((sum_b + half) / count) as u16;
                let yl = luma(u32::from(mr), u32::from(mg), u32::from(mb)) as u16;
                push_top_k(
                    &mut heap,
                    BlockCand {
                        dark,
                        luma: yl,
                        r: mr,
                        g: mg,
                        b: mb,
                        bx,
                        by,
                    },
                    tile_cap,
                );
                valid_blocks += 1;
            }
            lx0 = lx1;
        }
        ly0 = ly1;
    }

    Ok((valid_blocks, heap.into_iter().map(|w| w.0).collect()))
}

fn estimate_airlight(px: &Raster, cx: &AnalyzeCx<'_>) -> Result<DehazeAtmosOutput, EngineError> {
    cx.check()?;
    if !px.is_complete() {
        return Err(EngineError::Internal(
            "無効なタイルのある画素から大気光は推定できません".into(),
        ));
    }
    let fmt = px.format();
    let pal = px.palette().map(|p| p.colors.as_slice());
    if fmt == PixelFormat::Indexed8 && pal.is_none() {
        return Err(EngineError::Internal(
            "Indexed8 にパレットがありません".into(),
        ));
    }

    let max_blocks = u64::from(px.width().div_ceil(BLOCK))
        .saturating_mul(u64::from(px.height().div_ceil(BLOCK)));
    let cap_k = usize::try_from(max_blocks.div_ceil(1000).max(1))
        .map_err(|_| EngineError::Limit("大気光候補数の上限を超えました".into()))?;
    let tile_cap = cap_k.min(MAX_BLOCKS_PER_TILE);

    let mut global_heap = BinaryHeap::new();
    global_heap
        .try_reserve_exact(cap_k)
        .map_err(|_| EngineError::Limit("大気光候補の作業領域を確保できません".into()))?;
    let mut total_valid = 0u64;

    let tiles = tile_count(px);
    let mut batch_start = 0usize;
    while batch_start < tiles {
        let batch_end = (batch_start + BATCH_TILES).min(tiles);
        let batch_len = batch_end - batch_start;
        let parts = cx.par_blocks(batch_len, |local_i| {
            let (rect, tile) = tile_at(px, batch_start + local_i);
            scan_tile(fmt, pal, rect, tile, tile_cap)
        })?;
        for (valid, cands) in parts {
            total_valid = total_valid.saturating_add(valid);
            for cand in cands {
                push_top_k(&mut global_heap, cand, cap_k);
            }
        }
        batch_start = batch_end;
    }

    if total_valid == 0 {
        return Ok(DehazeAtmosOutput::default());
    }

    let top_k = usize::try_from(total_valid.div_ceil(1000).max(1))
        .unwrap_or(global_heap.len())
        .min(global_heap.len());
    let mut cands: Vec<BlockCand> = global_heap.into_iter().map(|w| w.0).collect();
    cands.sort_by(BlockCand::cmp_best_first);

    let mut sum_r = 0u64;
    let mut sum_g = 0u64;
    let mut sum_b = 0u64;
    for c in &cands[..top_k] {
        sum_r += u64::from(c.r);
        sum_g += u64::from(c.g);
        sum_b += u64::from(c.b);
    }
    let denom = (top_k as f64) * 65_535.0;
    Ok(DehazeAtmosOutput {
        airlight: [
            (sum_r as f64 / denom).clamp(AIRLIGHT_MIN, 1.0),
            (sum_g as f64 / denom).clamp(AIRLIGHT_MIN, 1.0),
            (sum_b as f64 / denom).clamp(AIRLIGHT_MIN, 1.0),
        ],
    })
}

/// 1 枚の画像の大気光推定解析（`adjust.dehaze` v1 が申告して使う内部解析）。
pub struct DehazeAtmos;

impl Analysis for DehazeAtmos {
    const ID: &'static str = "image.dehaze_atmos";
    const VERSION: u16 = 1;
    const ACCEPTS: &'static [ValueKind] = &[ValueKind::Image];
    const NUMERIC: Numeric = Numeric::Float;
    const INTERNAL: bool = true;
    type Params = NoParams;
    type Output = DehazeAtmosOutput;

    fn run(_p: &NoParams, v: &Value, cx: &AnalyzeCx<'_>) -> Result<DehazeAtmosOutput, EngineError> {
        cx.check()?;
        let Value::Image(img) = v else {
            return Err(EngineError::Internal(format!(
                "{} は 1 枚の画像だけを受け付けます",
                Self::ID
            )));
        };
        estimate_airlight(&img.px, cx)
    }

    fn examples() -> Vec<AnalysisExample<NoParams>> {
        let ex = |name, input| AnalysisExample {
            name,
            params: NoParams {},
            input,
        };
        vec![
            ex(
                "photo-rgb8",
                InputGen::Photo {
                    w: 64,
                    h: 48,
                    seed: 341,
                },
            ),
            ex(
                "rgba8-across-tiles",
                InputGen::Sprite {
                    w: 300,
                    h: 280,
                    rect: IRect::new(200, 180, 90, 90),
                },
            ),
            ex(
                "gray8-noise",
                InputGen::Noise {
                    w: 37,
                    h: 29,
                    fmt: PixelFormat::Gray8,
                    seed: 342,
                },
            ),
            ex(
                "rgba16-noise",
                InputGen::Noise {
                    w: 41,
                    h: 23,
                    fmt: PixelFormat::Rgba16,
                    seed: 343,
                },
            ),
            ex(
                "indexed8-palette",
                InputGen::Noise {
                    w: 29,
                    h: 19,
                    fmt: PixelFormat::Indexed8,
                    seed: 344,
                },
            ),
        ]
    }

    fn estimate(_p: &NoParams, input: &Shape) -> Estimate {
        let (pixels, _, _, _) = shape_pixels(input);
        // `{"airlight":[f64,f64,f64]}` は 120 バイト未満
        Estimate {
            cost: pixels,
            bytes: 256,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::analysis::image::test_util::run;
    use crate::imaging::pixels::{is_16, read_rgba};
    use crate::value::{Image, ImageMeta};

    /// 素朴な全画像単スレッド参照実装（タイル分割なし）と全 9 形式で 1 ビット完全一致する。
    #[test]
    fn matches_naive_reference_for_all_formats() {
        for fmt in PixelFormat::ALL {
            let v = (InputGen::Noise {
                w: 270,
                h: 35,
                fmt,
                seed: 349,
            })
            .generate()
            .unwrap();
            let got = run::<DehazeAtmos>(&NoParams {}, &v);
            let Value::Image(img) = &v else { panic!() };
            let px = &img.px;
            let pal = px.palette().map(|p| p.colors.as_slice());
            let six = is_16(fmt);

            let mut cands = Vec::new();
            for by in 0..px.height().div_ceil(BLOCK) {
                for bx in 0..px.width().div_ceil(BLOCK) {
                    let mut dark = u16::MAX;
                    let (mut sr, mut sg, mut sb, mut n) = (0u64, 0u64, 0u64, 0u64);
                    for y in (by * BLOCK)..((by + 1) * BLOCK).min(px.height()) {
                        for x in (bx * BLOCK)..((bx + 1) * BLOCK).min(px.width()) {
                            let c = read_rgba(fmt, pal, px.pixel(x, y).unwrap()).unwrap();
                            if c[3] == 0 {
                                continue;
                            }
                            let scale = |v: u32| if six { v as u16 } else { up8(v) as u16 };
                            let (r, g, b) = (scale(c[0]), scale(c[1]), scale(c[2]));
                            dark = dark.min(r.min(g).min(b));
                            sr += u64::from(r);
                            sg += u64::from(g);
                            sb += u64::from(b);
                            n += 1;
                        }
                    }
                    if let Some(nz) = core::num::NonZeroU64::new(n) {
                        let half = nz.get() / 2;
                        let mr = ((sr + half) / nz) as u16;
                        let mg = ((sg + half) / nz) as u16;
                        let mb = ((sb + half) / nz) as u16;
                        let yl = luma(u32::from(mr), u32::from(mg), u32::from(mb)) as u16;
                        cands.push(BlockCand {
                            dark,
                            luma: yl,
                            r: mr,
                            g: mg,
                            b: mb,
                            bx,
                            by,
                        });
                    }
                }
            }
            cands.sort_by(BlockCand::cmp_best_first);
            let want = if cands.is_empty() {
                DehazeAtmosOutput::default()
            } else {
                let top_k = (cands.len() as u64).div_ceil(1000).max(1) as usize;
                let (mut sr, mut sg, mut sb) = (0u64, 0u64, 0u64);
                for c in &cands[..top_k] {
                    sr += u64::from(c.r);
                    sg += u64::from(c.g);
                    sb += u64::from(c.b);
                }
                let denom = (top_k as f64) * 65_535.0;
                DehazeAtmosOutput {
                    airlight: [
                        (sr as f64 / denom).clamp(AIRLIGHT_MIN, 1.0),
                        (sg as f64 / denom).clamp(AIRLIGHT_MIN, 1.0),
                        (sb as f64 / denom).clamp(AIRLIGHT_MIN, 1.0),
                    ],
                }
            };
            assert_eq!(got, want, "{fmt:?}");
            for &ch in &got.airlight {
                assert!(ch.is_finite() && (AIRLIGHT_MIN..=1.0).contains(&ch));
            }
        }
    }

    /// 純黒画像は `[0.05, 0.05, 0.05]` に下限クランプ、純白と全面透明は `[1.0, 1.0, 1.0]`。
    #[test]
    fn clamps_pure_black_and_handles_white_and_transparent() {
        let mk = |fmt, px: &[u8]| {
            Value::Image(Arc::new(Image {
                px: Raster::filled(16, 16, fmt, None, px).unwrap(),
                meta: ImageMeta::default(),
            }))
        };
        assert_eq!(
            run::<DehazeAtmos>(&NoParams {}, &mk(PixelFormat::Rgb8, &[0, 0, 0])).airlight,
            [AIRLIGHT_MIN, AIRLIGHT_MIN, AIRLIGHT_MIN]
        );
        assert_eq!(
            run::<DehazeAtmos>(&NoParams {}, &mk(PixelFormat::Rgb8, &[255, 255, 255])).airlight,
            [1.0, 1.0, 1.0]
        );
        assert_eq!(
            run::<DehazeAtmos>(&NoParams {}, &mk(PixelFormat::Rgba8, &[10, 20, 30, 0])).airlight,
            [1.0, 1.0, 1.0]
        );
    }
}
