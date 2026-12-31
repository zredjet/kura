//! メモリの見積もりと予算の照合（docs/editing.md §12。NFR-17・E25。段 10）。
//!
//! - 見積もり（[`Engine::estimate`]）は描かずに、計画と入力の形（ヘッダから読んだもの）と、読み方・書き方の指定から求める
//!   純粋な関数。デコードの前に呼べる（一括は、読む前に予算を確保する）。
//! - 段ごとの量（その段で生きている値と作業領域の最大）：
//!   - 読む：読み終えた入力 ＋ 読んでいる入力の値 ＋ max(デコーダの作業領域（[`Decoder::work_bytes`]。ファイルの長さを
//!     渡したら [`Decoder::file_work_bytes`]）, 読み取りの記録のダイジェストのバンド)。
//!   - 描く：入力 ＋ 生きている途中の値（最後の利用側のあとで落ちる。`release_schedule`）＋ 今のノードの出力 ＋ 作業領域
//!     （[`crate::op::Op::work_bytes`] の `Work::total(並列の数)`。持ち上げたノードはフレームの形で求める）＋ 申告した解析の
//!     結果。出力の量子化した値とダイジェストのバンドもここで数える。
//!   - 書く：入力 ＋ 出力 ＋ エンコーダの作業領域（[`Encoder::work_bytes`]）＋ 書いたバイト列（`CodecSet::encode_bytes` の
//!     `Vec`。値の 1 倍までとみなす）。
//! - ピーク ＝ max(読む, 描く ＋ 読む持ち越し, 書く ＋ 読む持ち越し ＋ 描く持ち越し)。段の中で返した領域はその段で使い回すが、
//!   段をまたぐと使い回さずにプロセスに残るとみなす。読む持ち越しは読む段の作業領域（値を除く）の和、描く持ち越しは描く段の
//!   最大から描き終えて残る値を引いた量。macOS のアロケータは返した大きな領域を手元に置き（large cache）、ほかの大きさ・ほかの
//!   スレッドの確保には使い回さない。24MP のプログレッシブの JPEG を読んで回して縮めて書く通し（3 スレッド）で、読む作業領域
//!   211 MiB のうち約 206 MiB が描く間も残り（`MallocLargeCache=0` で起こすと残らない）、描く段で返した途中の値も書く間に
//!   残った。docs/editing.md §12.10 の表の通しで、段の最大だけで見積もると 7 行のうち 4 行で実測が見積もりを
//!   27〜54% 上回り、この式では実測の 1.09〜1.43 倍になった（形からは見分けられないベースラインの JPEG の行は 1.97 倍）。
//! - 外したノードと、入力をそのまま返す出力は、元と同じ実体として数え直さない。キャッシュにヒットするノードは描かないので 0
//!   （値はキャッシュが数え、[`CacheLease`] が予算で覆う）。そのほかは共有を見ずに新しい値として数える（多めに見積もる側）。
//! - 数えないもの：タイル・ブロック 1 つぶんの一時の領域、スレッドのスタック、計画・文書・セッションの履歴（予算の外。
//!   履歴は `session::HistoryLimits` で別に抑える）。
//!
//! 予算の照合（[`Engine::admit`]・[`Engine::admit_cached`]）：見積もりのピークが予算の全体を超える計画は、何も確保せずに
//! `Limit`（操作は 1 つも動かない）。一括は確保できるまで待つ（中止できる）。エディタ（対話）は待たない：足りなければ
//! キャッシュの固定していないものを追い出してもう一度、それでも足りなければ `Limit`（追い出した値は戻らないが、キャッシュの
//! 上限と確保は元のまま）。確保は待つことがあるので、スレッドプールの外（ジョブのスレッド・プレビューの輪のスレッド）で行い、
//! 描き終えるまで持つ。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::cache::{FingerprintedInput, NodeCache, analysis_fingerprint, needed_for_outputs};
use super::{Engine, Plan, PlannedNode};
use crate::budget::{Class, Lease, MemoryBudget};
use crate::codec::{CodecSet, Decoder, Encoder};
use crate::digest::Digest;
use crate::doc::{InputId, NodeId, OutputId, PortRef};
use crate::error::EngineError;
use crate::monitor::Monitor;
use crate::shape::Shape;
use crate::value::raster::DIGEST_BAND_BYTES;

/// 入力の値をどこから得るか（見積もりでの数え方）。
#[derive(Clone, Copy)]
pub enum Source<'a> {
    /// 呼び出し側が予算の外で数えている値（エディタの入力は `NodeCache::register_external` で数え、[`CacheLease`] が覆う）。
    /// 見積もりに入れない。
    Held,
    /// メモリにある値（合成・テスト）。値だけ数える。
    Memory,
    /// 形式 `format` から読む（その形式を読むデコーダの作業領域の最大。[`CodecSet::decode_work_bytes`]）。
    Decode {
        codecs: &'a CodecSet,
        format: &'a str,
    },
    /// 決まったデコーダで読む（記録した識別子で作り直すとき）。
    Decoder {
        decoder: &'a dyn Decoder,
        format: &'a str,
    },
    /// 遅延の値（チャンクはソースの参照。M13 段 3）：値は数えず、ソースの LRU の上限 `resident` を読む段・描く段・書く段のどれにも
    /// 足す（読む段の作業領域は 0。保存は貸りた入力でも自分で数える）。
    Lazy { resident: u64 },
}

impl std::fmt::Debug for Source<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Held => write!(f, "Held"),
            Self::Memory => write!(f, "Memory"),
            Self::Decode { format, .. } => write!(f, "Decode({format})"),
            Self::Decoder { decoder, format } => write!(f, "Decoder({}, {format})", decoder.id()),
            Self::Lazy { resident } => write!(f, "Lazy({resident})"),
        }
    }
}

/// 出力の書き出し（見積もりでの数え方）。
#[derive(Clone, Copy)]
pub enum Sink<'a> {
    /// 形式 `format`・設定 `opts` で書く（[`CodecSet::encoder`] が選ぶエンコーダ）。
    Encode {
        codecs: &'a CodecSet,
        format: &'a str,
        opts: &'a serde_json::Value,
    },
    /// 決まったエンコーダで書く（書き出しの記録の識別子で書き直すとき）。
    Encoder {
        encoder: &'a dyn Encoder,
        format: &'a str,
        opts: &'a serde_json::Value,
    },
}

impl std::fmt::Debug for Sink<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Encode { format, .. } => write!(f, "Encode({format})"),
            Self::Encoder {
                encoder, format, ..
            } => write!(f, "Encoder({}, {format})", encoder.id()),
        }
    }
}

/// 見積もりの条件：入力をどう得るか・出力をどう書くか・並列の数。
#[derive(Debug, Clone, Default)]
pub struct EstimateSpec<'a> {
    /// 入力ごとの来し方。書いていない入力は [`Source::Memory`]（値だけ数える）。
    pub inputs: BTreeMap<InputId, Source<'a>>,
    /// 読む入力のファイルの長さ（バイト。分かるものだけ）。読む段の作業領域を [`Decoder::file_work_bytes`] で求める
    /// （ファイル全体を読んで持つデコーダが長さを足す）。読まない入力では使わない。
    pub lens: BTreeMap<InputId, u64>,
    /// 同一ファイルを共有して 1 パスまたは共有で読む入力の明示グループ ID（M22 段 3。docs/editing.md §22.4）。
    /// 同じグループに属する複数入力（例：100 レイヤー PSD の複数 `Primary` スロット、同一 `Fixed` ブロブ参照）では
    /// ファイル長さ `lens` をグループ全体で 1 回だけ計上する。未指定の入力は計画上の `InputRole`（`Primary` / `Fixed(hash)`）で自動グループ化する。
    pub file_groups: BTreeMap<InputId, u64>,
    /// 出力ごとの書き出し。書いていない出力は書き出さない。
    pub outputs: BTreeMap<OutputId, Sink<'a>>,
    /// 同時に動く並列の処理の数（描くプールのスレッドの数。`Work::total` に渡す）。0 は 1 とみなす。
    pub tasks: u64,
    /// 出力のダイジェストを取るか（バンドの作業領域を数える。保存・一括・照合）。
    pub digests: bool,
    /// 範囲の描画（`Engine::render_area`・表示の経路・音声のストリームの窓）の見積もり：出力と範囲（M13 段 1）。None は全体の描画。
    /// 範囲を持つ音声のノードは描くチャンクの範囲だけ、要らないノードは 0、ストリーミング求解は入力の窓 1 つを流す量と解析の結果を数える
    /// （画像は全体のまま。保守的）。
    pub area: Option<(OutputId, crate::render::region::Area)>,
    /// ストリーム（`Engine::stream_audio` の全体）の見積もり：出力の窓（`STREAM_CHUNKS` チャンク）1 つを描く間のピークを、どの窓を
    /// 描いても超えないように数える（M13 段 1 の検証後の修正。窓 0 の区間だけの見積もりは、窓ごとの最大ではない）。`area` より
    /// 先に見る。その出力を書き出すなら（`outputs`）、ストリーミングで書く量で数える（M13 段 3：窓の出力 ＋ エンコーダの
    /// `Encoder::stream_work_bytes` ＋ 値のダイジェストの作業領域 ＋ 遅延の入力の `resident`。書いたバイト列は持たない）。
    pub stream: Option<OutputId>,
    /// ポートの範囲（ストリーミング求解の処理 `PresolveJob` が、申告したノードの入力のポートを区切りで流す窓。M17 段 3）の見積もり：
    /// ポートがノードなら、そのノードを `area` だけ描く量（範囲の描画と同じ数え方）、＋ 渡す窓のコピー（区間 × チャンネル ×
    /// 4）。`area`・`stream` より先に見て、出力は数えない。
    pub port_area: Option<(PortRef, crate::render::region::Area)>,
    /// 表示だけの系列の範囲（`Engine::stream_node_series` の窓。M18 段 1）の見積もり：ノードを `area` だけ描く量（キャッシュに
    /// ヒットしても数える。系列のストリームはノードのカーネルをいつも作るため）＋ 系列の平面（区間 × 申告した系列の数（`Op::series_layout`。
    /// M18 段 5）× 4 の 2 倍：チャンクごとに描いたものと、つないだ平面）。系列を描く間はノードの入力の窓の値も持っているので、
    /// ノードを描く間の量（入力の値・表・作業領域 ＋ 出力の値の使用量）に平面を足したものと、ノードの入力を落としたあとの量の
    /// 大きいほうを取る。`port_area`・`area`・`stream` より先に見て、出力は数えない。
    pub series: Option<(NodeId, crate::render::region::Area)>,
    /// 系列のストリームに添える平面（[`crate::render::series::SeriesExtras`]。M18 段 5）：入力は窓のコピー（区間 × 入力の
    /// チャンネル × 4）、出力は系列と同じく描いたものとつないだもの（区間 × 出力のチャンネル × 4 の 2 倍）を足す。
    pub series_extras: crate::render::series::SeriesExtras,
}

impl<'a> EstimateSpec<'a> {
    /// ポート `port` の値を `area` だけ描いて流す見積もりにする（[`EstimateSpec::port_area`]。M17 段 3）。
    pub fn port_area(mut self, port: PortRef, area: crate::render::region::Area) -> Self {
        self.port_area = Some((port, area));
        self
    }

    /// ノード `node` の表示だけの系列を `area` だけ描いて流す見積もりにする（[`EstimateSpec::series`]。M18 段 1）。
    pub fn series_area(mut self, node: NodeId, area: crate::render::region::Area) -> Self {
        self.series = Some((node, area));
        self
    }

    /// 系列のストリームに添える平面（[`EstimateSpec::series_extras`]。M18 段 5）。
    pub fn series_extras(mut self, extras: crate::render::series::SeriesExtras) -> Self {
        self.series_extras = extras;
        self
    }

    /// 描くだけの見積もり（入力はメモリにあって数える・書き出さない・ダイジェストを取らない）。`tasks` は並列の数。
    pub fn new(tasks: u64) -> Self {
        Self {
            tasks,
            ..Self::default()
        }
    }

    /// 入力 `id` の来し方を決める。
    pub fn input(mut self, id: InputId, src: Source<'a>) -> Self {
        self.inputs.insert(id, src);
        self
    }

    /// 入力 `id` を読むファイルの長さを決める（[`Source::Decode`]・[`Source::Decoder`] のときに使う）。
    pub fn input_len(mut self, id: InputId, len: u64) -> Self {
        self.lens.insert(id, len);
        self
    }

    /// 入力 `id` が属するファイル実体グループを明示する（同じ `group` の複数入力は `file_len` を 1 回だけ計上する。M22 段 3）。
    /// アンカーファイルと元ファイルが別ファイルに分かれる経路などで、物理パス単位にグループを分けたい呼び出し側が使う。
    pub fn input_file_group(mut self, id: InputId, group: u64) -> Self {
        self.file_groups.insert(id, group);
        self
    }

    /// 計画のすべての入力の来し方を `src` にする（エディタは [`Source::Held`]）。
    pub fn all_inputs(mut self, plan: &Plan, src: Source<'a>) -> Self {
        for id in plan.inputs.keys() {
            self.inputs.insert(*id, src);
        }
        self
    }

    /// 出力 `id` を書き出す。
    pub fn output(mut self, id: OutputId, sink: Sink<'a>) -> Self {
        self.outputs.insert(id, sink);
        self
    }

    /// 出力のダイジェストを取るかを決める。
    pub fn digests(mut self, on: bool) -> Self {
        self.digests = on;
        self
    }

    /// 並列の数を決める。
    pub fn tasks(mut self, tasks: u64) -> Self {
        self.tasks = tasks;
        self
    }

    /// 出力 `output` の範囲 `area` だけを描く見積もりにする（範囲の描画・表示の経路）。音声のストリームの前の確保は
    /// [`EstimateSpec::stream`] を使う。
    pub fn area(mut self, output: OutputId, area: crate::render::region::Area) -> Self {
        self.area = Some((output, area));
        self
    }

    /// 出力 `output` を流す（`Engine::stream_audio` で全体を窓ごとに描く）見積もりにする：窓 1 つを描く間のピークを、どの窓
    /// でも超えないように数える（窓が 3 つまでなら全部の窓、ほかは窓 0・最後の窓と、間の窓を覆う窓 1 の広げた数え方の
    /// 最大。`render/estimate.rs` の `stream_windows_bound`）。
    pub fn stream(mut self, output: OutputId) -> Self {
        self.stream = Some(output);
        self
    }
}

/// ノード 1 つの見積もり。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeEstimate {
    /// ノード。
    pub id: NodeId,
    /// 新しく作る値のバイト数（外したノード・キャッシュにヒットするノードは 0）。
    pub value: u64,
    /// 作業領域（`Work::total(並列の数)` ＋ 申告した解析の結果）。
    pub work: u64,
    /// キャッシュにヒットする（描かない）。
    pub hit: bool,
    /// このノードを描いている間の量（生きている値 ＋ 出力 ＋ 作業領域）。
    pub at: u64,
}

/// 計画を描く（読む・書く）間のメモリの見積もり（バイト）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryEstimate {
    /// ピーク：max(読む, 描く ＋ 読む持ち越し, 書く ＋ 読む持ち越し ＋ 描く持ち越し)。予算に照合する量。
    pub peak: u64,
    /// 読む間の最大（読まなければ 0）。
    pub decode: u64,
    /// 描く間の最大（出力の量子化・ダイジェストを含む。持ち越しを含まない）。
    pub render: u64,
    /// 書く間の最大（書かなければ 0。持ち越しを含まない）。
    pub encode: u64,
    /// 読む持ち越し：読む段の作業領域（値を除く）の和。読み終えて返しても、描く・書く間プロセスに残るとみなす量。
    pub carried_decode: u64,
    /// 描く持ち越し：描く段の最大から、描き終えて残る値（`retained`）を引いた量。書く間もプロセスに残るとみなす
    /// （書かなければ数えない）。
    pub carried_render: u64,
    /// 描き終えたあとも残る値（入力 ＋ 出力。[`Source::Held`] の入力とキャッシュにヒットした値は除く）。
    pub retained: u64,
    /// ノードごと（計画の順）。
    pub nodes: Vec<NodeEstimate>,
    /// ストリーミングで書くときに出力を全体で流す回数（`Encoder::stream_passes`。進捗の重み。ストリーミングで書かなければ 0。M13 段 3）。
    pub stream_passes: u32,
}

/// 見積もりでキャッシュのヒットを引くためのもの（エディタ）。`inputs` は `render_cached` に渡すのと同じもの。
#[derive(Clone, Copy)]
pub struct CacheProbe<'a> {
    pub cache: &'a NodeCache,
    pub inputs: &'a BTreeMap<InputId, FingerprintedInput>,
}

/// 値の実体の帳簿：実体ごとのバイト数と、指している値の数。外したノード・入力をそのまま返す出力は同じ実体を指す。
#[derive(Default)]
struct Ledger {
    bytes: Vec<u64>,
    refs: Vec<u32>,
    live: u64,
}

impl Ledger {
    /// 新しい実体（生きている）。番号を返す。
    fn add(&mut self, bytes: u64) -> usize {
        self.bytes.push(bytes);
        self.refs.push(1);
        self.live = self.live.saturating_add(bytes);
        self.bytes.len() - 1
    }

    /// 同じ実体を指す値を 1 つ増やす。
    fn share(&mut self, b: usize) {
        if let Some(r) = self.refs.get_mut(b) {
            *r = r.saturating_add(1);
        }
    }

    /// 値を 1 つ落とす（どの値も指さなくなった実体は生きている量から引く）。
    fn release(&mut self, b: usize) {
        if let Some(r) = self.refs.get_mut(b)
            && *r > 0
        {
            *r -= 1;
            if *r == 0 {
                self.live = self.live.saturating_sub(self.bytes[b]);
            }
        }
    }
}

/// ダイジェストのバンドの作業領域（値のダイジェストは行を `DIGEST_BAND_BYTES` までのバンドに詰めて足す。値より大きくはならない）。
fn digest_work(shape: &Shape) -> u64 {
    shape.value_bytes().min(DIGEST_BAND_BYTES as u64)
}

/// 予算の全体を超える見込みのエラー（描く前に拒否する）。
fn over_total(peak: u64, total: u64) -> EngineError {
    EngineError::Limit(format!(
        "メモリの予算を超える見込みです（見積もり {peak} バイト。予算は {total} バイト）"
    ))
}

/// 長さ `frames` の音声を流す窓（`STREAM_CHUNKS` チャンクずつ。`audio::stream::stream_windows` と同じ切り方）の、どれを
/// 描いても見積もりが下回らない窓の候補：（区間, 広げて数えるか）。窓が 3 つまでなら全部の窓をそのまま。4 つ以上なら、窓 0
/// （左端で切れる）と最後の窓（短い・右端で切れる）をそのまま、間の窓（長さが同じ）は窓 1 を、出力のノードのほかの要る区間を
/// 両側へ 1 チャンク広げて数える（間の窓どうしは、要る区間の長さがほぼ同じで、チャンクへの揃い方だけが違う。揃え方の違いは
/// ノードごとに 1 チャンクまでで、広げた区間はそれを覆い、上流へも長い区間として伝わる）。長さ 0 は空の区間 1 つ。
fn stream_windows_bound(frames: u64) -> Vec<(crate::render::region::Area, bool)> {
    use crate::render::region::Area;
    let w = (crate::audio::stream::STREAM_CHUNKS * crate::value::AUDIO_CHUNK) as u64;
    let count = frames.div_ceil(w);
    let span = |k: u64| Area::span(k * w, (k.saturating_add(1) * w).min(frames));
    match count {
        0 => vec![(Area::Empty, false)],
        1..=3 => (0..count).map(|k| (span(k), false)).collect(),
        _ => vec![(span(0), false), (span(1), true), (span(count - 1), false)],
    }
}

/// 1 ノードあたり保持する `Reach::Segments` 副セグメント区間の上限。
const MAX_SECONDARY_SPANS: usize = 256;

/// 副セグメント区間をソート・重複排除し、上限超過時は全クリップ区間 `(0, node_frames)` を分離したうえで
/// 重なり・隣接および最小ギャップの隣接組を統合して `MAX_SECONDARY_SPANS` 以下へ抑える。
fn cap_secondary_spans(spans: &mut Vec<(u64, u64)>, node_frames: u64) {
    spans.sort();
    spans.dedup();
    if spans.len() <= MAX_SECONDARY_SPANS {
        return;
    }
    let full = (0, node_frames);
    let has_full = node_frames > 0 && spans.contains(&full);
    if has_full {
        spans.retain(|&s| s != full);
    }
    let cap = MAX_SECONDARY_SPANS - usize::from(has_full);
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
    for &(lo, hi) in spans.iter() {
        if let Some(last) = merged.last_mut()
            && lo <= last.1
        {
            last.1 = last.1.max(hi);
        } else {
            merged.push((lo, hi));
        }
    }
    while merged.len() > cap && merged.len() > 1 {
        let mut best_i = 0;
        let mut best_gap = u64::MAX;
        for i in 0..merged.len() - 1 {
            let gap = merged[i + 1].0.saturating_sub(merged[i].1);
            if gap < best_gap {
                best_gap = gap;
                best_i = i;
            }
        }
        merged[best_i].1 = merged[best_i].1.max(merged[best_i + 1].1);
        merged.remove(best_i + 1);
    }
    if has_full {
        merged.push(full);
        merged.sort();
        merged.dedup();
    }
    *spans = merged;
}

/// 計画内の `Reach::Segments` の副セグメント（`audio.loop_crossfade` のドナー重ね等）が中央の窓に
/// あっても見積もりが過小にならないよう、該当区間へ掛かる窓も候補に加える。
fn stream_windows_bound_for(
    plan: &Plan,
    target: Option<NodeId>,
    frames: u64,
) -> Result<Vec<(crate::render::region::Area, bool)>, EngineError> {
    use crate::render::region::{Area, Reach};
    let mut windows = stream_windows_bound(frames);
    let Some(target_id) = target else {
        return Ok(windows);
    };
    let w = (crate::audio::stream::STREAM_CHUNKS * crate::value::AUDIO_CHUNK) as u64;
    let count = frames.div_ceil(w);
    if count <= 3 {
        return Ok(windows);
    }
    let shapes = super::area::Shapes::of(plan);
    let mut secondary: BTreeMap<NodeId, Vec<(u64, u64)>> = BTreeMap::new();
    for node in &plan.nodes {
        let Shape::Audio {
            frames: node_frames_dim,
            ..
        } = node.inferred.shape
        else {
            if node.id == target_id {
                break;
            }
            continue;
        };
        let node_frames = node_frames_dim.max();
        let mut spans: Vec<(u64, u64)> = Vec::new();
        if !node.enabled {
            if let Some(PortRef::Node { id }) = node.inputs.first()
                && let Some(prev) = secondary.get(id)
            {
                spans.extend_from_slice(prev);
            }
        } else {
            let in_shapes = shapes.inputs_of(node)?;
            let op_in = super::op_shapes(node, &in_shapes);
            let reach = node.op.audio_reach(node.params.as_ref(), &op_in)?;
            if let Reach::Segments(segs) = &reach {
                for seg in segs.iter().skip(1) {
                    let len = seg.src_end.saturating_sub(seg.src_start);
                    if len > 0 {
                        let lo = seg.dst_start.min(node_frames);
                        let hi = seg.dst_start.saturating_add(len).min(node_frames);
                        if lo < hi {
                            spans.push((lo, hi));
                        }
                    }
                }
            }
            if let Some(PortRef::Node { id }) = node.inputs.first()
                && let Some(prev) = secondary.get(id)
                && let Some(in_shape) = op_in.first()
            {
                for &(a, b) in prev {
                    match &reach {
                        Reach::Aligned {
                            grid,
                            before,
                            lead,
                            after,
                            frames: rf,
                        } => {
                            // 窓の逆像 [a - after, ceil_to(b + lead, grid) + before) のみに制限し、
                            // IIR 等の前方伝播でファイル末尾まで膨らむのを防ぐ。
                            let g = (*grid).max(1);
                            let lo = a.saturating_sub(*after).min(*rf).min(node_frames);
                            let hi = b
                                .saturating_add(*lead)
                                .div_ceil(g)
                                .saturating_mul(g)
                                .saturating_add(*before)
                                .min(*rf)
                                .min(node_frames);
                            if lo < hi {
                                spans.push((lo, hi));
                            }
                        }
                        _ => {
                            let mapped = reach.forward_in(&Area::span(a, b), in_shape);
                            match mapped {
                                Area::Samples(ms) => {
                                    for &(ma, mb) in ms.spans() {
                                        let lo = ma.min(node_frames);
                                        let hi = mb.min(node_frames);
                                        if lo < hi {
                                            spans.push((lo, hi));
                                        }
                                    }
                                }
                                Area::All if node_frames > 0 => spans.push((0, node_frames)),
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        if !spans.is_empty() {
            cap_secondary_spans(&mut spans, node_frames);
            secondary.insert(node.id, spans);
        }
        if node.id == target_id {
            break;
        }
    }
    let Some(target_spans) = secondary.get(&target_id) else {
        return Ok(windows);
    };
    let mut seen: BTreeSet<u64> = [0, 1, count - 1].into_iter().collect();
    let span = |k: u64| Area::span(k * w, (k.saturating_add(1) * w).min(frames));
    let mut add_span = |a: u64, b: u64| {
        let a = a.min(frames);
        let b = b.min(frames);
        if a >= b {
            return;
        }
        let k0 = (a / w).min(count - 1);
        let k_end = ((b - 1) / w).min(count - 1);
        for k in [k0, (k0 + 1).min(k_end), k_end] {
            if seen.insert(k) {
                windows.push((span(k), k > 0 && k + 1 < count));
            }
        }
    };
    for &(a, b) in target_spans {
        add_span(a, b);
    }
    Ok(windows)
}

/// 範囲の描画の量（[`Engine::estimate`] の `EstimateSpec::area`）。
#[derive(Default)]
struct RegionCost {
    /// 描くノード（要る範囲があり、キャッシュにヒットしないもの）。ほかは 0。
    drawn: BTreeSet<NodeId>,
    /// 範囲を持つ音声のノードの値の量（ほかは全体の値）。
    bytes: BTreeMap<NodeId, u64>,
    /// ストリーミング求解の量（入力のポートを窓で描いて流す間の最大 ＋ 解析の結果。カーネルで描く間の量との大きいほうを数える）。
    presolve: BTreeMap<NodeId, u64>,
    /// 描いたノードが解いて、描画の終わりまで持つ解析の結果（範囲の描画の中の表 `Presolved` が持つ。M17 段 1）：このノードの
    /// 申告の結果と、そのストリーミング求解の中で解いた上流の結果（入れ子）。`render_stage` はキーごとに 1 度だけ数え、このノードを
    /// 描いたあとの段に足し続ける（上流の結果は、このノードを描く間にも生きている）。
    held: BTreeMap<NodeId, Held>,
    /// ストリーミング求解の量（`presolve`）に結果を入れた申告のキー（このノードのもの）。呼び出し側の帳簿が先に数えてあれば、その範囲だけを
    /// ストリーミング求解の量から引く。
    presolve_keys: BTreeMap<NodeId, Vec<(NodeId, usize)>>,
}

/// 描画の終わりまで持つ解析の結果：（解析するノード, 申告の番号）→ 結果の見積もりのバイト数。同じ表は同じキーになるので、
/// 入れ子のストリーミング求解で何度出てきても 1 度だけ数える（M17 段 1）。
type Held = BTreeMap<(NodeId, usize), u64>;

/// ストリーミング求解の見積もりのキャッシュ（上流のポートのノード, 長さ, すでに解いてあるキー）→（窓を描いて流す間の最大, その中で解いて
/// 持つ結果）。ストリーミング求解は上流のポートの全体を流すので、外の窓によらない。入れ子のチェーンで同じポートを何度も数えないようにする
/// （k 段で 3^k 回にならない。M17 段 1）。
type PresolveMemo = BTreeMap<(NodeId, u64, Vec<(NodeId, usize)>), (u64, Held)>;

/// キャッシュにヒットするもの（描かないノード・量子化した出力の番号・キャッシュにある申告解析）。
#[derive(Default)]
struct Hits {
    nodes: BTreeSet<NodeId>,
    outputs: BTreeSet<usize>,
    analyses: BTreeSet<(NodeId, usize)>,
}

impl Engine {
    /// 計画を描く（読む・書く）間のメモリの見積もり（描かない）。入力の形は計画のもの（ヘッダから読んだ形で compile して
    /// おけば、読む前に見積もれる）。`cache` を渡すと、ヒットするノード（`render_cached` が描かないもの）を引く。
    pub fn estimate(
        &self,
        plan: &Plan,
        spec: &EstimateSpec<'_>,
        cache: Option<CacheProbe<'_>>,
    ) -> Result<MemoryEstimate, EngineError> {
        if spec.port_area.is_some() || spec.series.is_some() {
            return self.estimate_with(plan, spec, cache, false, None);
        }
        let Some(out) = spec.stream else {
            return self.estimate_with(plan, spec, cache, false, None);
        };
        // ストリーム：どの窓を描いても超えない見積もり（窓の候補ごとの見積もりの、ピークの最大）
        let (from, frames) = match plan.outputs.iter().find(|o| o.0 == out) {
            Some((_, from, Shape::Audio { frames, .. }, _)) => (
                match from {
                    PortRef::Node { id } => Some(*id),
                    PortRef::Input { .. } => None,
                },
                frames.max(),
            ),
            Some(_) => {
                return Err(EngineError::Unsupported(
                    "音声でない出力は流せません".into(),
                ));
            }
            None => {
                return Err(EngineError::Internal(format!(
                    "見積もりの出力 {} はありません",
                    out.0
                )));
            }
        };
        let mut most: Option<MemoryEstimate> = None;
        for (window, pad) in stream_windows_bound_for(plan, from, frames)? {
            let mut one = spec.clone();
            one.stream = None;
            one.area = Some((out, window));
            let e = self.estimate_with(plan, &one, cache, pad, Some(out))?;
            if most.as_ref().is_none_or(|m| e.peak > m.peak) {
                most = Some(e);
            }
        }
        most.ok_or_else(|| EngineError::Internal("ストリームの窓の見積もりがありません".into()))
    }

    /// [`Engine::estimate`] の本体（`pad` は範囲の描画の見積もりで、出力のノードのほかの要る区間を両側へ 1 チャンク広げる。
    /// `streamed` は流す出力（書き出すならストリーミングで書く量で数える）。
    fn estimate_with(
        &self,
        plan: &Plan,
        spec: &EstimateSpec<'_>,
        cache: Option<CacheProbe<'_>>,
        pad: bool,
        streamed: Option<OutputId>,
    ) -> Result<MemoryEstimate, EngineError> {
        let mut hits = match cache {
            Some(probe) => self.cache_hits(plan, probe)?,
            None => Hits::default(),
        };
        // 系列のストリームはノードのカーネルをいつも作る（出力がキャッシュにあっても描く）
        if let Some((id, _)) = &spec.series {
            hits.nodes.remove(id);
        }
        let tasks = spec.tasks.max(1);
        let mut ledger = Ledger::default();
        // 読む：入力を順に読む。読み終えた入力は描き終えるまで呼び出し側が持つ。返した作業領域は残るとみなす（持ち越し）
        // 同一ファイル実体を共有する複数入力では `file_len`（ファイル全体読み／表保持分）を 1 回だけ計上する（M22 段 3）
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        enum FileGroup {
            Explicit(u64),
            Primary,
            Fixed(Digest),
        }
        let mut charged_file_len: BTreeMap<FileGroup, u64> = BTreeMap::new();
        let mut decode = 0u64;
        let mut carried = 0u64;
        let mut input_buf: BTreeMap<InputId, usize> = BTreeMap::new();
        for (id, shape) in &plan.inputs {
            let src = spec.inputs.get(id).copied().unwrap_or(Source::Memory);
            let bytes = match src {
                Source::Held => 0,
                // 遅延の値はソースの LRU の上限だけを持つ（どの段にも足す）
                Source::Lazy { resident } => resident,
                _ => shape.value_bytes(),
            };
            let len = spec.lens.get(id).copied().map(|l| {
                if !matches!(src, Source::Decode { .. } | Source::Decoder { .. }) {
                    return l;
                }
                let group = spec
                    .file_groups
                    .get(id)
                    .copied()
                    .map(FileGroup::Explicit)
                    .or_else(|| {
                        plan.input_file(*id).map(|k| match k {
                            super::InputFileKey::Primary => FileGroup::Primary,
                            super::InputFileKey::Fixed(h) => FileGroup::Fixed(h),
                        })
                    });
                match group {
                    Some(g) => {
                        let prev = charged_file_len.entry(g).or_insert(0);
                        let delta = l.saturating_sub(*prev);
                        if l > *prev {
                            *prev = l;
                        }
                        delta
                    }
                    None => l,
                }
            });
            let work = match (src, len) {
                (Source::Decode { codecs, format }, None) => {
                    Some(codecs.decode_work_bytes(format, shape))
                }
                (Source::Decode { codecs, format }, Some(len)) => {
                    Some(codecs.decode_file_work_bytes(format, shape, len))
                }
                (Source::Decoder { decoder, format }, None) => {
                    Some(decoder.work_bytes(format, shape))
                }
                (Source::Decoder { decoder, format }, Some(len)) => {
                    Some(decoder.file_work_bytes(format, shape, len))
                }
                (Source::Held | Source::Memory | Source::Lazy { .. }, _) => None,
            };
            if let Some(work) = work {
                // 読み取りの記録のために、読んだ値のダイジェストも取る
                let work = work.max(digest_work(shape));
                let at = ledger
                    .live
                    .saturating_add(carried)
                    .saturating_add(bytes)
                    .saturating_add(work);
                decode = decode.max(at);
                carried = carried.saturating_add(work);
            }
            input_buf.insert(*id, ledger.add(bytes));
        }
        // 描く（範囲の描画なら、後ろからの走査で描くノードと量を求めておく）
        let region = match (&spec.series, &spec.port_area, &spec.area) {
            (Some((id, area)), _, _) | (None, Some((PortRef::Node { id }, area)), _) => {
                Some(self.node_region(plan, *id, area, &hits, cache, tasks)?)
            }
            // 計画の入力のポートは描かない（流す窓のコピーだけ。下で数える）
            (None, Some((PortRef::Input { .. }, _)), _) => Some(RegionCost::default()),
            (None, None, Some((out, area))) => {
                self.output_region(plan, *out, area, &hits, cache, tasks, pad)?
            }
            (None, None, None) => None,
        };
        // 縮小レベルの計画で region == None のとき（エディタの admit_preview）も、SEAM_NODE ヒット＋解析キャッシュヒットで
        // 描かれない等倍上流ノードと不要入力を過大計上しない（render_cached / render_area の実際の走査と一致させる）
        let needed_nodes = if region.is_none()
            && plan.level != 0
            && (!hits.nodes.is_empty() || !hits.analyses.is_empty())
        {
            Some(needed_for_outputs(
                plan,
                &|n| hits.nodes.contains(&n.id),
                &|n, k| Ok(hits.analyses.contains(&(n.id, k))),
            )?)
        } else {
            None
        };
        // 作業色空間の入力境界変換が新しく確保するラスタ分を帳簿へ計上する（M20 段 6）
        account_working_color_inputs(
            plan,
            spec,
            &hits,
            region.as_ref(),
            needed_nodes.as_ref(),
            cache,
            &mut ledger,
        );
        // 流す出力（`output_stream`）は解いた結果を呼び出しをまたいで持つので、2 つ目からの窓では、表は窓の先頭から生きている：
        // 描く結果をすべて先頭から数えておく（保守的。M17 段 1）
        let mut pre = BTreeSet::new();
        if let (Some(_), Some(rc)) = (streamed, region.as_ref()) {
            let mut all = Held::new();
            for set in rc.held.values() {
                for (k, b) in set {
                    let e = all.entry(*k).or_insert(0);
                    *e = (*e).max(*b);
                }
            }
            ledger.add(all.values().fold(0u64, |a, b| a.saturating_add(*b)));
            pre = all.into_keys().collect();
        }
        let (mut render, nodes) = self.render_stage(
            plan,
            &mut ledger,
            &input_buf,
            &hits,
            region.as_ref(),
            needed_nodes.as_ref(),
            tasks,
            &pre,
        )?;
        // 出力：量子化した値は新しい値（量子化は音声の出力だけ）。範囲の描画は要求した区間のチャンクの範囲だけを量子化する
        // （入力をそのまま出す出力・外したノードだけのチェーン・全体で描いた出力のノードも同じ。render/area.rs の `AudioFinish`）。
        // ダイジェストは出力ごとにバンドを持つ（範囲の描画は要求した出力の描いた範囲だけ）
        if let Some((id, area)) = &spec.series {
            let shapes = super::area::Shapes::of(plan);
            let shape = shapes.port(&PortRef::Node { id: *id });
            if let Some(
                s @ Shape::Audio {
                    channels, frames, ..
                },
            ) = shape
            {
                let target = super::area::clip_to_canvas(area, &s);
                let covered = super::audio::covered_frames(&target, frames.max());
                // 系列の数は操作の申告（カーネルを作らずに決める。M18 段 5）
                let pn = plan.nodes.iter().find(|n| n.id == *id).ok_or_else(|| {
                    EngineError::Internal(format!("見積もりのノード {} はありません", id.0))
                })?;
                let in_shapes = super::op_shapes(pn, &shapes.inputs_of(pn)?);
                let count = pn.op.series_count(pn.params.as_ref(), &in_shapes)?;
                let x = spec.series_extras;
                let in_channels = match in_shapes.first() {
                    Some(Shape::Audio { channels, .. }) if x.input => u64::from(*channels),
                    _ => 0,
                };
                let lanes =
                    (count as u64).saturating_add(if x.output { u64::from(channels) } else { 0 });
                let planes = covered.saturating_mul(lanes).saturating_mul(4);
                let copy = covered.saturating_mul(in_channels).saturating_mul(4);
                // 帳簿は描いたあとにノードの入力を落としているが、系列のストリームは入力の窓の値（カーネルが持つ）を持ったまま、チャンクごと
                // の系列（と出力）とつないだ平面・入力のコピーを同時に持つ：ノードを描く間の量（入力・表・作業領域・出力の値）＋
                // 平面 1 つ分（出力の値はつないだ平面と同じ時に持たない）と、入力を落としたあとの量の大きいほう
                let at = nodes.iter().find(|n| n.id == *id).map_or(0, |n| n.at);
                let out_value = covered
                    .saturating_mul(u64::from(channels))
                    .saturating_mul(4);
                ledger.add(planes.saturating_mul(2).saturating_add(copy));
                render = render.max(ledger.live).max(
                    at.saturating_sub(out_value)
                        .saturating_add(planes.saturating_mul(2))
                        .saturating_add(copy),
                );
            }
        } else if let Some((port, area)) = &spec.port_area {
            // 流す窓のコピー（`read_planes`）と、コピーする間も持っている窓の値。帳簿は最後の利用側の表どおりにポートのノードの値を
            // 落としているが、ストリームはその値を持ったままコピーする（出力のポートは表から外れているので、出力のストリームでは起きない）。
            // 新しく作る値ならその大きさ、キャッシュにヒットする・外したノード・計画の入力（遅延のソースから読む窓）はコピーと同じ大きさ
            let shape = super::area::Shapes::of(plan).port(port);
            if let Some(
                s @ Shape::Audio {
                    channels, frames, ..
                },
            ) = shape
            {
                let target = super::area::clip_to_canvas(area, &s);
                let copy = super::audio::covered_frames(&target, frames.max())
                    .saturating_mul(u64::from(channels))
                    .saturating_mul(4);
                let held = match port {
                    PortRef::Node { id } => {
                        nodes.iter().find(|n| n.id == *id).map_or(0, |n| n.value)
                    }
                    PortRef::Input { .. } => 0,
                };
                ledger.add(copy.saturating_add(if held > 0 { held } else { copy }));
                render = render.max(ledger.live);
            }
        }
        for (k, (id, _, shape, quantize)) in plan.outputs.iter().enumerate() {
            if spec.port_area.is_some() || spec.series.is_some() {
                break;
            }
            let bytes = match &spec.area {
                Some((out, _)) if out != id => continue,
                Some((_, area)) => match shape {
                    Shape::Audio {
                        channels, frames, ..
                    } => {
                        let target = super::area::clip_to_canvas(area, shape);
                        super::audio::covered_frames(&target, frames.max())
                            .saturating_mul(u64::from(*channels))
                            .saturating_mul(4)
                    }
                    _ => shape.value_bytes(),
                },
                None => shape.value_bytes(),
            };
            if quantize.is_some() && !hits.outputs.contains(&k) {
                ledger.add(bytes);
                render = render.max(ledger.live);
            }
            if spec.digests && spec.area.is_none() {
                render = render.max(ledger.live.saturating_add(digest_work(shape)));
            }
        }
        let retained = ledger.live;
        // 書く：出力を順に書く。書いたバイト列は書き終えるまで持つとみなす
        let mut encode = 0u64;
        let mut files = 0u64;
        let mut writes = false;
        let mut stream_passes = 0u32;
        for (id, _, shape, _) in &plan.outputs {
            let Some(sink) = spec.outputs.get(id) else {
                continue;
            };
            writes = true;
            if streamed == Some(*id) {
                // ストリーミングで書く（M13 段 3）：窓の出力（描く段の残り `retained` に入っている）＋ エンコーダのストリームの作業領域 ＋
                // 値のダイジェスト（R1）の作業領域。書いたバイト列はファイルへ出すので持たない
                let (work, passes) = match *sink {
                    Sink::Encode {
                        codecs,
                        format,
                        opts,
                    } => (
                        codecs.encode_stream_work_bytes(format, shape, opts),
                        codecs
                            .encoder(format, shape)
                            .map_or(1, |e| e.stream_passes(format, opts)),
                    ),
                    Sink::Encoder {
                        encoder,
                        format,
                        opts,
                    } => (
                        encoder.stream_work_bytes(format, shape, opts),
                        encoder.stream_passes(format, opts),
                    ),
                };
                let channels = match shape {
                    Shape::Audio { channels, .. } => usize::from(*channels),
                    _ => 0,
                };
                let digest = if spec.digests {
                    crate::audio::digest::PcmTreeDigest::work_bytes(channels, tasks)
                } else {
                    0
                };
                stream_passes = stream_passes.max(passes);
                encode = encode.max(
                    retained
                        .saturating_add(files)
                        .saturating_add(work)
                        .saturating_add(digest),
                );
                continue;
            }
            let work = match *sink {
                Sink::Encode {
                    codecs,
                    format,
                    opts,
                } => codecs.encode_work_bytes(format, shape, opts),
                Sink::Encoder {
                    encoder,
                    format,
                    opts,
                } => encoder.work_bytes(format, shape, opts),
            };
            let file = shape.value_bytes();
            files = files.saturating_add(file);
            encode = encode.max(retained.saturating_add(files).saturating_add(work));
        }
        // 段をまたぐと、前の段で返した領域は使い回さないとみなす（描き終えて残る値は書く段で数えている）
        let carried_render = if writes {
            render.saturating_sub(retained)
        } else {
            0
        };
        Ok(MemoryEstimate {
            peak: decode.max(render.saturating_add(carried)).max(
                encode
                    .saturating_add(carried)
                    .saturating_add(carried_render),
            ),
            decode,
            render,
            encode,
            carried_decode: carried,
            carried_render,
            retained,
            nodes,
            stream_passes,
        })
    }

    /// ノードの出力値のヒープ見積もり（持ち上げなしは `Op::output_bytes` に委譲し、全ゼロ `image.blank` は 0 B）。
    fn node_output_bytes(
        &self,
        node: &PlannedNode,
        in_shapes: &[Shape],
    ) -> Result<u64, EngineError> {
        if node.lifted {
            return Ok(node.inferred.shape.value_bytes());
        }
        node.op
            .output_bytes(node.params.as_ref(), in_shapes, &node.inferred.shape)
    }

    /// ノードの作業領域：操作の申告（持ち上げたノードはフレームの画像の形で。フレームは順に適用するので 1 フレーム分）を
    /// 並列の数で足したものと、申告した解析（キャッシュにないもの。形は `need_ports` の等倍形）の結果の見積もり。
    fn node_work(
        &self,
        node: &PlannedNode,
        in_shapes: &[Shape],
        need_shapes: &[Shape],
        hits: &Hits,
        tasks: u64,
    ) -> Result<u64, EngineError> {
        let mut ins = in_shapes.to_vec();
        let mut out = node.inferred.shape;
        if node.lifted {
            if let Some(frame) = ins.first().and_then(Shape::frame_image) {
                ins[0] = frame;
            }
            out = out.frame_image().unwrap_or(out);
        }
        let mut work = node
            .op
            .work_bytes(node.params.as_ref(), &ins, &out)?
            .total(tasks);
        for (k, need) in node.needs.iter().enumerate() {
            if hits.analyses.contains(&(node.id, k)) {
                continue;
            }
            let a = self.solvable(need)?;
            let shape = need_shapes.get(k).ok_or_else(|| {
                EngineError::Internal("解析する入力の形がありません".into()).at(node.id)
            })?;
            let estimate = a.estimate(&need.params, shape).map_err(|_| {
                EngineError::Internal(format!(
                    "{} v{} の見積もりができません（計画を作ったときは通りました）",
                    need.id, need.v
                ))
                .at(node.id)
            })?;
            work = work.saturating_add(estimate.bytes);
        }
        Ok(work)
    }

    /// 描く段の量（読み終えた入力を持った `ledger` から）：計画の順に、描くノードの値と作業領域を足し、最後の利用側のあとで
    /// 落とす。`region` があれば範囲の描画の量（描かないノードは 0、範囲を持つ音声のノードは描くチャンクの使用量。ストリーミング求解はカーネルで
    /// 描く前に終わるので、描く間の量との大きいほう）。返すのは段の最大とノードごとの見積もり。
    #[allow(clippy::too_many_arguments)]
    fn render_stage(
        &self,
        plan: &Plan,
        ledger: &mut Ledger,
        input_buf: &BTreeMap<InputId, usize>,
        hits: &Hits,
        region: Option<&RegionCost>,
        needed: Option<&BTreeSet<NodeId>>,
        tasks: u64,
        pre: &BTreeSet<(NodeId, usize)>,
    ) -> Result<(u64, Vec<NodeEstimate>), EngineError> {
        let mut render = ledger.live;
        let mut shapes: BTreeMap<NodeId, Shape> = BTreeMap::new();
        let mut node_buf: BTreeMap<NodeId, usize> = BTreeMap::new();
        let mut nodes = Vec::with_capacity(plan.nodes.len());
        // 描画の終わりまで持つ解析の結果のうち、もう数えたもの（同じ表を 2 度数えない。`pre` は呼び出し側の帳簿が数えてあるキー）
        let mut counted: BTreeSet<(NodeId, usize)> = pre.clone();
        let buf_of = |node_buf: &BTreeMap<NodeId, usize>, r: &PortRef| match r {
            PortRef::Input { id } => input_buf.get(id).copied(),
            PortRef::Node { id } => node_buf.get(id).copied(),
        };
        for (i, node) in plan.nodes.iter().enumerate() {
            let in_shapes = node
                .inputs
                .iter()
                .map(|r| super::lookup(&shapes, &plan.inputs, r))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| EngineError::Internal("ノードの入力の形がありません".into()))?;
            let need_shapes = node
                .need_ports
                .iter()
                .map(|r| super::lookup(&shapes, &plan.inputs, r))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| EngineError::Internal("解析する入力の形がありません".into()))?;
            let hit = node.enabled && hits.nodes.contains(&node.id);
            let skipped = needed.as_ref().is_some_and(|s| !s.contains(&node.id));
            let empty = Held::new();
            let (value, work, presolve, held) = match region {
                _ if !node.enabled || hit || skipped => (0, 0, 0, &empty),
                Some(rc) if !rc.drawn.contains(&node.id) => (0, 0, 0, &empty),
                Some(rc) => {
                    let out_bytes = self.node_output_bytes(node, &in_shapes)?;
                    (
                        rc.bytes.get(&node.id).copied().unwrap_or(out_bytes),
                        self.node_work(node, &in_shapes, &need_shapes, hits, tasks)?,
                        rc.presolve.get(&node.id).copied().unwrap_or(0),
                        rc.held.get(&node.id).unwrap_or(&empty),
                    )
                }
                None => (
                    self.node_output_bytes(node, &in_shapes)?,
                    self.node_work(node, &in_shapes, &need_shapes, hits, tasks)?,
                    0,
                    &empty,
                ),
            };
            // ストリーミング求解の中で解いた上流の結果で、まだ数えていないもの（このノードの結果は作業領域に数えてある）
            let inner = held
                .iter()
                .filter(|(k, _)| k.0 != node.id && !counted.contains(k))
                .fold(0u64, |a, (_, b)| a.saturating_add(*b));
            // このノードの結果が呼び出し側の帳簿で先に数えてある（流す出力・入れ子の窓）なら、作業領域（すべての申告の結果を含む）
            // からはその部分を、ストリーミング求解の項からはストリーミングで解く申告の範囲だけを引く（同じ表を 2 度数えない）
            let own_pre = held
                .iter()
                .filter(|(k, _)| k.0 == node.id && pre.contains(k))
                .fold(0u64, |a, (_, b)| a.saturating_add(*b));
            let streamed_pre =
                region
                    .and_then(|rc| rc.presolve_keys.get(&node.id))
                    .map_or(0u64, |keys| {
                        keys.iter().filter(|k| pre.contains(k)).fold(0u64, |a, k| {
                            a.saturating_add(held.get(k).copied().unwrap_or(0))
                        })
                    });
            let (work, presolve) = (
                work.saturating_sub(own_pre),
                presolve.saturating_sub(streamed_pre),
            );
            // ストリーミング求解はカーネルで描く前に終わる（入力の窓を流す間の最大と、描く間の最大の大きいほう）。描く間も、ストリーミング求解の中で
            // 解いた上流の結果は生きている
            let at = ledger.live.saturating_add(
                value
                    .saturating_add(work)
                    .saturating_add(inner)
                    .max(presolve),
            );
            render = render.max(at);
            let buf = if node.enabled {
                ledger.add(value)
            } else {
                // 外したノードは入力 0 をそのまま通す（同じ実体）
                let first = node
                    .inputs
                    .first()
                    .and_then(|r| buf_of(&node_buf, r))
                    .ok_or_else(|| {
                        EngineError::Internal("外したノードの入力がありません".into())
                    })?;
                ledger.share(first);
                first
            };
            node_buf.insert(node.id, buf);
            shapes.insert(node.id, node.inferred.shape);
            for id in plan.released_after(i) {
                if let Some(b) = node_buf.get(id) {
                    ledger.release(*b);
                }
            }
            // 解いた結果は描画の終わりまで持つ（落とさない。キーごとに 1 度だけ）
            let mut keep = 0u64;
            for (k, b) in held {
                if counted.insert(*k) {
                    keep = keep.saturating_add(*b);
                }
            }
            if keep > 0 {
                ledger.add(keep);
            }
            nodes.push(NodeEstimate {
                id: node.id,
                value,
                work,
                hit,
                at,
            });
        }
        Ok((render, nodes))
    }

    /// ノード `node` の出力を `area` だけ描く量（[`EstimateSpec::port_area`]）。
    fn node_region(
        &self,
        plan: &Plan,
        node: NodeId,
        area: &crate::render::region::Area,
        hits: &Hits,
        cache: Option<CacheProbe<'_>>,
        tasks: u64,
    ) -> Result<RegionCost, EngineError> {
        let shape = super::area::Shapes::of(plan)
            .port(&PortRef::Node { id: node })
            .ok_or_else(|| {
                EngineError::Internal(format!("見積もりのノード {} はありません", node.0))
            })?;
        let probe = match cache {
            Some(p) => Some((super::area::PassCx::new(self, plan, p.inputs)?, p.cache)),
            None => None,
        };
        let target = super::area::clip_to_canvas(area, &shape);
        self.region_cost(
            plan,
            node,
            target,
            hits,
            probe.as_ref(),
            tasks,
            0,
            false,
            &mut PresolveMemo::new(),
            &BTreeSet::new(),
        )
    }

    /// 範囲の描画の出力 `output`・範囲 `area` の量（入力をそのまま出す出力は None）。
    #[allow(clippy::too_many_arguments)]
    fn output_region(
        &self,
        plan: &Plan,
        output: OutputId,
        area: &crate::render::region::Area,
        hits: &Hits,
        cache: Option<CacheProbe<'_>>,
        tasks: u64,
        pad: bool,
    ) -> Result<Option<RegionCost>, EngineError> {
        let Some((_, from, shape, _)) = plan.outputs.iter().find(|o| o.0 == output) else {
            return Err(EngineError::Internal(format!(
                "見積もりの出力 {} はありません",
                output.0
            )));
        };
        let PortRef::Node { id } = from else {
            return Ok(None);
        };
        let probe = match cache {
            Some(p) => Some((super::area::PassCx::new(self, plan, p.inputs)?, p.cache)),
            None => None,
        };
        let target = super::area::clip_to_canvas(area, shape);
        Ok(Some(self.region_cost(
            plan,
            *id,
            target,
            hits,
            probe.as_ref(),
            tasks,
            0,
            pad,
            &mut PresolveMemo::new(),
            &BTreeSet::new(),
        )?))
    }

    /// 範囲の描画の量（`region_needs` と同じ走査を、値なしで）：描くノード、範囲を持つ音声のノードの値の量（描くチャンクの
    /// 長さの和 × チャンネル × 4）、ストリーミング求解の量（入力のポートを窓 `STREAM_CHUNKS` チャンクで描く間の、どの窓でも超えない
    /// 最大 ＋ 解析の結果）。`pad` なら、出力のノードのほかの要る区間を両側へ 1 チャンク広げて数える（ストリームの間の窓を覆う）。
    #[allow(clippy::too_many_arguments)]
    fn region_cost(
        &self,
        plan: &Plan,
        node_id: NodeId,
        target: crate::render::region::Area,
        hits: &Hits,
        probe: Option<&(super::area::PassCx<'_>, &NodeCache)>,
        tasks: u64,
        depth: usize,
        pad: bool,
        memo: &mut PresolveMemo,
        outside: &BTreeSet<(NodeId, usize)>,
    ) -> Result<RegionCost, EngineError> {
        use crate::value::AUDIO_CHUNK;
        let shapes = super::area::Shapes::of(plan);
        let audio_ok = |n: &PlannedNode, s: &[Shape]| -> Result<bool, EngineError> {
            Ok(self.audio_regional(n, s)?
                && match probe {
                    Some((cx, cache)) => self.needs_ready(cx, cache, n)?,
                    None => self.needs_streamable(&shapes, n)?,
                })
        };
        let walk = self.region_needs(
            plan,
            &shapes,
            node_id,
            target,
            false,
            pad,
            &audio_ok,
            &|n| hits.nodes.contains(&n.id),
            &|n, k| Ok(hits.analyses.contains(&(n.id, k))),
        )?;
        let index: BTreeMap<NodeId, &PlannedNode> =
            plan.nodes.iter().map(|n| (n.id, n.as_ref())).collect();
        let mut rc = RegionCost {
            drawn: walk
                .need
                .keys()
                .filter(|id| !walk.hits.contains(id))
                .copied()
                .collect(),
            ..RegionCost::default()
        };
        // 描いた値が完全な値になるか（範囲の描画の前から描く経路 `port_pass` と同じ判定）：外したノードは入力 0 のまま、ヒットは
        // 完全、音声の範囲を持つノードはすべてのチャンクが要り入力がどれも完全なら全体で描く、範囲を持たないノードは全体で描く
        // （入力が部分の値なら全体で描き直す）。画像の範囲を持つノードは部分の値とみなす（音声の解析の入力にならない）。
        // ストリーミング求解は、申告した解析の入力がここで部分の値になるときだけ起きる（入力が完全なら値に適用して解く）。広げて数える
        // ときは、範囲を持つノードを部分の値とみなす（広げた区間がすべてのチャンクを覆っても、実際の窓では覆わないことがある）
        let mut complete: BTreeMap<NodeId, bool> = BTreeMap::new();
        for node in plan.nodes.iter().filter(|n| walk.need.contains_key(&n.id)) {
            let port_ok = |r: &PortRef, complete: &BTreeMap<NodeId, bool>| match r {
                PortRef::Input { .. } => true,
                PortRef::Node { id } => complete.get(id).copied().unwrap_or(false),
            };
            let c = if !node.enabled {
                node.inputs.first().is_some_and(|r| port_ok(r, &complete))
            } else if walk.hits.contains(&node.id) {
                true
            } else if let Some(rounded) = walk.regional.get(&node.id) {
                let all_chunks = !pad
                    && match node.inferred.shape {
                        Shape::Audio {
                            frames: crate::shape::Dim::Exact(n),
                            ..
                        } => usize::try_from(n).is_ok_and(|n| {
                            super::audio::chunks_covering(rounded, n).count()
                                == n.div_ceil(AUDIO_CHUNK)
                        }),
                        _ => false,
                    };
                all_chunks && node.inputs.iter().all(|r| port_ok(r, &complete))
            } else {
                true
            };
            complete.insert(node.id, c);
        }
        // 描くノードが解く申告の結果は、どの経路（ストリーミング求解・値に適用する・全体で描く）でもこの描画の表に入り、終わりまで持つ
        for id in &rc.drawn {
            let Some(node) = index.get(id).filter(|n| n.enabled) else {
                continue;
            };
            for (k, need) in node.needs.iter().enumerate() {
                if hits.analyses.contains(&(*id, k)) {
                    continue;
                }
                let Some(shape) = node.need_ports.get(k).and_then(|r| shapes.port(r)) else {
                    continue;
                };
                let bytes = self
                    .solvable(need)?
                    .estimate(&need.params, &shape)
                    .map_or(0, |e| e.bytes);
                rc.held.entry(*id).or_default().insert((*id, k), bytes);
            }
        }
        // 先に解いてあるキー：呼び出し側の段で解いたもの（`outside`）と、計画の順で前にある描くノードが解いたもの（範囲の描画は
        // 計画の順に描き、描くノードは申告を解いてこの描画の表に入れる。描く区間がなく解かないことのあるノード
        // （`blank_region`）は入れない）。ストリーミング求解の窓の中では、それらを解き直さず、呼び出し側の帳簿が数えてある
        let mut solved = outside.clone();
        for planned in &plan.nodes {
            let id = &planned.id;
            if let Some(rounded) = walk.regional.get(id) {
                'body: {
                    let Some(node) = index.get(id) else {
                        break 'body;
                    };
                    let Shape::Audio {
                        channels,
                        frames: crate::shape::Dim::Exact(n),
                        ..
                    } = node.inferred.shape
                    else {
                        break 'body;
                    };
                    let n = usize::try_from(n).unwrap_or(usize::MAX);
                    let frames: u64 = super::audio::chunks_covering(rounded, n)
                        .iter()
                        .map(|k| (n - k * AUDIO_CHUNK).min(AUDIO_CHUNK) as u64)
                        .sum();
                    rc.bytes.insert(
                        *id,
                        frames.saturating_mul(u64::from(channels)).saturating_mul(4),
                    );
                    // ストリーミング求解：入力が部分の値で、解析がキャッシュにないもの
                    let mut extra = 0u64;
                    let mut inner_all = Held::new();
                    for (k, need) in node.needs.iter().enumerate() {
                        let Some(r) = node.need_ports.get(k) else {
                            continue;
                        };
                        // 前のノードが解いてある（この描画の表にある）
                        if solved.contains(&(*id, k)) {
                            continue;
                        }
                        let complete = match r {
                            PortRef::Input { .. } => true,
                            PortRef::Node { id } => complete.get(id).copied().unwrap_or(false),
                        };
                        let cached = match probe {
                            Some((cx, cache)) => {
                                let fp = match r {
                                    PortRef::Input { id } => cx.input_fps.get(id).copied(),
                                    PortRef::Node { id } => cx.fps.nodes.get(id).copied(),
                                };
                                match fp {
                                    Some(fp) => {
                                        let key = super::cache::analysis_fingerprint(
                                            fp,
                                            need.id,
                                            need.v,
                                            &need.params,
                                        )?;
                                        cache.contains_analysis(&key)
                                    }
                                    None => false,
                                }
                            }
                            None => false,
                        };
                        if complete || cached {
                            continue;
                        }
                        let in_shape = shapes.port(r).ok_or_else(|| {
                            EngineError::Internal("解析する入力の形がありません".into())
                        })?;
                        let result = self
                            .solvable(need)?
                            .estimate(&need.params, &in_shape)
                            .map_or(0, |e| e.bytes);
                        let (window, inner_held): (u64, Held) = match (r, in_shape) {
                            (
                                PortRef::Node { id: up },
                                Shape::Audio {
                                    frames: crate::shape::Dim::Exact(m),
                                    ..
                                },
                            ) if depth < plan.nodes.len() => {
                                let memo_key = (*up, m, solved.iter().copied().collect::<Vec<_>>());
                                if let Some(known) = memo.get(&memo_key) {
                                    known.clone()
                                } else {
                                    // 窓 0 の区間だけでは窓ごとの最大にならない（縮めるリサンプルでは、間の窓が上流のノードごとに
                                    // 1 チャンク多く掛かる）ので、どの窓でも超えない数え方（`stream_windows_bound`）の最大
                                    let (mut most, mut inner_held) = (0u64, Held::new());
                                    for (window, pad) in
                                        stream_windows_bound_for(plan, Some(*up), m)?
                                    {
                                        let inner = self.region_cost(
                                            plan,
                                            *up,
                                            window,
                                            hits,
                                            probe,
                                            tasks,
                                            depth + 1,
                                            pad,
                                            memo,
                                            &solved,
                                        )?;
                                        let mut fresh = Ledger::default();
                                        let inputs: BTreeMap<InputId, usize> = plan
                                            .inputs
                                            .keys()
                                            .map(|k| (*k, fresh.add(0)))
                                            .collect();
                                        let at = self
                                            .render_stage(
                                                plan,
                                                &mut fresh,
                                                &inputs,
                                                hits,
                                                Some(&inner),
                                                None,
                                                tasks,
                                                &solved,
                                            )?
                                            .0;
                                        most = most.max(at);
                                        for set in inner.held.values() {
                                            for (k, b) in set {
                                                let e = inner_held.entry(*k).or_insert(0);
                                                *e = (*e).max(*b);
                                            }
                                        }
                                    }
                                    memo.insert(memo_key, (most, inner_held.clone()));
                                    (most, inner_held)
                                }
                            }
                            _ => (0, Held::new()),
                        };
                        extra = extra.saturating_add(window).saturating_add(result);
                        rc.presolve_keys.entry(*id).or_default().push((*id, k));
                        for (k, b) in inner_held {
                            let e = inner_all.entry(k).or_insert(0);
                            *e = (*e).max(b);
                        }
                    }
                    if extra > 0 {
                        rc.presolve.insert(*id, extra);
                    }
                    if !inner_all.is_empty() {
                        let set = rc.held.entry(*id).or_default();
                        for (k, b) in inner_all {
                            let e = set.entry(k).or_insert(0);
                            *e = (*e).max(b);
                        }
                    }
                }
            }
            // このノードが解いたキー（描くノードで、区間があるか全体で描くもの）
            if rc.drawn.contains(id) && planned.enabled && !planned.needs.is_empty() {
                let solves = match (walk.regional.get(id), planned.inferred.shape) {
                    (
                        Some(rounded),
                        Shape::Audio {
                            frames: crate::shape::Dim::Exact(n),
                            ..
                        },
                    ) => usize::try_from(n)
                        .is_ok_and(|n| !super::audio::chunks_covering(rounded, n).is_empty()),
                    (Some(_), _) => false,
                    (None, _) => true,
                };
                if solves {
                    for k in 0..planned.needs.len() {
                        solved.insert((*id, k));
                    }
                }
            }
        }
        Ok(rc)
    }

    /// キャッシュにヒットするもの（有効なノードの値と、量子化した出力）。別のエンジンの計画は `Internal`。
    fn cache_hits(&self, plan: &Plan, probe: CacheProbe<'_>) -> Result<Hits, EngineError> {
        if plan.engine != self.token {
            return Err(EngineError::Internal(
                "別のエンジンで作った計画です（キャッシュの指紋が登録表に縛られないため）".into(),
            ));
        }
        let fps = self.fingerprints(plan, probe.inputs)?;
        let input_fps = &fps.inputs;
        let mut hits = Hits::default();
        for node in plan.nodes.iter().filter(|n| n.enabled) {
            if fps
                .nodes
                .get(&node.id)
                .is_some_and(|fp| probe.cache.contains(fp))
            {
                hits.nodes.insert(node.id);
            }
            for (k, (need, port)) in node.needs.iter().zip(&node.need_ports).enumerate() {
                if let Some(port_fp) = super::lookup(&fps.nodes, input_fps, port) {
                    let key = analysis_fingerprint(port_fp, need.id, need.v, &need.params)?;
                    if probe.cache.contains_analysis(&key) {
                        hits.analyses.insert((node.id, k));
                    }
                }
            }
        }
        for (k, ((_, _, _, q), (_, fp))) in plan.outputs.iter().zip(&fps.outputs).enumerate() {
            if q.is_some() && probe.cache.contains(fp) {
                hits.outputs.insert(k);
            }
        }
        Ok(hits)
    }

    /// 描く前に予算を確保する（§12）。見積もりが予算の全体を超えれば、何も確保せずに `Limit`（操作は 1 つも動かない）。
    /// 一括は確保できるまで待つ（`mon` の中止で `Canceled`。使用量は変えない）。対話は待たない（今すぐ確保できなければ
    /// `Limit`。キャッシュを追い出して再確認するのは [`Engine::admit_cached`]）。プールの外で呼び、返したものを描き終えるまで持つ。
    pub fn admit(
        &self,
        plan: &Plan,
        spec: &EstimateSpec<'_>,
        budget: &Arc<MemoryBudget>,
        class: Class,
        mon: &dyn Monitor,
    ) -> Result<Admission, EngineError> {
        let estimate = self.estimate(plan, spec, None)?;
        if estimate.peak > budget.total() {
            return Err(over_total(estimate.peak, budget.total()));
        }
        let lease = budget.acquire(estimate.peak, class, mon)?;
        Ok(Admission { estimate, lease })
    }

    /// エディタ（対話）の確保：キャッシュのヒットを引いて見積もり、`held` を「キャッシュの使用量 ＋ ピーク」まで待たずに伸ばす。
    /// 伸ばせなければ、キャッシュの固定していないものを古い順に追い出して上限を下げ、見積もり直してもう一度（通ったら、
    /// `held` を「下げた上限の減少量 ＋ ピーク」に合わせる）。追い出せるものがなくなっても足りなければ `Limit`：追い出した値は
    /// 戻らないが、キャッシュの上限と `held` は呼ぶ前のままにする（Limit のあとに settle を呼ばなくても、上限が下がったまま
    /// 残らない。追い出したあとの見積もりが予算の全体を超えたときも同じ）。最初の見積もりが予算の全体を超えれば、何も
    /// 変えずに `Limit`。描いたあとは [`CacheLease::settle`] で伸ばした部分を返す。`spec` の入力はふつう [`Source::Held`]（入力は `register_external` でキャッシュが数える）。
    pub fn admit_cached(
        &self,
        plan: &Plan,
        spec: &EstimateSpec<'_>,
        inputs: &BTreeMap<InputId, FingerprintedInput>,
        cache: &mut NodeCache,
        held: &mut CacheLease,
    ) -> Result<MemoryEstimate, EngineError> {
        let total = held.budget.total();
        // Limit のときに戻す上限（確保は通るまで縮めないので、そのまま残る）
        let start_capacity = cache.capacity();
        let mut lowered = false;
        // 空きを読んでから伸ばすまでの間に、ほかの確保が空きを返したときだけ、追い出さずに再確認する（回数を限る）
        let mut recheck = 0;
        loop {
            let estimate = self.estimate(plan, spec, Some(CacheProbe { cache, inputs }))?;
            if estimate.peak > total {
                if lowered {
                    cache.set_capacity(start_capacity);
                }
                return Err(over_total(estimate.peak, total));
            }
            // 持ち続ける表示の分（`CacheLease::extra`）もキャッシュの使用量に足す
            let base = cache_floor(cache);
            let need = base
                .saturating_add(held.extra)
                .saturating_add(estimate.peak);
            if need <= total && held.lease.try_grow_to(need)? {
                if lowered {
                    // 上限を下げて通った：確保を「下げた上限の減少量 ＋ ピーク」まで返す（今の確保が need 以上で通ったとき）
                    held.lease.shrink_to(need)?;
                }
                return Ok(estimate);
            }
            // 足りない：今すぐ持てる量（今の確保 ＋ 予算の空き）からピークを引いた量まで、キャッシュの上限を下げる
            let reach = held.lease.bytes().saturating_add(held.free()?);
            let target = reach
                .saturating_sub(estimate.peak)
                .saturating_sub(held.extra);
            if target >= base && need <= total && recheck < RECHECKS {
                recheck += 1;
                continue;
            }
            cache.set_capacity(cache.capacity().min(target));
            lowered = true;
            let after = cache_floor(cache);
            if after >= base {
                // 追い出した値は戻せない。上限は呼ぶ前に戻す（確保は縮めていない）
                cache.set_capacity(start_capacity);
                return Err(EngineError::Limit(format!(
                    "メモリの予算が足りません（見積もり {} バイト。キャッシュを追い出しても、固定した値と入力で {after} バイト\
                     を使っています。予算は {total} バイト）",
                    estimate.peak
                )));
            }
            // 追い出したヒットの部分は、見積もり直しで外れとして数える（確保はまだ縮めない：Limit のときに元のまま残すため。
            // 確保は上限の分より大きいままなので、次の try_grow_to は下がった need に対して確認する）
        }
    }
}

/// 作業色空間が指定された計画の入力境界色変換（`prepare_inputs_direct` / `prepare_inputs_cached`）が
/// 新しく確保する変換済みラスタ分を `ledger` に計上する（M20 段 6）。
///
/// - `plan.working_color_space == None` では 0 B（スキーマ 3 互換）。
/// - `Indexed8` はパレット変換のみでタイル共有のため 0 B、音声は対象外で 0 B。
/// - `cache: Some(probe)` 時は、到達使用される入力のうち `plan_value_conversion` が実変換（`Rgb`/`Gray`）かつ
///   まだ `NodeCache` に未登録のものだけを計上する（キャッシュ済み・`Identity`・`RetagOnly`・`Unconvertible` は 0 B）。
/// - `cache: None`（保存・一括）時は保守的に対象の非 `Indexed8` 画像／フレーム入力ごとに `shape.value_bytes()` を計上する。
fn account_working_color_inputs(
    plan: &Plan,
    spec: &EstimateSpec<'_>,
    hits: &Hits,
    region: Option<&RegionCost>,
    needed_nodes: Option<&BTreeSet<NodeId>>,
    cache: Option<CacheProbe<'_>>,
    ledger: &mut Ledger,
) {
    let Some(ws) = plan.working_color_space else {
        return;
    };
    let target = crate::imaging::color::ColorSpace::from(ws);
    let needed_inputs: Option<BTreeSet<InputId>> = if cache.is_some() || region.is_some() {
        let mut set = BTreeSet::new();
        if let Some(rc) = region {
            if let Some((PortRef::Input { id }, _)) = &spec.port_area {
                set.insert(*id);
            }
            for node in &plan.nodes {
                if !rc.drawn.contains(&node.id) {
                    continue;
                }
                if !node.enabled {
                    if let Some(PortRef::Input { id }) = node.inputs.first() {
                        set.insert(*id);
                    }
                } else {
                    for r in node.inputs.iter().chain(&node.need_ports) {
                        if let PortRef::Input { id } = *r {
                            set.insert(id);
                        }
                    }
                }
            }
        } else if let Some((out, _)) = &spec.area {
            if let Some((_, PortRef::Input { id }, _, _)) =
                plan.outputs.iter().find(|o| o.0 == *out)
            {
                set.insert(*id);
            }
        } else {
            for (_, from, _, _) in &plan.outputs {
                if let PortRef::Input { id } = *from {
                    set.insert(id);
                }
            }
            for node in &plan.nodes {
                if needed_nodes.is_some_and(|s| !s.contains(&node.id)) {
                    continue;
                }
                if !node.enabled {
                    if let Some(PortRef::Input { id }) = node.inputs.first() {
                        set.insert(*id);
                    }
                    continue;
                }
                if !hits.nodes.contains(&node.id) {
                    for r in node.inputs.iter().chain(&node.need_ports) {
                        if let PortRef::Input { id } = *r {
                            set.insert(id);
                        }
                    }
                }
            }
        }
        Some(set)
    } else {
        None
    };

    for (id, shape) in &plan.inputs {
        let is_raster_input = matches!(
            shape,
            Shape::Image { fmt, .. } | Shape::Frames { fmt, .. }
                if *fmt != crate::value::PixelFormat::Indexed8
        );
        if !is_raster_input {
            continue;
        }
        if needed_inputs.as_ref().is_some_and(|s| !s.contains(id)) {
            continue;
        }
        if let Some(probe) = cache
            && let Some(fi) = probe.inputs.get(id)
        {
            let eff_fp = super::cache::working_input_fingerprint(fi.fingerprint, Some(ws));
            if probe.cache.contains(&eff_fp) {
                continue;
            }
            let allocates = matches!(
                crate::imaging::color::plan_value_conversion(&fi.value, target, true),
                crate::imaging::color::ConversionPlan::Rgb(_)
                    | crate::imaging::color::ConversionPlan::Gray { .. }
            );
            if !allocates {
                continue;
            }
        }
        ledger.add(shape.value_bytes());
    }
}

/// [`Engine::admit_cached`] が、空きの読み違い（ほかのスレッドの確保・返却と重なったとき）で再確認する回数の上限。
const RECHECKS: u32 = 3;

/// キャッシュの使用量の確保に要る量：上限（描く間に入れうる量）と今の大きさ（固定と外の値で上限を超えうる）の大きいほう。
fn cache_floor(cache: &NodeCache) -> u64 {
    cache.capacity().max(cache.bytes())
}

/// 描く前に確保した予算（[`Engine::admit`]）。描き終えるまで持ち、落とすと返す。
#[derive(Debug)]
pub struct Admission {
    /// 照合した見積もり。
    pub estimate: MemoryEstimate,
    /// 確保（見積もりのピークの量）。
    pub lease: Lease,
}

/// エディタのキャッシュの使用量の確保（§12：キャッシュの値と入力も予算に数える）。確保は、描いていない間はキャッシュの上限と
/// 今の大きさの大きいほう、描く間は [`Engine::admit_cached`] がそれに見積もりのピークを追加分まで伸ばす。対話の確保なので
/// 待たない。描いていない間の部分は、操作の合間も持ち続ける対話として予算に申告する（`settle`。一括の待機の条件に入る。描く間
/// だけ伸ばす分は入れない）。エディタを開いている間の予約枠（`MemoryBudget::set_reserved`）は呼び出し側が決める。
pub struct CacheLease {
    budget: Arc<MemoryBudget>,
    lease: Lease,
    /// 望むキャッシュの上限（予算が空いていれば、ここまで戻す）。
    want: u64,
    /// キャッシュの外で保持量（M13 段 4：音声のエディタの公開した表示の値・波形のレベル。[`CacheLease::set_extra`]）。
    extra: u64,
}

impl CacheLease {
    /// エディタを開くとき：キャッシュの上限を `want`（ふつうは予約枠の量）にして、その部分を対話で確保する。待たない：
    /// 予算が空いていなければ、空き容量まで上限を下げる（描いたあとの [`CacheLease::settle`] で戻す）。
    pub fn open(
        budget: &Arc<MemoryBudget>,
        cache: &mut NodeCache,
        want: u64,
    ) -> Result<Self, EngineError> {
        let lease = budget.try_acquire(0, Class::Interactive)?.ok_or_else(|| {
            EngineError::Internal("0 バイトの対話の確保が通りませんでした".into())
        })?;
        let mut held = Self {
            budget: Arc::clone(budget),
            lease,
            want,
            extra: 0,
        };
        held.settle(cache)?;
        Ok(held)
    }

    /// 確保しているバイト数。
    pub fn bytes(&self) -> u64 {
        self.lease.bytes()
    }

    /// 望むキャッシュの上限。
    pub fn want(&self) -> u64 {
        self.want
    }

    /// キャッシュの外で保持量（バイト）。
    pub fn extra(&self) -> u64 {
        self.extra
    }

    /// キャッシュの外で保持量を `bytes` にする（M13 段 4。音声のエディタが公開した表示の値と波形のレベル）。確保は
    /// 描いていない間も「キャッシュの使用量 ＋ extra」になり（足りなければキャッシュの上限を下げる）、`admit_cached` も extra を
    /// 足して伸ばす。持ち続ける対話の申告にも入る。効くのは次の [`CacheLease::settle`] から。
    pub fn set_extra(&mut self, bytes: u64) {
        self.extra = bytes;
    }

    /// 一時的にキャッシュの上限を現在保持中の実使用量（`cache.bytes()`）まで縮め、
    /// 空き上限分の確保を予算へ返却する（エディタからの PSD 書き出し等の重い対話操作前用。
    /// 終了後は [`CacheLease::settle`] で望む上限 `want` へ戻す）。
    pub fn shrink_to_used(&mut self, cache: &mut NodeCache) -> Result<(), EngineError> {
        let used = cache.bytes();
        cache.set_capacity(used);
        let need = used.saturating_add(self.extra);
        if need < self.lease.bytes() {
            self.lease.shrink_to(need)?;
        }
        let standing = self.lease.bytes();
        self.lease.set_standing(standing)
    }

    /// 描いたあと・外の値を足したあと：確保をキャッシュの使用量（上限と今の大きさの大きいほう）に戻す。上限が望む量より
    /// 小さければ、予算の空きまで戻す（待たない）。固定した値と外の値（入力）だけで予算に収まらなければ、確保できる
    /// だけ確保して `Limit`（開くときなら、エディタを開けない）。戻した確保は操作の合間も持ち続ける対話として予算に申告する
    /// （`Lease::set_standing`。予約枠を超えていれば、それを超える一括は待機して後ろの一括を塞がない）。
    pub fn settle(&mut self, cache: &mut NodeCache) -> Result<(), EngineError> {
        let r = self.fit(cache);
        let standing = self.lease.bytes();
        let marked = self.lease.set_standing(standing);
        r.and(marked)
    }

    /// 確保をキャッシュの使用量に戻す（[`CacheLease::settle`] の本体）。
    fn fit(&mut self, cache: &mut NodeCache) -> Result<(), EngineError> {
        let total = self.budget.total();
        let extra = self.extra;
        let reach = self.lease.bytes().saturating_add(self.free()?);
        cache.set_capacity(self.want.min(reach.saturating_sub(extra)));
        let need = cache_floor(cache).saturating_add(extra);
        if need <= self.lease.bytes() {
            return self.lease.shrink_to(need);
        }
        if need <= total && self.lease.try_grow_to(need)? {
            return Ok(());
        }
        // 空きをほかの確保が先に使った：今の確保に収まる上限にする（固定と外の値は残る）
        cache.set_capacity(self.lease.bytes().saturating_sub(extra));
        let need = cache_floor(cache).saturating_add(extra);
        if need <= self.lease.bytes() || (need <= total && self.lease.try_grow_to(need)?) {
            return Ok(());
        }
        Err(EngineError::Limit(format!(
            "メモリの予算が足りません（キャッシュの固定した値と入力で {need} バイト。確保できたのは {} バイト・予算は \
             {total} バイト）",
            self.lease.bytes()
        )))
    }

    /// 予算の空き（全体 − 対話 − 一括）。
    fn free(&self) -> Result<u64, EngineError> {
        let u = self.budget.usage()?;
        Ok(u.total.saturating_sub(u.interactive.saturating_add(u.bulk)))
    }
}

impl std::fmt::Debug for CacheLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CacheLease")
            .field("bytes", &self.lease.bytes())
            .field("want", &self.want)
            .field("extra", &self.extra)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::stream::STREAM_CHUNKS;
    use crate::doc::Graph;
    use crate::shape::Dim;
    use crate::value::AUDIO_CHUNK;
    use serde_json::json;

    #[test]
    fn stream_windows_bound_samples_overlapping_crossfades() {
        let engine = Engine::new().unwrap();
        let w = (STREAM_CHUNKS * AUDIO_CHUNK) as u64;
        let rate = 384_000u32;
        let frames = 26 * w;
        let shape = Shape::Audio {
            rate,
            channels: 2,
            frames: Dim::Exact(frames),
        };
        let fade_ms = (3 * w) as f64 * 1000.0 / f64::from(rate);
        let mut g = Graph::new_single();
        g.push_linear("audio.gain", 1, json!({ "db": -1.0 }), 1)
            .unwrap();
        g.push_linear(
            "audio.loop_crossfade",
            1,
            json!({
                "loop": { "start": 5 * w, "end": 23 * w },
                "fadeMs": fade_ms,
                "curve": "equalPower",
            }),
            2,
        )
        .unwrap();
        g.push_linear(
            "audio.loop_crossfade",
            1,
            json!({
                "loop": { "start": 13 * w, "end": 25 * w },
                "fadeMs": fade_ms,
                "curve": "equalPower",
            }),
            3,
        )
        .unwrap();
        let plan = engine
            .compile(&g, &BTreeMap::from([(InputId(0), shape)]))
            .unwrap();
        let from = match plan.outputs[0].1 {
            PortRef::Node { id } => Some(id),
            PortRef::Input { .. } => None,
        };
        let cands = stream_windows_bound_for(&plan, from, frames).unwrap();
        let win22_start = 22 * w;
        let win22_end = 23 * w;
        assert!(
            cands
                .iter()
                .any(|(area, _)| *area == crate::render::region::Area::span(win22_start, win22_end)),
            "expected window 22 in candidates: {cands:?}"
        );
        let stream_est = engine
            .estimate(
                &plan,
                &EstimateSpec::new(3)
                    .stream(OutputId(0))
                    .input(InputId(0), Source::Lazy { resident: 64 << 20 }),
                None,
            )
            .unwrap()
            .peak;
        let win22_est = engine
            .estimate(
                &plan,
                &EstimateSpec::new(3)
                    .area(
                        OutputId(0),
                        crate::render::region::Area::span(win22_start, win22_end),
                    )
                    .input(InputId(0), Source::Lazy { resident: 64 << 20 }),
                None,
            )
            .unwrap()
            .peak;
        assert!(
            stream_est >= win22_est,
            "stream_est ({stream_est}) must be >= window 22 est ({win22_est})"
        );
    }

    #[test]
    fn stream_windows_bound_keeps_aligned_eq_chain_bounded() {
        let engine = Engine::new().unwrap();
        let w = (STREAM_CHUNKS * AUDIO_CHUNK) as u64;
        let rate = 48_000u32;
        let frames = 90 * w;
        let shape = Shape::Audio {
            rate,
            channels: 2,
            frames: Dim::Exact(frames),
        };
        let mut g = Graph::new_single();
        g.push_linear("audio.gain", 1, json!({ "db": -1.0 }), 1)
            .unwrap();
        g.push_linear(
            "audio.loop_crossfade",
            1,
            json!({
                "loop": { "start": 2 * w, "end": 4 * w + 100 },
                "fadeMs": 1.0,
                "curve": "equalPower",
            }),
            2,
        )
        .unwrap();
        g.push_linear(
            "audio.eq",
            2,
            json!({
                "bands": [{
                    "type": "bell",
                    "freq": 1000.0,
                    "gainDb": 3.0,
                    "q": 1.0,
                    "slope": 12,
                    "channel": "all",
                    "enabled": true
                }],
                "phase": "minimum",
                "gainDb": 0.0
            }),
            3,
        )
        .unwrap();
        g.push_linear(
            "audio.loop_crossfade",
            1,
            json!({
                "loop": { "start": 20 * w, "end": 82 * w + 480_000 },
                "fadeMs": 10_000.0,
                "curve": "equalPower",
            }),
            4,
        )
        .unwrap();
        let plan = engine
            .compile(&g, &BTreeMap::from([(InputId(0), shape)]))
            .unwrap();
        let from = match plan.outputs[0].1 {
            PortRef::Node { id } => Some(id),
            PortRef::Input { .. } => None,
        };
        let cands = stream_windows_bound_for(&plan, from, frames).unwrap();
        let win82_start = 82 * w;
        let win82_end = 83 * w;
        assert!(
            cands
                .iter()
                .any(|(area, _)| *area == crate::render::region::Area::span(win82_start, win82_end)),
            "expected window 82 in candidates: {cands:?}"
        );
        let stream_est = engine
            .estimate(
                &plan,
                &EstimateSpec::new(3)
                    .stream(OutputId(0))
                    .input(InputId(0), Source::Lazy { resident: 64 << 20 }),
                None,
            )
            .unwrap()
            .peak;
        let win82_est = engine
            .estimate(
                &plan,
                &EstimateSpec::new(3)
                    .area(
                        OutputId(0),
                        crate::render::region::Area::span(win82_start, win82_end),
                    )
                    .input(InputId(0), Source::Lazy { resident: 64 << 20 }),
                None,
            )
            .unwrap()
            .peak;
        assert!(
            stream_est >= win82_est,
            "stream_est ({stream_est}) must be >= window 82 est ({win82_est})"
        );
    }

    #[test]
    fn cap_secondary_spans_preserves_full_clip_separately_and_bounds_len() {
        let node_frames = 10_000u64;
        let mut spans: Vec<(u64, u64)> = (0..500u64).map(|i| (i * 10, i * 10 + 4)).collect();
        spans.push((0, node_frames));
        cap_secondary_spans(&mut spans, node_frames);
        assert!(spans.len() <= MAX_SECONDARY_SPANS, "len={}", spans.len());
        assert!(spans.contains(&(0, node_frames)));
        // 全クリップ区間に狭い区間が飲み込まれないこと
        assert!(spans.iter().any(|&(a, b)| (a, b) != (0, node_frames)));
    }

    #[test]
    fn stream_windows_bound_handles_chained_doubling_crossfades() {
        let engine = Engine::new().unwrap();
        let w = (STREAM_CHUNKS * AUDIO_CHUNK) as u64;
        let rate = 384_000u32;
        let frames = 6 * w;
        let shape = Shape::Audio {
            rate,
            channels: 2,
            frames: Dim::Exact(frames),
        };
        let mut g = Graph::new_single();
        let base = 200_000u64;
        let mut id = 1u64;
        // 40 個の独立した副セグメント区間を [base, base + 240) に配置
        for i in 0..40u64 {
            let fade = 3u64;
            let fade_ms = fade as f64 * 1000.0 / f64::from(rate);
            g.push_linear(
                "audio.loop_crossfade",
                1,
                json!({
                    "loop": { "start": 100 + i * 6, "end": base + i * 6 + fade },
                    "fadeMs": fade_ms,
                    "curve": "equalPower",
                }),
                id,
            )
            .unwrap();
            id += 1;
        }
        // 9 個の倍増ノード（未制限なら 40 × 2^9 = 20,480 区間）
        let mut span_w = 240u64;
        for _ in 0..9 {
            let fade = span_w;
            let fade_ms = fade as f64 * 1000.0 / f64::from(rate);
            g.push_linear(
                "audio.loop_crossfade",
                1,
                json!({
                    "loop": { "start": base + span_w, "end": base + 3 * span_w },
                    "fadeMs": fade_ms,
                    "curve": "equalPower",
                }),
                id,
            )
            .unwrap();
            id += 1;
            span_w *= 3;
        }
        let plan = engine
            .compile(&g, &BTreeMap::from([(InputId(0), shape)]))
            .unwrap();
        let from = match plan.outputs[0].1 {
            PortRef::Node { id } => Some(id),
            PortRef::Input { .. } => None,
        };
        let cands = stream_windows_bound_for(&plan, from, frames).unwrap();
        assert!(
            cands.len() <= 3 * MAX_SECONDARY_SPANS + 3,
            "unbounded candidate windows: {}",
            cands.len()
        );
        let est = engine
            .estimate(
                &plan,
                &EstimateSpec::new(3)
                    .stream(OutputId(0))
                    .input(InputId(0), Source::Lazy { resident: 64 << 20 }),
                None,
            )
            .unwrap();
        assert!(est.peak > 0);
    }
}
