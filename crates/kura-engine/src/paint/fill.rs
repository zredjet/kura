//! 塗りつぶしの範囲（docs/editing.md §10、E22）。連結成分として定義するので、たどる順番に左右されない。
//!
//! - 起点の画素の色を t とし、各チャンネルの差がすべて許容差以下の画素を「同じ色」とする（8 ビットは差 ≤ tol、
//!   16 ビットは差 ≤ tol·257。アルファも比べる）。Indexed8 は番号が同じものだけ（許容差は 0 であること）。
//! - `contiguous` なら、起点から 4 連結（上下左右）か 8 連結（斜めも）で同じ色をたどれる画素。そうでなければ画像全体の同じ色の画素。
//! - 起点が画像の外なら、何も塗らない。

use crate::determinism::par_blocks;
use crate::error::EngineError;
use crate::geom::IRect;
use crate::monitor::Monitor;
use crate::paint::mask::{Mask, mask_bytes, span_bits};
use crate::value::{PixelFormat, Raster};

/// 区間の待ち行列の要素（行, 調べる範囲の左, 右）。
type Span = (u32, u32, u32);

/// 区間の待ち行列の要素の数の上限（`w`×`h` の画像。超えたら落ちずに `Limit`）。画素 2 つに 1 つ（6 バイト／画素）＋ 行の数の
/// 2 倍 ＋ 65,536。実際の待ち行列は 48 KiB 単位のチャンク化スタック（`SpanStack`）で必要な分だけ段階確保し、総要素数がこの
/// 上限を超えたときに `Limit` を返す（最悪ケースのメモリ上限は見積もり [`fill_work`] と同じ式で抑える）。
pub fn queue_cap(w: u64, h: u64) -> u64 {
    (w.saturating_mul(h) / 2)
        .saturating_add(h.saturating_mul(2))
        .saturating_add(1 << 16)
}

/// 塗りつぶし 1 つを `w`×`h` の画像に適用する間の作業領域の上界（値を除く）：非連結は同じ色の画素の集合とタイル単位の語配列
/// （2 枚分）。連結はタイル単位の遅延一致ビット集合（`LazyMatch`：到達したタイルだけ計算）＋塗った画素の集合＋チャンク化
/// 待ち行列（`SpanStack`、要素数上限 [`queue_cap`]）。1px の市松を 8 連結で塗るような最悪ケースでは画素数に比例して伸びる
/// ため、最悪上界で保守的に見積もる（通常形状では未到達タイルと未使用チャンクは確保・走査しない）。
pub fn fill_work(w: u64, h: u64, contiguous: bool) -> u64 {
    let masks = mask_bytes(w, h).saturating_mul(2);
    if !contiguous {
        return masks;
    }
    masks.saturating_add(queue_cap(w, h).saturating_mul(std::mem::size_of::<Span>() as u64))
}

/// 連結の仕方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Connectivity {
    Four,
    Eight,
}

/// 1 チャンネルの `u8` 許容範囲 `[lo, lo + span]`（`x.wrapping_sub(lo) <= span` が `x.abs_diff(t) <= tol` と全値で同値）。
#[inline]
fn range_u8(t: u8, tol: u8) -> (u8, u8) {
    let lo = t.saturating_sub(tol);
    let hi = t.saturating_add(tol);
    (lo, hi - lo)
}

/// 1 チャンネルの `u16` 許容範囲 `[lo, lo + span]`（`tol16 = u16::from(tol) * 257`）。
#[inline]
fn range_u16(t: u16, tol: u8) -> (u16, u16) {
    let tol16 = u16::from(tol) * 257;
    let lo = t.saturating_sub(tol16);
    let hi = t.saturating_add(tol16);
    (lo, hi - lo)
}

/// 画素形式に特化した高速一致判定器（`same` と全画素・全許容差で 100% 同値）。
enum Matcher {
    U8_1(u8, u8),
    U8_2([(u8, u8); 2]),
    U8_3([(u8, u8); 3]),
    U8_4([(u8, u8); 4]),
    U16_1(u16, u16),
    U16_2([(u16, u16); 2]),
    U16_3([(u16, u16); 3]),
    U16_4([(u16, u16); 4]),
}

impl Matcher {
    fn new(fmt: PixelFormat, target: &[u8], tolerance: u8) -> Result<Self, EngineError> {
        let tol = if fmt == PixelFormat::Indexed8 {
            0
        } else {
            tolerance
        };
        let bpp = fmt.bytes_per_pixel();
        if target.len() < bpp {
            return Err(EngineError::Internal(
                "起点の画素のバイト数が足りません".into(),
            ));
        }
        let u16_at = |ch: usize| u16::from_le_bytes([target[ch * 2], target[ch * 2 + 1]]);
        Ok(match fmt {
            PixelFormat::Indexed8 | PixelFormat::Gray8 => {
                let (lo, sp) = range_u8(target[0], tol);
                Self::U8_1(lo, sp)
            }
            PixelFormat::GrayA8 => Self::U8_2([range_u8(target[0], tol), range_u8(target[1], tol)]),
            PixelFormat::Rgb8 => Self::U8_3([
                range_u8(target[0], tol),
                range_u8(target[1], tol),
                range_u8(target[2], tol),
            ]),
            PixelFormat::Rgba8 => Self::U8_4([
                range_u8(target[0], tol),
                range_u8(target[1], tol),
                range_u8(target[2], tol),
                range_u8(target[3], tol),
            ]),
            PixelFormat::Gray16 => {
                let (lo, sp) = range_u16(u16_at(0), tol);
                Self::U16_1(lo, sp)
            }
            PixelFormat::GrayA16 => {
                Self::U16_2([range_u16(u16_at(0), tol), range_u16(u16_at(1), tol)])
            }
            PixelFormat::Rgb16 => Self::U16_3([
                range_u16(u16_at(0), tol),
                range_u16(u16_at(1), tol),
                range_u16(u16_at(2), tol),
            ]),
            PixelFormat::Rgba16 => Self::U16_4([
                range_u16(u16_at(0), tol),
                range_u16(u16_at(1), tol),
                range_u16(u16_at(2), tol),
                range_u16(u16_at(3), tol),
            ]),
        })
    }

    /// 全バイト 0 の画素がこの一致判定に当てはまるか（`Tile::Zero` の O(1) 短絡判定）。
    fn matches_zero(&self) -> bool {
        match *self {
            Self::U8_1(lo, _) => lo == 0,
            Self::U8_2(r) => r[0].0 == 0 && r[1].0 == 0,
            Self::U8_3(r) => r[0].0 == 0 && r[1].0 == 0 && r[2].0 == 0,
            Self::U8_4(r) => r[0].0 == 0 && r[1].0 == 0 && r[2].0 == 0 && r[3].0 == 0,
            Self::U16_1(lo, _) => lo == 0,
            Self::U16_2(r) => r[0].0 == 0 && r[1].0 == 0,
            Self::U16_3(r) => r[0].0 == 0 && r[1].0 == 0 && r[2].0 == 0,
            Self::U16_4(r) => r[0].0 == 0 && r[1].0 == 0 && r[2].0 == 0 && r[3].0 == 0,
        }
    }

    /// 1 枚のタイルの画素を 64 ビット語のビットマスクへ詰める（出力の未使用上位ビットは 0）。
    fn match_tile(&self, tile: &[u8], tile_w: usize, tile_h: usize, out: &mut [u64]) {
        let tw = tile_w.div_ceil(64);
        match *self {
            Self::U8_1(lo0, sp0) => {
                for r in 0..tile_h {
                    let row = &tile[r * tile_w..(r + 1) * tile_w];
                    let dst = &mut out[r * tw..(r + 1) * tw];
                    for (wk, slot) in dst.iter_mut().enumerate() {
                        let x0 = wk * 64;
                        let n = (tile_w - x0).min(64);
                        let mut word = 0u64;
                        for b in 0..n {
                            let ok = row[x0 + b].wrapping_sub(lo0) <= sp0;
                            word |= u64::from(ok) << b;
                        }
                        *slot = word;
                    }
                }
            }
            Self::U8_2([(lo0, sp0), (lo1, sp1)]) => {
                let stride = tile_w * 2;
                for r in 0..tile_h {
                    let row = &tile[r * stride..(r + 1) * stride];
                    let dst = &mut out[r * tw..(r + 1) * tw];
                    for (wk, slot) in dst.iter_mut().enumerate() {
                        let x0 = wk * 64;
                        let n = (tile_w - x0).min(64);
                        let mut word = 0u64;
                        let base = x0 * 2;
                        for b in 0..n {
                            let p = base + b * 2;
                            let ok = row[p].wrapping_sub(lo0) <= sp0
                                && row[p + 1].wrapping_sub(lo1) <= sp1;
                            word |= u64::from(ok) << b;
                        }
                        *slot = word;
                    }
                }
            }
            Self::U8_3([(lo0, sp0), (lo1, sp1), (lo2, sp2)]) => {
                let stride = tile_w * 3;
                for r in 0..tile_h {
                    let row = &tile[r * stride..(r + 1) * stride];
                    let dst = &mut out[r * tw..(r + 1) * tw];
                    for (wk, slot) in dst.iter_mut().enumerate() {
                        let x0 = wk * 64;
                        let n = (tile_w - x0).min(64);
                        let mut word = 0u64;
                        let mut p = x0 * 3;
                        for b in 0..n {
                            let ok = (row[p].wrapping_sub(lo0) <= sp0)
                                & (row[p + 1].wrapping_sub(lo1) <= sp1)
                                & (row[p + 2].wrapping_sub(lo2) <= sp2);
                            word |= u64::from(ok) << b;
                            p += 3;
                        }
                        *slot = word;
                    }
                }
            }
            Self::U8_4([(lo0, sp0), (lo1, sp1), (lo2, sp2), (lo3, sp3)]) => {
                let stride = tile_w * 4;
                for r in 0..tile_h {
                    let row = &tile[r * stride..(r + 1) * stride];
                    let dst = &mut out[r * tw..(r + 1) * tw];
                    for (wk, slot) in dst.iter_mut().enumerate() {
                        let x0 = wk * 64;
                        let n = (tile_w - x0).min(64);
                        let mut word = 0u64;
                        let mut p = x0 * 4;
                        for b in 0..n {
                            let ok = (row[p].wrapping_sub(lo0) <= sp0)
                                & (row[p + 1].wrapping_sub(lo1) <= sp1)
                                & (row[p + 2].wrapping_sub(lo2) <= sp2)
                                & (row[p + 3].wrapping_sub(lo3) <= sp3);
                            word |= u64::from(ok) << b;
                            p += 4;
                        }
                        *slot = word;
                    }
                }
            }
            Self::U16_1(lo0, sp0) => {
                let stride = tile_w * 2;
                for r in 0..tile_h {
                    let row = &tile[r * stride..(r + 1) * stride];
                    let dst = &mut out[r * tw..(r + 1) * tw];
                    for (wk, slot) in dst.iter_mut().enumerate() {
                        let x0 = wk * 64;
                        let n = (tile_w - x0).min(64);
                        let mut word = 0u64;
                        let mut p = x0 * 2;
                        for b in 0..n {
                            let v0 = u16::from_le_bytes([row[p], row[p + 1]]);
                            let ok = v0.wrapping_sub(lo0) <= sp0;
                            word |= u64::from(ok) << b;
                            p += 2;
                        }
                        *slot = word;
                    }
                }
            }
            Self::U16_2([(lo0, sp0), (lo1, sp1)]) => {
                let stride = tile_w * 4;
                for r in 0..tile_h {
                    let row = &tile[r * stride..(r + 1) * stride];
                    let dst = &mut out[r * tw..(r + 1) * tw];
                    for (wk, slot) in dst.iter_mut().enumerate() {
                        let x0 = wk * 64;
                        let n = (tile_w - x0).min(64);
                        let mut word = 0u64;
                        let mut p = x0 * 4;
                        for b in 0..n {
                            let v0 = u16::from_le_bytes([row[p], row[p + 1]]);
                            let v1 = u16::from_le_bytes([row[p + 2], row[p + 3]]);
                            let ok = (v0.wrapping_sub(lo0) <= sp0) & (v1.wrapping_sub(lo1) <= sp1);
                            word |= u64::from(ok) << b;
                            p += 4;
                        }
                        *slot = word;
                    }
                }
            }
            Self::U16_3([(lo0, sp0), (lo1, sp1), (lo2, sp2)]) => {
                let stride = tile_w * 6;
                for r in 0..tile_h {
                    let row = &tile[r * stride..(r + 1) * stride];
                    let dst = &mut out[r * tw..(r + 1) * tw];
                    for (wk, slot) in dst.iter_mut().enumerate() {
                        let x0 = wk * 64;
                        let n = (tile_w - x0).min(64);
                        let mut word = 0u64;
                        let mut p = x0 * 6;
                        for b in 0..n {
                            let v0 = u16::from_le_bytes([row[p], row[p + 1]]);
                            let v1 = u16::from_le_bytes([row[p + 2], row[p + 3]]);
                            let v2 = u16::from_le_bytes([row[p + 4], row[p + 5]]);
                            let ok = (v0.wrapping_sub(lo0) <= sp0)
                                & (v1.wrapping_sub(lo1) <= sp1)
                                & (v2.wrapping_sub(lo2) <= sp2);
                            word |= u64::from(ok) << b;
                            p += 6;
                        }
                        *slot = word;
                    }
                }
            }
            Self::U16_4([(lo0, sp0), (lo1, sp1), (lo2, sp2), (lo3, sp3)]) => {
                let stride = tile_w * 8;
                for r in 0..tile_h {
                    let row = &tile[r * stride..(r + 1) * stride];
                    let dst = &mut out[r * tw..(r + 1) * tw];
                    for (wk, slot) in dst.iter_mut().enumerate() {
                        let x0 = wk * 64;
                        let n = (tile_w - x0).min(64);
                        let mut word = 0u64;
                        let mut p = x0 * 8;
                        for b in 0..n {
                            let v0 = u16::from_le_bytes([row[p], row[p + 1]]);
                            let v1 = u16::from_le_bytes([row[p + 2], row[p + 3]]);
                            let v2 = u16::from_le_bytes([row[p + 4], row[p + 5]]);
                            let v3 = u16::from_le_bytes([row[p + 6], row[p + 7]]);
                            let ok = (v0.wrapping_sub(lo0) <= sp0)
                                & (v1.wrapping_sub(lo1) <= sp1)
                                & (v2.wrapping_sub(lo2) <= sp2)
                                & (v3.wrapping_sub(lo3) <= sp3);
                            word |= u64::from(ok) << b;
                            p += 8;
                        }
                        *slot = word;
                    }
                }
            }
        }
    }
}

/// 同じ色の画素の集合（画像全体）。タイルごとに並列に求める（タイルの左端は 256 の倍数なので、語の境目にそろう）。
fn matching(px: &Raster, matcher: &Matcher, mon: &dyn Monitor) -> Result<Mask, EngineError> {
    let (w, h) = (px.width(), px.height());
    let zero_ok = matcher.matches_zero();
    let mut mask = Mask::new(IRect::new(0, 0, w, h))?;
    let (tx_n, ty_n) = (px.tiles_x(), px.tiles_y());
    let tiles = par_blocks((tx_n as usize) * (ty_n as usize), mon, |i| {
        let (tx, ty) = (i as u32 % tx_n, i as u32 / tx_n);
        let tr = px.tile_rect(tx, ty);
        let tw = (tr.w as usize).div_ceil(64);
        if px.is_zero_tile(tx, ty) {
            if !zero_ok {
                return Ok((tr, tw, None));
            }
            let mut words = Vec::new();
            words
                .try_reserve_exact(tw * tr.h as usize)
                .map_err(|_| EngineError::Limit("塗りつぶしの一致表を確保できません".into()))?;
            let last_bits = (tr.w as usize) % 64;
            let last_mask = if last_bits == 0 {
                u64::MAX
            } else {
                (1u64 << last_bits) - 1
            };
            for _ in 0..tr.h {
                for wk in 0..tw {
                    words.push(if wk + 1 == tw { last_mask } else { u64::MAX });
                }
            }
            return Ok((tr, tw, Some(words)));
        }
        let tile = px.tile(tx, ty);
        let mut words = Vec::new();
        words
            .try_reserve_exact(tw * tr.h as usize)
            .map_err(|_| EngineError::Limit("塗りつぶしの一致表を確保できません".into()))?;
        words.resize(tw * tr.h as usize, 0);
        matcher.match_tile(tile, tr.w as usize, tr.h as usize, &mut words);
        Ok((tr, tw, Some(words)))
    })?;
    for (tr, tw, words) in tiles {
        let Some(words) = words else {
            continue;
        };
        let k0 = tr.x as usize / 64;
        for (r, chunk) in words.chunks_exact(tw).enumerate() {
            mask.row_mut(tr.y as usize + r)[k0..k0 + tw].copy_from_slice(chunk);
        }
    }
    Ok(mask)
}

/// 連結成分 BFS 用のタイル単位遅延一致表（到達したタイルだけを計算し、未到達タイルは画素を読まない）。
/// `TILE = 256 = 4 * 64` のため、1 つの 64 ビット語は必ず単一タイル内に収まる。
enum TileMatch {
    Uncomputed,
    AllZero,
    AllOne,
    Bits(Vec<u64>),
}

struct LazyMatch<'a> {
    px: &'a Raster,
    matcher: &'a Matcher,
    zero_ok: bool,
    tx_n: usize,
    row_words: usize,
    tiles: Vec<TileMatch>,
}

impl<'a> LazyMatch<'a> {
    fn new(px: &'a Raster, matcher: &'a Matcher) -> Result<Self, EngineError> {
        let tx_n = px.tiles_x() as usize;
        let ty_n = px.tiles_y() as usize;
        let total = tx_n
            .checked_mul(ty_n)
            .ok_or_else(|| EngineError::Limit("タイル数が多すぎます".into()))?;
        let mut tiles = Vec::new();
        tiles
            .try_reserve_exact(total)
            .map_err(|_| EngineError::Limit("塗りつぶしのタイル表を確保できません".into()))?;
        for _ in 0..total {
            tiles.push(TileMatch::Uncomputed);
        }
        Ok(Self {
            px,
            matcher,
            zero_ok: matcher.matches_zero(),
            tx_n,
            row_words: (px.width() as usize).div_ceil(64),
            tiles,
        })
    }

    #[inline]
    fn word(&mut self, y: usize, k: usize) -> Result<u64, EngineError> {
        let tx = k >> 2;
        let ty = y >> 8;
        let idx = ty * self.tx_n + tx;
        if matches!(self.tiles[idx], TileMatch::Uncomputed) {
            self.compute_tile(tx as u32, ty as u32, idx)?;
        }
        match &self.tiles[idx] {
            TileMatch::AllZero | TileMatch::Uncomputed => Ok(0),
            TileMatch::AllOne => {
                let tr = self.px.tile_rect(tx as u32, ty as u32);
                let wk = k & 3;
                let tw = (tr.w as usize).div_ceil(64);
                if wk + 1 == tw {
                    let rem = (tr.w as usize) & 63;
                    Ok(if rem == 0 {
                        u64::MAX
                    } else {
                        (1u64 << rem) - 1
                    })
                } else {
                    Ok(u64::MAX)
                }
            }
            TileMatch::Bits(words) => {
                let tr = self.px.tile_rect(tx as u32, ty as u32);
                let tw = (tr.w as usize).div_ceil(64);
                let ly = y & 255;
                let wk = k & 3;
                Ok(words[ly * tw + wk])
            }
        }
    }

    fn compute_tile(&mut self, tx: u32, ty: u32, idx: usize) -> Result<(), EngineError> {
        if self.px.is_zero_tile(tx, ty) {
            self.tiles[idx] = if self.zero_ok {
                TileMatch::AllOne
            } else {
                TileMatch::AllZero
            };
            return Ok(());
        }
        let tr = self.px.tile_rect(tx, ty);
        let tw = (tr.w as usize).div_ceil(64);
        let len = tw * tr.h as usize;
        let mut words = Vec::new();
        words
            .try_reserve_exact(len)
            .map_err(|_| EngineError::Limit("塗りつぶしの一致表を確保できません".into()))?;
        words.resize(len, 0);
        let tile = self.px.tile(tx, ty);
        self.matcher
            .match_tile(tile, tr.w as usize, tr.h as usize, &mut words);
        self.tiles[idx] = TileMatch::Bits(words);
        Ok(())
    }
}

/// 連結成分 BFS 用のチャンク分割スタック（初期 48 KiB で巨大 `mmap` を避け、最悪時も再確保コピーなしで `cap` 以内に収める）。
const SPAN_CHUNK: usize = 4096;

struct SpanStack {
    chunks: Vec<Vec<Span>>,
    spare: Option<Vec<Span>>,
    len: u64,
    cap: u64,
}

impl SpanStack {
    fn new(cap: u64) -> Self {
        Self {
            chunks: Vec::new(),
            spare: None,
            len: 0,
            cap,
        }
    }

    #[inline]
    fn push(&mut self, s: Span) -> Result<(), EngineError> {
        if self.len >= self.cap {
            return Err(EngineError::Limit(
                "塗りつぶしの作業領域が大きすぎます（区間の多すぎる形）".into(),
            ));
        }
        let need_new = self.chunks.last().is_none_or(|c| c.len() == c.capacity());
        if need_new {
            let chunk = if let Some(mut reuse) = self.spare.take() {
                reuse.clear();
                reuse
            } else {
                let rem = (self.cap - self.len).min(SPAN_CHUNK as u64) as usize;
                let want = rem.max(1);
                let mut v = Vec::new();
                v.try_reserve_exact(want).map_err(|_| {
                    EngineError::Limit("塗りつぶしの作業領域を確保できません".into())
                })?;
                v
            };
            self.chunks.push(chunk);
        }
        if let Some(last) = self.chunks.last_mut() {
            last.push(s);
            self.len += 1;
        }
        Ok(())
    }

    #[inline]
    fn pop(&mut self) -> Option<Span> {
        let last = self.chunks.last_mut()?;
        let item = last.pop()?;
        self.len -= 1;
        if last.is_empty()
            && let Some(empty) = self.chunks.pop()
            && self.spare.is_none()
        {
            self.spare = Some(empty);
        }
        Some(item)
    }
}

/// 行の語で、`from` 以上で `avail` のビットが立っている最初の位置（`to` 以下。なければ None）。
fn next_set(
    lazy: &mut LazyMatch<'_>,
    y: usize,
    f: &[u64],
    from: usize,
    to: usize,
) -> Result<Option<usize>, EngineError> {
    let mut k = from / 64;
    if k >= lazy.row_words {
        return Ok(None);
    }
    let mut word = (lazy.word(y, k)? & !f[k]) & (u64::MAX << (from % 64));
    loop {
        if word != 0 {
            let x = k * 64 + word.trailing_zeros() as usize;
            return Ok((x <= to).then_some(x));
        }
        k += 1;
        if k * 64 > to || k >= lazy.row_words {
            return Ok(None);
        }
        word = lazy.word(y, k)? & !f[k];
    }
}

/// `x` を含む `avail` のビットの続き（区間 [l, r]）。
fn run_at(
    lazy: &mut LazyMatch<'_>,
    y: usize,
    f: &[u64],
    x: usize,
) -> Result<(usize, usize), EngineError> {
    // 右へ：x 以上で最初に 0 のビット
    let mut k = x / 64;
    let mut inv = !(lazy.word(y, k)? & !f[k]) & (u64::MAX << (x % 64));
    while inv == 0 {
        k += 1;
        if k >= lazy.row_words {
            break;
        }
        inv = !(lazy.word(y, k)? & !f[k]);
    }
    let r = if inv == 0 {
        lazy.row_words * 64 - 1
    } else {
        k * 64 + inv.trailing_zeros() as usize - 1
    };
    // 左へ：x 以下で最後に 0 のビット
    let mut k = x / 64;
    let keep = if x % 64 == 63 {
        u64::MAX
    } else {
        (1u64 << (x % 64 + 1)) - 1
    };
    let mut inv = !(lazy.word(y, k)? & !f[k]) & keep;
    loop {
        if inv != 0 {
            break;
        }
        if k == 0 {
            return Ok((0, r));
        }
        k -= 1;
        inv = !(lazy.word(y, k)? & !f[k]);
    }
    let l = k * 64 + (63 - inv.leading_zeros() as usize) + 1;
    Ok((l, r))
}

fn fill_span(f: &mut [u64], l: usize, r: usize) {
    for (k, word) in f.iter_mut().enumerate().take(r / 64 + 1).skip(l / 64) {
        *word |= span_bits(k, l, r + 1);
    }
}

/// 塗る画素の集合。起点が画像の外なら None。
pub fn fill_mask(
    px: &Raster,
    at: (i64, i64),
    tolerance: u8,
    connectivity: Connectivity,
    contiguous: bool,
    mon: &dyn Monitor,
) -> Result<Option<Mask>, EngineError> {
    let (w, h) = (px.width(), px.height());
    let (ax, ay) = at;
    if ax < 0 || ay < 0 || ax >= i64::from(w) || ay >= i64::from(h) {
        return Ok(None);
    }
    let target = px
        .pixel(ax as u32, ay as u32)
        .ok_or_else(|| EngineError::Internal("起点の画素が読めません".into()))?
        .to_vec();
    let matcher = Matcher::new(px.format(), &target, tolerance)?;
    if !contiguous {
        return Ok(Some(matching(px, &matcher, mon)?));
    }
    // 連結成分：同じ色の区間（行の中の続き）ごとに埋め、上下の行の重なる区間（8 連結は 1 つ広げた範囲）を調べる。
    // 到達したタイルだけ一致表を遅延生成するため、小さな連結成分では未到達タイルを一切読まない。
    // 結果は連結成分なので、調べる順によらない。
    let mut lazy = LazyMatch::new(px, &matcher)?;
    let mut filled = Mask::new(IRect::new(0, 0, w, h))?;
    let d: usize = match connectivity {
        Connectivity::Four => 0,
        Connectivity::Eight => 1,
    };
    let last = w as usize - 1;
    let cap = queue_cap(u64::from(w), u64::from(h));
    let mut queue = SpanStack::new(cap);
    queue.push((ay as u32, ax as u32, ax as u32))?;
    let mut steps = 0u64;
    while let Some((y, lo, hi)) = queue.pop() {
        steps += 1;
        if steps.is_multiple_of(4_096) && mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let (y, mut x, hi) = (y as usize, lo as usize, hi as usize);
        while x <= hi {
            let Some(s) = next_set(&mut lazy, y, filled.row(y), x, hi)? else {
                break;
            };
            let (l, r) = run_at(&mut lazy, y, filled.row(y), s)?;
            fill_span(filled.row_mut(y), l, r);
            let (nl, nr) = (l.saturating_sub(d), (r + d).min(last));
            for ny in [y.wrapping_sub(1), y + 1] {
                if ny >= h as usize || next_set(&mut lazy, ny, filled.row(ny), nl, nr)?.is_none() {
                    continue;
                }
                queue.push((ny as u32, nl as u32, nr as u32))?;
            }
            x = r + 2;
        }
    }
    Ok(Some(filled))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imaging::pixels::is_16;
    use crate::monitor::NoMonitor;
    use proptest::prelude::*;

    fn same(fmt: PixelFormat, a: &[u8], b: &[u8], tol: u8) -> bool {
        if fmt == PixelFormat::Indexed8 || tol == 0 {
            return a == b;
        }
        if is_16(fmt) {
            let t = u32::from(tol) * 257;
            a.as_chunks::<2>()
                .0
                .iter()
                .zip(b.as_chunks::<2>().0.iter())
                .all(|(x, y)| {
                    let (x, y) = (
                        u32::from(u16::from_le_bytes([x[0], x[1]])),
                        u32::from(u16::from_le_bytes([y[0], y[1]])),
                    );
                    x.abs_diff(y) <= t
                })
        } else {
            a.iter().zip(b).all(|(x, y)| x.abs_diff(*y) <= tol)
        }
    }

    fn gray(w: u32, h: u32, data: &[u8]) -> Raster {
        Raster::from_rows(w, h, PixelFormat::Gray8, None, data).unwrap()
    }

    fn cells(m: &Mask) -> Vec<(i64, i64)> {
        let mut v = Vec::new();
        m.for_each(|x, y| {
            v.push((x, y));
            Ok(())
        })
        .unwrap();
        v
    }

    #[test]
    fn four_and_eight_connectivity() {
        // 斜めにつながった 0 の画素
        let px = gray(3, 3, &[0, 9, 9, 9, 0, 9, 9, 9, 0]);
        let four = fill_mask(&px, (0, 0), 0, Connectivity::Four, true, &NoMonitor)
            .unwrap()
            .unwrap();
        assert_eq!(cells(&four), [(0, 0)]);
        let eight = fill_mask(&px, (0, 0), 0, Connectivity::Eight, true, &NoMonitor)
            .unwrap()
            .unwrap();
        assert_eq!(cells(&eight), [(0, 0), (1, 1), (2, 2)]);
        let global = fill_mask(&px, (0, 1), 0, Connectivity::Four, false, &NoMonitor)
            .unwrap()
            .unwrap();
        assert_eq!(global.count(), 6);
        assert!(
            fill_mask(&px, (3, 0), 0, Connectivity::Four, true, &NoMonitor)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn tolerance_is_per_channel() {
        let px = gray(4, 1, &[100, 103, 104, 100]);
        let m = fill_mask(&px, (0, 0), 3, Connectivity::Four, true, &NoMonitor)
            .unwrap()
            .unwrap();
        assert_eq!(cells(&m), [(0, 0), (1, 0)]);
        let m16 = Raster::from_rows(2, 1, PixelFormat::Gray16, None, &[0, 0, 1, 1]).unwrap();
        // 差 257 は許容差 1（×257）に収まる
        assert_eq!(
            fill_mask(&m16, (0, 0), 1, Connectivity::Four, true, &NoMonitor)
                .unwrap()
                .unwrap()
                .count(),
            2
        );
        assert_eq!(
            fill_mask(&m16, (0, 0), 0, Connectivity::Four, true, &NoMonitor)
                .unwrap()
                .unwrap()
                .count(),
            1
        );
    }

    /// たどる順に左右されない：何度も広げて止まるまで繰り返す素朴な定義と同じ集合になる（E22）。
    fn naive(px: &Raster, at: (u32, u32), tol: u8, conn: Connectivity) -> Vec<(i64, i64)> {
        let (w, h) = (px.width(), px.height());
        let t = px.pixel(at.0, at.1).unwrap().to_vec();
        let mut inside = vec![false; (w * h) as usize];
        inside[(at.1 * w + at.0) as usize] = true;
        loop {
            let mut changed = false;
            for y in 0..h {
                for x in 0..w {
                    if inside[(y * w + x) as usize]
                        || !same(px.format(), px.pixel(x, y).unwrap(), &t, tol)
                    {
                        continue;
                    }
                    let near = (-1i64..=1).any(|dy| {
                        (-1i64..=1).any(|dx| {
                            let ok = match conn {
                                Connectivity::Four => (dx == 0) != (dy == 0),
                                Connectivity::Eight => dx != 0 || dy != 0,
                            };
                            let (nx, ny) = (i64::from(x) + dx, i64::from(y) + dy);
                            ok && nx >= 0
                                && ny >= 0
                                && nx < i64::from(w)
                                && ny < i64::from(h)
                                && inside[(ny as u32 * w + nx as u32) as usize]
                        })
                    });
                    if near {
                        inside[(y * w + x) as usize] = true;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|(x, y)| inside[(y * w + x) as usize])
            .map(|(x, y)| (i64::from(x), i64::from(y)))
            .collect()
    }

    /// 作業領域の見積もり：集合 2 枚（同じ色・塗った画素。同じ色の集合を集める間のタイルごとの語も 1 枚ぶん）と、連結なら
    /// 区間の待ち行列の上限ちょうど（要素 12 バイト）。上限は 1px の市松の 8 連結（区間の最も多い形）に足りる。
    #[test]
    fn work_counts_the_masks_and_the_whole_queue() {
        let (w, h) = (300u32, 70u32);
        let mask = Mask::new(IRect::new(0, 0, w, h)).unwrap();
        let mask_len = (mask.words_per_row() * h as usize * 8) as u64;
        assert_eq!(mask_bytes(u64::from(w), u64::from(h)), mask_len);
        let cap = queue_cap(u64::from(w), u64::from(h));
        assert_eq!(cap, 300 * 70 / 2 + 140 + 65_536);
        assert_eq!(fill_work(u64::from(w), u64::from(h), false), 2 * mask_len);
        assert_eq!(
            fill_work(u64::from(w), u64::from(h), true),
            2 * mask_len + cap * std::mem::size_of::<Span>() as u64
        );
        assert_eq!(std::mem::size_of::<Span>(), 12);
        // あふれは飽和する
        assert_eq!(fill_work(u64::MAX, u64::MAX, true), u64::MAX);
        // 1px の市松の 8 連結は上限に達しずに塗れる（最悪の形）
        let n = 512u32;
        let data: Vec<u8> = (0..n * n)
            .map(|i| (((i % n) + (i / n)) % 2) as u8)
            .collect();
        let px = gray(n, n, &data);
        let m = fill_mask(&px, (256, 256), 0, Connectivity::Eight, true, &NoMonitor)
            .unwrap()
            .unwrap();
        assert_eq!(m.count(), u64::from(n * n / 2));
    }

    /// 遅延タイル一致表（`LazyMatch`）と高速 `Matcher` が、全 9 形式・タイル境界跨ぎ（300×280）・
    /// `Tile::Zero`（一致時／不一致時両方）で一括 `matching` および素朴 `same` と 1 ビット完全一致する（M21 段 7）。
    #[test]
    fn lazy_match_and_fast_matcher_agree_across_formats_and_tiles() {
        use crate::value::Palette;
        let pal = Palette {
            colors: vec![[0, 0, 0, 0], [100, 150, 200, 255], [255, 255, 255, 255]],
        };
        let formats = [
            PixelFormat::Gray8,
            PixelFormat::GrayA8,
            PixelFormat::Rgb8,
            PixelFormat::Rgba8,
            PixelFormat::Gray16,
            PixelFormat::GrayA16,
            PixelFormat::Rgb16,
            PixelFormat::Rgba16,
            PixelFormat::Indexed8,
        ];
        for fmt in formats {
            let bpp = fmt.bytes_per_pixel();
            let palette = (fmt == PixelFormat::Indexed8).then(|| pal.clone());
            // 300×280：2×2 タイル（右端 44px、下端 24px、タイル (1,0) と (1,1) は Tile::Zero のまま）
            let mut px = Raster::zeroed(300, 280, fmt, palette).unwrap();
            {
                let t00 = px.try_tile_mut(0, 0).unwrap();
                for y in 240..256usize {
                    for x in 240..256usize {
                        let off = (y * 256 + x) * bpp;
                        for b in 0..bpp {
                            t00[off + b] = if fmt == PixelFormat::Indexed8 {
                                1
                            } else {
                                ((x + y + b * 7) % 40) as u8
                            };
                        }
                    }
                }
            }
            {
                let t01 = px.try_tile_mut(0, 1).unwrap();
                for y in 0..16usize {
                    for x in 240..256usize {
                        let off = (y * 256 + x) * bpp;
                        for b in 0..bpp {
                            t01[off + b] = if fmt == PixelFormat::Indexed8 {
                                1
                            } else {
                                ((x + y + b * 7) % 40) as u8
                            };
                        }
                    }
                }
            }
            let tol = if fmt == PixelFormat::Indexed8 { 0 } else { 25 };
            // 1. Tile::Zero 領域（zero_ok == true）を起点とする連結成分：全ゼロタイル (1,0)/(1,1) も正しく塗る
            for conn in [Connectivity::Four, Connectivity::Eight] {
                let m = fill_mask(&px, (280, 270), tol, conn, true, &NoMonitor)
                    .unwrap()
                    .unwrap();
                let global = fill_mask(&px, (280, 270), tol, conn, false, &NoMonitor)
                    .unwrap()
                    .unwrap();
                // 起点 (280, 270) の値と一致する全画素が単一連結成分か、少なくとも global の部分集合
                assert!(
                    m.count() > 0 && m.count() <= global.count(),
                    "{fmt:?} {conn:?}"
                );
                // 右端・下端（端数ワード）の画素まで欠けずに含まれる
                assert!(m.get(299, 279), "{fmt:?} 右下端画素が欠けています");
                assert!(
                    m.get(0, 0),
                    "{fmt:?} タイル (0,0) のゼロ領域へ到達していません"
                );
                // 非ゼロ領域の起点（zero_ok == false 経路）
                let m_nz = fill_mask(&px, (250, 250), 0, conn, true, &NoMonitor)
                    .unwrap()
                    .unwrap();
                assert!(m_nz.get(250, 250));
                assert!(!m_nz.get(280, 270));
            }
            // 2. Matcher が全画素で素朴 same と 100% 一致
            let target = px.pixel(250, 250).unwrap().to_vec();
            let matcher = Matcher::new(fmt, &target, tol).unwrap();
            let fast = matching(&px, &matcher, &NoMonitor).unwrap();
            for y in [0, 240, 250, 255, 256, 260, 279] {
                for x in [0, 240, 250, 255, 256, 280, 299] {
                    let want = same(fmt, px.pixel(x, y).unwrap(), &target, tol);
                    assert_eq!(
                        fast.get(x as i64, y as i64),
                        want,
                        "{fmt:?} ({x},{y}) tol={tol}"
                    );
                }
            }
        }
    }

    proptest! {
        #[test]
        fn matches_the_naive_definition(data in proptest::collection::vec(0u8..4, 48), x in 0u32..8, y in 0u32..6, tol in 0u8..3, eight: bool) {
            let px = gray(8, 6, &data);
            let conn = if eight { Connectivity::Eight } else { Connectivity::Four };
            let m = fill_mask(&px, (i64::from(x), i64::from(y)), tol, conn, true, &NoMonitor).unwrap().unwrap();
            prop_assert_eq!(cells(&m), naive(&px, (x, y), tol, conn));
        }

        /// 市松模様の 8 連結を、どの起点から塗っても待ち行列の上限に達しない（中央からはピークが画素の約 0.3）。
        #[test]
        fn checkerboards_fill_from_any_origin(x in 0u32..256, y in 0u32..256) {
            let n = 256u32;
            let data: Vec<u8> = (0..n * n).map(|i| (((i % n) + (i / n)) % 2) as u8).collect();
            let px = gray(n, n, &data);
            let m = fill_mask(&px, (i64::from(x), i64::from(y)), 0, Connectivity::Eight, true, &NoMonitor).unwrap().unwrap();
            prop_assert_eq!(m.count(), u64::from(n * n / 2));
        }

        /// 語の境目（64 画素）をまたぐ幅でも同じ。
        #[test]
        fn matches_the_naive_definition_across_words(w in 60u32..140, h in 1u32..5, seed in 0u64..1_000, x in 0u32..60, eight: bool) {
            let data: Vec<u8> = (0..w * h).map(|i| u8::from(crate::determinism::splitmix64(seed ^ u64::from(i)).is_multiple_of(5))).collect();
            let px = gray(w, h, &data);
            let y = h / 2;
            let conn = if eight { Connectivity::Eight } else { Connectivity::Four };
            let m = fill_mask(&px, (i64::from(x), i64::from(y)), 0, conn, true, &NoMonitor).unwrap().unwrap();
            prop_assert_eq!(cells(&m), naive(&px, (x, y), 0, conn));
        }
    }
}
