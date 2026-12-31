//! 範囲（docs/editing.md §12。段 10）：値の中の範囲（[`Area`]）、出力が入力のどこに依るか（[`Reach`]）、タイルの集合
//! （[`Tiles`]）、範囲だけを描いた値（[`PartialValue`]）。
//!
//! - 座標系：画像の画素は**キャンバスの座標**で持つ（1 枚の画像はその画像の座標、フレームの列は共通のキャンバスの座標）。
//!   トリムしたフレーム（位置 `offset`）の画素 (x, y) はキャンバスの (offset.x + x, offset.y + y)。範囲はフレームの番号
//!   （画像は 0）ごとの矩形の集合で持つ（docs/editing.md §5.2）。音声は全チャンネルに共通のフレームの区間。
//! - どれも保守的（大きめでよく、小さすぎてはいけない）。矩形が [`MAX_RECTS`] 個を超えたら外接矩形に畳む。
//! - タイルの集合は 1 辺を持つ：範囲の描画は値のタイル（[`TILE`]。並列の分け方）、変わった範囲の報告は [`VIEW_TILE`]
//!   （配信の単位。値は同じ 256 だが意味が別なので、別の定数にする）。
//! - 範囲だけを描いた値は、描かなかったタイルを無効にした値（`Raster` の無効なタイル。読むと記録され、`read_rect` は失敗する。
//!   docs/editing.md §5.2）。ダイジェストを取れず（`Value::digest` が拒否する）、ノードのキャッシュに入らない。外へは
//!   [`PartialValue`] で渡す。

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::audio::resample::{dest_window, source_window};
use crate::error::EngineError;
use crate::geom::{IPoint, IRect, Size};
use crate::imaging::resample::{Filter, dest_span, source_span};
use crate::mapping::{IntAffine, Seg};
use crate::paint::Sample;
use crate::render::cache::Origin;
use crate::shape::{Dim, Shape};
use crate::value::{
    AudioMeta, Frame, Frames, Image, ImageMeta, Palette, PixelFormat, Raster, TILE, Value,
};

/// 配信と変わった範囲の報告の単位（タイルの 1 辺）。値は [`TILE`] と同じだが、意味が別（`TILE` は並列の分け方）。
pub const VIEW_TILE: u32 = 256;

/// 1 フレームの矩形の数の上限（超えたら外接矩形に畳む。保守的なまま、計算コストを一定に抑える）。
pub const MAX_RECTS: usize = 64;

/// 音声の区間の数の上限（超えたら全体を覆う 1 つの区間に畳む）。
pub const MAX_SPANS: usize = 64;

/// 範囲の推論で、フレームの数ごとに広げる上限（これより多いフレームの「全体」は `Area::All` のまま）。
const MAX_EXPAND_FRAMES: u64 = 1 << 16;

/// 2 つの矩形の重なり（なければ None）。
fn intersect(a: &IRect, b: &IRect) -> Option<IRect> {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    let (x1, y1) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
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

/// `outer` が `inner` を覆えば true。
fn covers(outer: &IRect, inner: &IRect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.right() >= inner.right()
        && outer.bottom() >= inner.bottom()
}

/// 2 つの矩形の外接矩形（大きさは u32 で上限）。
fn hull(a: &IRect, b: &IRect) -> IRect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = (a.right().max(b.right()), a.bottom().max(b.bottom()));
    IRect::new(
        x0,
        y0,
        u32::try_from(x1.saturating_sub(x0)).unwrap_or(u32::MAX),
        u32::try_from(y1.saturating_sub(y0)).unwrap_or(u32::MAX),
    )
}

/// 大きさの矩形 `[0, w) × [0, h)`。
fn size_rect(s: Size) -> IRect {
    IRect::new(0, 0, s.w, s.h)
}

/// 1 フレームの中の画素の範囲：矩形の集合（重なってよい）か、フレーム全体。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Rects {
    whole: bool,
    list: Vec<IRect>,
}

impl Rects {
    /// 空の範囲。
    pub fn new() -> Self {
        Self::default()
    }

    /// フレーム全体。
    pub fn whole() -> Self {
        Self {
            whole: true,
            list: Vec::new(),
        }
    }

    /// 矩形 1 つ（空なら空の範囲）。
    pub fn one(r: IRect) -> Self {
        let mut s = Self::new();
        s.push(r);
        s
    }

    /// フレーム全体なら true。
    pub fn is_whole(&self) -> bool {
        self.whole
    }

    /// 空なら true。
    pub fn is_empty(&self) -> bool {
        !self.whole && self.list.is_empty()
    }

    /// 矩形の並び（フレーム全体なら空）。
    pub fn rects(&self) -> &[IRect] {
        &self.list
    }

    /// 矩形を足す（空の矩形は無視。ほかに覆われるものは足さない。[`MAX_RECTS`] 個を超えたら外接矩形に畳む。外接矩形の幅・
    /// 高さが u32 に収まらなければ、1 つの矩形では覆えないのでフレーム全体にする）。
    pub fn push(&mut self, r: IRect) {
        if self.whole || r.w == 0 || r.h == 0 || self.list.iter().any(|q| covers(q, &r)) {
            return;
        }
        self.list.retain(|q| !covers(&r, q));
        self.list.push(r);
        if self.list.len() > MAX_RECTS {
            match self.bounds() {
                Some(b) if self.list.iter().all(|q| covers(&b, q)) => self.list = vec![b],
                _ => *self = Self::whole(),
            }
        }
    }

    /// 和をとる。
    pub fn union_with(&mut self, other: &Rects) {
        if other.whole {
            *self = Self::whole();
            return;
        }
        for r in &other.list {
            self.push(*r);
        }
    }

    /// 矩形の並びの外接矩形（空・フレーム全体は None）。幅・高さは u32 で上限に達する（遠く離れた矩形の並びでは、すべてを
    /// 覆うとは限らない）。
    pub fn bounds(&self) -> Option<IRect> {
        let first = self.list.first()?;
        Some(self.list.iter().fold(*first, |acc, r| hull(&acc, r)))
    }

    /// 点（画素）を含めば true。
    pub fn contains(&self, x: i64, y: i64) -> bool {
        self.whole
            || self
                .list
                .iter()
                .any(|r| x >= r.x && x < r.right() && y >= r.y && y < r.bottom())
    }

    /// 矩形と重なれば true。
    pub fn intersects(&self, r: &IRect) -> bool {
        self.whole || self.list.iter().any(|q| intersect(q, r).is_some())
    }

    /// `bounds` で切った矩形の並び（フレーム全体は `bounds` そのもの）。
    pub fn clipped(&self, bounds: &IRect) -> Vec<IRect> {
        if self.whole {
            return if bounds.w > 0 && bounds.h > 0 {
                vec![*bounds]
            } else {
                Vec::new()
            };
        }
        self.list
            .iter()
            .filter_map(|r| intersect(r, bounds))
            .collect()
    }
}

/// 音声のフレームの区間の集合（`[start, end)`。並べて併合する）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Spans(Vec<(u64, u64)>);

impl Spans {
    /// 空の集合。
    pub fn new() -> Self {
        Self::default()
    }

    /// 区間 1 つ（空なら空の集合）。
    pub fn one(start: u64, end: u64) -> Self {
        let mut s = Self::new();
        s.push(start, end);
        s
    }

    /// 区間を足す（重なる・接する区間と併合する。[`MAX_SPANS`] 個を超えたら全体を覆う 1 つに畳む）。
    pub fn push(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut all = std::mem::take(&mut self.0);
        all.push((start, end));
        all.sort();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(all.len());
        for (a, b) in all {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        if merged.len() > MAX_SPANS
            && let (Some(first), Some(last)) = (merged.first(), merged.last())
        {
            merged = vec![(first.0, last.1)];
        }
        self.0 = merged;
    }

    /// 和をとる。
    pub fn union_with(&mut self, other: &Spans) {
        for (a, b) in &other.0 {
            self.push(*a, *b);
        }
    }

    /// 区間の並び（小さい順・重ならない）。
    pub fn spans(&self) -> &[(u64, u64)] {
        &self.0
    }

    /// 空なら true。
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// 位置を含めば true。
    pub fn contains(&self, i: u64) -> bool {
        self.0.iter().any(|(a, b)| i >= *a && i < *b)
    }
}

/// 値の中の範囲（保守的：大きめでよく、小さすぎてはいけない）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Area {
    /// どこもない。
    #[default]
    Empty,
    /// すべて（全フレーム・全区間）。
    All,
    /// 画像の画素（キャンバスの座標）。フレームの番号（画像は 0）ごとの範囲。空の範囲のフレームは持たない。
    Pixels(BTreeMap<u32, Rects>),
    /// 音声のフレームの区間（全チャンネル）。空の集合は持たない。
    Samples(Spans),
}

impl Area {
    /// フレーム `frame` の矩形 1 つ。
    pub fn rect(frame: u32, r: IRect) -> Self {
        Self::frame(frame, Rects::one(r))
    }

    /// フレーム `frame` の範囲。
    pub fn frame(frame: u32, rects: Rects) -> Self {
        Self::pixels(BTreeMap::from([(frame, rects)]))
    }

    /// フレーム `frame` の全体。
    pub fn whole_frame(frame: u32) -> Self {
        Self::frame(frame, Rects::whole())
    }

    /// フレームごとの範囲（空のフレームを除き、どこもなければ `Empty`）。
    pub fn pixels(mut map: BTreeMap<u32, Rects>) -> Self {
        map.retain(|_, r| !r.is_empty());
        if map.is_empty() {
            Self::Empty
        } else {
            Self::Pixels(map)
        }
    }

    /// 音声の区間 `[start, end)`。
    pub fn span(start: u64, end: u64) -> Self {
        Self::samples(Spans::one(start, end))
    }

    /// 音声の区間の集合（空なら `Empty`）。
    pub fn samples(s: Spans) -> Self {
        if s.is_empty() {
            Self::Empty
        } else {
            Self::Samples(s)
        }
    }

    /// どこもなければ true。
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    /// すべてなら true。
    pub fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    /// 和（画素と音声を混ぜると `All`）。
    pub fn union(&self, other: &Area) -> Area {
        match (self, other) {
            (Self::Empty, x) | (x, Self::Empty) => x.clone(),
            (Self::All, _) | (_, Self::All) => Self::All,
            (Self::Pixels(a), Self::Pixels(b)) => {
                let mut out = a.clone();
                for (f, r) in b {
                    out.entry(*f).or_default().union_with(r);
                }
                Self::pixels(out)
            }
            (Self::Samples(a), Self::Samples(b)) => {
                let mut s = a.clone();
                s.union_with(b);
                Self::samples(s)
            }
            _ => Self::All,
        }
    }

    /// 和をとって入れる。
    pub fn union_with(&mut self, other: &Area) {
        if !other.is_empty() {
            *self = self.union(other);
        }
    }

    /// フレーム `frame` の範囲（`All` はフレーム全体。音声・そのフレームがなければ None）。
    pub fn frame_rects(&self, frame: u32) -> Option<Rects> {
        match self {
            Self::All => Some(Rects::whole()),
            Self::Pixels(map) => map.get(&frame).cloned(),
            Self::Empty | Self::Samples(_) => None,
        }
    }

    /// 画素（キャンバスの座標）を含めば true。
    pub fn contains_pixel(&self, frame: u32, x: i64, y: i64) -> bool {
        match self {
            Self::All => true,
            Self::Pixels(map) => map.get(&frame).is_some_and(|r| r.contains(x, y)),
            Self::Empty | Self::Samples(_) => false,
        }
    }

    /// 音声の位置を含めば true。
    pub fn contains_sample(&self, i: u64) -> bool {
        match self {
            Self::All => true,
            Self::Samples(s) => s.contains(i),
            Self::Empty | Self::Pixels(_) => false,
        }
    }

    /// 形の分かる値について、`All` をフレームごとの全体・音声の全区間に開いたもの（逆写像・順方向に写像するときに大きさを使えるように）。
    /// フレームの数・長さが決まっていなければ `All` のまま。
    pub fn expand(&self, shape: &Shape) -> Area {
        if !self.is_all() {
            return self.clone();
        }
        match shape {
            Shape::Image { .. } => Self::whole_frame(0),
            Shape::Frames {
                count: Dim::Exact(n),
                ..
            } if *n <= MAX_EXPAND_FRAMES => {
                let n = u32::try_from(*n).unwrap_or(0);
                Self::pixels((0..n).map(|f| (f, Rects::whole())).collect())
            }
            Shape::Audio {
                frames: Dim::Exact(n),
                ..
            } => Self::span(0, *n),
            _ => Self::All,
        }
    }

    /// フレームごとに適用する操作（`Lift::PerFrame`）の、1 フレームの画像の範囲（フレーム 0）を、`count` 枚のフレームの列に
    /// 広げたもの（どのフレームにも同じ範囲）。数が決まっていなければ `All`。
    pub fn lift(&self, count: Dim) -> Area {
        let Self::Pixels(map) = self else {
            return self.clone();
        };
        let Some(r) = map.get(&0) else {
            return Self::Empty;
        };
        match count {
            Dim::Exact(n) if n <= MAX_EXPAND_FRAMES => {
                let n = u32::try_from(n).unwrap_or(0);
                Self::pixels((0..n).map(|f| (f, r.clone())).collect())
            }
            _ => Self::All,
        }
    }
}

/// タイルの集合（1 辺 `size` の格子で、大きさ `w × h` の画像を覆うもの）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tiles {
    size: u32,
    w: u32,
    h: u32,
    bits: Vec<u64>,
}

impl Tiles {
    /// 空の集合。
    pub fn none(w: u32, h: u32, size: u32) -> Self {
        let size = size.max(1);
        let n = w.div_ceil(size) as usize * h.div_ceil(size) as usize;
        Self {
            size,
            w,
            h,
            bits: vec![0; n.div_ceil(64)],
        }
    }

    /// すべてのタイル。
    pub fn all(w: u32, h: u32, size: u32) -> Self {
        let mut t = Self::none(w, h, size);
        for ty in 0..t.tiles_y() {
            for tx in 0..t.tiles_x() {
                t.insert(tx, ty);
            }
        }
        t
    }

    /// 範囲（キャンバスの座標）に重なるタイル。`origin` は画像（フレーム）のキャンバスの中の位置。
    pub fn covering(w: u32, h: u32, size: u32, rects: &Rects, origin: IPoint) -> Self {
        if rects.is_whole() {
            return Self::all(w, h, size);
        }
        let mut t = Self::none(w, h, size);
        let image = IRect::new(0, 0, w, h);
        for r in rects.rects() {
            let local = IRect::new(
                r.x.saturating_sub(origin.x),
                r.y.saturating_sub(origin.y),
                r.w,
                r.h,
            );
            let Some(c) = intersect(&local, &image) else {
                continue;
            };
            let s = i64::from(t.size);
            let (tx0, ty0) = ((c.x / s) as u32, (c.y / s) as u32);
            let (tx1, ty1) = (((c.right() - 1) / s) as u32, ((c.bottom() - 1) / s) as u32);
            for ty in ty0..=ty1 {
                for tx in tx0..=tx1 {
                    t.insert(tx, ty);
                }
            }
        }
        t
    }

    /// タイルの 1 辺。
    pub fn size(&self) -> u32 {
        self.size
    }

    /// 覆う画像の幅。
    pub fn width(&self) -> u32 {
        self.w
    }

    /// 覆う画像の高さ。
    pub fn height(&self) -> u32 {
        self.h
    }

    /// 横のタイルの数。
    pub fn tiles_x(&self) -> u32 {
        self.w.div_ceil(self.size)
    }

    /// 縦のタイルの数。
    pub fn tiles_y(&self) -> u32 {
        self.h.div_ceil(self.size)
    }

    fn index(&self, tx: u32, ty: u32) -> Option<usize> {
        (tx < self.tiles_x() && ty < self.tiles_y())
            .then(|| ty as usize * self.tiles_x() as usize + tx as usize)
    }

    /// タイルが入っていれば true。
    pub fn contains(&self, tx: u32, ty: u32) -> bool {
        self.index(tx, ty)
            .is_some_and(|i| (self.bits[i / 64] >> (i % 64)) & 1 == 1)
    }

    /// タイルを入れる（格子の外は無視）。
    pub fn insert(&mut self, tx: u32, ty: u32) {
        if let Some(i) = self.index(tx, ty) {
            self.bits[i / 64] |= 1 << (i % 64);
        }
    }

    /// タイルを外す。
    pub fn remove(&mut self, tx: u32, ty: u32) {
        if let Some(i) = self.index(tx, ty) {
            self.bits[i / 64] &= !(1 << (i % 64));
        }
    }

    /// 入っているタイルの数。
    pub fn count(&self) -> usize {
        self.bits.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// 空なら true。
    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|w| *w == 0)
    }

    /// すべてのタイルが入っていれば true。
    pub fn is_full(&self) -> bool {
        self.count() == self.tiles_x() as usize * self.tiles_y() as usize
    }

    /// 同じ格子なら true。
    pub fn same_grid(&self, other: &Tiles) -> bool {
        (self.size, self.w, self.h) == (other.size, other.w, other.h)
    }

    /// 和（格子が違えば `Internal`）。
    pub fn union_with(&mut self, other: &Tiles) -> Result<(), EngineError> {
        self.combine(other, |a, b| a | b)
    }

    /// 差（格子が違えば `Internal`）。
    pub fn subtract(&mut self, other: &Tiles) -> Result<(), EngineError> {
        self.combine(other, |a, b| a & !b)
    }

    /// 共通部分（格子が違えば `Internal`）。
    pub fn intersect_with(&mut self, other: &Tiles) -> Result<(), EngineError> {
        self.combine(other, |a, b| a & b)
    }

    fn combine(&mut self, other: &Tiles, f: impl Fn(u64, u64) -> u64) -> Result<(), EngineError> {
        if !self.same_grid(other) {
            return Err(EngineError::Internal(
                "タイルの格子が違う集合を合わせようとしました".into(),
            ));
        }
        for (a, b) in self.bits.iter_mut().zip(&other.bits) {
            *a = f(*a, *b);
        }
        Ok(())
    }

    /// `other` に含まれていれば true（格子が違えば false）。
    pub fn is_subset_of(&self, other: &Tiles) -> bool {
        self.same_grid(other) && self.bits.iter().zip(&other.bits).all(|(a, b)| a & !b == 0)
    }

    /// 入っているタイル（行の順）。
    pub fn iter(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        let tx_n = self.tiles_x();
        (0..self.tiles_y())
            .flat_map(move |ty| (0..tx_n).map(move |tx| (tx, ty)))
            .filter(|(tx, ty)| self.contains(*tx, *ty))
    }

    /// タイルの矩形（画像の座標。端のタイルは画像の中に切る）。
    pub fn tile_rect(&self, tx: u32, ty: u32) -> IRect {
        let (x, y) = (tx.saturating_mul(self.size), ty.saturating_mul(self.size));
        IRect::new(
            i64::from(x),
            i64::from(y),
            self.size.min(self.w.saturating_sub(x)),
            self.size.min(self.h.saturating_sub(y)),
        )
    }

    /// 入っているタイルを覆う矩形（キャンバスの座標。`origin` は画像の位置）。行ごとに続いたタイルを 1 つの矩形にする。
    pub fn to_rects(&self, origin: IPoint) -> Rects {
        if self.is_full() && !self.is_empty() {
            let mut r = Rects::new();
            r.push(IRect::new(origin.x, origin.y, self.w, self.h));
            return r;
        }
        let mut out = Rects::new();
        for ty in 0..self.tiles_y() {
            let mut tx = 0;
            while tx < self.tiles_x() {
                if !self.contains(tx, ty) {
                    tx += 1;
                    continue;
                }
                let start = tx;
                while tx < self.tiles_x() && self.contains(tx, ty) {
                    tx += 1;
                }
                let a = self.tile_rect(start, ty);
                let b = self.tile_rect(tx - 1, ty);
                let run = hull(&a, &b);
                out.push(IRect::new(
                    run.x.saturating_add(origin.x),
                    run.y.saturating_add(origin.y),
                    run.w,
                    run.h,
                ));
            }
        }
        out
    }
}

/// フレームの番号（画像は 0）ごとのタイルの集合（範囲の描画で描くタイル）。
pub type FrameTiles = BTreeMap<u32, Tiles>;

/// `Reach::Warp` 用の三角形 1 枚の逆写像範囲（M24 段 2）。
#[derive(Debug, Clone, PartialEq)]
pub struct WarpReachTri {
    /// 出力ローカル座標での三角形外接矩形 `[min_x, max_x, min_y, max_y]`。
    pub out_bounds: [f64; 4],
    /// Newton 最大変位マージン拡張・`[0, 1]²` クランプ後の入力物理座標範囲 `[sx_min, sx_max, sy_min, sy_max]`。
    pub in_bounds: [f64; 4],
}

/// `Reach::Warp` 用の共有データ（M24 段 2。`Reach` 全体のサイズを抑えるため `Arc` で保持する）。
#[derive(Debug, Clone, PartialEq)]
pub struct WarpReachData {
    /// 制御格子の列数（`1..=8`）。
    pub cols: u8,
    /// 制御格子の行数（`1..=8`）。
    pub rows: u8,
    /// フィルタカーネルの半径（nearest: 0・bilinear: 1・lanczos3: 3）。
    pub radius: u32,
    /// 端延長（`OutsideFill::Clamp`）か。
    pub clamp_edge: bool,
    /// 入力寸法。
    pub in_size: Size,
    /// 出力寸法。
    pub out_size: Size,
    /// 各セル（行優先 `cy * cols + cx`）の双 3 次 Bézier 16 制御点の出力外接矩形 `[min_x, max_x, min_y, max_y]`。
    pub cell_out_bounds: Vec<[f64; 4]>,
    /// 細分化三角形の逆写像範囲一覧。
    pub tris: Vec<WarpReachTri>,
    /// 出力 256×256 タイル数（横）。
    pub tiles_x: u32,
    /// 出力 256×256 タイル数（縦）。
    pub tiles_y: u32,
    /// タイルバケット CSR オフセット（上限超過で直接走査に落とした場合は `None`）。
    pub bucket_offsets: Option<Vec<u32>>,
    /// タイルバケット CSR 三角形添字列（`bucket_offsets` が `Some` のとき有効）。
    pub bucket_tris: Vec<u32>,
}

/// 出力が入力ポートのどこに依るか（操作の申告。`Op::reach`・`Op::reach_for`）。
#[derive(Debug, Clone, PartialEq)]
pub enum Reach {
    /// この入力ポートに一切依らない（例：`layer.blend` の `opacity == 0` 時の `top`・`mask`。M20 段 2）。
    Empty,
    /// 全体に依る（既定。保守的）。
    Global,
    /// 同じフレームの同じ位置の画素だけに依る。
    Same,
    /// 近傍の畳み込み（ぼかし・アンシャープマスクなど）：出力の画素 (x, y) は入力の [x − rx, x + rx] × [y − ry, y + ry] に依る。
    /// 逆写像・順方向に写像するのどちらも矩形を ±rx・±ry だけ広げる（画像の外は端の画素を延ばすので、縁のタイルも画像の中に切るだけで保守的）。
    Neighborhood { rx: u32, ry: u32 },
    /// 軸に沿った単位の写像（平行移動・反転・90° の回転）：出力の点 p は入力の `m⁻¹(p)` に依る。`m` は入力から出力へ
    /// （`SpaceMap::Affine` と同じ向き）。入力の外に写る出力の画素（キャンバスの広げた部分）はどこにも依らない。
    Affine {
        m: IntAffine,
        in_size: Size,
        out_size: Size,
    },
    /// リサイズ：最近傍は `nearest_index`、平滑は重みの範囲（`imaging::resample::source_span`）。
    Resample {
        filter: Filter,
        in_size: Size,
        out_size: Size,
    },
    /// 任意の角度の回転（`image.rotate`。M19 段 4）：出力の矩形の 4 隅を逆回転し、カーネルの半径 `radius`
    /// （nearest: 0・bilinear: 1・lanczos3: 3）と丸めの余裕を足す。`clamp_edge` が真（`crop`）のときは
    /// 画像の外を端の画素へクランプするため、外に出たタイルも端の画素を含め、順方向に写像するときは入力の 4 辺に触れる
    /// 変更を出力全体へ保守的に広げる。
    Rotate {
        angle: f64,
        radius: u32,
        clamp_edge: bool,
        in_size: Size,
        out_size: Size,
    },
    /// ホモグラフィ変形（`image.transform`・`image.perspective`。M24 段 1）：出力画素→入力画素の逆写像 `inv` と
    /// 入力画素→出力画素の順写像 `fwd`（どちらも重心符号正規化済み分母 `w_center > 0`）で 4 隅をコピーし、カーネルの半径
    /// `radius` と丸めの余裕を足す。1 隅でも消失線裏側（`w <= 1e-6 * w_center`）に落ちる場合は全面へ保守フォールバックする。
    Transform {
        inv: [[f64; 3]; 3],
        fwd: [[f64; 3]; 3],
        inv_w_center: f64,
        fwd_w_center: f64,
        radius: u32,
        clamp_edge: bool,
        in_size: Size,
        out_size: Size,
    },
    /// 制御格子ワープ（`image.warp`。M24 段 2）：出力タイルバケット内三角形の Newton 変位マージン拡張後
    /// 入力範囲（`backward`）およびフィルタ半径先行拡張＋交差セル Bézier 凸包（`forward`）で保守的にコピーする。
    Warp(Arc<WarpReachData>),
    /// レイヤー効果（`layer.effects`。M25 段 3）：非対称パディング平行移動 `(pad_left, pad_top)` と
    /// 各有効効果の厳密ハロー和 `(halo_left, halo_top, halo_right, halo_bottom)` で逆写像・順写像を厳密に行う。
    Effects {
        pad_left: u32,
        pad_top: u32,
        halo_left: u32,
        halo_top: u32,
        halo_right: u32,
        halo_bottom: u32,
        in_size: Size,
        out_size: Size,
    },
    /// 音声：同じ位置（全チャンネル）。
    SameTime,
    /// 音声：区間ごとのずらし（トリム。`TimeMap::Segments` と同じ形）。
    Segments(Vec<Seg>),
    /// 音声：多相 FIR の窓（`audio::resample`。`(l, m)` は比、`h` はタップの数の半分）。
    Rate { l: u64, m: u64, h: u64 },
    /// 音声：状態を運ぶ操作（M17 段 1。docs/editing.md §18.2）。出力 [a, b) は入力 [0, b + after) に依り、入力 [a, b) が
    /// 変わると出力 [a − after, n) が変わりうる（`after` は先読み）。`frames` は入力と出力の長さ（同じ。時間の写像は恒等）で、
    /// どちらの向きも [0, frames) で切る。
    Prefix { after: u64, frames: u64 },
    /// 音声：状態の表を使うカーネルの読み（`Op::audio_reach`）。出力 [a, b) を描くのに入力
    /// [⌊(a − before)/grid⌋·grid − lead, b + after) を読む（表の格子 `grid` の境からストリーミング、処理が先読みより長い過去を読むなら
    /// 境より前を `lead` だけ読む。M18 段 3）。順方向に写像するのは [a − after, n)（保守的）。`grid` は表の格子で、`AUDIO_CHUNK` の
    /// 倍数であることに頼らない（0 は 1 とみなす）。
    Aligned {
        grid: u64,
        before: u64,
        lead: u64,
        after: u64,
        frames: u64,
    },
    /// 音声：出力のブロック（長さ `align`）を絶対位置 0 に揃える重なり保存（直線位相の FIR）。出力 [a, b) は入力
    /// [⌊a/align⌋·align − before, ⌈b/align⌉·align + after) に依り、入力 [a, b) が変わると出力
    /// [⌊(a − after)/align⌋·align, ⌈(b + before)/align⌉·align) が変わりうる（0 は 1 とみなす）。
    Window {
        before: u64,
        after: u64,
        align: u64,
        frames: u64,
    },
}

impl Reach {
    /// 逆写像：出力の範囲 `out` を描くのに要る入力の範囲（範囲の描画）。`out` の `All` は、呼び出し側が `Area::expand` で
    /// 開いておくと狭く求まる（開いていなければ `All`）。
    pub fn backward(&self, out: &Area) -> Area {
        if out.is_empty() {
            return Area::Empty;
        }
        match self {
            Self::Empty => Area::Empty,
            Self::Global => Area::All,
            Self::Same | Self::SameTime => out.clone(),
            Self::Neighborhood { rx, ry } => expand_pixels(out, *rx, *ry),
            Self::Affine {
                m,
                in_size,
                out_size,
            } => match m.inverse() {
                Some(inv) => map_pixels(out, *out_size, *in_size, |r| inv.map_rect(r)),
                None => Area::All,
            },
            Self::Resample {
                filter,
                in_size,
                out_size,
            } => map_pixels(out, *out_size, *in_size, |r| {
                let (x0, x1) = axis(r.x, r.w)?;
                let (y0, y1) = axis(r.y, r.h)?;
                let (sx0, sx1) = source_span(in_size.w, out_size.w, *filter, x0, x1);
                let (sy0, sy1) = source_span(in_size.h, out_size.h, *filter, y0, y1);
                Some(span_rect(sx0, sx1, sy0, sy1))
            }),
            Self::Rotate {
                angle,
                radius,
                clamp_edge,
                in_size,
                out_size,
            } => map_pixels(out, *out_size, *in_size, |r| {
                rotate_backward_rect(r, *angle, *radius, *clamp_edge, *in_size, *out_size)
            }),
            Self::Transform {
                inv,
                inv_w_center,
                radius,
                clamp_edge,
                in_size,
                out_size,
                ..
            } => map_pixels(out, *out_size, *in_size, |r| {
                transform_backward_rect(
                    r,
                    inv,
                    *inv_w_center,
                    *radius,
                    *clamp_edge,
                    *in_size,
                    *out_size,
                )
            }),
            Self::Warp(data) => map_pixels(out, data.out_size, data.in_size, |r| {
                warp_backward_rect(r, data)
            }),
            Self::Effects {
                pad_left,
                pad_top,
                halo_left,
                halo_top,
                halo_right,
                halo_bottom,
                in_size,
                out_size,
            } => map_pixels(out, *out_size, *in_size, |r| {
                effects_backward_rect(
                    r,
                    *pad_left,
                    *pad_top,
                    *halo_left,
                    *halo_top,
                    *halo_right,
                    *halo_bottom,
                    *in_size,
                )
            }),
            Self::Segments(segs) => map_spans(out, |a, b, s| {
                for seg in segs {
                    let len = seg.src_end.saturating_sub(seg.src_start);
                    let (d0, d1) = (seg.dst_start, seg.dst_start.saturating_add(len));
                    let (lo, hi) = (a.max(d0), b.min(d1));
                    if lo < hi {
                        s.push(
                            seg.src_start.saturating_add(lo - d0),
                            seg.src_start.saturating_add(hi - d0),
                        );
                    }
                }
            }),
            Self::Rate { l, m, h } => map_spans(out, |a, b, s| {
                let (lo, hi) = source_window(*l, *m, *h, a, b);
                s.push(lo, hi);
            }),
            Self::Prefix { after, frames } => map_spans(out, |_, b, s| {
                push_clipped(s, 0, b.saturating_add(*after), *frames);
            }),
            Self::Aligned {
                grid,
                before,
                lead,
                after,
                frames,
            } => map_spans(out, |a, b, s| {
                push_clipped(
                    s,
                    floor_to(a.saturating_sub(*before), *grid).saturating_sub(*lead),
                    b.saturating_add(*after),
                    *frames,
                );
            }),
            Self::Window {
                before,
                after,
                align,
                frames,
            } => map_spans(out, |a, b, s| {
                push_clipped(
                    s,
                    floor_to(a, *align).saturating_sub(*before),
                    ceil_to(b, *align).saturating_add(*after),
                    *frames,
                );
            }),
        }
    }

    /// 位置を写像する申告（Affine・Resample・Segments・Rate・Prefix・Aligned・Window）なら true（`All` を開いてからコピーすると狭く
    /// 求まるもの）。型を足したら、どちらかに入れる（網羅の match）。
    fn maps_positions(&self) -> bool {
        match self {
            Self::Empty
            | Self::Global
            | Self::Same
            | Self::Neighborhood { .. }
            | Self::SameTime => false,
            Self::Affine { .. }
            | Self::Resample { .. }
            | Self::Rotate { .. }
            | Self::Transform { .. }
            | Self::Warp(_)
            | Self::Effects { .. }
            | Self::Segments(_)
            | Self::Rate { .. }
            | Self::Prefix { .. }
            | Self::Aligned { .. }
            | Self::Window { .. } => true,
        }
    }

    /// [`Reach::backward`] の、出力の形 `out_shape` で `All` を開いてからコピーするバージョン（位置を写像しない申告は `All` のまま）。
    pub fn backward_in(&self, out: &Area, out_shape: &Shape) -> Area {
        if self.maps_positions() {
            self.backward(&out.expand(out_shape))
        } else {
            self.backward(out)
        }
    }

    /// [`Reach::forward`] の、対象入力ポートの形 `in_shape` で `All` を開いてからコピーするバージョン（位置を写像しない申告は `All` のまま）。
    pub fn forward_in(&self, d: &Area, in_shape: &Shape) -> Area {
        if self.maps_positions() {
            self.forward(&d.expand(in_shape))
        } else {
            self.forward(d)
        }
    }

    /// 順方向に写像する：入力の範囲 `d` が変わったとき、出力の変わりうる範囲（変わった範囲の伝播）。`All` は `Area::expand` で
    /// 開いておくと狭く求まる。
    pub fn forward(&self, d: &Area) -> Area {
        if d.is_empty() {
            return Area::Empty;
        }
        match self {
            Self::Empty => Area::Empty,
            Self::Global => Area::All,
            Self::Same | Self::SameTime => d.clone(),
            Self::Neighborhood { rx, ry } => expand_pixels(d, *rx, *ry),
            Self::Affine {
                m,
                in_size,
                out_size,
            } => map_pixels(d, *in_size, *out_size, |r| m.map_rect(r)),
            Self::Resample {
                filter,
                in_size,
                out_size,
            } => map_pixels(d, *in_size, *out_size, |r| {
                let (x0, x1) = axis(r.x, r.w)?;
                let (y0, y1) = axis(r.y, r.h)?;
                let (dx0, dx1) = dest_span(in_size.w, out_size.w, *filter, x0, x1);
                let (dy0, dy1) = dest_span(in_size.h, out_size.h, *filter, y0, y1);
                Some(span_rect(dx0, dx1, dy0, dy1))
            }),
            Self::Rotate {
                angle,
                radius,
                clamp_edge,
                in_size,
                out_size,
            } => map_pixels(d, *in_size, *out_size, |r| {
                rotate_forward_rect(r, *angle, *radius, *clamp_edge, *in_size, *out_size)
            }),
            Self::Transform {
                fwd,
                fwd_w_center,
                radius,
                clamp_edge,
                in_size,
                out_size,
                ..
            } => map_pixels(d, *in_size, *out_size, |r| {
                transform_forward_rect(
                    r,
                    fwd,
                    *fwd_w_center,
                    *radius,
                    *clamp_edge,
                    *in_size,
                    *out_size,
                )
            }),
            Self::Warp(data) => map_pixels(d, data.in_size, data.out_size, |r| {
                warp_forward_rect(r, data)
            }),
            Self::Effects {
                pad_left,
                pad_top,
                halo_left,
                halo_top,
                halo_right,
                halo_bottom,
                in_size,
                out_size,
            } => map_pixels(d, *in_size, *out_size, |r| {
                effects_forward_rect(
                    r,
                    *pad_left,
                    *pad_top,
                    *halo_left,
                    *halo_top,
                    *halo_right,
                    *halo_bottom,
                    *out_size,
                )
            }),
            Self::Segments(segs) => map_spans(d, |a, b, s| {
                for seg in segs {
                    let (lo, hi) = (a.max(seg.src_start), b.min(seg.src_end));
                    if lo < hi {
                        s.push(
                            seg.dst_start.saturating_add(lo - seg.src_start),
                            seg.dst_start.saturating_add(hi - seg.src_start),
                        );
                    }
                }
            }),
            Self::Rate { l, m, h } => map_spans(d, |a, b, s| {
                let (lo, hi) = dest_window(*l, *m, *h, a, b);
                s.push(lo, hi);
            }),
            Self::Prefix { after, frames } | Self::Aligned { after, frames, .. } => {
                map_spans(d, |a, _, s| {
                    push_clipped(s, a.saturating_sub(*after), *frames, *frames);
                })
            }
            Self::Window {
                before,
                after,
                align,
                frames,
            } => map_spans(d, |a, b, s| {
                push_clipped(
                    s,
                    floor_to(a.saturating_sub(*after), *align),
                    ceil_to(b.saturating_add(*before), *align),
                    *frames,
                );
            }),
        }
    }
}

/// `a` を `step` の倍数に切り下げる（`step` の 0 は 1 とみなす）。
fn floor_to(a: u64, step: u64) -> u64 {
    let step = step.max(1);
    a / step * step
}

/// `b` を `step` の倍数に切り上げる（`step` の 0 は 1 とみなす。あふれは飽和）。
fn ceil_to(b: u64, step: u64) -> u64 {
    let step = step.max(1);
    b.div_ceil(step).saturating_mul(step)
}

/// 区間 [a, b) を [0, n) で切って足す。
fn push_clipped(s: &mut Spans, a: u64, b: u64, n: u64) {
    s.push(a.min(n), b.min(n));
}

/// 矩形の軸の区間（0 以上に切った u32。空なら None）。
fn axis(start: i64, len: u32) -> Option<(u32, u32)> {
    let a = u32::try_from(start.max(0)).ok()?;
    let b = u32::try_from(start.saturating_add(i64::from(len)).max(0)).unwrap_or(u32::MAX);
    (a < b).then_some((a, b))
}

/// 軸の区間から矩形（空なら大きさ 0）。
fn span_rect(x0: u32, x1: u32, y0: u32, y1: u32) -> IRect {
    IRect::new(
        i64::from(x0),
        i64::from(y0),
        x1.saturating_sub(x0),
        y1.saturating_sub(y0),
    )
}

/// f64 の整数値を安全に i64 へ変換する（非有限・`±2^52` 超えは None で `Area::All` へ保守フォールバック）。
fn f64_to_i64_checked(v: f64) -> Option<i64> {
    const LIM: f64 = 4_503_599_627_370_496.0; // 2^52
    (v.is_finite() && (-LIM..=LIM).contains(&v)).then_some(v as i64)
}

/// 連続点 `(px, py)` を `from` の中心から `to` の中心へ回転（順回転は `sin_t = sin θ`、逆回転は `sin_t = -sin θ`）。
fn rotate_point(px: f64, py: f64, from: Size, to: Size, cos_t: f64, sin_t: f64) -> (f64, f64) {
    let dx = px - f64::from(from.w) * 0.5;
    let dy = py - f64::from(from.h) * 0.5;
    (
        f64::from(to.w) * 0.5 + cos_t * dx - sin_t * dy,
        f64::from(to.h) * 0.5 + sin_t * dx + cos_t * dy,
    )
}

/// 連続矩形 `[x0, x1] × [y0, y1]` の 4 隅を回転した外接範囲 `(min_x, max_x, min_y, max_y)`。
fn rotate_box_bounds(
    (x0, x1): (f64, f64),
    (y0, y1): (f64, f64),
    from: Size,
    to: Size,
    cos_t: f64,
    sin_t: f64,
) -> (f64, f64, f64, f64) {
    let corners = [
        rotate_point(x0, y0, from, to, cos_t, sin_t),
        rotate_point(x1, y0, from, to, cos_t, sin_t),
        rotate_point(x0, y1, from, to, cos_t, sin_t),
        rotate_point(x1, y1, from, to, cos_t, sin_t),
    ];
    let mut min_x = corners[0].0;
    let mut max_x = corners[0].0;
    let mut min_y = corners[0].1;
    let mut max_y = corners[0].1;
    for &(cx, cy) in &corners[1..] {
        min_x = crate::math::min(min_x, cx);
        max_x = crate::math::max(max_x, cx);
        min_y = crate::math::min(min_y, cy);
        max_y = crate::math::max(max_y, cy);
    }
    (min_x, max_x, min_y, max_y)
}

/// `Reach::Rotate` の逆写像：出力矩形 `r` を描くのに要る入力の矩形（保守的）。写像できなければ None（`Area::All`）。
pub(crate) fn rotate_backward_rect(
    r: IRect,
    angle: f64,
    radius: u32,
    clamp_edge: bool,
    in_size: Size,
    out_size: Size,
) -> Option<IRect> {
    if !angle.is_finite() || in_size.w == 0 || in_size.h == 0 || out_size.w == 0 || out_size.h == 0
    {
        return None;
    }
    let theta = angle * std::f64::consts::PI / 180.0;
    let cos_t = crate::math::cos(theta);
    let sin_t = crate::math::sin(theta);
    let (min_x, max_x, min_y, max_y) = rotate_box_bounds(
        (r.x as f64, r.right() as f64),
        (r.y as f64, r.bottom() as f64),
        out_size,
        in_size,
        cos_t,
        -sin_t,
    );
    let pad = f64::from(radius) + 1.0;
    let ix0 = f64_to_i64_checked((min_x - pad).floor())?;
    let ix1 = f64_to_i64_checked((max_x + pad).ceil())?;
    let iy0 = f64_to_i64_checked((min_y - pad).floor())?;
    let iy1 = f64_to_i64_checked((max_y + pad).ceil())?;
    if clamp_edge {
        let w_last = i64::from(in_size.w) - 1;
        let h_last = i64::from(in_size.h) - 1;
        let cx0 = ix0.clamp(0, w_last);
        let cx1 = ix1.saturating_sub(1).max(ix0).clamp(0, w_last);
        let cy0 = iy0.clamp(0, h_last);
        let cy1 = iy1.saturating_sub(1).max(iy0).clamp(0, h_last);
        return Some(IRect::new(
            cx0,
            cy0,
            u32::try_from(cx1 - cx0 + 1).ok()?,
            u32::try_from(cy1 - cy0 + 1).ok()?,
        ));
    }
    let cx0 = ix0.max(0);
    let cx1 = ix1.min(i64::from(in_size.w));
    let cy0 = iy0.max(0);
    let cy1 = iy1.min(i64::from(in_size.h));
    if cx0 >= cx1 || cy0 >= cy1 {
        return Some(IRect::new(0, 0, 0, 0));
    }
    Some(IRect::new(
        cx0,
        cy0,
        u32::try_from(cx1 - cx0).ok()?,
        u32::try_from(cy1 - cy0).ok()?,
    ))
}

/// `Reach::Rotate` の順方向に写像し：入力の変更矩形 `r` により出力が変わりうる矩形（保守的）。写像できなければ None（`Area::All`）。
fn rotate_forward_rect(
    r: IRect,
    angle: f64,
    radius: u32,
    clamp_edge: bool,
    in_size: Size,
    out_size: Size,
) -> Option<IRect> {
    if !angle.is_finite() || in_size.w == 0 || in_size.h == 0 || out_size.w == 0 || out_size.h == 0
    {
        return None;
    }
    // 端延長（crop）で入力の 4 辺に触れる変更は、入力外へ延長される出力画素へ広く届きうるため出力全体へ保守的に広げる
    if clamp_edge
        && (r.x <= 0
            || r.right() >= i64::from(in_size.w)
            || r.y <= 0
            || r.bottom() >= i64::from(in_size.h))
    {
        return Some(size_rect(out_size));
    }
    let theta = angle * std::f64::consts::PI / 180.0;
    let cos_t = crate::math::cos(theta);
    let sin_t = crate::math::sin(theta);
    let pad = f64::from(radius) + 1.0;
    let (min_x, max_x, min_y, max_y) = rotate_box_bounds(
        (r.x as f64 - pad, r.right() as f64 + pad),
        (r.y as f64 - pad, r.bottom() as f64 + pad),
        in_size,
        out_size,
        cos_t,
        sin_t,
    );
    let ox0 = f64_to_i64_checked((min_x - 1.0).floor())?.max(0);
    let ox1 = f64_to_i64_checked((max_x + 1.0).ceil())?.min(i64::from(out_size.w));
    let oy0 = f64_to_i64_checked((min_y - 1.0).floor())?.max(0);
    let oy1 = f64_to_i64_checked((max_y + 1.0).ceil())?.min(i64::from(out_size.h));
    if ox0 >= ox1 || oy0 >= oy1 {
        return Some(IRect::new(0, 0, 0, 0));
    }
    Some(IRect::new(
        ox0,
        oy0,
        u32::try_from(ox1 - ox0).ok()?,
        u32::try_from(oy1 - oy0).ok()?,
    ))
}

/// ホモグラフィ 4 隅射影の結果分類。
enum BoxProj {
    /// 全 4 隅が消失線の手前（`w > cutoff`）：4 隅の最小外接範囲。
    Bounds(f64, f64, f64, f64),
    /// 全 4 隅が有限かつ十分に消失線の裏側（丸め誤差を含めて矩形内全画素が `w <= cutoff`）。
    AllBehind,
    /// 消失線跨ぎ・非有限・不正分母：全面へ保守フォールバックする。
    Fallback,
}

/// 連続矩形 `[x0, x1] × [y0, y1]` の 4 隅をホモグラフィ行列 `m`（重心正分母 `w_center`）でコピーした外接範囲。
fn transform_box_bounds(
    (x0, x1): (f64, f64),
    (y0, y1): (f64, f64),
    m: &[[f64; 3]; 3],
    w_center: f64,
) -> BoxProj {
    if !w_center.is_finite() || w_center <= 0.0 {
        return BoxProj::Fallback;
    }
    let cutoff = crate::imaging::warp::VANISHING_EPS * w_center;
    let behind_limit = 0.5 * cutoff;
    let corners = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)];
    let mut all_behind = true;
    let mut any_invalid = false;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (px, py) in corners {
        let w = m[2][0] * px + (m[2][1] * py + m[2][2]);
        let w_mag = m[2][0].abs() * px.abs() + m[2][1].abs() * py.abs() + m[2][2].abs();
        if !w.is_finite() || !w_mag.is_finite() {
            return BoxProj::Fallback;
        }
        // 丸め誤差上限（1e-12 * w_mag）込みでも確実にカットオフ未満であることを確認
        if !(w <= behind_limit && w_mag * 1e-12 <= 0.25 * cutoff) {
            all_behind = false;
        }
        if w <= cutoff {
            any_invalid = true;
            continue;
        }
        let u = (m[0][0] * px + (m[0][1] * py + m[0][2])) / w;
        let v = (m[1][0] * px + (m[1][1] * py + m[1][2])) / w;
        if !u.is_finite() || !v.is_finite() {
            return BoxProj::Fallback;
        }
        min_x = crate::math::min(min_x, u);
        max_x = crate::math::max(max_x, u);
        min_y = crate::math::min(min_y, v);
        max_y = crate::math::max(max_y, v);
    }
    if all_behind {
        BoxProj::AllBehind
    } else if any_invalid {
        BoxProj::Fallback
    } else {
        BoxProj::Bounds(min_x, max_x, min_y, max_y)
    }
}

/// 有限 `f64` の床を `[lo, hi]` に飽和クランプする（非有限は `None`）。
fn clamp_floor_i64(v: f64, lo: i64, hi: i64) -> Option<i64> {
    if !v.is_finite() {
        return None;
    }
    if v <= lo as f64 {
        Some(lo)
    } else if v >= hi as f64 {
        Some(hi)
    } else {
        Some((v.floor() as i64).clamp(lo, hi))
    }
}

/// 有限 `f64` の天井を `[lo, hi]` に飽和クランプする（非有限は `None`）。
fn clamp_ceil_i64(v: f64, lo: i64, hi: i64) -> Option<i64> {
    if !v.is_finite() {
        return None;
    }
    if v <= lo as f64 {
        Some(lo)
    } else if v >= hi as f64 {
        Some(hi)
    } else {
        Some((v.ceil() as i64).clamp(lo, hi))
    }
}

/// `Reach::Transform` の逆写像：出力矩形 `r` を描くのに要る入力の矩形（保守的）。
///
/// 1 隅でも消失線裏側へ落ちる場合は入力全体 `size_rect(in_size)` へ保守フォールバックする。
pub(crate) fn transform_backward_rect(
    r: IRect,
    inv: &[[f64; 3]; 3],
    inv_w_center: f64,
    radius: u32,
    clamp_edge: bool,
    in_size: Size,
    out_size: Size,
) -> Option<IRect> {
    if in_size.w == 0 || in_size.h == 0 || out_size.w == 0 || out_size.h == 0 {
        return None;
    }
    let (min_x, max_x, min_y, max_y) = match transform_box_bounds(
        (r.x as f64, r.right() as f64),
        (r.y as f64, r.bottom() as f64),
        inv,
        inv_w_center,
    ) {
        BoxProj::Bounds(a, b, c, d) => (a, b, c, d),
        // 全 4 隅が十分に消失線の裏側：矩形内の全出力画素が [0,..,0] で入力を一切読まない
        BoxProj::AllBehind => return Some(IRect::new(0, 0, 0, 0)),
        BoxProj::Fallback => return Some(size_rect(in_size)),
    };
    let pad = f64::from(radius) + 1.0;
    let lo_x = min_x - pad;
    let hi_x = max_x + pad;
    let lo_y = min_y - pad;
    let hi_y = max_y + pad;
    if clamp_edge {
        let w_last = i64::from(in_size.w) - 1;
        let h_last = i64::from(in_size.h) - 1;
        let (Some(cx0), Some(cx1_raw), Some(cy0), Some(cy1_raw)) = (
            clamp_floor_i64(lo_x, 0, w_last),
            clamp_ceil_i64(hi_x, 0, i64::from(in_size.w)),
            clamp_floor_i64(lo_y, 0, h_last),
            clamp_ceil_i64(hi_y, 0, i64::from(in_size.h)),
        ) else {
            return Some(size_rect(in_size));
        };
        let cx1 = cx1_raw.saturating_sub(1).max(cx0).clamp(0, w_last);
        let cy1 = cy1_raw.saturating_sub(1).max(cy0).clamp(0, h_last);
        return Some(IRect::new(
            cx0,
            cy0,
            u32::try_from(cx1 - cx0 + 1).ok()?,
            u32::try_from(cy1 - cy0 + 1).ok()?,
        ));
    }
    let iw_i = i64::from(in_size.w);
    let ih_i = i64::from(in_size.h);
    let (Some(cx0), Some(cx1), Some(cy0), Some(cy1)) = (
        clamp_floor_i64(lo_x, 0, iw_i),
        clamp_ceil_i64(hi_x, 0, iw_i),
        clamp_floor_i64(lo_y, 0, ih_i),
        clamp_ceil_i64(hi_y, 0, ih_i),
    ) else {
        return Some(size_rect(in_size));
    };
    if cx0 >= cx1 || cy0 >= cy1 {
        return Some(IRect::new(0, 0, 0, 0));
    }
    Some(IRect::new(
        cx0,
        cy0,
        u32::try_from(cx1 - cx0).ok()?,
        u32::try_from(cy1 - cy0).ok()?,
    ))
}

/// `Reach::Transform` の順方向に写像し：入力の変更矩形 `r` により出力が変わりうる矩形（保守的）。
///
/// 1. `clamp_edge` が真かつ `r` が入力 4 辺のいずれかに接する場合は出力全体へ保守フォールバックする。
/// 2. それ以外は入力変更矩形をフィルタ半径 `±(radius + 1)` 拡張した 4 隅を `fwd` で順写像し、
///    1 隅でも順写像の消失線裏側（`w_fwd <= 1e-6 * fwd_w_center`）に落ちれば出力全体へ保守フォールバックする。
fn transform_forward_rect(
    r: IRect,
    fwd: &[[f64; 3]; 3],
    fwd_w_center: f64,
    radius: u32,
    clamp_edge: bool,
    in_size: Size,
    out_size: Size,
) -> Option<IRect> {
    if in_size.w == 0 || in_size.h == 0 || out_size.w == 0 || out_size.h == 0 {
        return None;
    }
    if clamp_edge
        && (r.x <= 0
            || r.right() >= i64::from(in_size.w)
            || r.y <= 0
            || r.bottom() >= i64::from(in_size.h))
    {
        return Some(size_rect(out_size));
    }
    let pad = f64::from(radius) + 1.0;
    let BoxProj::Bounds(min_x, max_x, min_y, max_y) = transform_box_bounds(
        (r.x as f64 - pad, r.right() as f64 + pad),
        (r.y as f64 - pad, r.bottom() as f64 + pad),
        fwd,
        fwd_w_center,
    ) else {
        return Some(size_rect(out_size));
    };
    let ow_i = i64::from(out_size.w);
    let oh_i = i64::from(out_size.h);
    let (Some(ox0), Some(ox1), Some(oy0), Some(oy1)) = (
        clamp_floor_i64(min_x - 1.0, 0, ow_i),
        clamp_ceil_i64(max_x + 1.0, 0, ow_i),
        clamp_floor_i64(min_y - 1.0, 0, oh_i),
        clamp_ceil_i64(max_y + 1.0, 0, oh_i),
    ) else {
        return Some(size_rect(out_size));
    };
    if ox0 >= ox1 || oy0 >= oy1 {
        return Some(IRect::new(0, 0, 0, 0));
    }
    Some(IRect::new(
        ox0,
        oy0,
        u32::try_from(ox1 - ox0).ok()?,
        u32::try_from(oy1 - oy0).ok()?,
    ))
}

/// `Reach::Warp` の逆写像：出力矩形 `r` を描くのに要る入力の矩形（保守的）。
///
/// 対象タイルバケット内の全三角形のうち `r`（`±1.5 px` 拡張）と交差する三角形の
/// Newton 変位マージン込み入力範囲を合併し、さらにフィルタ半径 `±(R + 1)` を加える。
pub(crate) fn warp_backward_rect(r: IRect, data: &WarpReachData) -> Option<IRect> {
    if data.in_size.w == 0 || data.in_size.h == 0 || data.out_size.w == 0 || data.out_size.h == 0 {
        return None;
    }
    if r.w == 0
        || r.h == 0
        || r.right() <= 0
        || r.bottom() <= 0
        || r.x >= i64::from(data.out_size.w)
        || r.y >= i64::from(data.out_size.h)
    {
        return Some(IRect::new(0, 0, 0, 0));
    }
    let qx0 = r.x as f64 - 1.5;
    let qx1 = r.right() as f64 + 1.5;
    let qy0 = r.y as f64 - 1.5;
    let qy1 = r.bottom() as f64 + 1.5;
    let mut found = false;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    let mut visit = |tri: &WarpReachTri| -> bool {
        let b = tri.out_bounds;
        if !b[0].is_finite() || !b[1].is_finite() || !b[2].is_finite() || !b[3].is_finite() {
            return false;
        }
        if b[1] < qx0 || b[0] > qx1 || b[3] < qy0 || b[2] > qy1 {
            return true;
        }
        let ib = tri.in_bounds;
        if !ib[0].is_finite() || !ib[1].is_finite() || !ib[2].is_finite() || !ib[3].is_finite() {
            return false;
        }
        found = true;
        min_x = crate::math::min(min_x, ib[0]);
        max_x = crate::math::max(max_x, ib[1]);
        min_y = crate::math::min(min_y, ib[2]);
        max_y = crate::math::max(max_y, ib[3]);
        true
    };

    if let Some(offsets) = &data.bucket_offsets
        && data.tiles_x > 0
        && data.tiles_y > 0
    {
        let ts = i64::from(TILE);
        let max_tx = i64::from(data.tiles_x - 1);
        let max_ty = i64::from(data.tiles_y - 1);
        // `qx0..qx1` / `qy0..qy1`（`±1.5 px` 拡張）と同じ拡張基準で対象タイル索引を算出し、非タイル整列クエリでも直接走査と一致させる
        let tx0 = (r.x.saturating_sub(2).max(0) / ts).min(max_tx) as u32;
        let ty0 = (r.y.saturating_sub(2).max(0) / ts).min(max_ty) as u32;
        let tx1 = (r.right().saturating_add(1).max(0) / ts).min(max_tx) as u32;
        let ty1 = (r.bottom().saturating_add(1).max(0) / ts).min(max_ty) as u32;
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let b_idx = (ty as usize) * (data.tiles_x as usize) + (tx as usize);
                if let (Some(&start), Some(&end)) = (offsets.get(b_idx), offsets.get(b_idx + 1)) {
                    for &ti in &data.bucket_tris[start as usize..end as usize] {
                        if let Some(tri) = data.tris.get(ti as usize)
                            && !visit(tri)
                        {
                            return Some(size_rect(data.in_size));
                        }
                    }
                }
            }
        }
    } else {
        for tri in &data.tris {
            if !visit(tri) {
                return Some(size_rect(data.in_size));
            }
        }
    }

    if !found {
        return Some(if data.clamp_edge {
            IRect::new(0, 0, 1, 1)
        } else {
            IRect::new(0, 0, 0, 0)
        });
    }

    let pad = f64::from(data.radius) + 1.0;
    let lo_x = min_x - pad;
    let hi_x = max_x + pad;
    let lo_y = min_y - pad;
    let hi_y = max_y + pad;
    if data.clamp_edge {
        let w_last = i64::from(data.in_size.w) - 1;
        let h_last = i64::from(data.in_size.h) - 1;
        let (Some(cx0), Some(cx1_raw), Some(cy0), Some(cy1_raw)) = (
            clamp_floor_i64(lo_x, 0, w_last),
            clamp_ceil_i64(hi_x, 0, i64::from(data.in_size.w)),
            clamp_floor_i64(lo_y, 0, h_last),
            clamp_ceil_i64(hi_y, 0, i64::from(data.in_size.h)),
        ) else {
            return Some(size_rect(data.in_size));
        };
        let cx1 = cx1_raw.saturating_sub(1).max(cx0).clamp(0, w_last);
        let cy1 = cy1_raw.saturating_sub(1).max(cy0).clamp(0, h_last);
        return Some(IRect::new(
            cx0,
            cy0,
            u32::try_from(cx1 - cx0 + 1).ok()?,
            u32::try_from(cy1 - cy0 + 1).ok()?,
        ));
    }
    let iw_i = i64::from(data.in_size.w);
    let ih_i = i64::from(data.in_size.h);
    let (Some(cx0), Some(cx1), Some(cy0), Some(cy1)) = (
        clamp_floor_i64(lo_x, 0, iw_i),
        clamp_ceil_i64(hi_x, 0, iw_i),
        clamp_floor_i64(lo_y, 0, ih_i),
        clamp_ceil_i64(hi_y, 0, ih_i),
    ) else {
        return Some(size_rect(data.in_size));
    };
    if cx0 >= cx1 || cy0 >= cy1 {
        return Some(IRect::new(0, 0, 0, 0));
    }
    Some(IRect::new(
        cx0,
        cy0,
        u32::try_from(cx1 - cx0).ok()?,
        u32::try_from(cy1 - cy0).ok()?,
    ))
}

/// `Reach::Warp` の順方向に写像し：入力の変更矩形 `r` により出力が変わりうる矩形（保守的）。
///
/// 1. `clamp_edge` が真かつ `r` が入力 4 辺のいずれかに接する場合は出力全体へ保守フォールバックする。
/// 2. それ以外は入力変更矩形 `r` を先にフィルタ半径 `±(R + 1)` 拡張してから各セルの入力矩形と交差判定し、
///    交差セルの Bézier 16 制御点出力外接矩形の和へ画素中心丸め `±1 px` を加えて出力矩形へクリップする。
fn warp_forward_rect(r: IRect, data: &WarpReachData) -> Option<IRect> {
    if data.in_size.w == 0
        || data.in_size.h == 0
        || data.out_size.w == 0
        || data.out_size.h == 0
        || data.cols == 0
        || data.rows == 0
    {
        return None;
    }
    if r.w == 0 || r.h == 0 {
        return Some(IRect::new(0, 0, 0, 0));
    }
    if data.clamp_edge
        && (r.x <= 0
            || r.right() >= i64::from(data.in_size.w)
            || r.y <= 0
            || r.bottom() >= i64::from(data.in_size.h))
    {
        return Some(size_rect(data.out_size));
    }
    let pad = f64::from(data.radius) + 1.0;
    let ix0 = r.x as f64 - pad;
    let ix1 = r.right() as f64 + pad;
    let iy0 = r.y as f64 - pad;
    let iy1 = r.bottom() as f64 + pad;
    let iw_f = f64::from(data.in_size.w);
    let ih_f = f64::from(data.in_size.h);
    let cols_f = f64::from(data.cols);
    let rows_f = f64::from(data.rows);
    let cols_u = usize::from(data.cols);

    let mut found = false;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    for cy in 0..usize::from(data.rows) {
        let cell_y0 = (cy as f64 / rows_f) * ih_f;
        let cell_y1 = ((cy + 1) as f64 / rows_f) * ih_f;
        if iy1 < cell_y0 || iy0 > cell_y1 {
            continue;
        }
        for cx in 0..cols_u {
            let cell_x0 = (cx as f64 / cols_f) * iw_f;
            let cell_x1 = ((cx + 1) as f64 / cols_f) * iw_f;
            if ix1 < cell_x0 || ix0 > cell_x1 {
                continue;
            }
            let Some(&ob) = data.cell_out_bounds.get(cy * cols_u + cx) else {
                return Some(size_rect(data.out_size));
            };
            if !ob[0].is_finite() || !ob[1].is_finite() || !ob[2].is_finite() || !ob[3].is_finite()
            {
                return Some(size_rect(data.out_size));
            }
            found = true;
            min_x = crate::math::min(min_x, ob[0]);
            max_x = crate::math::max(max_x, ob[1]);
            min_y = crate::math::min(min_y, ob[2]);
            max_y = crate::math::max(max_y, ob[3]);
        }
    }

    if !found {
        return Some(IRect::new(0, 0, 0, 0));
    }
    let ow_i = i64::from(data.out_size.w);
    let oh_i = i64::from(data.out_size.h);
    let (Some(ox0), Some(ox1), Some(oy0), Some(oy1)) = (
        clamp_floor_i64(min_x - 1.0, 0, ow_i),
        clamp_ceil_i64(max_x + 1.0, 0, ow_i),
        clamp_floor_i64(min_y - 1.0, 0, oh_i),
        clamp_ceil_i64(max_y + 1.0, 0, oh_i),
    ) else {
        return Some(size_rect(data.out_size));
    };
    if ox0 >= ox1 || oy0 >= oy1 {
        return Some(IRect::new(0, 0, 0, 0));
    }
    Some(IRect::new(
        ox0,
        oy0,
        u32::try_from(ox1 - ox0).ok()?,
        u32::try_from(oy1 - oy0).ok()?,
    ))
}

/// `Reach::Effects` の逆写像：出力矩形 `r` を描くのに要る入力の矩形（保守的）。
#[allow(clippy::too_many_arguments)]
fn effects_backward_rect(
    r: IRect,
    pad_left: u32,
    pad_top: u32,
    halo_left: u32,
    halo_top: u32,
    halo_right: u32,
    halo_bottom: u32,
    in_size: Size,
) -> Option<IRect> {
    if in_size.w == 0 || in_size.h == 0 || r.w == 0 || r.h == 0 {
        return Some(IRect::new(0, 0, 0, 0));
    }
    let ix0 =
        r.x.saturating_sub(i64::from(pad_left))
            .saturating_sub(i64::from(halo_left))
            .max(0);
    let iy0 =
        r.y.saturating_sub(i64::from(pad_top))
            .saturating_sub(i64::from(halo_top))
            .max(0);
    let ix1 = r
        .right()
        .saturating_sub(i64::from(pad_left))
        .saturating_add(i64::from(halo_right))
        .min(i64::from(in_size.w));
    let iy1 = r
        .bottom()
        .saturating_sub(i64::from(pad_top))
        .saturating_add(i64::from(halo_bottom))
        .min(i64::from(in_size.h));
    if ix0 >= ix1 || iy0 >= iy1 {
        return Some(IRect::new(0, 0, 0, 0));
    }
    Some(IRect::new(
        ix0,
        iy0,
        u32::try_from(ix1 - ix0).ok()?,
        u32::try_from(iy1 - iy0).ok()?,
    ))
}

/// `Reach::Effects` の順方向に写像し：入力の変更矩形 `r` により出力が変わりうる矩形（保守的）。
#[allow(clippy::too_many_arguments)]
fn effects_forward_rect(
    r: IRect,
    pad_left: u32,
    pad_top: u32,
    halo_left: u32,
    halo_top: u32,
    halo_right: u32,
    halo_bottom: u32,
    out_size: Size,
) -> Option<IRect> {
    if out_size.w == 0 || out_size.h == 0 || r.w == 0 || r.h == 0 {
        return Some(IRect::new(0, 0, 0, 0));
    }
    let ox0 =
        r.x.saturating_add(i64::from(pad_left))
            .saturating_sub(i64::from(halo_right))
            .max(0);
    let oy0 =
        r.y.saturating_add(i64::from(pad_top))
            .saturating_sub(i64::from(halo_bottom))
            .max(0);
    let ox1 = r
        .right()
        .saturating_add(i64::from(pad_left))
        .saturating_add(i64::from(halo_left))
        .min(i64::from(out_size.w));
    let oy1 = r
        .bottom()
        .saturating_add(i64::from(pad_top))
        .saturating_add(i64::from(halo_top))
        .min(i64::from(out_size.h));
    if ox0 >= ox1 || oy0 >= oy1 {
        return Some(IRect::new(0, 0, 0, 0));
    }
    Some(IRect::new(
        ox0,
        oy0,
        u32::try_from(ox1 - ox0).ok()?,
        u32::try_from(oy1 - oy0).ok()?,
    ))
}

/// 画素の範囲を、フレームごと・矩形ごとに上下 `ry`・左右 `rx` だけ広げる（幅・高さが u32 を超えるときはフレーム全体へフォールバック）。
fn expand_pixels(area: &Area, rx: u32, ry: u32) -> Area {
    let Area::Pixels(map) = area else {
        return match area {
            Area::Empty => Area::Empty,
            _ => Area::All,
        };
    };
    if rx == 0 && ry == 0 {
        return area.clone();
    }
    let (dx, dy) = (i64::from(rx), i64::from(ry));
    let mut out = BTreeMap::new();
    for (frame, rects) in map {
        if rects.is_whole() {
            out.insert(*frame, Rects::whole());
            continue;
        }
        let mut res = Rects::new();
        for r in rects.rects() {
            let x0 = r.x.saturating_sub(dx);
            let y0 = r.y.saturating_sub(dy);
            let x1 = r.right().saturating_add(dx);
            let y1 = r.bottom().saturating_add(dy);
            let (Ok(w), Ok(h)) = (
                u32::try_from(x1.saturating_sub(x0)),
                u32::try_from(y1.saturating_sub(y0)),
            ) else {
                res = Rects::whole();
                break;
            };
            res.push(IRect::new(x0, y0, w, h));
        }
        out.insert(*frame, res);
    }
    Area::pixels(out)
}

/// 画素の範囲を、フレームごと・矩形ごとにコピーする（`from` の大きさで切ってから `f` でコピーし、`to` の大きさで切る）。
/// `f` が None（写像できない）なら `All`。フレーム全体は `from` の矩形としてコピーする。
fn map_pixels(area: &Area, from: Size, to: Size, f: impl Fn(IRect) -> Option<IRect>) -> Area {
    let Area::Pixels(map) = area else {
        return match area {
            Area::Empty => Area::Empty,
            _ => Area::All,
        };
    };
    let (from_rect, to_rect) = (size_rect(from), size_rect(to));
    let mut out = BTreeMap::new();
    for (frame, rects) in map {
        let mut res = Rects::new();
        for r in rects.clipped(&from_rect) {
            let Some(m) = f(r) else {
                return Area::All;
            };
            if let Some(c) = intersect(&m, &to_rect) {
                res.push(c);
            }
        }
        out.insert(*frame, res);
    }
    Area::pixels(out)
}

/// 音声の区間を写像する（`f` が写像した区間を足す）。画素の範囲は `All`。
fn map_spans(area: &Area, f: impl Fn(u64, u64, &mut Spans)) -> Area {
    match area {
        Area::Samples(spans) => {
            let mut out = Spans::new();
            for (a, b) in spans.spans() {
                f(*a, *b, &mut out);
            }
            Area::samples(out)
        }
        Area::Empty => Area::Empty,
        _ => Area::All,
    }
}

/// 大きさの決まった 1 枚の画像の形なら、その大きさ（操作の `reach` の補助。決まっていなければ None で、`Global` にする）。
pub fn exact_image_size(s: &Shape) -> Option<Size> {
    match *s {
        Shape::Image {
            w: Dim::Exact(w),
            h: Dim::Exact(h),
            ..
        } => Some(Size {
            w: u32::try_from(w).ok()?,
            h: u32::try_from(h).ok()?,
        }),
        _ => None,
    }
}

/// 範囲の描画の前の値の画素（1 枚の画像の操作の補助。画像でなければ `Internal`）。
pub fn base_image(base: Option<&Value>) -> Result<Option<&Raster>, EngineError> {
    match base {
        None => Ok(None),
        Some(Value::Image(img)) => Ok(Some(&img.px)),
        Some(_) => Err(EngineError::Internal(
            "範囲の描画の前の値が画像ではありません".into(),
        )),
    }
}

/// 値の画像のフレーム（番号, 画素, キャンバスの中の位置）。1 枚の画像はフレーム 0・位置 0。音声は空。
pub fn frames_of(v: &Value) -> Vec<(u32, &Raster, IPoint)> {
    match v {
        Value::Image(img) => vec![(0, &img.px, IPoint { x: 0, y: 0 })],
        Value::Frames(fr) => fr
            .frames()
            .iter()
            .enumerate()
            .map(|(i, f)| (u32::try_from(i).unwrap_or(u32::MAX), &f.px, f.offset))
            .collect(),
        Value::Audio(_) | Value::Font(_) | Value::Lut(_) => Vec::new(),
    }
}

/// 値の各フレームについて、範囲に重なるタイル（1 辺 `size`）。範囲に掛からないフレームも空の集合で入れる。
pub fn tiles_in(v: &Value, area: &Area, size: u32) -> FrameTiles {
    frames_of(v)
        .into_iter()
        .map(|(i, px, origin)| {
            let t = match area.frame_rects(i) {
                Some(r) => Tiles::covering(px.width(), px.height(), size, &r, origin),
                None => Tiles::none(px.width(), px.height(), size),
            };
            (i, t)
        })
        .collect()
}

/// フレーム `frame` の、範囲の描画で描くタイル（なければ空の集合）。格子は大きさ `w × h` の値のタイル（[`TILE`]）。
pub fn pick_of(tiles: &FrameTiles, frame: u32, w: u32, h: u32) -> Tiles {
    tiles
        .get(&frame)
        .cloned()
        .unwrap_or_else(|| Tiles::none(w, h, TILE))
}

/// 範囲の描画の補助：画像かフレームの列の画素を、フレームごとに `f(フレーム, 画素, 描くタイル, 前の値の画素)` で作り直す
/// （メタデータ・位置・表示時間・キャンバス・繰り返しはそのまま）。`base` は前の出力（同じ種類・同じフレームの数）。
pub fn map_rasters_region(
    src: &Value,
    tiles: &FrameTiles,
    base: Option<&Value>,
    mut f: impl FnMut(u32, &Raster, &Tiles, Option<&Raster>) -> Result<Raster, EngineError>,
) -> Result<Value, EngineError> {
    let mismatch = || EngineError::Internal("範囲の描画の前の値の形が違います".into());
    match src {
        Value::Image(img) => {
            let b = match base {
                Some(Value::Image(b)) => Some(&b.px),
                Some(_) => return Err(mismatch()),
                None => None,
            };
            let px = f(
                0,
                &img.px,
                &pick_of(tiles, 0, img.px.width(), img.px.height()),
                b,
            )?;
            Ok(Value::Image(Arc::new(Image {
                px,
                meta: img.meta.clone(),
            })))
        }
        Value::Frames(fr) => {
            let b = match base {
                Some(Value::Frames(b)) if b.frames().len() == fr.frames().len() => Some(b),
                Some(_) => return Err(mismatch()),
                None => None,
            };
            let mut out = Vec::with_capacity(fr.frames().len());
            for (i, frame) in fr.frames().iter().enumerate() {
                let n = u32::try_from(i).unwrap_or(u32::MAX);
                let bp = b.and_then(|b| b.frames().get(i)).map(|f| &f.px);
                out.push(Frame {
                    px: f(
                        n,
                        &frame.px,
                        &pick_of(tiles, n, frame.px.width(), frame.px.height()),
                        bp,
                    )?,
                    offset: frame.offset,
                    duration_ms: frame.duration_ms,
                });
            }
            Ok(Value::Frames(Arc::new(Frames::new(
                out,
                fr.canvas(),
                fr.meta.clone(),
                fr.loop_count,
            )?)))
        }
        Value::Audio(_) | Value::Font(_) | Value::Lut(_) => Err(EngineError::Internal(
            "画像・フレーム以外には画素の範囲の描画を適用できません".into(),
        )),
    }
}

/// 範囲の描画の補助：画素をそのまま使う操作（メタデータ・パレットだけを変えるもの）の、描くタイルの内容を入力から共有した
/// 値（ほかは前の値のタイルか無効なタイル。[`Raster::splice`]）。
pub fn splice_value(
    src: &Value,
    tiles: &FrameTiles,
    base: Option<&Value>,
) -> Result<Value, EngineError> {
    map_rasters_region(src, tiles, base, |_, px, pick, b| {
        Raster::splice(px, pick, b)
    })
}

/// 値の範囲 `area` に重なるタイルを無効にした値（内容は共有したまま。継ぎはぎの前の値から、変わった範囲を外すのに使う）。
pub fn invalidate(v: &Value, area: &Area) -> Result<Value, EngineError> {
    if area.is_empty() {
        return Ok(v.clone());
    }
    let tiles = tiles_in(v, area, TILE);
    map_rasters_region(v, &tiles, None, |_, px, pick, _| Ok(px.invalidate(pick)))
}

/// 範囲だけを描いた値（`Engine::render_area` の結果）。描かなかったタイルは無効で、読むとエラー（`Internal`）になる。
/// ダイジェストを取れず、保存・一括・解析に使わない（全体の値が要るときは `exact` で、由来が `Exact` のものだけを取り出す）。
#[derive(Debug, Clone)]
pub struct PartialValue {
    value: Value,
    origin: Origin,
}

impl PartialValue {
    /// 値と由来から作る（実行器だけ）。
    pub(crate) fn new(value: Value, origin: Origin) -> Self {
        Self { value, origin }
    }

    /// 全体を描いた値（`render`・`render_cached` の出力）から作る（継ぎはぎの前の値に使う）。無効なタイルがなければ由来は
    /// `Exact`、あれば `Partial`。
    pub fn full(value: Value) -> Self {
        let origin = if value.is_complete() {
            Origin::Exact
        } else {
            Origin::Partial
        };
        Self { value, origin }
    }

    /// 由来（`Exact` は等倍で全体を描いた値、`Patched` は前の値に継ぎはぎした値、`Partial` は範囲だけを描いた値、`Scaled` は
    /// プレビューのレベルの計画で描いた値。`Exact` のほかは配信にだけ使う）。
    pub fn origin(&self) -> Origin {
        self.origin
    }

    /// 形。
    pub fn shape(&self) -> Shape {
        self.value.shape()
    }

    /// すべてのタイルが有効なら true（継ぎはぎの値は、すべて有効でも由来は `Patched`）。
    pub fn is_complete(&self) -> bool {
        self.value.is_complete()
    }

    /// 由来が `Exact`（等倍で全体を描いた値）のときだけ、その値（保存・解析・照合に使ってよいもの）。
    pub fn exact(&self) -> Option<&Value> {
        (self.origin == Origin::Exact && self.value.is_complete()).then_some(&self.value)
    }

    /// 実行器の中で、値そのもの（無効なタイルを含む）。
    pub(crate) fn value(&self) -> &Value {
        &self.value
    }

    /// フレームの数（音声は 0）。
    pub fn frame_count(&self) -> usize {
        frames_of(&self.value).len()
    }

    // 配信の API（M12 が kura:// でタイル・メタデータを出すのに使う。読むだけで、保存の経路に渡せる値は返さない）

    /// 画素の形式（フレームの列は全フレームで同じ）。音声は None。
    pub fn format(&self) -> Option<PixelFormat> {
        frames_of(&self.value).first().map(|(_, px, _)| px.format())
    }

    /// パレット（Indexed8 のとき。フレームの列は全フレームで同じ）。`tile`・`read_rect` が返すパレットの番号を色にするのに
    /// 使う。
    pub fn palette(&self) -> Option<&Palette> {
        frames_of(&self.value)
            .first()
            .and_then(|(_, px, _)| px.palette())
            .map(|p| p.as_ref())
    }

    /// 画像・フレームの列のメタデータ（格子・ピボット・スライス・タグなど。キャンバスの座標）。音声は None。
    pub fn image_meta(&self) -> Option<&ImageMeta> {
        match &self.value {
            Value::Image(img) => Some(&img.meta),
            Value::Frames(fr) => Some(&fr.meta),
            Value::Audio(_) | Value::Font(_) | Value::Lut(_) => None,
        }
    }

    /// 音声のメタデータ（ループ点・マーカーなど）。画像は None。
    pub fn audio_meta(&self) -> Option<&AudioMeta> {
        match &self.value {
            Value::Audio(a) => Some(&a.meta),
            _ => None,
        }
    }

    /// フレームの列のフレーム `frame` の表示時間（ミリ秒）。1 枚の画像・音声・範囲の外は None。
    pub fn frame_duration_ms(&self, frame: u32) -> Option<u32> {
        match &self.value {
            Value::Frames(fr) => fr
                .frames()
                .get(usize::try_from(frame).ok()?)
                .map(|f| f.duration_ms),
            _ => None,
        }
    }

    /// フレームの列の繰り返しの回数（0 は無限）。フレームの列でなければ None。
    pub fn loop_count(&self) -> Option<u32> {
        match &self.value {
            Value::Frames(fr) => Some(fr.loop_count),
            _ => None,
        }
    }

    /// フレームのキャンバスの中の矩形（なければ None）。
    pub fn frame_rect(&self, frame: u32) -> Option<IRect> {
        frames_of(&self.value)
            .into_iter()
            .find(|(i, _, _)| *i == frame)
            .map(|(_, px, o)| IRect::new(o.x, o.y, px.width(), px.height()))
    }

    /// フレームの有効なタイル（1 辺 [`TILE`]。フレームの画像の座標）。音声・フレームがなければ None。
    pub fn valid(&self, frame: u32) -> Option<Tiles> {
        frames_of(&self.value)
            .into_iter()
            .find(|(i, _, _)| *i == frame)
            .map(|(_, px, _)| px.valid_tiles())
    }

    /// 範囲（キャンバスの座標・音声の区間）に重なるタイル・チャンクがどれも有効なら true。
    pub fn covers(&self, area: &Area) -> bool {
        if let Value::Audio(a) = &self.value {
            let need = crate::render::audio::chunks_covering(area, a.frames());
            let valid = a.valid_chunks();
            return need.iter().all(|k| valid.contains(k));
        }
        if area.is_all() {
            return self.value.is_complete();
        }
        tiles_in(&self.value, area, TILE).iter().all(|(f, need)| {
            self.valid(*f)
                .is_some_and(|valid| need.is_subset_of(&valid))
        })
    }

    // 音声の配信の API（M13 段 1。読むだけで、保存の経路に渡せる値は返さない）

    /// 音声の有効なチャンクの番号（画像は None）。区間（`Spans`）にすると 64 個を超えたときに外接の区間へ畳まれ、無効な
    /// チャンクまで有効と報告してしまうので、集合で返す（区間が要るなら `render::audio::chunk_spans`。M13 段 1 の検証後の修正）。
    pub fn audio_valid(&self) -> Option<crate::value::ChunkSet> {
        match &self.value {
            Value::Audio(a) => Some(a.valid_chunks()),
            _ => None,
        }
    }

    /// 音声のチャンネル `ch` のフレーム `start` から `out.len()` 個をコピーする（長さの外は 0）。描いていない区間に掛かればエラー
    /// （`Internal`。読んだフラグは立てない）。画像はエラー。
    pub fn audio_read(&self, ch: usize, start: u64, out: &mut [f32]) -> Result<(), EngineError> {
        let a = self.audio()?;
        let end = start.saturating_add(out.len() as u64);
        if !self.covers(&Area::span(start, end)) {
            return Err(EngineError::Internal(format!(
                "範囲だけを描いた値の、描いていない音声の区間（チャンネル {ch}・[{start}, {end})）を読もうとしました"
            )));
        }
        a.read(ch, start, out)
    }

    /// 音声のチャンネル `ch` のチャンク `k` の内容（コピーせずに借りる）。描いていないチャンク・範囲の外はエラー（読んだフラグは
    /// 立てない）。画像はエラー。
    pub fn audio_chunk(
        &self,
        ch: usize,
        k: usize,
    ) -> Result<crate::value::ChunkData<'_>, EngineError> {
        let a = self.audio()?;
        if !a.valid_chunks().contains(k) {
            return Err(EngineError::Internal(format!(
                "範囲だけを描いた値の、描いていない音声のチャンク（チャンネル {ch}・{k}）を読もうとしました"
            )));
        }
        a.chunk_data(ch, k)
    }

    /// 音声のチャンネル `ch` のチャンク `k` の実体を共有していれば true（テスト用）。
    pub fn shares_audio_chunk(&self, other: &PartialValue, ch: usize, k: usize) -> bool {
        match (&self.value, &other.value) {
            (Value::Audio(a), Value::Audio(b)) => a.same_chunk(b, ch, k),
            _ => false,
        }
    }

    /// 内容を持つチャンク・タイルのバイト数（音声は有効なチャンクの内容。ソースの参照は数えない。画像は有効なタイル）。
    /// エディタが表示の値を保持量を予算に申告するのに使う。
    pub fn resident_bytes(&self) -> u64 {
        match &self.value {
            Value::Audio(a) => a.resident_bytes(),
            v => {
                let mut list = Vec::new();
                v.chunks(&mut list);
                let unique: BTreeMap<usize, u64> = list.into_iter().collect();
                unique.values().fold(0u64, |acc, b| acc.saturating_add(*b))
            }
        }
    }

    fn audio(&self) -> Result<&crate::value::Audio, EngineError> {
        match &self.value {
            Value::Audio(a) => Ok(a),
            _ => Err(EngineError::Internal("音声の値ではありません".into())),
        }
    }

    /// タイルの内容（フレームの画像の座標のタイル）。無効なタイル・範囲の外はエラー。
    pub fn tile(&self, frame: u32, tx: u32, ty: u32) -> Result<&[u8], EngineError> {
        let px = self.raster(frame)?;
        if tx >= px.tiles_x() || ty >= px.tiles_y() || px.is_hole(tx, ty) {
            return Err(EngineError::Internal(format!(
                "範囲だけを描いた値の、描いていないタイル（フレーム {frame}・{tx},{ty}）を読もうとしました"
            )));
        }
        Ok(px.tile(tx, ty))
    }

    /// タイルが疎なゼロタイル（`Tile::Zero`）なら true（範囲外・穴・画像以外は false）。
    pub fn is_zero_tile(&self, frame: u32, tx: u32, ty: u32) -> bool {
        let Ok(px) = self.raster(frame) else {
            return false;
        };
        if tx >= px.tiles_x() || ty >= px.tiles_y() || px.is_hole(tx, ty) {
            return false;
        }
        px.is_zero_tile(tx, ty)
    }

    /// 矩形（フレームの画像の座標）の画素を、行を詰めて `out` にコピーする。無効なタイルに掛かればエラー。
    pub fn read_rect(&self, frame: u32, rect: IRect, out: &mut [u8]) -> Result<(), EngineError> {
        self.raster(frame)?.read_rect(rect, out)
    }

    /// スポイト：1 画素（キャンバスの座標）を取得する。画像の外なら None。無効なタイルの画素はエラー。
    pub fn sample(&self, frame: u32, x: i64, y: i64) -> Result<Option<Sample>, EngineError> {
        let Some(r) = self.frame_rect(frame) else {
            return Ok(None);
        };
        if x < r.x || y < r.y || x >= r.right() || y >= r.bottom() {
            return Ok(None);
        }
        let px = self.raster(frame)?;
        let (lx, ly) = ((x - r.x) as u32, (y - r.y) as u32);
        if px.is_hole(lx / TILE, ly / TILE) {
            return Err(EngineError::Internal(format!(
                "範囲だけを描いた値の、描いていない画素（フレーム {frame}・{x},{y}）を取得しようとしました"
            )));
        }
        Ok(crate::paint::sample(&self.value, frame, x, y))
    }

    /// 同じタイルの実体を共有していれば true（テスト用）。
    pub fn shares_tile(&self, other: &PartialValue, frame: u32, tx: u32, ty: u32) -> bool {
        match (self.raster(frame), other.raster(frame)) {
            (Ok(a), Ok(b)) => a.shares_tile(b, tx, ty),
            _ => false,
        }
    }

    fn raster(&self, frame: u32) -> Result<&Raster, EngineError> {
        frames_of(&self.value)
            .into_iter()
            .find(|(i, _, _)| *i == frame)
            .map(|(_, px, _)| px)
            .ok_or_else(|| EngineError::Internal(format!("フレーム {frame} はありません")))
    }
}

/// 継ぎはぎの前の値（`Engine::render_area` に渡す）：前のバージョンの出力と、そこから変わりうる範囲（`Engine::delta` の推論）。
/// 変わりうる範囲の外のタイルは前の値を使い、中だけを描き直す（推論が保守的なら、全体を描いたものと同じ）。
#[derive(Debug, Clone, Copy)]
pub struct Base<'a> {
    /// 前のバージョンのこの出力の値。
    pub value: &'a PartialValue,
    /// 前のバージョンから変わりうる範囲（キャンバスの座標）。
    pub changed: &'a Area,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rects_merge_cover_and_fold() {
        let mut r = Rects::new();
        r.push(IRect::new(0, 0, 10, 10));
        r.push(IRect::new(2, 2, 3, 3)); // 覆われる
        r.push(IRect::new(0, 0, 0, 5)); // 空
        assert_eq!(r.rects().len(), 1);
        r.push(IRect::new(-5, -5, 20, 20)); // 前のものを覆う
        assert_eq!(r.rects(), &[IRect::new(-5, -5, 20, 20)]);
        let mut many = Rects::new();
        for i in 0..(MAX_RECTS as i64 + 1) {
            many.push(IRect::new(i * 10, 0, 2, 2));
        }
        assert_eq!(
            many.rects(),
            &[IRect::new(0, 0, 10 * MAX_RECTS as u32 + 2, 2)]
        );
        assert!(many.contains(5, 1) && !many.contains(5, 2));
        // 遠く離れた矩形を混ぜて畳むと外接矩形の幅・高さが u32 に収まらない：覆えないのでフレーム全体にする（段 10 の検証の
        // S3。docs/editing.md §12.5 の Rects の畳み）
        for far in [
            IRect::new(-(1 << 40), 0, 1, 1),
            IRect::new(0, i64::MAX - 1, 1, 1),
            IRect::new(i64::MIN, i64::MIN, 1, 1),
        ] {
            let mut r = Rects::new();
            r.push(far);
            for i in 0..MAX_RECTS as i64 {
                r.push(IRect::new(i * 10, 0, 2, 2));
            }
            assert!(r.is_whole(), "{far:?}: {:?}", r.rects());
            assert!(r.contains(5, 1) && r.contains(far.x, far.y));
        }
        let mut w = Rects::one(IRect::new(1, 1, 1, 1));
        w.union_with(&Rects::whole());
        assert!(w.is_whole() && w.contains(-100, 100));
    }

    #[test]
    fn spans_merge() {
        let mut s = Spans::new();
        s.push(10, 20);
        s.push(0, 5);
        s.push(5, 7); // 接する
        s.push(15, 30);
        s.push(3, 3); // 空
        assert_eq!(s.spans(), &[(0, 7), (10, 30)]);
        let mut many = Spans::new();
        for i in 0..(MAX_SPANS as u64 + 1) {
            many.push(i * 10, i * 10 + 1);
        }
        assert_eq!(many.spans(), &[(0, MAX_SPANS as u64 * 10 + 1)]);
    }

    #[test]
    fn area_union_expand_and_lift() {
        let a = Area::rect(0, IRect::new(0, 0, 4, 4));
        let b = Area::rect(1, IRect::new(2, 2, 4, 4));
        let u = a.union(&b);
        assert!(u.contains_pixel(0, 1, 1) && u.contains_pixel(1, 3, 3));
        assert!(!u.contains_pixel(1, 1, 1));
        assert_eq!(a.union(&Area::Empty), a);
        assert!(a.union(&Area::span(0, 3)).is_all());
        assert!(Area::rect(0, IRect::new(0, 0, 0, 1)).is_empty());
        let frames = Shape::Frames {
            count: Dim::Exact(3),
            w: Dim::Exact(9),
            h: Dim::Exact(9),
            fmt: PixelFormat::Rgba8,
            full: crate::shape::Fullness::Full,
        };
        let e = Area::All.expand(&frames);
        assert_eq!(e.frame_rects(2), Some(Rects::whole()));
        assert_eq!(e.frame_rects(3), None);
        let audio = Shape::Audio {
            rate: 8000,
            channels: 1,
            frames: Dim::Exact(100),
        };
        assert_eq!(Area::All.expand(&audio), Area::span(0, 100));
        let lifted = a.lift(Dim::Exact(2));
        assert!(lifted.contains_pixel(1, 3, 3) && !lifted.contains_pixel(2, 3, 3));
        assert!(a.lift(Dim::AtMost(4)).is_all());
    }

    #[test]
    fn tiles_cover_rects_with_offsets() {
        let r = Rects::one(IRect::new(250, 0, 10, 1));
        let t = Tiles::covering(600, 300, 256, &r, IPoint { x: 0, y: 0 });
        assert_eq!(t.iter().collect::<Vec<_>>(), vec![(0, 0), (1, 0)]);
        // フレームの位置を引く
        let t = Tiles::covering(600, 300, 256, &r, IPoint { x: 250, y: 0 });
        assert_eq!(t.iter().collect::<Vec<_>>(), vec![(0, 0)]);
        let t = Tiles::covering(
            600,
            300,
            256,
            &Rects::one(IRect::new(-9, -9, 5, 5)),
            IPoint { x: 0, y: 0 },
        );
        assert!(t.is_empty());
        let all = Tiles::all(600, 300, 256);
        assert_eq!(all.count(), 6);
        assert!(all.is_full());
        let mut d = all.clone();
        d.subtract(&t).unwrap();
        assert!(d.is_full());
        d.remove(2, 1);
        assert!(!d.is_full() && d.is_subset_of(&all) && !all.is_subset_of(&d));
        assert_eq!(all.tile_rect(2, 1), IRect::new(512, 256, 88, 44));
        assert!(d.union_with(&Tiles::none(5, 5, 256)).is_err());
        let rects = d.to_rects(IPoint { x: 1, y: 2 });
        assert!(
            rects.contains(1, 2) && rects.contains(511 + 1, 299 + 2) && !rects.contains(513, 259)
        );
    }

    #[test]
    fn reach_maps_rects_both_ways() {
        let size = |w, h| Size { w, h };
        // 切り抜き (10, 20) から：出力 (0, 0, 5, 5) は入力 (10, 20, 5, 5)
        let crop = Reach::Affine {
            m: IntAffine::translate(-10, -20),
            in_size: size(100, 100),
            out_size: size(50, 50),
        };
        let out = Area::rect(0, IRect::new(0, 0, 5, 5));
        assert_eq!(crop.backward(&out), Area::rect(0, IRect::new(10, 20, 5, 5)));
        assert_eq!(crop.forward(&Area::rect(0, IRect::new(10, 20, 5, 5))), out);
        // 入力の外に出る範囲（キャンバスを広げた部分）は依らない
        let canvas = Reach::Affine {
            m: IntAffine::translate(5, 5),
            in_size: size(10, 10),
            out_size: size(20, 20),
        };
        assert!(
            canvas
                .backward(&Area::rect(0, IRect::new(0, 0, 5, 5)))
                .is_empty()
        );
        assert_eq!(
            canvas.forward(&Area::whole_frame(0)),
            Area::rect(0, IRect::new(5, 5, 10, 10))
        );
        // 左右の反転
        let flip = Reach::Affine {
            m: IntAffine::flip_h(10),
            in_size: size(10, 4),
            out_size: size(10, 4),
        };
        assert_eq!(
            flip.backward(&Area::rect(0, IRect::new(0, 0, 3, 4))),
            Area::rect(0, IRect::new(7, 0, 3, 4))
        );
        // 最近傍の 2 倍
        let up = Reach::Resample {
            filter: Filter::Nearest,
            in_size: size(10, 10),
            out_size: size(20, 20),
        };
        assert_eq!(
            up.backward(&Area::rect(0, IRect::new(4, 4, 4, 4))),
            Area::rect(0, IRect::new(2, 2, 2, 2))
        );
        assert_eq!(
            up.forward(&Area::rect(0, IRect::new(2, 2, 2, 2))),
            Area::rect(0, IRect::new(4, 4, 4, 4))
        );
        assert!(Reach::Empty.backward(&out).is_empty());
        assert!(Reach::Empty.backward(&Area::All).is_empty());
        assert!(Reach::Empty.forward(&out).is_empty());
        assert!(Reach::Empty.forward(&Area::All).is_empty());
        assert!(Reach::Global.backward(&out).is_all());
        assert!(Reach::Global.forward(&Area::Empty).is_empty());
        assert_eq!(Reach::Same.backward(&out), out);
        // 音声のずらし
        let trim = Reach::Segments(vec![Seg {
            src_start: 100,
            src_end: 200,
            dst_start: 0,
        }]);
        assert_eq!(trim.backward(&Area::span(10, 20)), Area::span(110, 120));
        assert_eq!(trim.forward(&Area::span(150, 400)), Area::span(50, 100));
        assert!(trim.forward(&Area::span(0, 100)).is_empty());
    }

    /// M17 段 1 の 3 つの型の式（docs/editing.md §18.2 の表）を、決まった値で確認する。
    #[test]
    fn stateful_reaches_follow_the_table() {
        let n = 100_000;
        let prefix = Reach::Prefix {
            after: 5,
            frames: n,
        };
        assert_eq!(
            prefix.backward(&Area::span(20_000, 20_010)),
            Area::span(0, 20_015)
        );
        assert_eq!(
            prefix.forward(&Area::span(20_000, 20_010)),
            Area::span(19_995, n)
        );
        // 長さで切る
        assert_eq!(prefix.backward(&Area::span(99_998, n)), Area::span(0, n));
        assert!(prefix.forward(&Area::span(n + 5, n + 9)).is_empty());
        let aligned = Reach::Aligned {
            grid: 3 * 4_096,
            before: 100,
            lead: 0,
            after: 5,
            frames: n,
        };
        // ⌊(20,000 − 100)/12,288⌋·12,288 = 12,288
        assert_eq!(
            aligned.backward(&Area::span(20_000, 20_010)),
            Area::span(12_288, 20_015)
        );
        assert_eq!(
            aligned.backward(&Area::span(12_400, 12_401)),
            Area::span(12_288, 12_406)
        );
        // before で前の格子へ
        assert_eq!(
            aligned.backward(&Area::span(12_300, 12_301)),
            Area::span(0, 12_306)
        );
        assert_eq!(
            aligned.forward(&Area::span(20_000, 20_010)),
            Area::span(19_995, n)
        );
        // lead は格子の境より前を読む（M18 段 3）。前の写像は変わらない
        let led = Reach::Aligned {
            grid: 3 * 4_096,
            before: 100,
            lead: 40,
            after: 5,
            frames: n,
        };
        assert_eq!(
            led.backward(&Area::span(20_000, 20_010)),
            Area::span(12_248, 20_015)
        );
        assert_eq!(
            led.backward(&Area::span(12_300, 12_301)),
            Area::span(0, 12_306)
        );
        assert_eq!(
            led.forward(&Area::span(20_000, 20_010)),
            Area::span(19_995, n)
        );
        let window = Reach::Window {
            before: 7,
            after: 9,
            align: 1_000,
            frames: n,
        };
        assert_eq!(
            window.backward(&Area::span(2_500, 3_001)),
            Area::span(1_993, 4_009)
        );
        // ブロック 1 は入力 [993, 2,009) までしか読まない
        assert_eq!(
            window.forward(&Area::span(2_010, 2_990)),
            Area::span(2_000, 3_000)
        );
        // 入力 2,005 はブロック 1 にも、入力 2,994 はブロック 3（入力 [2,993, 4,009) を読む）にも効く
        assert_eq!(
            window.forward(&Area::span(2_005, 2_995)),
            Area::span(1_000, 4_000)
        );
        // 0 は 1 とみなす（割り算で落ちない）
        let zero = Reach::Aligned {
            grid: 0,
            before: 0,
            lead: 0,
            after: 0,
            frames: 10,
        };
        assert_eq!(zero.backward(&Area::span(3, 4)), Area::span(3, 4));
        let zero = Reach::Window {
            before: 0,
            after: 0,
            align: 0,
            frames: 10,
        };
        assert_eq!(zero.backward(&Area::span(3, 4)), Area::span(3, 4));
        assert_eq!(zero.forward(&Area::span(3, 4)), Area::span(3, 4));
        // 端に近い値でもあふれない
        let far = Reach::Window {
            before: u64::MAX,
            after: u64::MAX,
            align: u64::MAX,
            frames: u64::MAX,
        };
        assert!(!far.backward(&Area::span(5, 6)).is_empty());
        assert!(!far.forward(&Area::span(5, 6)).is_empty());
        // 位置を写像する申告なので、`All` は長さで開いてからコピーする
        let shape = Shape::Audio {
            rate: 48_000,
            channels: 2,
            frames: Dim::Exact(n),
        };
        assert_eq!(prefix.backward_in(&Area::All, &shape), Area::span(0, n));
        assert_eq!(window.forward_in(&Area::All, &shape), Area::span(0, n));
    }

    /// M17 段 1：`Prefix`・`Aligned`・`Window` の逆写像と前の写像が、出力の位置ごとの素朴な依存の区間を覆い、[0, n) の中に
    /// ある。格子・揃えに 1・C を割り切らない値（3·4,096）・C・C より大きい値（2C）を含める（実行器は要求をチャンクに揃えて
    /// からコピーするので、C を割り切る値だけでは式の穴が見えない。docs/editing.md §18.2）。
    #[test]
    fn stateful_reaches_cover_the_dependencies() {
        use rand_chacha::rand_core::Rng;
        let c = crate::value::AUDIO_CHUNK as u64;
        let mut r = crate::determinism::rng_at(17, 0, 0);
        let mut below = |n: u64| r.next_u64() % n.max(1);
        let covered = |s: &Area, lo: u64, hi: u64| match s {
            Area::Samples(sp) => sp.spans().iter().any(|(a, b)| *a <= lo && hi <= *b),
            Area::All => true,
            _ => lo >= hi,
        };
        let inside = |s: &Area, n: u64| match s {
            Area::Samples(sp) => sp.spans().iter().all(|(_, b)| *b <= n),
            Area::Empty => true,
            _ => false,
        };
        let mut checked = 0;
        for step in [1, 3 * 4_096, c, 2 * c] {
            for (before, after, lead) in [
                (0, 0, 0),
                (0, 37, 0),
                (5_000, 1, 0),
                (1, 70_000, 0),
                (0, 37, 47),
                (5_000, 1, 70_000),
            ] {
                for _ in 0..6 {
                    let n = 1 + below(3 * step + 2 * c);
                    let reaches = [
                        Reach::Prefix { after, frames: n },
                        Reach::Aligned {
                            grid: step,
                            before,
                            lead,
                            after,
                            frames: n,
                        },
                        Reach::Window {
                            before,
                            after,
                            align: step,
                            frames: n,
                        },
                    ];
                    // 出力の位置 i の依存（入力の区間。[0, n) で切る）
                    let dep = |k: usize, i: u64| -> (u64, u64) {
                        let (lo, hi) = match k {
                            0 => (0, i + 1 + after),
                            1 => (
                                ((i.saturating_sub(before)) / step * step).saturating_sub(lead),
                                i + 1 + after,
                            ),
                            _ => {
                                let j = i / step;
                                ((j * step).saturating_sub(before), (j + 1) * step + after)
                            }
                        };
                        (lo.min(n), hi.min(n))
                    };
                    // 区間 2 つ（離れているか重なる）
                    let mut spans = Vec::new();
                    for _ in 0..2 {
                        let a = below(n);
                        let len = 1 + below((n - a).min(2 * step + 9));
                        spans.push((a, a + len));
                    }
                    let mut area = Spans::new();
                    for (a, b) in &spans {
                        area.push(*a, *b);
                    }
                    let area = Area::samples(area);
                    for (k, reach) in reaches.iter().enumerate() {
                        // 逆写像：要求した区間の出力の位置ごとの依存を覆う
                        let back = reach.backward(&area);
                        assert!(inside(&back, n), "{reach:?} {spans:?} → {back:?}");
                        for (a, b) in &spans {
                            for i in *a..*b {
                                let (lo, hi) = dep(k, i);
                                assert!(
                                    covered(&back, lo, hi),
                                    "{reach:?} の逆写像が出力 {i} の依存 [{lo}, {hi}) を覆わない（{spans:?} → {back:?}）"
                                );
                            }
                        }
                        // 前の写像：変わった入力の区間に依存が掛かる出力の位置をすべて含む
                        let fwd = reach.forward(&area);
                        assert!(inside(&fwd, n), "{reach:?} {spans:?} → {fwd:?}");
                        for i in 0..n {
                            let (lo, hi) = dep(k, i);
                            let hit = spans.iter().any(|(a, b)| lo < *b && *a < hi);
                            if hit {
                                assert!(
                                    covered(&fwd, i, i + 1),
                                    "{reach:?} の前の写像が出力 {i}（依存 [{lo}, {hi})）を含まない（{spans:?} → {fwd:?}）"
                                );
                            }
                        }
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 4 * 6 * 6 * 3);
    }

    #[test]
    fn spliced_and_invalidated_values_track_holes() {
        let px = Raster::filled(600, 300, PixelFormat::Gray8, None, &[7]).unwrap();
        let v = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        let hole = invalidate(&v, &Area::rect(0, IRect::new(300, 10, 1, 1))).unwrap();
        assert!(!hole.is_complete());
        assert!(hole.digest().is_err());
        let p = PartialValue::full(hole.clone());
        assert_eq!(p.origin(), Origin::Partial);
        assert!(p.tile(0, 1, 0).is_err() && p.tile(0, 0, 0).is_ok());
        assert!(p.sample(0, 300, 10).is_err());
        assert_eq!(p.sample(0, 2, 2).unwrap().unwrap().raw, vec![7]);
        assert!(p.sample(0, 900, 2).unwrap().is_none());
        assert!(p.covers(&Area::rect(0, IRect::new(0, 0, 256, 256))));
        assert!(!p.covers(&Area::rect(0, IRect::new(0, 0, 257, 1))));
        // 無効なタイルを選んで共有しようとするとエラー（読んだことになる）
        let Value::Image(img) = &hole else { panic!() };
        let mut pick = Tiles::none(600, 300, TILE);
        pick.insert(1, 0);
        assert!(Raster::splice(&img.px, &pick, None).is_err());
        assert!(img.px.holes_read());
        // 有効なタイルを選ぶと共有し、ほかは無効（前の値があればそのタイル）
        let mut pick = Tiles::none(600, 300, TILE);
        pick.insert(0, 0);
        let only = splice_value(&v, &BTreeMap::from([(0, pick.clone())]), None).unwrap();
        let only = PartialValue::full(only);
        assert!(only.shares_tile(&PartialValue::full(v.clone()), 0, 0, 0));
        assert_eq!(only.valid(0).unwrap(), pick);
        let full = splice_value(&v, &BTreeMap::new(), Some(&v)).unwrap();
        assert!(full.is_complete());
    }

    #[test]
    fn reach_neighborhood_expands_symmetrically_and_handles_edges() {
        let reach = Reach::Neighborhood { rx: 5, ry: 3 };
        assert!(!reach.maps_positions());
        assert_eq!(reach.backward(&Area::Empty), Area::Empty);
        assert_eq!(reach.forward(&Area::Empty), Area::Empty);
        assert_eq!(reach.backward(&Area::All), Area::All);
        assert_eq!(reach.forward(&Area::All), Area::All);
        assert_eq!(reach.backward(&Area::Samples(Spans::one(0, 4))), Area::All);

        let r = Area::rect(0, IRect::new(10, 20, 4, 6));
        let want = Area::rect(0, IRect::new(5, 17, 14, 12));
        assert_eq!(reach.backward(&r), want);
        assert_eq!(reach.forward(&r), want);

        // 端の画素（0, 0）は負座標へ広がり、タイルの切り取りで画像内の [0, rx] × [0, ry] を覆う
        let edge = Area::rect(0, IRect::new(0, 0, 1, 1));
        assert_eq!(
            reach.backward(&edge),
            Area::rect(0, IRect::new(-5, -3, 11, 7))
        );

        // 幅が u32 を超えるときはフレーム全体へフォールバック（保守的）
        let huge = Area::rect(0, IRect::new(0, 0, u32::MAX, 1));
        let back = reach.backward(&huge);
        let Area::Pixels(map) = back else { panic!() };
        assert!(map[&0].is_whole());

        // 半径 0 はそのまま
        let zero = Reach::Neighborhood { rx: 0, ry: 0 };
        assert_eq!(zero.backward(&r), r);
        assert_eq!(zero.forward(&r), r);
    }

    #[test]
    fn reach_rotate_covers_taps_and_edge_clamping() {
        let in_size = Size { w: 200, h: 120 };
        let out_size = Size { w: 240, h: 200 };
        let keep = Reach::Rotate {
            angle: 27.5,
            radius: 3,
            clamp_edge: false,
            in_size,
            out_size,
        };
        assert!(keep.maps_positions());
        assert_eq!(keep.backward(&Area::Empty), Area::Empty);
        assert_eq!(keep.forward(&Area::Empty), Area::Empty);
        // コーナーの完全に透明な 1×1（入力の外）は keep で空になる
        let corner = Area::rect(0, IRect::new(0, 0, 1, 1));
        assert_eq!(keep.backward(&corner), Area::Empty);

        // 同じ出力サイズで clamp_edge = true（crop＋大きい size）なら、外に出たタイルも端の画素を残す
        let crop_big = Reach::Rotate {
            angle: 27.5,
            radius: 3,
            clamp_edge: true,
            in_size,
            out_size,
        };
        let back = crop_big.backward(&corner);
        assert!(matches!(back, Area::Pixels(_)), "{back:?}");
        // 端に触れる入力変更は出力全体へ保守的に広げる
        let edge_change = Area::rect(0, IRect::new(0, 50, 4, 4));
        assert_eq!(
            crop_big.forward(&edge_change),
            Area::rect(0, IRect::new(0, 0, out_size.w, out_size.h))
        );
        // 内部だけの入力変更は局所矩形のまま
        let inner_change = Area::rect(0, IRect::new(90, 50, 10, 10));
        let fwd = crop_big.forward(&inner_change);
        let Area::Pixels(map) = &fwd else { panic!() };
        assert!(!map[&0].is_whole());
        let b = map[&0].bounds().unwrap();
        assert!(b.w < out_size.w && b.h < out_size.h, "{b:?}");

        // 非有限角は安全に Area::All へフォールバック
        let nan_reach = Reach::Rotate {
            angle: f64::NAN,
            radius: 1,
            clamp_edge: false,
            in_size,
            out_size,
        };
        assert_eq!(
            nan_reach.backward(&Area::rect(0, IRect::new(10, 10, 5, 5))),
            Area::All
        );
        assert_eq!(nan_reach.forward(&inner_change), Area::All);

        // 双対性の検証：ランダムな入力点 p が backward(q) に入る出力点 q は必ず forward(p) に入る
        let theta = 27.5_f64 * std::f64::consts::PI / 180.0;
        let (cos_t, sin_t) = (crate::math::cos(theta), crate::math::sin(theta));
        for oy in (0..out_size.h).step_by(11) {
            for ox in (0..out_size.w).step_by(13) {
                let (sx, sy) = rotate_point(
                    f64::from(ox) + 0.5,
                    f64::from(oy) + 0.5,
                    out_size,
                    in_size,
                    cos_t,
                    -sin_t,
                );
                let bx = (sx - 0.5).floor() as i64;
                let by = (sy - 0.5).floor() as i64;
                let back_q = keep.backward(&Area::rect(
                    0,
                    IRect::new(i64::from(ox), i64::from(oy), 1, 1),
                ));
                for dy in -2..=3 {
                    for dx in -2..=3 {
                        let ix = bx + dx;
                        let iy = by + dy;
                        if ix >= 0
                            && ix < i64::from(in_size.w)
                            && iy >= 0
                            && iy < i64::from(in_size.h)
                        {
                            assert!(
                                back_q.contains_pixel(0, ix, iy),
                                "backward missed ({ix},{iy}) for ({ox},{oy})"
                            );
                            let fwd_p = keep.forward(&Area::rect(0, IRect::new(ix, iy, 1, 1)));
                            assert!(
                                fwd_p.contains_pixel(0, i64::from(ox), i64::from(oy)),
                                "forward missed ({ox},{oy}) for ({ix},{iy})"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn reach_transform_duality_vanishing_clamp_and_non_finite() {
        use crate::imaging::warp::Homography;

        let in_size = Size { w: 200, h: 150 };
        let out_size = Size { w: 200, h: 150 };
        // 1. 通常の遠近四角形での双対性検証（Lanczos3 6×6 タップ）
        let q = [[20.0, 12.0], [188.0, 24.0], [176.0, 142.0], [10.0, 130.0]];
        let homog = Homography::from_forward_quad(&q, 200.0, 150.0).unwrap();
        let reach_t = Reach::Transform {
            inv: homog.inv_px,
            fwd: homog.fwd_px,
            inv_w_center: homog.inv_w_center,
            fwd_w_center: homog.fwd_w_center,
            radius: 3,
            clamp_edge: false,
            in_size,
            out_size,
        };
        assert!(reach_t.maps_positions());
        for oy in (0..out_size.h).step_by(11) {
            for ox in (0..out_size.w).step_by(13) {
                let Some((sx, sy)) = homog.eval_inv(f64::from(ox) + 0.5, f64::from(oy) + 0.5)
                else {
                    continue;
                };
                let bx = (sx - 0.5).floor() as i64;
                let by = (sy - 0.5).floor() as i64;
                let back_q = reach_t.backward(&Area::rect(
                    0,
                    IRect::new(i64::from(ox), i64::from(oy), 1, 1),
                ));
                for dy in -2..=3 {
                    for dx in -2..=3 {
                        let ix = bx + dx;
                        let iy = by + dy;
                        if ix >= 0
                            && ix < i64::from(in_size.w)
                            && iy >= 0
                            && iy < i64::from(in_size.h)
                        {
                            assert!(
                                back_q.contains_pixel(0, ix, iy),
                                "Reach::Transform backward missed ({ix},{iy}) for ({ox},{oy})"
                            );
                            let fwd_p = reach_t.forward(&Area::rect(0, IRect::new(ix, iy, 1, 1)));
                            assert!(
                                fwd_p.contains_pixel(0, i64::from(ox), i64::from(oy)),
                                "Reach::Transform forward missed ({ox},{oy}) for ({ix},{iy})"
                            );
                        }
                    }
                }
            }
        }

        // 2. clamp_edge: 入力 4 辺接触は出力全体、内部のみの変更は局所矩形
        let reach_clamp = Reach::Transform {
            inv: homog.inv_px,
            fwd: homog.fwd_px,
            inv_w_center: homog.inv_w_center,
            fwd_w_center: homog.fwd_w_center,
            radius: 3,
            clamp_edge: true,
            in_size,
            out_size,
        };
        for edge in [
            IRect::new(0, 50, 4, 4),
            IRect::new(196, 50, 4, 4),
            IRect::new(80, 0, 4, 4),
            IRect::new(80, 146, 4, 4),
        ] {
            assert_eq!(
                reach_clamp.forward(&Area::rect(0, edge)),
                Area::rect(0, IRect::new(0, 0, out_size.w, out_size.h)),
                "clamp_edge 端接触 {edge:?} は出力全体へ"
            );
        }
        let inner = reach_clamp.forward(&Area::rect(0, IRect::new(90, 60, 8, 8)));
        let Area::Pixels(map) = &inner else { panic!() };
        let b = map[&0].bounds().unwrap();
        assert!(b.w < out_size.w && b.h < out_size.h, "{b:?}");

        // 3. 消失線：完全裏側タイルは空矩形（入力読込 0 画素）、跨ぎタイルは入力全体へフォールバック
        let vq = [[80.0, 45.0], [120.0, 45.0], [180.0, 135.0], [20.0, 135.0]];
        let v_homog = Homography::from_forward_quad(&vq, 200.0, 150.0).unwrap();
        // 消失線は y = 15.0（y = 0..10 は完全裏側、y = 10..30 は跨ぎ）
        let reach_v = Reach::Transform {
            inv: v_homog.inv_px,
            fwd: v_homog.fwd_px,
            inv_w_center: v_homog.inv_w_center,
            fwd_w_center: v_homog.fwd_w_center,
            radius: 1,
            clamp_edge: true,
            in_size,
            out_size,
        };
        assert_eq!(
            reach_v.backward(&Area::rect(0, IRect::new(0, 0, 200, 10))),
            Area::Empty,
            "完全消失線裏側タイルは入力読込 0"
        );
        assert_eq!(
            reach_v.backward(&Area::rect(0, IRect::new(0, 10, 200, 20))),
            Area::rect(0, IRect::new(0, 0, in_size.w, in_size.h)),
            "消失線跨ぎタイルは入力全体へ保守フォールバック"
        );

        // 4. 非有限・ゼロ分母の安全フォールバック（panic なし）
        let reach_nan = Reach::Transform {
            inv: homog.inv_px,
            fwd: homog.fwd_px,
            inv_w_center: f64::NAN,
            fwd_w_center: 0.0,
            radius: 3,
            clamp_edge: false,
            in_size,
            out_size,
        };
        assert_eq!(
            reach_nan.backward(&Area::rect(0, IRect::new(10, 10, 10, 10))),
            Area::rect(0, IRect::new(0, 0, in_size.w, in_size.h))
        );
        assert_eq!(
            reach_nan.forward(&Area::rect(0, IRect::new(10, 10, 10, 10))),
            Area::rect(0, IRect::new(0, 0, out_size.w, out_size.h))
        );
    }

    /// `Reach::Warp`（M24 段 2）：Newton 変位マージン付き `backward` とフィルタ先行拡張＋Bézier 凸包 `forward` の
    /// 健全性・`clamp_edge` 4 辺接触と内部局所化・空バケットタイル・`bucket_offsets: None` 直接走査一致。
    #[test]
    fn reach_warp_duality_overshoot_clamp_and_empty_bucket() {
        use crate::imaging::warp::{OutsideFill, TransformCanvas, WarpFilter};
        use crate::op::Op;
        use crate::ops::image::warp::{Warp, WarpParams, WarpPreset, warp_preset_grid};
        use crate::shape::Shape;
        use crate::value::PixelFormat;

        let in_size = Size { w: 120, h: 90 };
        let in_shape = Shape::Image {
            w: crate::shape::Dim::Exact(u64::from(in_size.w)),
            h: crate::shape::Dim::Exact(u64::from(in_size.h)),
            fmt: PixelFormat::Rgba8,
        };
        let p_arch = WarpParams {
            cols: 3,
            rows: 3,
            points: warp_preset_grid(WarpPreset::Arch, 3, 3, 0.7),
            canvas: TransformCanvas::Expand,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Lanczos3,
            preview_bounds: None,
            preview_level: 0,
        };
        let reach = Warp::reach(&p_arch, &[in_shape]);
        let Reach::Warp(ref data) = reach else {
            panic!("非恒等ワープは Reach::Warp を返すはず");
        };
        assert_eq!(data.in_size, in_size);
        assert!(data.out_size.h > in_size.h, "Arch expand で高さ拡張");
        assert!(data.bucket_offsets.is_some());

        // 1. タイルバケットあり vs bucket_offsets: None 直接走査で backward が完全一致
        let mut data_direct = (**data).clone();
        data_direct.bucket_offsets = None;
        data_direct.bucket_tris.clear();
        let reach_direct = Reach::Warp(Arc::new(data_direct));
        for rect in [
            IRect::new(0, 0, 16, 16),
            IRect::new(50, 40, 24, 24),
            IRect::new(
                i64::from(data.out_size.w) - 16,
                i64::from(data.out_size.h) - 16,
                16,
                16,
            ),
        ] {
            let a = Area::rect(0, rect);
            assert_eq!(
                reach.backward(&a),
                reach_direct.backward(&a),
                "bucket vs direct mismatch at {rect:?}"
            );
        }

        // 2. 空バケット（アーチ上隅の透明角）で !clamp_edge は Empty、clamp_edge は 1×1 端を残す
        let mut data_empty = (**data).clone();
        data_empty.tris.clear();
        data_empty.bucket_offsets = None;
        data_empty.bucket_tris.clear();
        let r_trans = Reach::Warp(Arc::new(data_empty.clone()));
        assert_eq!(
            r_trans.backward(&Area::rect(0, IRect::new(0, 0, 10, 10))),
            Area::Empty
        );
        data_empty.clamp_edge = true;
        let r_clamp_empty = Reach::Warp(Arc::new(data_empty));
        assert_eq!(
            r_clamp_empty.backward(&Area::rect(0, IRect::new(0, 0, 10, 10))),
            Area::rect(0, IRect::new(0, 0, 1, 1))
        );

        // 3. clamp_edge の forward：4 辺接触は出力全体、内部小矩形は出力全体より狭い局所矩形
        let p_clamp = WarpParams {
            cols: 3,
            rows: 3,
            points: warp_preset_grid(WarpPreset::Wave, 3, 3, 0.35),
            canvas: TransformCanvas::Keep,
            outside: OutsideFill::Clamp,
            filter: WarpFilter::Lanczos3,
            preview_bounds: None,
            preview_level: 0,
        };
        let reach_c = Warp::reach(&p_clamp, &[in_shape]);
        let Reach::Warp(ref dc) = reach_c else {
            panic!();
        };
        for edge in [
            IRect::new(0, 40, 2, 4),
            IRect::new(i64::from(in_size.w) - 2, 40, 2, 4),
            IRect::new(50, 0, 4, 2),
            IRect::new(50, i64::from(in_size.h) - 2, 4, 2),
        ] {
            assert_eq!(
                reach_c.forward(&Area::rect(0, edge)),
                Area::rect(0, IRect::new(0, 0, dc.out_size.w, dc.out_size.h)),
                "clamp_edge 辺接触 {edge:?}"
            );
        }
        // 中央セルの内部小変更は局所化される
        let inner = reach_c.forward(&Area::rect(0, IRect::new(56, 42, 4, 4)));
        let Area::Pixels(map) = &inner else {
            panic!();
        };
        let b = map[&0].bounds().unwrap();
        assert!(b.w < dc.out_size.w && b.h < dc.out_size.h, "inner {b:?}");

        // 4. セル境界跨ぎの Lanczos3 参照漏れ防止：セル (0, 0) 右端の 1 px 手前変更がセル (1, 0) の出力も含む
        let near_seam = reach_c.forward(&Area::rect(0, IRect::new(38, 42, 2, 2)));
        let Area::Pixels(sm) = &near_seam else {
            panic!();
        };
        let sb = sm[&0].bounds().unwrap();
        assert!(
            sb.right() > 60,
            "セル境界を跨ぐフィルタ半径先行拡張がセル (1, 0) 出力まで覆うはず: {sb:?}"
        );

        // 5. 非有限 in_bounds を含む場合は空にせず入力全体へ保守フォールバックする（m2）
        let mut data_nan = (**data).clone();
        data_nan.tris.push(WarpReachTri {
            out_bounds: [0.0, 20.0, 0.0, 20.0],
            in_bounds: [f64::NAN, 10.0, 0.0, 10.0],
        });
        data_nan.bucket_offsets = None;
        data_nan.bucket_tris.clear();
        let reach_nan = Reach::Warp(Arc::new(data_nan));
        assert_eq!(
            reach_nan.backward(&Area::rect(0, IRect::new(0, 0, 16, 16))),
            Area::rect(0, IRect::new(0, 0, in_size.w, in_size.h)),
            "非有限 in_bounds は全面保守フォールバック"
        );

        // 6. タイル境界直前の 1 px 非整列クエリでもバケット有りと直接走査が完全一致（m2）
        let big_in = Size { w: 400, h: 120 };
        let big_shape = Shape::Image {
            w: crate::shape::Dim::Exact(400),
            h: crate::shape::Dim::Exact(120),
            fmt: PixelFormat::Rgba8,
        };
        let reach_big = Warp::reach(&p_arch, &[big_shape]);
        let Reach::Warp(ref big_data) = reach_big else {
            panic!();
        };
        let mut big_direct = (**big_data).clone();
        big_direct.bucket_offsets = None;
        big_direct.bucket_tris.clear();
        let reach_big_direct = Reach::Warp(Arc::new(big_direct));
        for q in [
            IRect::new(255, 0, 1, 1),
            IRect::new(256, 0, 1, 1),
            IRect::new(254, 40, 4, 8),
        ] {
            let a = Area::rect(0, q);
            assert_eq!(
                reach_big.backward(&a),
                reach_big_direct.backward(&a),
                "非整列クエリ {q:?} でバケット有り == 直接走査 ({big_in:?})"
            );
        }
    }
}
