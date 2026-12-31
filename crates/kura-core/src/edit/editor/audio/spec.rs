//! スペクトルのタイル（M17 段 4。docs/editing.md §18.4・§12.12・§12.13）。
//!
//! 式は kura-engine の `audio::spec`（`kura-spec/1`）にあり、ここはタイルを作って配る部品（波形のレベルと同じ置き方）。
//!
//! - 表示の要求（`AudioViewport::spec`。2 つまで：前と後）が、ポート（ノードの入力・出力。なければ出力）・チャンネル・出力の
//!   フレームの区間を指す。表示の計画（ストリーミング求解の間は保持用の計画）で、そのポートの区間に掛かるチャンクのタイルを作る。区間は
//!   出力のフレームで受け、時間の写像でポートのフレームに写像する（応答に写像の区分を返す）。
//! - 作ったタイルは公開のストア（`SpecStore`。`Published` の中、16 MiB の LRU）に置き、配信（`/edit/{s}/spec/{key}/{ch}/{レベル}/{番号}`）
//!   はそれを読んでまとめるだけ（描かない・状態のロックを待たない）。ストアはチャンクごと・時間の縮小のレベル（M17 段 8。
//!   `kura-spec/1` のレベル l の 1 列は f_l フレーム）ごとの列で持ち、レベル l のタイル t はチャンク [t·f_l, (t+1)·f_l) の列を
//!   まとめたもの（1 チャンクのフレームの数ぶんの列。レベル 0 はチャンク 1 つ）。キーはポートの指紋の先頭 16 バイトとチャンネルとレベルと
//!   チャンクで、内容は変わらない（immutable）。1 つでも欠けていれば（追い出された・作っていない）404 で、フロントは再要求する。
//! - 1 回の要求で作る量：バックグラウンドの要求（`work`）は区切りの締め切りの残りで（ストリーミング求解のあと、波形のレベルの前）、ほかの要求
//!   （編集操作・表示）は `INLINE_CHUNKS` チャンクまで。操作中は向きが出力のポート（編集操作ごとにキーが変わる「後」）は作らない（画面は
//!   前 ＋ 曲線で描く）。残りは `pending` で通知し、フロントはバックグラウンド処理を要求する。
//! - ポートは [`Port`]（`Editor::resolve_port`）：文書の出力か、出力の時間の写像の連鎖（`Plan::time_chain`）にあるノードの
//!   入力 0・出力。キーはポートの指紋（`Engine::fingerprints`・`Engine::port_fingerprint`）、写像はポートより下流の連鎖の
//!   `source_map`。文書の出力のサンプルは、公開した表示の値が覆っていればそこから読み、覆っていなければ出力を区間で流す
//!   （`stream_audio`）。ノードのポートは `Engine::stream_node_port` で流す（ポートに届く申告した解析が手元になければ
//!   拒否されるので、作らずに `pending` のまま）。どちらも読みはソースの LRU に入れず、窓の前後 2N を足す。
//! - 部分の作り直し：文書の出力は「タイルを作ったキー」からの変わった区間を貯め（形が変われば全体）、新しいキーでは、貯めた
//!   区間 ±(4N − hop) に掛からないチャンクのタイルを前のキーからコピーする（値は同じ）。ノードのポートは作り直す。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use kura_engine::audio::source::read_through;
use kura_engine::audio::spec::{
    SPEC_VERSION, SpecChannel, SpecChunk, SpecInput, SpecParams, level_frames_for,
};
use kura_engine::audio::stream::{AudioSink, StreamInfo};
use kura_engine::doc::{NodeId, PortRef};
use kura_engine::render::Plan;
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::port::PortSide;
use kura_engine::render::region::{Area, PartialValue, Spans};
use kura_engine::value::AUDIO_CHUNK;
use kura_engine::{EngineError, Monitor};

use super::super::view::AudioViewport;
use super::super::{Editor, State, settle};
use super::slice::{Limit, Pace, WorkProgress};
use super::spec_average::{AverageJob, GroupStore, Summary, SummaryStore};
use super::spectro::SpectroJob;
use super::timeline::{self, SourcePiece};
use super::{ChangedSpans, audio_shape};

/// 公開のストアの上限（バイト）。
pub const SPEC_STORE_BYTES: u64 = 16 << 20;
/// 1 回の要求のポートの数（前と後）。
pub const MAX_SPEC_PORTS: usize = 2;
/// バックグラウンド処理でない要求（編集操作・表示）で作るチャンクの数。
pub const INLINE_CHUNKS: u64 = 2;
/// 1 回のまとまりで作るチャンクの数の上限。
const MAX_GROUP_CHUNKS: u64 = 8;
/// 1 回のまとまりの一時の作業領域（流したサンプルと帯域の値の行）の上限（バイト）。まとまりのチャンクの数をこれで切る。予約枠には
/// 数えない（区切りの中だけで持つ）。
pub const WORK_BYTES: u64 = 8 << 20;

/// 1 つのポートの 1 回の要求で受け付けるチャンクの数：ストアの半分をポートの数で分けた量に入るタイルの数（要求の順で切る）。
/// 要求したタイルが、同じ要求で作るほかのタイルに追い出されないようにする。
pub fn max_chunks(p: &SpecParams) -> u64 {
    let tile = TILE_HEADER as u64 + p.frames_per_chunk() * p.bands().len() as u64;
    (SPEC_STORE_BYTES / 2 / MAX_SPEC_PORTS as u64 / tile.max(1)).max(1)
}

/// 1 回のまとまりで作るチャンクの数（[`MAX_GROUP_CHUNKS`] と、作業領域 [`WORK_BYTES`] に入る数の小さいほう。1 以上）。
pub fn group_chunks(p: &SpecParams, channels: u16) -> u64 {
    let rows = p.work_bytes(0, p.frames_per_chunk());
    let planes = u64::from(channels) * AUDIO_CHUNK as u64 * 4;
    (WORK_BYTES / rows.saturating_add(planes).max(1)).clamp(1, MAX_GROUP_CHUNKS)
}
/// タイルの形式のマジックナンバー。
pub const TILE_MAGIC: &[u8; 4] = b"kst1";
/// タイルのヘッダの長さ（バイト）。
pub const TILE_HEADER: usize = 40;

/// ポートの向き。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SpecSide {
    /// ノードの入力（前）。
    Input,
    /// ノードの出力（後）。
    Output,
}

/// スペクトルの要求 1 つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecRequest {
    /// ノード（None は文書の出力）。
    pub node: Option<NodeId>,
    pub side: SpecSide,
    pub channel: SpecChannel,
    /// 出力のフレームの区間（先のものほど先に作る）。
    pub spans: Vec<(u64, u64)>,
}

/// ポート 1 つのスペクトルの状態（表示の情報）。
#[derive(Debug, Clone, PartialEq)]
pub struct SpecPortInfo {
    pub node: Option<NodeId>,
    pub side: SpecSide,
    pub channel: SpecChannel,
    /// ポートのキー（指紋の先頭 16 バイトの 16 進。配信の URL に入れる）。
    pub key: String,
    /// ポートのレート・長さ（フレーム）。
    pub rate: u32,
    pub frames: u64,
    /// 式の窓の大きさ・hop・帯域の数（`kura-spec/1`）。
    pub n: u32,
    pub hop: u32,
    pub bands: u32,
    /// 出力のフレーム → ポートのフレームの写像の区分（`in` がポート）。
    pub map: Vec<SourcePiece>,
    /// 1 回の要求で受け付けるチャンクの数（[`max_chunks`]。超過分は要求の順で切り、`ready`・`pending` に入らない）。
    pub max_chunks: u64,
    /// ストアにあるチャンクの区間（チャンクの番号の半開区間）。
    pub ready: Vec<(u64, u64)>,
    /// 要求した区間のうち、まだ作っていないチャンクがある。
    pub pending: bool,
}

/// チャンクのキー：（ポートのキー, チャンネルの符号, チャンク）（チャンクの要約）。
pub(crate) type TileKey = ([u8; 16], u16, u64);

/// ストアのキー：（ポートのキー, チャンネルの符号, レベル, チャンク）。内容はそのチャンクのレベルの列（列 × 帯域の u8。ヘッダなし）。
pub(crate) type LevelKey = ([u8; 16], u16, u8, u64);

/// ストアが保持するポートの形（配るときにタイルのヘッダを書き、まとめる範囲を決める）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PortMeta {
    pub(crate) rate: u32,
    pub(crate) n: u32,
    pub(crate) hop: u32,
    pub(crate) bands: u16,
    /// STFT のフレームの数。
    pub(crate) frames: u64,
}

impl PortMeta {
    /// 式 `p` で長さ `len`（サンプル）のポート。
    pub(crate) fn of(p: &SpecParams, len: u64) -> Self {
        Self {
            rate: p.rate(),
            n: p.n() as u32,
            hop: p.hop() as u32,
            bands: p.bands().len() as u16,
            frames: p.frames(len),
        }
    }

    /// 1 チャンクのフレームの数。
    fn per_chunk(&self) -> u64 {
        AUDIO_CHUNK as u64 / u64::from(self.hop.max(1))
    }

    /// チャンクの数。
    fn chunks(&self) -> u64 {
        self.frames.div_ceil(self.per_chunk().max(1))
    }
}

/// ストアが形を保持するポートの数。
const MAX_PORT_METAS: usize = 16;

/// ストアの 1 項目の、列のほかの量（2 つの BTreeMap の項目・`Arc` の先頭・確保の丸め。見積もり。レベル 3 の列は 491 バイトなので、
/// 数えないと量を 3〜4 割少なく数える）。
const ENTRY_OVERHEAD: u64 = 160;

/// ストアの 1 項目の量（列 ＋ [`ENTRY_OVERHEAD`]）。
fn entry_bytes(columns: &[u8]) -> u64 {
    columns.len() as u64 + ENTRY_OVERHEAD
}

/// 公開のストア（`Published` の中。配信はロックを待たずにここを読む）。使った順の LRU。
#[derive(Default)]
pub(crate) struct SpecStore {
    tiles: BTreeMap<LevelKey, (u64, Arc<Vec<u8>>)>,
    order: BTreeMap<u64, LevelKey>,
    /// ポートの形（新しいものが後）。
    ports: Vec<([u8; 16], PortMeta)>,
    tick: u64,
    bytes: u64,
}

impl SpecStore {
    /// チャンクのレベルの列（使った順を新しくする）。
    pub(crate) fn get(&mut self, key: &LevelKey) -> Option<Arc<Vec<u8>>> {
        let (old, bytes) = self.tiles.get(key).map(|(t, b)| (*t, b.clone()))?;
        self.order.remove(&old);
        self.tick += 1;
        self.order.insert(self.tick, *key);
        if let Some(e) = self.tiles.get_mut(key) {
            e.0 = self.tick;
        }
        Some(bytes)
    }

    pub(crate) fn contains(&self, key: &LevelKey) -> bool {
        self.tiles.contains_key(key)
    }

    /// ポートの形を保持する（新しいものとして）。
    pub(crate) fn note_port(&mut self, key: [u8; 16], meta: PortMeta) {
        self.ports.retain(|(k, _)| *k != key);
        self.ports.push((key, meta));
        if self.ports.len() > MAX_PORT_METAS {
            self.ports.remove(0);
        }
    }

    /// 保持しているポートの形。
    pub(crate) fn port(&self, key: &[u8; 16]) -> Option<PortMeta> {
        self.ports.iter().find(|(k, _)| k == key).map(|(_, m)| *m)
    }

    /// レベル `level` のタイル `tile` のバイト列（`kst1`）：まとめるチャンクの列がすべてストアにあるときだけ。
    pub(crate) fn tile(
        &mut self,
        key: &[u8; 16],
        code: u16,
        level: u8,
        tile: u64,
    ) -> Option<Vec<u8>> {
        let meta = self.port(key)?;
        let (c0, c1) = tile_chunks(&meta, level, tile)?;
        let f = level_frames_for(meta.per_chunk(), level)?;
        let mut parts = Vec::with_capacity((c1 - c0) as usize);
        for c in c0..c1 {
            parts.push(self.get(&(*key, code, level, c))?);
        }
        let len: usize = parts.iter().map(|p| p.len()).sum();
        let columns = len / usize::from(meta.bands.max(1));
        let mut out = tile_header(&meta, code, f as u16, c0 * meta.per_chunk(), columns as u32);
        out.reserve(len);
        for p in &parts {
            out.extend_from_slice(p);
        }
        Some(out)
    }

    /// 入れて、上限まで古い順に追い出す。
    pub(crate) fn put(&mut self, key: LevelKey, bytes: Arc<Vec<u8>>) {
        if let Some((t, b)) = self.tiles.remove(&key) {
            self.order.remove(&t);
            self.bytes = self.bytes.saturating_sub(entry_bytes(&b));
        }
        self.tick += 1;
        self.bytes = self.bytes.saturating_add(entry_bytes(&bytes));
        self.order.insert(self.tick, key);
        self.tiles.insert(key, (self.tick, bytes));
        while self.bytes > SPEC_STORE_BYTES {
            let Some((_, k)) = self.order.pop_first() else {
                break;
            };
            if let Some((_, b)) = self.tiles.remove(&k) {
                self.bytes = self.bytes.saturating_sub(entry_bytes(&b));
            }
        }
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// チャンネルの符号（タイルのヘッダとキー）：番号はそのまま、M = 0xFFFD、S = 0xFFFE、和 = 0xFFFF。
pub fn chan_code(c: SpecChannel) -> u16 {
    match c {
        SpecChannel::Index(i) => i.min(0xFFFC),
        SpecChannel::Mid => 0xFFFD,
        SpecChannel::Side => 0xFFFE,
        SpecChannel::Sum => 0xFFFF,
    }
}

/// URL のチャンネルの綴り（番号の 10 進・`m`・`s`・`sum`）。
pub fn chan_token(c: SpecChannel) -> String {
    match c {
        SpecChannel::Index(i) => i.to_string(),
        SpecChannel::Mid => "m".into(),
        SpecChannel::Side => "s".into(),
        SpecChannel::Sum => "sum".into(),
    }
}

/// URL のチャンネルの綴りを読む。
pub fn parse_chan_token(s: &str) -> Option<SpecChannel> {
    match s {
        "m" => Some(SpecChannel::Mid),
        "s" => Some(SpecChannel::Side),
        "sum" => Some(SpecChannel::Sum),
        _ if !s.is_empty() && s.len() <= 5 && s.bytes().all(|b| b.is_ascii_digit()) => {
            let i: u32 = s.parse().ok()?;
            (i <= 0xFFFC && (s == "0" || !s.starts_with('0')))
                .then_some(SpecChannel::Index(i as u16))
        }
        _ => None,
    }
}

/// ポートのキーの 16 進（32 文字）。
pub fn key_hex(key: &[u8; 16]) -> String {
    crate::library::hex(key)
}

/// 16 進（32 文字・小文字）をキーに。
pub fn parse_key_hex(s: &str) -> Option<[u8; 16]> {
    if s.len() != 32
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// レベル `level` のタイル `tile` がまとめるチャンクの区間 [t·f_l, (t+1)·f_l)（長さで切る。レベルの外・長さの外は None）。
fn tile_chunks(meta: &PortMeta, level: u8, tile: u64) -> Option<(u64, u64)> {
    let f = level_frames_for(meta.per_chunk(), level)?;
    let c0 = tile.checked_mul(f)?;
    let total = meta.chunks();
    (c0 < total).then(|| (c0, c0.saturating_add(f).min(total)))
}

/// タイルのヘッダ（`kst1`。リトルエンディアン）：マジックナンバー・式の番号（u16）・チャンネルの符号（u16）・レート（u32）・N（u32）・
/// hop（u32）・帯域の数（u16）・1 列のフレーム数（u16。レベル l で f_l）・最初のフレームの番号（u64）・列の数（u32）・予約（u32 の 0）。
/// 続けて列 × 帯域の u8（列が外）。
fn tile_header(meta: &PortMeta, code: u16, per_column: u16, first: u64, columns: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(TILE_HEADER);
    out.extend_from_slice(TILE_MAGIC);
    out.extend_from_slice(&SPEC_VERSION.to_le_bytes());
    out.extend_from_slice(&code.to_le_bytes());
    out.extend_from_slice(&meta.rate.to_le_bytes());
    out.extend_from_slice(&meta.n.to_le_bytes());
    out.extend_from_slice(&meta.hop.to_le_bytes());
    out.extend_from_slice(&meta.bands.to_le_bytes());
    out.extend_from_slice(&per_column.to_le_bytes());
    out.extend_from_slice(&first.to_le_bytes());
    out.extend_from_slice(&columns.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

/// レベル 0 のタイル（チャンク 1 つ。`kst1`）のバイト列。
pub fn tile_bytes(p: &SpecParams, chan: SpecChannel, chunk: &SpecChunk) -> Vec<u8> {
    let meta = PortMeta::of(p, 0);
    let mut out = tile_header(&meta, chan_code(chan), 1, chunk.first_frame, chunk.frames);
    out.extend_from_slice(&chunk.data);
    out
}

/// チャンク `chunk` のレベル `level` の列（レベル 0 は `data`）。
fn level_columns(chunk: &SpecChunk, level: u8) -> Option<&[u8]> {
    match level {
        0 => Some(&chunk.data),
        l => chunk.levels.get(usize::from(l) - 1).map(Vec::as_slice),
    }
}

/// 変わった区間（タイルを作ったキーから）。
#[derive(Debug, Clone, PartialEq)]
enum Dirty {
    All,
    Spans(Vec<(u64, u64)>),
}

impl Dirty {
    fn add(&mut self, changed: &ChangedSpans) {
        match (&mut *self, changed) {
            (Self::All, _) => {}
            (_, ChangedSpans::All) => *self = Self::All,
            (Self::Spans(v), ChangedSpans::Spans(s)) => v.extend(s.iter().copied()),
        }
    }

    /// チャンク `c` の窓（前後 `pad`）が変わった区間に掛かるか。
    fn touches(&self, c: u64, pad: u64) -> bool {
        match self {
            Self::All => true,
            Self::Spans(v) => {
                let size = AUDIO_CHUNK as u64;
                let (a, b) = ((c * size).saturating_sub(pad), (c + 1) * size + pad);
                v.iter().any(|(x, y)| *x < b && a < *y)
            }
        }
    }
}

/// 部分の作り直しで、変わった区間の前後に足す量（4N − hop。長い窓が掛かる箇所）。
fn lineage_pad(params: &SpecParams) -> u64 {
    (params.n() * kura_engine::audio::spec::LONG - params.hop()) as u64
}

/// 出力のポートのキーの移り（部分の作り直し）。
#[derive(Debug, Clone)]
struct Lineage {
    /// タイルを作ったキーと、そのキーからの変わった区間（新しい順。[`MAX_BASES`] まで）。前の元も残すのは、拡大して編集し
    /// （作ったのは見えている部分だけ）、全体に戻したときに、要求したチャンクの外の列を前の元からコピーするため。
    bases: Vec<([u8; 16], Dirty)>,
    /// 今のキー。
    cur: [u8; 16],
    /// 今の形（レート・チャンネル・長さ）。
    shape: (u32, u16, u64),
}

/// キーの移りが保持する、タイルを作ったキーの数。
const MAX_BASES: usize = 4;

/// セッションのスペクトルの処理（`AudioState`）。
#[derive(Default)]
pub(crate) struct SpecJob {
    params: BTreeMap<u32, Arc<SpecParams>>,
    /// タイルを作る速さ（区間の平均と分け合う）。
    pub(crate) pace: Pace,
    lineage: Option<Lineage>,
    /// チャンクの要約（区間の平均）。
    pub(crate) summaries: SummaryStore,
    /// まとまりの要約（区間の平均）。
    pub(crate) groups: GroupStore,
    /// 区間の平均の予約と結果。
    pub(crate) average: AverageJob,
    /// 前の要求のポート・チャンネルごとのキー（操作中に、キーが変わったポートを作らないため。同じポートの L と R を別に
    /// 要求しても、どちらも前の要求と比べる）。
    last_keys: Vec<(Option<NodeId>, SpecSide, SpecChannel, [u8; 16])>,
    /// スペクトログラムの処理（M17 段 8）。
    pub(crate) spectro: SpectroJob,
}

impl SpecJob {
    /// 持っている式の表のバイト数（予約枠に数える）。
    pub(crate) fn params_bytes(&self) -> u64 {
        self.params
            .values()
            .map(|p| p.resident_bytes())
            .fold(0, u64::saturating_add)
    }

    /// ポート・チャンネルの前のキーを `key` に替え、前のキーと同じだったか（初めてなら偽）。
    fn same_key(
        &mut self,
        node: Option<NodeId>,
        side: SpecSide,
        chan: SpecChannel,
        key: [u8; 16],
    ) -> bool {
        match self
            .last_keys
            .iter_mut()
            .find(|(n, s, c, _)| *n == node && *s == side && *c == chan)
        {
            Some(e) => {
                let same = e.3 == key;
                e.3 = key;
                same
            }
            None => {
                self.last_keys.push((node, side, chan, key));
                if self.last_keys.len() > 2 * MAX_SPEC_PORTS {
                    self.last_keys.remove(0);
                }
                false
            }
        }
    }

    /// レートの式（作ったものを使い回す）。
    pub(super) fn params(&mut self, rate: u32) -> Result<Arc<SpecParams>, EngineError> {
        if let Some(p) = self.params.get(&rate) {
            return Ok(p.clone());
        }
        let p = Arc::new(SpecParams::for_rate(rate)?);
        self.params.insert(rate, p.clone());
        Ok(p)
    }

    /// 出力を公開した（キー `key`・形 `shape`（レート・チャンネル・長さ）、前の表示からの変わった区間 `changed`）。レートか
    /// チャンネルが変われば全体、長さが変われば前と今の長さの間も変わったとする（末尾のチャンクの窓は長さの外を 0 で読む）。
    pub(crate) fn note_output(
        &mut self,
        key: [u8; 16],
        shape: (u32, u16, u64),
        changed: &ChangedSpans,
    ) {
        match self.lineage.as_mut() {
            None => {
                self.lineage = Some(Lineage {
                    bases: vec![(key, Dirty::Spans(Vec::new()))],
                    cur: key,
                    shape,
                });
            }
            Some(l) if l.cur == key => {}
            Some(l) => {
                let all = (l.shape.0, l.shape.1) != (shape.0, shape.1);
                let grown = (l.shape.2 != shape.2)
                    .then(|| (l.shape.2.min(shape.2), l.shape.2.max(shape.2)));
                for (_, dirty) in &mut l.bases {
                    if all {
                        *dirty = Dirty::All;
                        continue;
                    }
                    dirty.add(changed);
                    if let Some(span) = grown {
                        dirty.add(&ChangedSpans::Spans(vec![span]));
                    }
                }
                l.cur = key;
                l.shape = shape;
            }
        }
    }
}

/// 区間 [start, end) を集める受け手（出力を流すとき）。
struct Collect {
    start: u64,
    planes: Vec<Vec<f32>>,
}

impl AudioSink for Collect {
    fn begin(&mut self, _info: &StreamInfo) -> Result<(), EngineError> {
        Ok(())
    }

    fn feed(
        &mut self,
        start: u64,
        planes: &[&[f32]],
        _mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        for (dst, src) in self.planes.iter_mut().zip(planes) {
            let end = self.start + dst.len() as u64;
            let (a, b) = (start.max(self.start), (start + src.len() as u64).min(end));
            if a >= b {
                continue;
            }
            let (da, sa) = ((a - self.start) as usize, (a - start) as usize);
            let n = (b - a) as usize;
            dst[da..da + n].copy_from_slice(&src[sa..sa + n]);
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), EngineError> {
        Ok(())
    }
}

/// 要求した区間（ポートのフレーム）に掛かるチャンクを、要求の順に重ねずに並べる（長さ `frames` の内）。
fn wanted_chunks(spans: &[(u64, u64)], frames: u64) -> Vec<u64> {
    let size = AUDIO_CHUNK as u64;
    let (mut out, mut seen) = (Vec::new(), BTreeSet::new());
    for &(a, b) in spans {
        let (a, b) = (a.min(frames), b.min(frames));
        if a >= b {
            continue;
        }
        for c in a / size..b.div_ceil(size) {
            if seen.insert(c) {
                out.push(c);
            }
        }
    }
    out
}

/// チャンクの番号の並び（昇順にしたもの）を半開区間の列に。
pub(super) fn runs(mut chunks: Vec<u64>) -> Vec<(u64, u64)> {
    chunks.sort_unstable();
    chunks.dedup();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for c in chunks {
        match out.last_mut() {
            Some(r) if r.1 == c => r.1 = c + 1,
            _ => out.push((c, c + 1)),
        }
    }
    out
}

/// 要求のポート（文書の出力か、ノードの入力 0・出力）を今の計画で解いたもの。
#[derive(Debug, Clone)]
pub(crate) struct Port {
    pub(crate) node: Option<NodeId>,
    pub(crate) side: SpecSide,
    /// 見積もりのポート（ノードのとき）。
    pub(super) port_ref: Option<PortRef>,
    /// ポートのキー（指紋の先頭 16 バイト）。
    pub(crate) key: [u8; 16],
    pub(crate) rate: u32,
    pub(crate) channels: u16,
    /// ポートの長さ（フレーム）。
    pub(crate) frames: u64,
    /// 出力のフレーム → ポートのフレームの写像の区分。
    pub(crate) map: Vec<SourcePiece>,
}

impl Port {
    /// 出力のフレームの区間の列を、ポートのフレームの区間の列に写像する（区分の中は比で写像し、先頭は切り捨て・終わりは切り上げ）。
    pub(crate) fn to_port(&self, spans: &[(u64, u64)]) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        for &(a, b) in spans {
            for p in &self.map {
                let (x, y) = (a.max(p.out_start), b.min(p.out_end));
                if x >= y {
                    continue;
                }
                let scale = |d: u64, up: bool| -> u64 {
                    let num = u128::from(d) * u128::from(p.in_rate);
                    let den = u128::from(p.out_rate.max(1));
                    let q = if up { num.div_ceil(den) } else { num / den };
                    u64::try_from(q).unwrap_or(u64::MAX)
                };
                let s = p.in_start.saturating_add(scale(x - p.out_start, false));
                let e = p.in_start.saturating_add(scale(y - p.out_start, true));
                if s < e {
                    out.push((s, e.min(self.frames)));
                }
            }
        }
        out
    }
}

impl From<SpecSide> for PortSide {
    fn from(s: SpecSide) -> Self {
        match s {
            SpecSide::Input => Self::Input,
            SpecSide::Output => Self::Output,
        }
    }
}

impl Editor {
    /// 要求のポートを計画 `plan` で解く：ノードがなければ文書の出力（向きは出力だけ）、あればそのノードの入力 0・出力（出力の
    /// 時間の写像の連鎖にあるノードだけ）。写像できない（`Unknown`・`Reset`）・長さの分からないポートは None。
    pub(in crate::edit::editor) fn resolve_port(
        &self,
        st: &State,
        plan: &Plan,
        node: Option<NodeId>,
        side: SpecSide,
    ) -> Option<Port> {
        let Some(node) = node else {
            if side != SpecSide::Output {
                return None;
            }
            let full = plan
                .output_shapes()
                .into_iter()
                .find(|(o, _)| *o == st.output)
                .map(|(_, s)| s)?;
            let (rate, channels, frames) = audio_shape(&full)?;
            let fps = self
                .runtime
                .preview(|e| e.fingerprints(plan, &st.inputs))
                .ok()?;
            let fp = fps
                .outputs
                .iter()
                .find(|(o, _)| *o == st.output)
                .map(|(_, f)| *f)?;
            let mut key = [0u8; 16];
            key.copy_from_slice(&fp.0.0[..16]);
            return Some(Port {
                node: None,
                side,
                port_ref: None,
                key,
                rate,
                channels,
                frames,
                map: vec![SourcePiece {
                    out_start: 0,
                    out_end: frames,
                    in_start: 0,
                    in_rate: rate,
                    out_rate: rate,
                }],
            });
        };
        let chain = plan.time_chain(st.output)?;
        let i = chain.iter().position(|l| l.node == node)?;
        let (shape, rest) = match side {
            SpecSide::Input => (chain[i].input, &chain[i..]),
            SpecSide::Output => (chain[i].output, &chain[i + 1..]),
        };
        let port_ref = plan.node_port(node, side.into()).ok()?;
        let (rate, channels, frames) = audio_shape(&shape)?;
        let map = timeline::source_map(rest, &shape)?;
        let fp = self
            .runtime
            .preview(|e| e.port_fingerprint(plan, &st.inputs, node, side.into()))
            .ok()?;
        let mut key = [0u8; 16];
        key.copy_from_slice(&fp.0.0[..16]);
        Some(Port {
            node: Some(node),
            side,
            port_ref: Some(port_ref),
            key,
            rate,
            channels,
            frames,
            map,
        })
    }

    /// ポートに届く申告した解析がすべて手元にあるか（なければ流すと拒否される・ロックの中でストリーミングで求解する）。
    pub(in crate::edit::editor) fn port_solved(
        &self,
        st: &State,
        plan: &Plan,
        port: &Port,
    ) -> bool {
        let missing = self.runtime.preview(|e| match port.node {
            None => e.missing_solves(plan, &st.inputs, &st.cache, st.output),
            Some(node) => {
                e.missing_port_solves(plan, &st.inputs, &st.cache, node, port.side.into())
            }
        });
        missing.is_ok_and(|m| !m.unstreamable && m.tasks.is_empty())
    }

    /// 表示の要求のスペクトル（モジュールの説明）：`plan` は表示の計画、`shown` はその表示の値。`limit` はバックグラウンド処理の区切り
    /// （None は編集操作・表示の要求）。要求のポートの状態を返す。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::edit::editor) fn advance_spec(
        &self,
        st: &mut State,
        plan: &Plan,
        shown: &PartialValue,
        avp: &AudioViewport,
        mut limit: Option<&mut Limit>,
        progress: &mut WorkProgress,
        mon: &dyn Monitor,
    ) -> Vec<SpecPortInfo> {
        let mut infos = Vec::new();
        let mut inline = INLINE_CHUNKS;
        for req in avp.spec.iter().take(MAX_SPEC_PORTS) {
            let Some(info) = self.spec_port(
                st,
                plan,
                shown,
                req,
                avp,
                &mut limit,
                &mut inline,
                progress,
                mon,
            ) else {
                continue;
            };
            infos.push(info);
        }
        infos
    }

    #[allow(clippy::too_many_arguments)]
    fn spec_port(
        &self,
        st: &mut State,
        plan: &Plan,
        shown: &PartialValue,
        req: &SpecRequest,
        avp: &AudioViewport,
        limit: &mut Option<&mut Limit>,
        inline: &mut u64,
        progress: &mut WorkProgress,
        mon: &dyn Monitor,
    ) -> Option<SpecPortInfo> {
        let port = self.resolve_port(st, plan, req.node, req.side)?;
        if !req.channel.valid_for(usize::from(port.channels)) {
            return None;
        }
        let key = port.key;
        let code = chan_code(req.channel);
        let params = st.audio.as_mut()?.spec.params(port.rate).ok()?;
        // ストアに収まる数まで（要求の順で切る）
        let cap = max_chunks(&params);
        let mut wanted = wanted_chunks(&port.to_port(&req.spans), port.frames);
        wanted.truncate(usize::try_from(cap).unwrap_or(usize::MAX));
        let group = group_chunks(&params, port.channels);
        // 操作中は、前の要求からキーが変わったポート（ドラッグしているノードより下流。後は編集操作ごとに変わる）を作らない（画面は
        // 前 ＋ 曲線で描く）
        let same_key = st
            .audio
            .as_mut()?
            .spec
            .same_key(req.node, req.side, req.channel, key);
        let may_build = !avp.interacting || same_key;
        // 部分の作り直し（文書の出力だけ）：前のキーのタイルのうち、変わった区間に掛からないものをコピーする
        self.inherit_tiles(st, &port, &params, &[code], &wanted, 0..1);
        let missing: Vec<u64> = {
            let p = self.lock_published();
            wanted
                .iter()
                .copied()
                .filter(|c| !p.spec.contains(&(key, code, 0, *c)))
                .collect()
        };
        let mut built_any = false;
        let mut left: BTreeSet<u64> = missing.iter().copied().collect();
        for &c0 in &missing {
            if !may_build {
                break;
            }
            if !left.contains(&c0) {
                continue;
            }
            let want = match limit.as_deref_mut() {
                Some(l) => {
                    let pace = st.audio.as_ref().map(|a| a.spec.pace).unwrap_or_default();
                    l.grant(&pace, group)
                }
                None => (*inline).min(group),
            };
            if want == 0 {
                break;
            }
            // 先頭のチャンクから続いたものを want まで
            let mut c1 = c0 + 1;
            while c1 - c0 < want && left.contains(&c1) {
                c1 += 1;
            }
            let started = Instant::now();
            match self.build_tiles(st, plan, shown, &port, &params, req.channel, c0, c1, mon) {
                Ok(()) => {
                    built_any = true;
                    let n = c1 - c0;
                    progress.moved = progress.moved.saturating_add(n);
                    if limit.is_none() {
                        *inline = inline.saturating_sub(n);
                    }
                    if let Some(a) = st.audio.as_mut() {
                        a.spec.pace.note(n, started.elapsed());
                    }
                    for c in c0..c1 {
                        left.remove(&c);
                    }
                }
                Err(e) if matches!(e.root(), EngineError::Canceled) => break,
                Err(err) => {
                    // ポートに届く申告した解析がまだない（ストリーミング求解の前）ときは拒否される。ほかは通知する
                    if !matches!(err.root(), EngineError::Unsupported(_)) {
                        tracing::warn!(%err, "スペクトルのタイルを作れません");
                    }
                    progress.blocked = true;
                    break;
                }
            }
        }
        if built_any {
            Self::rebase_lineage(st, &port);
        }
        // ストアと照合して決める（作ったあとに追い出されたものは作っていないのと同じ）。配信が引けるよう、ポートの形を
        // 新しいものとして再保持する（ほかのポートの形に追い出されていても、列が残っていれば配れる）
        let (ready, pending) = {
            let mut p = self.lock_published();
            p.spec.note_port(key, PortMeta::of(&params, port.frames));
            let have: Vec<u64> = wanted
                .iter()
                .copied()
                .filter(|c| p.spec.contains(&(key, code, 0, *c)))
                .collect();
            let pending = have.len() < wanted.len();
            (runs(have), pending)
        };
        Some(SpecPortInfo {
            node: port.node,
            side: req.side,
            channel: req.channel,
            key: key_hex(&key),
            rate: port.rate,
            frames: port.frames,
            n: params.n() as u32,
            hop: params.hop() as u32,
            bands: params.bands().len() as u32,
            map: port.map.clone(),
            max_chunks: cap,
            ready,
            pending,
        })
    }

    /// 部分の作り直し（文書の出力だけ）：タイルを作ったキーの列のうち、変わった区間 ±(4N − hop) に掛からないチャンク `chunks`
    /// のものを、今のキーへコピーする（チャンネルの符号 `codes`・レベル `levels`。値は同じ）。今のキーの形も保持する（前のキーの形は長さが
    /// 違うことがあるのでコピーしない。コピーだけで作らない編集操作が続いても、配信が形を引ける）。
    pub(super) fn inherit_tiles(
        &self,
        st: &State,
        port: &Port,
        params: &SpecParams,
        codes: &[u16],
        chunks: &[u64],
        levels: std::ops::Range<u8>,
    ) {
        let lineage = st
            .audio
            .as_ref()
            .and_then(|a| a.spec.lineage.as_ref())
            .filter(|l| port.node.is_none() && l.cur == port.key);
        let Some(l) = lineage else {
            return;
        };
        let key = port.key;
        let pad = lineage_pad(params);
        let mut p = self.lock_published();
        p.spec.note_port(key, PortMeta::of(params, port.frames));
        for &c in chunks {
            for &code in codes {
                for level in levels.clone() {
                    let want = (key, code, level, c);
                    if p.spec.contains(&want) {
                        continue;
                    }
                    // 新しい元から：変わった区間は新しい元ほど狭いので、掛かったら古い元も掛かる
                    for (base, dirty) in &l.bases {
                        if *base == key {
                            continue;
                        }
                        if dirty.touches(c, pad) {
                            break;
                        }
                        if let Some(bytes) = p.spec.get(&(*base, code, level, c)) {
                            p.spec.put(want, bytes);
                            break;
                        }
                    }
                }
            }
        }
    }

    /// 文書の出力のポートでタイルを作った：そのキーを部分の作り直しの新しい元にする（前の元は [`MAX_BASES`] まで残し、要求した
    /// チャンクの外の列はそこからコピーする）。
    pub(super) fn rebase_lineage(st: &mut State, port: &Port) {
        if port.node.is_some() {
            return;
        }
        if let Some(l) = st
            .audio
            .as_mut()
            .and_then(|a| a.spec.lineage.as_mut())
            .filter(|l| l.cur == port.key)
        {
            l.bases.retain(|(k, _)| *k != port.key);
            l.bases.insert(0, (port.key, Dirty::Spans(Vec::new())));
            l.bases.truncate(MAX_BASES);
        }
    }

    /// ポートのチャンク [c0, c1) のタイルを作って公開のストアに入れ、チャンクの要約を保持する。
    #[allow(clippy::too_many_arguments)]
    fn build_tiles(
        &self,
        st: &mut State,
        plan: &Plan,
        shown: &PartialValue,
        port: &Port,
        params: &SpecParams,
        chan: SpecChannel,
        c0: u64,
        c1: u64,
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        let (a, b) = params.needed_span(c0, c1, port.frames);
        let planes = self.port_samples(st, plan, Some(shown), port, a, b, mon)?;
        let input = SpecInput {
            start: a,
            len: port.frames,
            planes: &planes,
        };
        let chunks = self
            .runtime
            .preview(|_| params.chunks(&input, chan, c0, c1, mon))?;
        self.keep_chunks(st, params, chan, port, &chunks, Some(0..1));
        Ok(())
    }

    /// ポートのサンプルの区間 [a, b)（チャンネル × 区間）：文書の出力は [`Self::output_samples`]、ノードのポートは区間で流す
    /// （`Engine::stream_node_port`。ポートに届く申告した解析が手元になければ `Unsupported`。読みはソースの LRU に入れない）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn port_samples(
        &self,
        st: &mut State,
        plan: &Plan,
        shown: Option<&PartialValue>,
        port: &Port,
        a: u64,
        b: u64,
        mon: &dyn Monitor,
    ) -> Result<Vec<Vec<f32>>, EngineError> {
        let (Some(node), Some(port_ref)) = (port.node, port.port_ref) else {
            return self.output_samples(st, plan, shown, a, b, mon);
        };
        let len = usize::try_from(b.saturating_sub(a))
            .map_err(|_| EngineError::Limit("スペクトルの区間が長すぎます".into()))?;
        if len == 0 {
            return Ok(vec![Vec::new(); usize::from(port.channels)]);
        }
        let spec = EstimateSpec::new(0)
            .all_inputs(plan, Source::Held)
            .port_area(port_ref, Area::span(a, b));
        let admitted =
            self.runtime
                .admit_preview(plan, spec, &st.inputs, &mut st.cache, &mut st.lease);
        if let Err(e) = admitted {
            settle(st);
            return Err(EngineError::Limit(format!("スペクトルの区間の確保：{e}")));
        }
        // 受け手の区間は確保のあとに作る（一時の作業領域 `WORK_BYTES` の内）
        let planes = vec![vec![0f32; len]; usize::from(port.channels)];
        let mut sink = Collect { start: a, planes };
        let spans = Spans::one(a, b);
        let side = PortSide::from(port.side);
        let (inputs, cache) = (&st.inputs, &mut st.cache);
        let r = self.runtime.preview(|e| {
            read_through(|| {
                e.stream_node_port(
                    plan,
                    inputs,
                    cache,
                    node,
                    side,
                    Some(&spans),
                    &mut sink,
                    mon,
                )
            })
        });
        settle(st);
        r?;
        Ok(sink.planes)
    }

    /// 作ったチャンクの要約を保持し、`levels` のレベルの列を公開のストアに入れる（None は入れない）。
    pub(super) fn keep_chunks(
        &self,
        st: &mut State,
        params: &SpecParams,
        chan: SpecChannel,
        port: &Port,
        chunks: &[SpecChunk],
        levels: Option<std::ops::Range<u8>>,
    ) {
        let (key, code) = (port.key, chan_code(chan));
        if let Some(levels) = levels {
            let mut p = self.lock_published();
            p.spec.note_port(key, PortMeta::of(params, port.frames));
            for c in chunks {
                for level in levels.clone() {
                    if let Some(cols) = level_columns(c, level) {
                        p.spec
                            .put((key, code, level, c.chunk), Arc::new(cols.to_vec()));
                    }
                }
            }
        }
        if let Some(a) = st.audio.as_mut() {
            for c in chunks {
                a.spec
                    .summaries
                    .put((key, code, c.chunk), Arc::new(Summary::of(c)));
            }
        }
    }

    /// 出力のサンプルの区間 [a, b)（チャンネル × 区間）：`shown`（公開した表示の値）が覆っていればそこから、なければ出力を
    /// 区間で流す（読みはソースの LRU に入れない）。
    pub(super) fn output_samples(
        &self,
        st: &mut State,
        plan: &Plan,
        shown: Option<&PartialValue>,
        a: u64,
        b: u64,
        mon: &dyn Monitor,
    ) -> Result<Vec<Vec<f32>>, EngineError> {
        let full = plan
            .output_shapes()
            .into_iter()
            .find(|(o, _)| *o == st.output)
            .map(|(_, s)| s)
            .ok_or_else(|| EngineError::Internal("文書に出力がありません".into()))?;
        let Some((_, channels, _)) = audio_shape(&full) else {
            return Err(EngineError::Internal("出力が音声ではありません".into()));
        };
        let len = usize::try_from(b.saturating_sub(a))
            .map_err(|_| EngineError::Limit("スペクトルの区間が長すぎます".into()))?;
        if len == 0 {
            return Ok(vec![Vec::new(); usize::from(channels)]);
        }
        if let Some(shown) = shown.filter(|v| v.shape() == full && v.covers(&Area::span(a, b))) {
            let mut planes = vec![vec![0f32; len]; usize::from(channels)];
            for (ch, plane) in planes.iter_mut().enumerate() {
                shown.audio_read(ch, a, plane)?;
            }
            return Ok(planes);
        }
        // 出力に届く申告した解析が手元になければ流さない（描画の中のストリーミング求解で、ロックの中で入力の全体を流すため。ノードの
        // ポートの `stream_node_port` と同じ守り）
        let missing = self
            .runtime
            .preview(|e| e.missing_solves(plan, &st.inputs, &st.cache, st.output))?;
        if missing.unstreamable || !missing.tasks.is_empty() {
            return Err(EngineError::Unsupported(
                "出力を描くのに要る解析がまだ解けていません".into(),
            ));
        }
        let spec = EstimateSpec::new(0)
            .all_inputs(plan, Source::Held)
            .area(st.output, Area::span(a, b));
        let admitted =
            self.runtime
                .admit_preview(plan, spec, &st.inputs, &mut st.cache, &mut st.lease);
        if let Err(e) = admitted {
            settle(st);
            return Err(EngineError::Limit(format!("スペクトルの区間の確保：{e}")));
        }
        // 受け手の区間は確保のあとに作る（一時の作業領域 `WORK_BYTES` の内）
        let planes = vec![vec![0f32; len]; usize::from(channels)];
        let mut sink = Collect { start: a, planes };
        let mut spans = Spans::new();
        spans.push(a, b);
        let (inputs, cache, output) = (&st.inputs, &mut st.cache, st.output);
        let r = self.runtime.preview(|e| {
            read_through(|| {
                e.stream_audio(plan, inputs, cache, output, Some(&spans), &mut sink, mon)
            })
        });
        settle(st);
        r?;
        Ok(sink.planes)
    }

    /// 公開のストアのレベル `level` のタイル `tile`（配信用。まとめるチャンクが 1 つでもなければ None）。
    pub fn published_spec(
        &self,
        key: &[u8; 16],
        chan: SpecChannel,
        level: u8,
        tile: u64,
    ) -> Option<Vec<u8>> {
        self.lock_published()
            .spec
            .tile(key, chan_code(chan), level, tile)
    }
}

/// 配信（`/edit/{s}/spec/{key}/{ch}/{レベル}/{番号}`）：公開したチャンクの列をまとめたタイルのバイト列。
pub fn serve_spec(
    engine: &crate::edit::EngineServices,
    session: &str,
    key: &str,
    channel: &str,
    level: u8,
    tile: u64,
) -> Result<Vec<u8>, super::super::tile::TileError> {
    use super::super::tile::TileError;
    let editor = engine
        .editor_for(session)
        .ok_or_else(|| TileError::NotFound(format!("エディタ {session}")))?;
    let key = parse_key_hex(key).ok_or_else(|| TileError::NotFound(format!("キー {key}")))?;
    let chan = parse_chan_token(channel)
        .ok_or_else(|| TileError::NotFound(format!("チャンネル {channel}")))?;
    editor
        .published_spec(&key, chan, level, tile)
        .ok_or_else(|| TileError::NotFound(format!("スペクトルのタイル {level}/{tile}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// チャンネルの綴りと符号・キーの 16 進は往復する。読めない綴りは拒否する。
    #[test]
    fn tokens_round_trip() {
        for c in [
            SpecChannel::Index(0),
            SpecChannel::Index(1),
            SpecChannel::Index(17),
            SpecChannel::Mid,
            SpecChannel::Side,
            SpecChannel::Sum,
        ] {
            assert_eq!(parse_chan_token(&chan_token(c)), Some(c));
        }
        for bad in ["", "01", "x", "65533", "-1", "M", "sums"] {
            assert_eq!(parse_chan_token(bad), None, "{bad}");
        }
        let key: [u8; 16] = core::array::from_fn(|i| (i * 17) as u8);
        assert_eq!(parse_key_hex(&key_hex(&key)), Some(key));
        assert_eq!(parse_key_hex("00"), None);
        assert_eq!(parse_key_hex(&"G".repeat(32)), None);
        assert_eq!(parse_key_hex(&"A".repeat(32)), None, "大文字は読まない");
    }

    /// ストアは上限を超えたら古い順に追い出し、引くと新しくなる。
    #[test]
    fn store_is_an_lru() {
        let mut s = SpecStore::default();
        let tile = |n: usize| Arc::new(vec![0u8; n]);
        let big = (SPEC_STORE_BYTES / 4 - ENTRY_OVERHEAD) as usize;
        for c in 0..4 {
            s.put(([0; 16], 0, 0, c), tile(big));
        }
        assert_eq!(s.bytes(), SPEC_STORE_BYTES);
        assert!(s.get(&([0; 16], 0, 0, 0)).is_some());
        s.put(([0; 16], 0, 0, 9), tile(big));
        assert!(s.contains(&([0; 16], 0, 0, 0)), "引いたものは残る");
        assert!(
            !s.contains(&([0; 16], 0, 0, 1)),
            "いちばん古いものを追い出す"
        );
        assert!(s.bytes() <= SPEC_STORE_BYTES);
    }

    /// タイルの並びは共有のベクタ（`tests/vectors/edit/spec_tile.json`）と同じ。
    #[test]
    fn tiles_match_the_shared_vector() {
        let raw = include_str!("../../../../tests/vectors/edit/spec_tile.json");
        let v: serde_json::Value = serde_json::from_str(raw).unwrap();
        let tiles = v["tiles"].as_array().unwrap();
        assert_eq!(tiles.len(), 3);
        for t in tiles {
            let n = |k: &str| t[k].as_u64().unwrap();
            let p = SpecParams::for_rate(n("rate") as u32).unwrap();
            assert_eq!((p.n() as u64, p.hop() as u64), (n("n"), n("hop")));
            assert_eq!(p.bands().len() as u64, n("bands"));
            let chan = parse_chan_token(t["token"].as_str().unwrap()).unwrap();
            assert_eq!(u64::from(chan_code(chan)), n("channel"));
            let frames = n("frames") as usize;
            let chunk = SpecChunk {
                chunk: n("chunk"),
                first_frame: n("firstFrame"),
                frames: frames as u32,
                data: (0..frames * p.bands().len())
                    .map(|i| ((i * 37 + 11) % 256) as u8)
                    .collect(),
                sum: Vec::new(),
                max: Vec::new(),
                levels: Vec::new(),
            };
            assert_eq!(n("firstFrame"), n("chunk") * p.frames_per_chunk());
            assert_eq!(
                crate::library::hex(&tile_bytes(&p, chan, &chunk)),
                t["hex"].as_str().unwrap()
            );
        }
    }

    /// レベルつきのタイルは、ストアのチャンクの列をまとめたもので、共有のベクタ（`tests/vectors/edit/spec_tile_levels.json`。
    /// フロントの読み取り側と照合する）と同じ。まとめるチャンクが 1 つでも欠けていれば、レベルの外・長さの外・形を知らないポートは None。
    #[test]
    fn level_tiles_match_the_shared_vector() {
        let raw = include_str!("../../../../tests/vectors/edit/spec_tile_levels.json");
        let v: serde_json::Value = serde_json::from_str(raw).unwrap();
        let tiles = v["tiles"].as_array().unwrap();
        assert_eq!(tiles.len(), 4);
        for t in tiles {
            let n = |k: &str| t[k].as_u64().unwrap();
            let rate = n("rate") as u32;
            let p = SpecParams::for_rate(rate).unwrap();
            assert_eq!((p.n() as u64, p.hop() as u64), (n("n"), n("hop")));
            assert_eq!(p.bands().len() as u64, n("bands"));
            let level = n("level") as u8;
            assert_eq!(p.level_frames(level), Some(n("perColumn")));
            let chan = parse_chan_token(t["token"].as_str().unwrap()).unwrap();
            let code = chan_code(chan);
            assert_eq!(u64::from(code), n("channel"));
            let meta = PortMeta {
                rate,
                n: p.n() as u32,
                hop: p.hop() as u32,
                bands: p.bands().len() as u16,
                frames: n("frames"),
            };
            let per = p.frames_per_chunk();
            let f = n("perColumn");
            let key = [7u8; 16];
            let mut store = SpecStore::default();
            assert_eq!(store.tile(&key, code, level, n("tile")), None);
            store.note_port(key, meta);
            let (c0, c1) = tile_chunks(&meta, level, n("tile")).unwrap();
            assert_eq!(
                [c0, c1],
                [
                    t["chunks"][0].as_u64().unwrap(),
                    t["chunks"][1].as_u64().unwrap()
                ]
            );
            let bands = p.bands().len() as u64;
            let cols_of = |c: u64| (meta.frames - c * per).min(per).div_ceil(f);
            for c in c0..c1 {
                let data: Vec<u8> = (0..cols_of(c))
                    .flat_map(|i| {
                        (0..bands).map(move |k| ((c * 101 + i * 37 + k * 11 + 5) % 256) as u8)
                    })
                    .collect();
                store.put((key, code, level, c), Arc::new(data));
            }
            let bytes = store.tile(&key, code, level, n("tile")).unwrap();
            assert_eq!(crate::library::hex(&bytes), t["hex"].as_str().unwrap());
            // ほかのレベル・チャンネル・長さの外・レベルの外はない
            assert_eq!(store.tile(&key, code, level + 1, n("tile")), None);
            assert_eq!(store.tile(&key, code ^ 1, level, n("tile")), None);
            assert_eq!(store.tile(&key, code, level, meta.chunks()), None);
            assert_eq!(store.tile(&key, code, p.levels(), 0), None);
            // 1 つ欠けると None
            store.tiles.remove(&(key, code, level, c1 - 1));
            assert_eq!(store.tile(&key, code, level, n("tile")), None);
        }
    }

    /// 帯域の端は共有のベクタ（`tests/vectors/edit/spec_bands.json`。フロントの帯域の表と照合する）と同じ。
    #[test]
    fn bands_match_the_shared_vector() {
        let raw = include_str!("../../../../tests/vectors/edit/spec_bands.json");
        let v: serde_json::Value = serde_json::from_str(raw).unwrap();
        let rates = v["rates"].as_array().unwrap();
        assert_eq!(rates.len(), 3);
        for r in rates {
            let rate = r["rate"].as_u64().unwrap() as u32;
            let p = SpecParams::for_rate(rate).unwrap();
            assert_eq!(p.n() as u64, r["n"].as_u64().unwrap());
            assert_eq!(p.hop() as u64, r["hop"].as_u64().unwrap());
            let want = r["bands"].as_array().unwrap();
            assert_eq!(p.bands().len(), want.len(), "{rate}");
            for (b, w) in p.bands().iter().zip(want) {
                assert_eq!(b.lo.to_bits(), w[0].as_f64().unwrap().to_bits(), "{rate}");
                assert_eq!(b.hi.to_bits(), w[1].as_f64().unwrap().to_bits(), "{rate}");
                assert_eq!(b.long, w[2].as_bool().unwrap(), "{rate}");
            }
        }
    }

    /// 要求した区間のチャンクは要求の順に重ねずに、長さで切る。半開区間にまとめる。
    #[test]
    fn chunks_and_runs() {
        let c = AUDIO_CHUNK as u64;
        assert_eq!(
            wanted_chunks(
                &[(3 * c + 5, 4 * c + 1), (0, 1), (3 * c, 3 * c + 9)],
                10 * c
            ),
            vec![3, 4, 0]
        );
        assert_eq!(wanted_chunks(&[(9 * c, 20 * c)], 10 * c), vec![9]);
        assert_eq!(runs(vec![4, 0, 3, 1, 9]), vec![(0, 2), (3, 5), (9, 10)]);
    }
}
