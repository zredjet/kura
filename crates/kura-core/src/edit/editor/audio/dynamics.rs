//! 圧縮量のレベル（M18 段 5。docs/editing.md §18.8・§12.12、docs/design.md「ダイナミクス」）。
//!
//! ノードの表示だけの系列（コンプ・リミッターの圧縮量、ダイナミック EQ の適用している利得の差）と、ノードの入力・出力の水準を、
//! 波形のレベルと同じビン（[`DYN_BINS`]。256〜65,536 フレーム）の列に縮めて配る。画面は波形に圧縮量を重ね、メーター（入力・
//! 出力・圧縮量）と伝達の曲線の点、ダイナミック EQ の今の利得を、再生位置（止まっていればカーソル）の列から読む。
//!
//! - 表示の要求（`AudioViewport::dynamics`）が、ノード（出力の時間の写像の連鎖にあるもの。`Editor::resolve_port` の出力）・
//!   面の幅（CSS の画素）・作り始め位置（出力のフレーム）を指す。
//! - 列（[`DynColumns`]）：1 列は系列ごとの最も低い値・最も高い値（0.01 dB の i16。圧縮量は 0 以下）と、入力・出力の
//!   チャンネルの最大の |サンプル| の dBFS（0.01 dB の i16。無音は [`SILENT`]）。幅は 2 × 系列の数 ＋ 2。レベル 0 はビン 256 の
//!   列で、上のレベルは下のレベルの 4 列ずつ（低いほうの最小・高いほうの最大・水準の最大）。
//! - 流し：チャンクの区間（続いた欠け。[`MAX_GROUP_CHUNKS`] まで）ごとに `Engine::stream_node_series_with`（入力・出力を
//!   添える）で 1 回だけ流す（予算は `EstimateSpec::series_area` ＋ `series_extras`）。ノードに届く申告した解析がまだなければ
//!   拒否されるので、作らずに `pending` のまま（出力の前解きが解く。スペクトログラムと同じ）。
//! - ストア（[`DynStore`]。`Published` の中、[`DYN_STORE_BYTES`] の LRU）はチャンク（65,536 フレーム）ごと・レベルごとの列で
//!   持ち、レベル l のタイル t（1,024 列。[`DYN_TILE_BINS`]）は、そのチャンクの列をまとめたもの。キーはノードの出力のポートの指紋の
//!   先頭 16 バイト（系列は引数と入力だけで決まるので、出力のポートのキーが内容を決める）で、内容は変わらない（immutable）。
//!   1 つでも欠けていれば 404（作っていない・追い出された・閉じた）。スペクトルのストアとは分ける（列の形が違い、表示の
//!   重ねは別の面と同時に出る）。
//! - 作る順：作り始め位置のビン 256 のタイルとその次（メーター）→ 見えている区間を「1 画素に 1 列以上」の最も粗いレベルで、
//!   作り始め位置に近いタイルから → 曲の全体をいちばん粗いレベルで（尺を決める全体の最も深い量のため。チャンクの要約
//!   [`DynJob`] はストアの外にキーごと（[`EXTENT_KEYS`] まで）持ち、追い出されても・ノードを選び替えて戻っても尺は変わらず、
//!   全体を流し直さない）。メーターはストアの 1/4、見えている区間は 1/2 までに収める（収まらなければ粗くする・遠いタイルを
//!   切る）。1 回の要求で作る量は、バックグラウンド処理なら区切りの締め切りまで（1 回のストリーミングは [`MAX_GROUP_CHUNKS`] まで）、ほかの要求は
//!   [`INLINE_CHUNKS`] チャンクまで。操作中は、前の要求からキーが変わったノードを作らない（画面は前のキーの画像の
//!   まま）。キーが変われば作り直す（部分の作り直しはしない）。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use kura_engine::analysis::audio::peaks::PEAK_BINS;
use kura_engine::audio::source::read_through;
use kura_engine::audio::stream::{AudioSink, StreamInfo};
use kura_engine::doc::NodeId;
use kura_engine::op::SeriesSlot;
use kura_engine::render::Plan;
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::{Area, Spans};
use kura_engine::render::series::SeriesExtras;
use kura_engine::value::AUDIO_CHUNK;
use kura_engine::{EngineError, Monitor};

use super::super::view::AudioViewport;
use super::super::{Editor, State, TileError, settle};
use super::slice::{Limit, Pace, WorkProgress};
use super::spec::{SpecSide, key_hex, parse_key_hex, runs};
use super::timeline::SourcePiece;

/// レベルのビン（フレーム。波形のレベルと同じ）。
pub const DYN_BINS: [u32; 5] = PEAK_BINS;
/// タイル 1 枚の列の数。
pub const DYN_TILE_BINS: u32 = 1_024;
/// 公開のストアの上限（バイト）。
pub const DYN_STORE_BYTES: u64 = 8 << 20;
/// タイルの形式のマジックナンバー。
pub const DYN_TILE_MAGIC: &[u8; 4] = b"kdy1";
/// タイルのヘッダの長さ（バイト）。
pub const DYN_TILE_HEADER: usize = 32;
/// 無音（|サンプル| がすべて 0）の水準。
pub const SILENT: i16 = i16::MIN;
/// バックグラウンド処理でない要求（編集操作・表示）で作るチャンクの数。
pub const INLINE_CHUNKS: u64 = 1;
/// 1 回のストリーミングで作るチャンクの数の上限。
pub const MAX_GROUP_CHUNKS: u64 = 4;
/// チャンクの要約を持つキーの数（60 分で 1 つ約 130 KB）。
pub const EXTENT_KEYS: usize = 4;
/// いちばん粗いレベル。
const TOP: u8 = (DYN_BINS.len() - 1) as u8;
/// 1 チャンクのフレームの数。
const C: u64 = AUDIO_CHUNK as u64;

/// 圧縮量のレベルの要求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicsRequest {
    pub node: NodeId,
    /// 面の幅（CSS の画素。レベルを選ぶ。0 は 1 として扱う）。
    pub width: u32,
    /// 作り始め位置（再生位置か、止まっていればカーソル。出力のフレーム）。None は見えている区間の先頭から。
    pub anchor: Option<u64>,
}

/// 圧縮量のレベルの状態（表示の情報）。
#[derive(Debug, Clone, PartialEq)]
pub struct DynamicsInfo {
    pub node: NodeId,
    /// ノードの出力のポートのキー（指紋の先頭 16 バイトの 16 進。配信の URL に入れる）。
    pub key: String,
    /// ノードの出力のレート・長さ（フレーム）。
    pub rate: u32,
    pub frames: u64,
    /// ノードの入力・出力のチャンネルの数。
    pub in_channels: u16,
    pub out_channels: u16,
    /// 系列の並び（系列 i が表すもの。`Engine::series_layout`）。
    pub layout: Vec<SeriesSlot>,
    /// 出力のフレーム → ノードの出力のフレームの写像の区分（`in` がノードの出力）。
    pub map: Vec<SourcePiece>,
    /// 見えている区間のために選んだレベルのビン（フレーム）。
    pub bin: u32,
    /// ストアにある、選んだレベルのタイルの番号の区間（半開）。
    pub ready: Vec<(u64, u64)>,
    /// ストアにある、ビン 256 のタイルの番号の区間（メーターのために作り始め位置の近くを作る）。
    pub fine: Vec<(u64, u64)>,
    /// 要求したタイルのうち、まだ作っていないものがある（曲の全体の粗いレベルを含む）。
    pub pending: bool,
    /// 曲の全体のうち作ったチャンクの、系列の最も低い値・最も高い値（0.01 dB。作っていなければ None）と、全体を作ったか。
    pub extent: Option<(i16, i16)>,
    pub complete: bool,
}

/// 系列の最も低い値・最も高い値（0.01 dB）。
type Extent = (i16, i16);
/// チャンクごとの要約。
type ChunkExtents = BTreeMap<u64, Extent>;
/// 1 チャンクのレベルごとの列のバイト列と要約。
type ChunkCols = (u64, Vec<(u8, Vec<u8>)>, Option<Extent>);

/// セッションの圧縮量のレベルの処理（`AudioState` の中）。
#[derive(Default)]
pub(crate) struct DynJob {
    /// 1 チャンクを作る速さ。
    pub(crate) pace: Pace,
    /// 前の要求のノードとそのキー（操作中に、キーが変わったノードを作らないため）。
    last: Option<(NodeId, [u8; 16])>,
    /// キーごとのチャンクの要約（系列の最も低い値・最も高い値）と使った刻み。[`EXTENT_KEYS`] を超えたら長く使っていない
    /// キーから捨てる（ノードを選び替える・取り消しで前のキーに戻るとき、曲の全体を流し直さない）。
    extent: BTreeMap<[u8; 16], (u64, ChunkExtents)>,
    /// 要約を使った順の刻み。
    extent_tick: u64,
    /// テスト：ノードを流した回数と、流したチャンクの数。
    #[cfg(test)]
    pub(crate) streams: u64,
    #[cfg(test)]
    pub(crate) chunks: u64,
}

impl DynJob {
    /// ノードの前のキーを `key` に替え、前の要求と同じノードで同じキーだったか（初めて・ほかのノードなら偽）。
    fn same_key(&mut self, node: NodeId, key: [u8; 16]) -> bool {
        let same = self.last == Some((node, key));
        self.last = Some((node, key));
        same
    }

    /// チャンクの要約が持つ量（見積もり。BTreeMap の項目 1 つ 48 バイト）。
    pub(crate) fn extent_bytes(&self) -> u64 {
        self.extent.values().map(|(_, m)| m.len() as u64 * 48).sum()
    }

    /// キー `key` のチャンクの要約（使ったものにする。なければ空で足し、多ければ長く使っていないキーを捨てる）。
    fn extent_for(&mut self, key: [u8; 16]) -> &mut ChunkExtents {
        self.extent_tick += 1;
        let tick = self.extent_tick;
        if !self.extent.contains_key(&key)
            && self.extent.len() >= EXTENT_KEYS
            && let Some(old) = self
                .extent
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| *k)
        {
            self.extent.remove(&old);
        }
        let e = self.extent.entry(key).or_default();
        e.0 = tick;
        &mut e.1
    }
}

/// dB を 0.01 dB の i16 に（±327.67 に止める。NaN は 0）。
pub fn centi_db(db: f64) -> i16 {
    if db.is_nan() {
        return 0;
    }
    (db * 100.0).round().clamp(-32_767.0, 32_767.0) as i16
}

/// 最大の |サンプル| の dBFS（0.01 dB の i16。0・NaN は [`SILENT`]、∞ は上限）。
pub fn level_db(peak: f32) -> i16 {
    if peak.is_nan() || peak <= 0.0 {
        return SILENT;
    }
    centi_db(20.0 * f64::from(peak).log10())
}

/// レベル `level` の 1 チャンクの列の数（256 → 256 列、65,536 → 1 列）。
pub fn columns_per_chunk(level: u8) -> u64 {
    DYN_BINS
        .get(usize::from(level))
        .map_or(1, |b| C / u64::from(*b))
}

/// レベル `level` のタイル 1 枚がまとめるチャンクの数。
pub fn chunks_per_tile(level: u8) -> u64 {
    (u64::from(DYN_TILE_BINS) / columns_per_chunk(level).max(1)).max(1)
}

/// 列の並び（値の数・系列の数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DynColumns {
    /// 系列の数。
    pub count: usize,
    /// 1 列の値の数（2 × 系列 ＋ 入力 ＋ 出力）。
    pub width: usize,
}

impl DynColumns {
    pub fn new(count: usize) -> Self {
        Self {
            count,
            width: 2 * count + 2,
        }
    }

    /// 1 列：系列の平面 `series`（[a, b) を読む）・入力・出力のチャンネルの平面から。
    pub fn column(
        &self,
        series: &[&[f32]],
        input: &[&[f32]],
        output: &[&[f32]],
        out: &mut Vec<i16>,
    ) {
        for s in series.iter().take(self.count) {
            let (mut lo, mut hi) = min_max(s);
            if lo > hi {
                (lo, hi) = (0.0, 0.0);
            }
            out.push(centi_db(f64::from(lo)));
            out.push(centi_db(f64::from(hi)));
        }
        let peak = |planes: &[&[f32]]| planes.iter().fold(0f32, |m, p| m.max(abs_peak(p)));
        out.push(level_db(peak(input)));
        out.push(level_db(peak(output)));
    }

    /// 下のレベルの列 `cols` の 4 列ずつを縮めた上のレベル（低いほうは最小・高いほうと水準は最大。端の半端は残りだけで）。
    pub fn reduce(&self, cols: &[i16]) -> Vec<i16> {
        let w = self.width.max(1);
        let n = cols.len() / w;
        let mut out = Vec::with_capacity(n.div_ceil(4) * w);
        for g in (0..n).step_by(4) {
            let group = &cols[g * w..(g + 4).min(n) * w];
            for v in 0..w {
                let vals = group.iter().skip(v).step_by(w).copied();
                let low = v < 2 * self.count && v % 2 == 0;
                out.push(if low {
                    vals.min().unwrap_or(0)
                } else {
                    vals.max().unwrap_or(0)
                });
            }
        }
        out
    }

    /// 列の系列の最も低い値・最も高い値（系列がなければ None）。
    pub fn extent(&self, cols: &[i16]) -> Option<(i16, i16)> {
        if self.count == 0 {
            return None;
        }
        let w = self.width.max(1);
        let mut acc: Option<(i16, i16)> = None;
        for col in cols.chunks_exact(w) {
            for s in 0..self.count {
                let (lo, hi) = (col[2 * s], col[2 * s + 1]);
                acc = Some(match acc {
                    None => (lo, hi),
                    Some((a, b)) => (a.min(lo), b.max(hi)),
                });
            }
        }
        acc
    }
}

/// 縮めの並びの数（8 本の並びで最小・最大を取り、最後に合わせる。最小・最大は順によらない）。
const LANES: usize = 8;

/// 平面の最小・最大（NaN はスキップする：`f32::min`・`max` は NaN でない側を返す。値がなければ (∞, −∞)）。M18 段 6 で、
/// NaN を除く `filter` の 1 つずつの回りを、並びで縮める形にした（値は同じ。曲の全体のレベルの時間の約 15% だった）。
fn min_max(p: &[f32]) -> (f32, f32) {
    let mut lo = [f32::INFINITY; LANES];
    let mut hi = [f32::NEG_INFINITY; LANES];
    let (whole, rest) = p.as_chunks::<LANES>();
    for c in whole {
        for k in 0..LANES {
            lo[k] = lo[k].min(c[k]);
            hi[k] = hi[k].max(c[k]);
        }
    }
    let (mut a, mut b) = (f32::INFINITY, f32::NEG_INFINITY);
    for &x in rest {
        a = a.min(x);
        b = b.max(x);
    }
    for k in 0..LANES {
        a = a.min(lo[k]);
        b = b.max(hi[k]);
    }
    (a, b)
}

/// 平面の最大の |サンプル|（NaN はスキップする。値がなければ 0）。
fn abs_peak(p: &[f32]) -> f32 {
    let mut m = [0f32; LANES];
    let (whole, rest) = p.as_chunks::<LANES>();
    for c in whole {
        for k in 0..LANES {
            m[k] = m[k].max(c[k].abs());
        }
    }
    let mut a = rest.iter().fold(0f32, |a, x| a.max(x.abs()));
    for v in m {
        a = a.max(v);
    }
    a
}

/// i16 の列をリトルエンディアンのバイト列に。
fn le_bytes(vals: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vals.len() * 2);
    for v in vals {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// タイルのヘッダ（リトルエンディアン。`crates/kura-core/tests/vectors/edit/dyn_tile.json` が正）：`"kdy1"`・u16 幅（1 列の値の
/// 数）・u16 0・u32 bin・u32 tile・u32 列の数・u32 0・u64 frames（ノードの出力の長さ）。続けて列の数 × 幅 × i16。
pub fn tile_header(width: u16, bin: u32, tile: u32, columns: u32, frames: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(DYN_TILE_HEADER);
    out.extend_from_slice(DYN_TILE_MAGIC);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&bin.to_le_bytes());
    out.extend_from_slice(&tile.to_le_bytes());
    out.extend_from_slice(&columns.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&frames.to_le_bytes());
    out
}

/// ストアのキー（ポートのキー・レベル・チャンク）。
type DynKey = ([u8; 16], u8, u64);

/// ストアの 1 項目の、列のほかの量（見積もり。スペクトルのストアと同じ）。
const ENTRY_OVERHEAD: u64 = 160;

/// ストアが形を保持するポートの数。
const MAX_PORTS: usize = 8;

/// 公開のストア（`Published` の中。配信はロックを待たずにここを読む）。使った順の LRU。
#[derive(Default)]
pub(crate) struct DynStore {
    tiles: BTreeMap<DynKey, (u64, Arc<Vec<u8>>)>,
    order: BTreeMap<u64, DynKey>,
    /// ポートの形（長さ・1 列の値の数。新しいものが後）。
    ports: Vec<([u8; 16], u64, u16)>,
    tick: u64,
    bytes: u64,
}

impl DynStore {
    pub(crate) fn contains(&self, key: &DynKey) -> bool {
        self.tiles.contains_key(key)
    }

    /// ポートの形を保持する（新しいものとして）。
    pub(crate) fn note_port(&mut self, key: [u8; 16], frames: u64, width: u16) {
        self.ports.retain(|(k, _, _)| *k != key);
        self.ports.push((key, frames, width));
        if self.ports.len() > MAX_PORTS {
            self.ports.remove(0);
        }
    }

    /// ストアにあれば使ったことにして真。
    pub(crate) fn touch(&mut self, key: &DynKey) -> bool {
        self.get(key).is_some()
    }

    /// テスト：`pred` に合うものを追い出す。
    #[cfg(test)]
    pub(crate) fn evict_where(&mut self, pred: impl Fn(&DynKey) -> bool) {
        let gone: Vec<DynKey> = self.tiles.keys().filter(|k| pred(k)).copied().collect();
        for k in gone {
            if let Some((t, b)) = self.tiles.remove(&k) {
                self.order.remove(&t);
                self.bytes = self.bytes.saturating_sub(b.len() as u64 + ENTRY_OVERHEAD);
            }
        }
    }

    fn get(&mut self, key: &DynKey) -> Option<Arc<Vec<u8>>> {
        let (old, bytes) = self.tiles.get(key).map(|(t, b)| (*t, b.clone()))?;
        self.order.remove(&old);
        self.tick += 1;
        self.order.insert(self.tick, *key);
        if let Some(e) = self.tiles.get_mut(key) {
            e.0 = self.tick;
        }
        Some(bytes)
    }

    /// レベル `level` のタイル `tile` のバイト列（`kdy1`）：まとめるチャンクの列がすべてストアにあるときだけ。
    pub(crate) fn tile(&mut self, key: &[u8; 16], level: u8, tile: u64) -> Option<Vec<u8>> {
        let (_, frames, width) = *self.ports.iter().find(|(k, _, _)| k == key)?;
        let bin = *DYN_BINS.get(usize::from(level))?;
        let (c0, c1) = tile_chunks(frames, level, tile)?;
        let mut parts = Vec::with_capacity(usize::try_from(c1 - c0).ok()?);
        for c in c0..c1 {
            parts.push(self.get(&(*key, level, c))?);
        }
        let len: usize = parts.iter().map(|p| p.len()).sum();
        let columns = len / (usize::from(width).max(1) * 2);
        let mut out = tile_header(
            width,
            bin,
            u32::try_from(tile).ok()?,
            u32::try_from(columns).ok()?,
            frames,
        );
        out.reserve(len);
        for p in &parts {
            out.extend_from_slice(p);
        }
        Some(out)
    }

    /// 入れて、上限まで古い順に追い出す。
    pub(crate) fn put(&mut self, key: DynKey, bytes: Arc<Vec<u8>>) {
        let size = |b: &Arc<Vec<u8>>| b.len() as u64 + ENTRY_OVERHEAD;
        if let Some((t, b)) = self.tiles.remove(&key) {
            self.order.remove(&t);
            self.bytes = self.bytes.saturating_sub(size(&b));
        }
        self.tick += 1;
        self.bytes = self.bytes.saturating_add(size(&bytes));
        self.order.insert(self.tick, key);
        self.tiles.insert(key, (self.tick, bytes));
        while self.bytes > DYN_STORE_BYTES {
            let Some((_, k)) = self.order.pop_first() else {
                break;
            };
            if let Some((_, b)) = self.tiles.remove(&k) {
                self.bytes = self.bytes.saturating_sub(size(&b));
            }
        }
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// レベル `level` のタイル `tile` がまとめるチャンクの区間（長さ `frames` で切る。外なら None）。
fn tile_chunks(frames: u64, level: u8, tile: u64) -> Option<(u64, u64)> {
    let per = chunks_per_tile(level);
    let c0 = tile.checked_mul(per)?;
    let total = frames.div_ceil(C);
    (c0 < total).then(|| (c0, c0.saturating_add(per).min(total)))
}

/// レベルを選ぶ：1 列のフレーム × 幅 `width` が区間の長さ `span` 以下の、最も粗いレベル（レベル 0 でも収まらなければ 0）。
pub fn pick_level(span: u64, width: u32) -> u8 {
    let width = u64::from(width.max(1));
    let mut level = 0;
    for (l, bin) in DYN_BINS.iter().enumerate().skip(1) {
        if u64::from(*bin).saturating_mul(width) <= span {
            level = l as u8;
        } else {
            break;
        }
    }
    level
}

/// 区間（ノードの出力のフレームの区間の列）に掛かるレベル `level` のタイル（チャンクの数 `total` の内）を、タイル `from` に近い
/// 順に並べる（同じ近さは前を先に）。
fn tiles_near(spans: &[(u64, u64)], level: u8, total: u64, from: u64) -> Vec<u64> {
    let per = chunks_per_tile(level);
    let mut set = BTreeSet::new();
    for &(a, b) in spans {
        let (c0, c1) = (a / C, b.div_ceil(C).min(total));
        if a >= b || c0 >= c1 {
            continue;
        }
        set.extend(c0 / per..=(c1 - 1) / per);
    }
    let mut out: Vec<u64> = set.into_iter().collect();
    out.sort_by_key(|t| (t.abs_diff(from), *t));
    out
}

/// 1 チャンクのレベル `level` 以上の列の量（バイト。ストアに入れる量）。
fn chunk_bytes(cols: DynColumns, level: u8) -> u64 {
    (level..=TOP)
        .map(|l| columns_per_chunk(l) * cols.width as u64 * 2 + ENTRY_OVERHEAD)
        .sum()
}

/// 系列のストリームを受け取り、ビン 256 の列にする受け手（窓はチャンクに揃って続くこと）。
struct DynSink {
    cols: DynColumns,
    in_channels: usize,
    out_channels: usize,
    /// 次に来る窓の先頭（フレーム）。
    next: u64,
    /// レベル 0 の列（列の順 × 幅）。
    data: Vec<i16>,
}

impl AudioSink for DynSink {
    fn begin(&mut self, info: &StreamInfo) -> Result<(), EngineError> {
        if info.channels != self.cols.count + self.in_channels + self.out_channels {
            return Err(EngineError::Internal(
                "系列のストリームのチャンネルの数が並びと違います".into(),
            ));
        }
        Ok(())
    }

    fn feed(
        &mut self,
        start: u64,
        planes: &[&[f32]],
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let bin = DYN_BINS[0] as usize;
        if start != self.next || !start.is_multiple_of(bin as u64) {
            return Err(EngineError::Internal("系列の窓が続いていません".into()));
        }
        let n = planes.first().map_or(0, |p| p.len());
        if planes.iter().any(|p| p.len() != n) {
            return Err(EngineError::Internal(
                "系列の窓の長さがそろっていません".into(),
            ));
        }
        let (count, inc) = (self.cols.count, self.in_channels);
        let mut a = 0;
        // ビンごとのスライスの並び（窓の中で使い回す）
        let mut cut: Vec<&[f32]> = Vec::with_capacity(planes.len());
        while a < n {
            let b = (a + bin).min(n);
            cut.clear();
            cut.extend(planes.iter().map(|p| &p[a..b]));
            let (series, rest) = cut.split_at(count.min(cut.len()));
            let (input, output) = rest.split_at(inc.min(rest.len()));
            self.cols.column(series, input, output, &mut self.data);
            a = b;
        }
        self.next = start + n as u64;
        Ok(())
    }

    fn finish(&mut self) -> Result<(), EngineError> {
        Ok(())
    }
}

/// レベル 0 の列（チャンク c0 から続く）を、チャンクごとにレベル `levels` の列のバイト列と要約にする。
fn split_chunks(
    cols: DynColumns,
    data: &[i16],
    c0: u64,
    levels: std::ops::RangeInclusive<u8>,
) -> Vec<ChunkCols> {
    let w = cols.width.max(1);
    let per = columns_per_chunk(0) as usize * w;
    let mut out = Vec::new();
    for (j, part) in data.chunks(per).enumerate() {
        let mut levels_out = Vec::new();
        let mut cur = part.to_vec();
        for l in 0..=TOP {
            if levels.contains(&l) {
                levels_out.push((l, le_bytes(&cur)));
            }
            if l < TOP {
                cur = cols.reduce(&cur);
            }
        }
        out.push((c0 + j as u64, levels_out, cols.extent(part)));
    }
    out
}

impl Editor {
    /// 表示の要求の圧縮量のレベル（モジュールの説明）：`plan` は表示の計画、`out_frames` は出力の長さ。`limit` はバックグラウンド処理の
    /// 区切り（None は編集操作・表示の要求）。要求がない・ノードを解けない・系列を出さないノードなら None（フロントは重ねない）。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::edit::editor) fn advance_dynamics(
        &self,
        st: &mut State,
        plan: &Plan,
        avp: &AudioViewport,
        out_frames: u64,
        mut limit: Option<&mut Limit>,
        progress: &mut WorkProgress,
        mon: &dyn Monitor,
    ) -> Option<DynamicsInfo> {
        let req = avp.dynamics.as_ref()?;
        let port = self.resolve_port(st, plan, Some(req.node), SpecSide::Output)?;
        let layout = self
            .runtime
            .preview(|e| e.series_layout(plan, req.node))
            .ok()?;
        if layout.is_empty() {
            return None;
        }
        let in_port = self.resolve_port(st, plan, Some(req.node), SpecSide::Input)?;
        let cols = DynColumns::new(layout.len());
        let width = u16::try_from(cols.width).ok()?;
        let total = port.frames.div_ceil(C);
        let key = port.key;
        // 見えている区間と作り始め位置をノードの出力に写像する
        let spans = port.to_port(&[avp.visible.unwrap_or((0, out_frames))]);
        let from = req
            .anchor
            .and_then(|x| port.to_port(&[(x, x.saturating_add(1))]).first().copied())
            .or_else(|| spans.first().copied())
            .map_or(0, |s| s.0);
        let span: u64 = spans.iter().map(|(a, b)| b.saturating_sub(*a)).sum();
        let mut level = pick_level(span, req.width);
        // 要求する量がストアの半分を超えれば粗くする（いちばん粗いレベルでも超えれば遠いタイルを切る）
        let budget = DYN_STORE_BYTES / 2;
        let tiles = loop {
            let mut t = tiles_near(&spans, level, total, from / C / chunks_per_tile(level));
            let per_tile = chunks_per_tile(level).saturating_mul(chunk_bytes(cols, level));
            if (t.len() as u64).saturating_mul(per_tile) <= budget || level >= TOP {
                t.truncate(
                    usize::try_from((budget / per_tile.max(1)).max(1)).unwrap_or(usize::MAX),
                );
                break t;
            }
            level += 1;
        };
        let chunks_of = |l: u8, t: u64| {
            let per = chunks_per_tile(l);
            t.saturating_mul(per)..t.saturating_add(1).saturating_mul(per).min(total)
        };
        // メーター：作り始め位置のビン 256 のタイルとその次（ストアの 1/4 まで。見えている区間の半分と合わせてストアに
        // 収め、追い出しと作り直しを繰り返さない）
        let fine_tile = from / C / chunks_per_tile(0);
        let fine_bytes = chunks_per_tile(0).saturating_mul(chunk_bytes(cols, 0));
        let fine: Vec<u64> = [fine_tile, fine_tile + 1]
            .into_iter()
            .filter(|t| t.saturating_mul(chunks_per_tile(0)) < total)
            .take(usize::try_from(DYN_STORE_BYTES / 4 / fine_bytes.max(1)).unwrap_or(usize::MAX))
            .collect();
        // 作る順：（チャンク, レベル, 曲の全体の要約のためか）。全体の値は要約があれば足り、ストアから追い出されていても
        // 作り直さない
        let mut order: Vec<(u64, u8, bool)> = Vec::new();
        for &t in &fine {
            order.extend(chunks_of(0, t).map(|c| (c, 0, false)));
        }
        for &t in &tiles {
            order.extend(chunks_of(level, t).map(|c| (c, level, false)));
        }
        // 作り始め位置に近い順。続いたチャンクを 1 回で流せるよう、MAX_GROUP_CHUNKS ずつの組で近い順に、組の中は前から
        let from_group = from / C / MAX_GROUP_CHUNKS;
        let mut coarse: Vec<u64> = (0..total).collect();
        coarse.sort_by_key(|c| ((c / MAX_GROUP_CHUNKS).abs_diff(from_group), *c));
        order.extend(coarse.into_iter().map(|c| (c, TOP, true)));
        let same_key = st.audio.as_mut()?.dynamics.same_key(req.node, key);
        let may_build = !avp.interacting || same_key;
        {
            let mut p = self.lock_published();
            p.dynamics.note_port(key, port.frames, width);
        }
        // ストアにあるものは使ったことにする（作る間に、これから使うものを追い出さない）
        let have = |this: &Self, st: &mut State, c: u64, l: u8, whole: bool| -> bool {
            if whole {
                return st
                    .audio
                    .as_mut()
                    .is_some_and(|a| a.dynamics.extent_for(key).contains_key(&c));
            }
            this.lock_published().dynamics.touch(&(key, l, c))
        };
        // 欠けたもの（同じチャンクは細かいレベルの要求にまとめる）
        let mut need: BTreeMap<u64, u8> = BTreeMap::new();
        let mut seq: Vec<u64> = Vec::new();
        for &(c, l, whole) in &order {
            if have(self, st, c, l, whole) {
                continue;
            }
            match need.get_mut(&c) {
                Some(old) => *old = (*old).min(l),
                None => {
                    need.insert(c, l);
                    seq.push(c);
                }
            }
        }
        let mut inline = INLINE_CHUNKS;
        let mut i = 0;
        while i < seq.len() && may_build {
            let c0 = seq[i];
            let Some(&l0) = need.get(&c0) else {
                i += 1;
                continue;
            };
            let want = match limit.as_deref_mut() {
                Some(lim) => {
                    let pace = st
                        .audio
                        .as_ref()
                        .map(|a| a.dynamics.pace)
                        .unwrap_or_default();
                    lim.grant(&pace, MAX_GROUP_CHUNKS)
                }
                None => inline.min(MAX_GROUP_CHUNKS),
            };
            if want == 0 {
                break;
            }
            // 先頭から続いた、同じレベルの欠けを want まで
            let mut c1 = c0 + 1;
            while c1 - c0 < want && need.get(&c1) == Some(&l0) {
                c1 += 1;
            }
            let started = Instant::now();
            match self.build_dynamics(st, plan, req.node, &port, &in_port, cols, l0, c0, c1, mon) {
                Ok(()) => {
                    let n = c1 - c0;
                    #[cfg(test)]
                    if let Some(a) = st.audio.as_mut() {
                        a.dynamics.chunks += n;
                    }
                    progress.moved = progress.moved.saturating_add(n);
                    if limit.is_none() {
                        inline = inline.saturating_sub(n);
                    }
                    if let Some(a) = st.audio.as_mut() {
                        a.dynamics.pace.note(n, started.elapsed());
                    }
                    for c in c0..c1 {
                        need.remove(&c);
                    }
                }
                Err(e) if matches!(e.root(), EngineError::Canceled) => break,
                Err(err) => {
                    // ノードに届く申告した解析がまだない（ストリーミング求解の前）ときは拒否される。ほかは通知する
                    if !matches!(err.root(), EngineError::Unsupported(_)) {
                        tracing::warn!(%err, "圧縮量のレベルを作れません");
                    }
                    progress.blocked = true;
                    break;
                }
            }
            i += 1;
        }
        // ストアと照合して決める（作ったあとに追い出されたものは作っていないのと同じ）
        let ready_of = |this: &Self, l: u8, list: &[u64]| -> Vec<(u64, u64)> {
            let p = this.lock_published();
            runs(
                list.iter()
                    .copied()
                    .filter(|&t| chunks_of(l, t).all(|c| p.dynamics.contains(&(key, l, c))))
                    .collect(),
            )
        };
        let ready = ready_of(self, level, &tiles);
        let fine_ready = ready_of(self, 0, &fine);
        let (extent, complete) = match st.audio.as_mut() {
            Some(a) => {
                let m = a.dynamics.extent_for(key);
                let e = m.values().fold(None, |acc: Option<(i16, i16)>, (lo, hi)| {
                    Some(match acc {
                        None => (*lo, *hi),
                        Some((a, b)) => (a.min(*lo), b.max(*hi)),
                    })
                });
                (e, m.len() as u64 >= total)
            }
            None => (None, false),
        };
        let pending = !need.is_empty();
        Some(DynamicsInfo {
            node: req.node,
            key: key_hex(&key),
            rate: port.rate,
            frames: port.frames,
            in_channels: in_port.channels,
            out_channels: port.channels,
            layout,
            map: port.map.clone(),
            bin: DYN_BINS[usize::from(level)],
            ready,
            fine: fine_ready,
            pending,
            extent,
            complete,
        })
    }

    /// ノードのチャンク [c0, c1) を 1 回だけ流し（入力・出力を添える）、レベル `level` 以上の列をストアに、要約を処理に入れる。
    #[allow(clippy::too_many_arguments)]
    fn build_dynamics(
        &self,
        st: &mut State,
        plan: &Plan,
        node: NodeId,
        port: &super::spec::Port,
        in_port: &super::spec::Port,
        cols: DynColumns,
        level: u8,
        c0: u64,
        c1: u64,
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        let (a, b) = (c0.saturating_mul(C), c1.saturating_mul(C).min(port.frames));
        if a >= b {
            return Ok(());
        }
        let extras = SeriesExtras {
            input: true,
            output: true,
        };
        let spec = EstimateSpec::new(0)
            .all_inputs(plan, Source::Held)
            .series_area(node, Area::span(a, b))
            .series_extras(extras);
        if let Err(e) =
            self.runtime
                .admit_preview(plan, spec, &st.inputs, &mut st.cache, &mut st.lease)
        {
            settle(st);
            return Err(EngineError::Limit(format!("圧縮量のレベルの確保：{e}")));
        }
        let mut sink = DynSink {
            cols,
            in_channels: usize::from(in_port.channels),
            out_channels: usize::from(port.channels),
            next: a,
            data: Vec::new(),
        };
        let spans = Spans::one(a, b);
        let (inputs, cache) = (&st.inputs, &mut st.cache);
        let r = self.runtime.preview(|e| {
            read_through(|| {
                e.stream_node_series_with(
                    plan,
                    inputs,
                    cache,
                    node,
                    Some(&spans),
                    extras,
                    &mut sink,
                    mon,
                )
            })
        });
        settle(st);
        r?;
        #[cfg(test)]
        if let Some(au) = st.audio.as_mut() {
            au.dynamics.streams += 1;
        }
        if sink.next != b {
            return Err(EngineError::Internal(
                "系列のストリームが区間を覆いません".into(),
            ));
        }
        let key = port.key;
        let parts = split_chunks(cols, &sink.data, c0, level..=TOP);
        {
            let mut p = self.lock_published();
            for (c, levels, _) in &parts {
                for (l, bytes) in levels {
                    p.dynamics.put((key, *l, *c), Arc::new(bytes.clone()));
                }
            }
        }
        if let Some(au) = st.audio.as_mut() {
            let m = au.dynamics.extent_for(key);
            for (c, _, e) in parts {
                if let Some(e) = e {
                    m.insert(c, e);
                }
            }
        }
        Ok(())
    }

    /// 公開した圧縮量のレベルのタイル（ロックを待たない）。
    pub fn published_dynamics(&self, key: &[u8; 16], bin: u32, tile: u64) -> Option<Vec<u8>> {
        let level = u8::try_from(DYN_BINS.iter().position(|b| *b == bin)?).ok()?;
        self.lock_published().dynamics.tile(key, level, tile)
    }
}

/// 配信（`/edit/{s}/dyn/{key}/{bin}/{tile}`）：公開したチャンクの列をまとめたタイルのバイト列。
pub fn serve_dynamics(
    engine: &crate::edit::EngineServices,
    session: &str,
    key: &str,
    bin: u32,
    tile: u64,
) -> Result<Vec<u8>, TileError> {
    let editor = engine
        .editor_for(session)
        .ok_or_else(|| TileError::NotFound(format!("エディタ {session}")))?;
    let key = parse_key_hex(key).ok_or_else(|| TileError::NotFound(format!("キー {key}")))?;
    editor
        .published_dynamics(&key, bin, tile)
        .ok_or_else(|| TileError::NotFound(format!("圧縮量のタイル {bin}/{tile}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// dB の変換：0.01 dB に丸めて ±327.67 に止める。水準の 0・NaN は無音、∞ は上限。
    #[test]
    fn decibels_round_to_hundredths() {
        assert_eq!(centi_db(-4.876), -488);
        assert_eq!(centi_db(0.0), 0);
        assert_eq!(centi_db(-1e9), -32_767);
        assert_eq!(centi_db(f64::NAN), 0);
        assert_eq!(level_db(1.0), 0);
        assert_eq!(level_db(0.5), -602);
        assert_eq!(level_db(0.0), SILENT);
        assert_eq!(level_db(f32::NAN), SILENT);
        assert_eq!(level_db(f32::INFINITY), 32_767);
    }

    /// 1 列：系列ごとの最小・最大（NaN はスキップする）、入力・出力のチャンネルの最大の |サンプル|。
    #[test]
    fn columns_hold_the_extremes_and_levels() {
        let cols = DynColumns::new(2);
        let s0 = [-1.0f32, -3.5, f32::NAN, -0.25];
        let s1 = [0.5f32, 2.0, -1.0, 0.0];
        let l = [0.1f32, -0.5, 0.2, 0.0];
        let r = [0.0f32; 4];
        let o = [0.25f32, -0.125, 0.0, 0.0];
        let mut out = Vec::new();
        cols.column(&[&s0, &s1], &[&l, &r], &[&o], &mut out);
        assert_eq!(
            out,
            vec![-350, -25, -100, 200, level_db(0.5), level_db(0.25)]
        );
        // 無音の入力・系列がすべて NaN
        let mut out = Vec::new();
        cols.column(&[&[f32::NAN], &[0.0]], &[&[0.0]], &[&[0.0]], &mut out);
        assert_eq!(out, vec![0, 0, 0, 0, SILENT, SILENT]);
    }

    /// 並びで縮めた最小・最大・最大の |サンプル| は、NaN をスキップして 1 つずつ見たものと同じ列になる（長さ 0〜40 で半端を通し、
    /// NaN・±∞・−0 を混ぜる。M18 段 6）。
    #[test]
    fn lane_reductions_match_the_plain_loop() {
        use rand_chacha::ChaCha8Rng;
        use rand_chacha::rand_core::{Rng, SeedableRng};
        let mut rng = ChaCha8Rng::seed_from_u64(61);
        let plain = |p: &[f32]| {
            let (mut lo, mut hi, mut m) = (f32::INFINITY, f32::NEG_INFINITY, 0f32);
            for x in p.iter().filter(|x| !x.is_nan()) {
                lo = lo.min(*x);
                hi = hi.max(*x);
                m = m.max(x.abs());
            }
            (lo, hi, m)
        };
        // ±0 はどちらが残っても出力（centi-dB・水準）は同じなので、ビットでは +0 に揃えて比べる
        let bits = |x: f32| if x == 0.0 { 0 } else { x.to_bits() };
        let specials = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0, 0.0];
        for round in 0..400 {
            let len = round % 41;
            // 10 回に 1 回は全部 NaN の列（空でない値なしの列）
            let all_nan = round % 10 == 3;
            let p: Vec<f32> = (0..len)
                .map(|_| {
                    let r = rng.next_u32();
                    if all_nan {
                        f32::NAN
                    } else if r % 7 == 0 {
                        specials[(r / 7) as usize % specials.len()]
                    } else {
                        (f64::from(r) / f64::from(u32::MAX) * 80.0 - 40.0) as f32
                    }
                })
                .collect();
            let (lo, hi, m) = plain(&p);
            let (a, b) = min_max(&p);
            assert_eq!((bits(a), bits(b)), (bits(lo), bits(hi)), "{round}：{p:?}");
            assert_eq!(bits(abs_peak(&p)), bits(m), "{round}：{p:?}");
            let as_cols = |lo: f32, hi: f32| {
                let (lo, hi) = if lo > hi { (0.0, 0.0) } else { (lo, hi) };
                (centi_db(f64::from(lo)), centi_db(f64::from(hi)))
            };
            assert_eq!(as_cols(a, b), as_cols(lo, hi), "{round}：{p:?}");
            assert_eq!(level_db(abs_peak(&p)), level_db(m), "{round}：{p:?}");
        }
    }

    /// 上のレベル：4 列ずつの低いほうの最小・高いほうと水準の最大（端の半端は残りだけで）。
    #[test]
    fn upper_levels_reduce_four_columns() {
        let cols = DynColumns::new(1);
        let data: Vec<i16> = vec![
            -10, -1, -50, -40, //
            -20, 0, -60, -30, //
            -5, 3, SILENT, -20, //
            -30, -2, -40, -10, //
            -7, -7, -3, -3,
        ];
        assert_eq!(cols.reduce(&data), vec![-30, 3, -40, -10, -7, -7, -3, -3]);
        assert_eq!(cols.extent(&data), Some((-30, 3)));
        assert_eq!(DynColumns::new(0).extent(&[0, 0]), None);
    }

    /// レベルの大きさ：レベル 0 のタイルは 4 チャンク・レベル 4 は 1,024 チャンク。レベルは 1 画素に 1 列以上の最も粗いもの。
    #[test]
    fn levels_and_tiles() {
        assert_eq!(columns_per_chunk(0), 256);
        assert_eq!(columns_per_chunk(TOP), 1);
        assert_eq!(chunks_per_tile(0), 4);
        assert_eq!(chunks_per_tile(TOP), 1_024);
        assert_eq!(pick_level(1_000 * 256, 1_000), 0);
        assert_eq!(pick_level(1_000 * 1_024, 1_000), 1);
        assert_eq!(pick_level(1_000 * 70_000, 1_000), TOP);
        assert_eq!(pick_level(10, 0), 0);
        // 区間 [5C, 13C) のレベル 0 のタイル（4 チャンクずつ）を、タイル 2 に近い順に
        assert_eq!(tiles_near(&[(5 * C, 13 * C)], 0, 100, 2), vec![2, 1, 3]);
        assert_eq!(tile_chunks(10 * C + 1, 0, 2), Some((8, 11)));
        assert_eq!(tile_chunks(10 * C, 0, 3), None);
    }

    /// 受け手：続いた窓をビン 256 の列にし、チャンクごとにレベルの列へ分ける（最後のチャンクは半端）。
    #[test]
    fn sink_splits_into_chunks() {
        let cols = DynColumns::new(1);
        let mut sink = DynSink {
            cols,
            in_channels: 1,
            out_channels: 1,
            next: 0,
            data: Vec::new(),
        };
        let n = C as usize + 300;
        let s: Vec<f32> = (0..n).map(|i| -((i / 256) as f32) / 100.0).collect();
        let x = vec![0.5f32; n];
        sink.begin(&StreamInfo {
            rate: 8_000,
            channels: 3,
            frames: n as u64,
            meta: Default::default(),
        })
        .unwrap();
        sink.feed(0, &[&s, &x, &x], &kura_engine::NoMonitor)
            .unwrap();
        assert!(
            sink.feed(5, &[&s, &x, &x], &kura_engine::NoMonitor)
                .is_err()
        );
        assert_eq!(sink.data.len(), (256 + 2) * cols.width);
        let parts = split_chunks(cols, &sink.data, 7, 3..=TOP);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].0, 7);
        let levels: Vec<u8> = parts[0].1.iter().map(|(l, _)| *l).collect();
        assert_eq!(levels, vec![3, 4]);
        // レベル 3（16,384）は 4 列、レベル 4 は 1 列。半端なチャンクは 1 列ずつ
        assert_eq!(parts[0].1[0].1.len(), 4 * cols.width * 2);
        assert_eq!(parts[1].1[1].1.len(), cols.width * 2);
        assert_eq!(parts[0].2, Some((-255, 0)));
        assert_eq!(parts[1].2, Some((-257, -256)));
    }

    /// タイルの並びは共有のベクタ（`tests/vectors/edit/dyn_tile.json`）と同じ。
    #[test]
    fn tiles_match_the_shared_vector() {
        let raw = include_str!("../../../../tests/vectors/edit/dyn_tile.json");
        let v: serde_json::Value = serde_json::from_str(raw).unwrap();
        let n = |k: &str| v[k].as_u64().unwrap();
        let cols = DynColumns::new(n("count") as usize);
        assert_eq!(cols.width as u64, n("width"));
        let key = [5u8; 16];
        let mut s = DynStore::default();
        s.note_port(key, n("frames"), cols.width as u16);
        for c in v["chunks"].as_array().unwrap() {
            let vals: Vec<i16> = c["column"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_i64().unwrap() as i16)
                .collect();
            s.put(
                (key, TOP, c["chunk"].as_u64().unwrap()),
                Arc::new(le_bytes(&vals)),
            );
        }
        for t in v["tiles"].as_array().unwrap() {
            let bin = t["bin"].as_u64().unwrap() as u32;
            let level = DYN_BINS.iter().position(|b| *b == bin).unwrap() as u8;
            let got = s.tile(&key, level, t["tile"].as_u64().unwrap());
            assert_eq!(
                got.map(|b| crate::library::hex(&b)),
                t["hex"].as_str().map(String::from)
            );
        }
    }

    /// ストア：まとめるチャンクがそろえばタイル、1 つでも欠ければ None。上限で古いものから追い出す。
    #[test]
    fn store_serves_whole_tiles_only() {
        let mut s = DynStore::default();
        let key = [7u8; 16];
        let frames = 5 * C;
        s.note_port(key, frames, 4);
        let col = |v: i16| Arc::new(le_bytes(&[v, v, v, v]));
        for c in 0..4 {
            s.put((key, TOP, c), col(c as i16));
        }
        assert_eq!(s.tile(&key, TOP, 0), None, "チャンク 4 が欠けている");
        s.put((key, TOP, 4), col(4));
        let t = s.tile(&key, TOP, 0).unwrap();
        assert_eq!(&t[..4], DYN_TILE_MAGIC);
        assert_eq!(t.len(), DYN_TILE_HEADER + 5 * 4 * 2);
        assert_eq!(
            &t[..DYN_TILE_HEADER],
            &tile_header(4, 65_536, 0, 5, frames)[..]
        );
        assert_eq!(s.tile(&key, TOP, 1), None);
        assert_eq!(s.tile(&[0; 16], TOP, 0), None);
        // 上限を超えると古いものから
        let big = Arc::new(vec![0u8; (DYN_STORE_BYTES / 2) as usize]);
        s.put((key, 0, 100), big.clone());
        s.put((key, 0, 101), big);
        assert!(s.bytes() <= DYN_STORE_BYTES);
        assert!(!s.contains(&(key, TOP, 0)));
    }
}
