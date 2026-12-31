//! ノードのキャッシュ（docs/editing.md §12。段 10）。値の指紋・`NodeCache`・`Engine::render_cached`。
//!
//! - 指紋：ノードのキー（`op::node_key`）・規則・派生したシード・レベル・入力の指紋（順を含む）から作る。外したノードは入力 0 の
//!   指紋をそのまま使う。入力の指紋は値のダイジェスト（読むときに取った `DecodeStamp::value_digest` を使い回す）。
//!   指紋はメモリの中だけで使い、保存しない（バージョンをまたいで保つ規約はない）。
//! - 保持するのは、等倍で全体を描いた値（由来 `Exact`）と、その警告（操作の警告と写像の警告を分けて）だけ。エラー・中止・
//!   部分の値は入れない。ヒットに使うのは `Exact` だけ。ヒットしたら警告を同じ順で再生する。
//! - 申告した解析は (入力の指紋, ID, バージョン, 正規の引数) のキーで同じ表に入れる（Solver の trait は変えない）。
//! - 追い出しは使った順の番号（tick）で行う（時刻を使わない）。共有したタイル・チャンネルは実体の番地ごとに 1 度だけ
//!   数える。番地は、表がその実体を持っている間だけ数え、項目を消すのと同じ処理の中で数を減らす（解放した番地の使い回しで
//!   数を誤らない）。
//! - 固定：描く前に「ヒットする予定のもの」と focus の入力・出力を固定し、描いたあとは focus の入力・出力だけを残す。
//! - 1 つのキャッシュは 1 つのエンジンでだけ使う（エンジンの通し番号が違えば `Internal`）。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::{
    Engine, Plan, PlannedNode, bad_input, check_node_shape, lookup, node_inputs, node_need_values,
    node_seed, pass_through_port, prepare_inputs_cached, push_warnings,
};
use crate::analysis::{AnyOutput, DynAnalysis, Need};
use crate::codec::DecodeStamp;
use crate::digest::{Digest, Hasher, canonical_json};
use crate::doc::{InputId, NodeId, OutputId, PortRef, Quantize, WorkingColorSpace};
use crate::error::{EngineError, Issue};
use crate::monitor::Monitor;
use crate::op::{AnyParams, DynOp, MetaAccess, OpState};
use crate::render::region::Reach;
use crate::shape::{Dim, Fullness, Shape};
use crate::value::Value;

/// 入力の生の指紋に計画の作業色空間を織り込んだ実効入力指紋（M20 段 6）。
/// `working_color_space == None` のときは元の指紋をそのまま返す（スキーマ 3 完全互換）。
pub fn working_input_fingerprint(
    raw: Fingerprint,
    working_color_space: Option<WorkingColorSpace>,
) -> Fingerprint {
    let Some(ws) = working_color_space else {
        return raw;
    };
    let tag = match ws {
        WorkingColorSpace::Srgb => [1u8],
        WorkingColorSpace::DisplayP3 => [2u8],
    };
    Fingerprint::derive("kura-input-wcs-v1", raw, &tag)
}

/// 計画の作業色空間を反映した入力指紋の表。
pub(super) fn effective_input_fps(
    plan: &Plan,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
) -> BTreeMap<InputId, Fingerprint> {
    inputs
        .iter()
        .map(|(k, v)| {
            (
                *k,
                working_input_fingerprint(v.fingerprint, plan.working_color_space),
            )
        })
        .collect()
}

/// 値の指紋（キャッシュのキー）。メモリの中だけで使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Fingerprint(pub Digest);

impl Fingerprint {
    /// 値のダイジェスト（§8.6）を指紋にする（テスト・合成の値。大きな値では時間がかかる）。
    pub fn of_value(v: &Value) -> Result<Self, EngineError> {
        Ok(Self(v.digest()?))
    }

    /// 読み取りの記録の値のダイジェストを指紋にする（読むときに必ず取っているので、取り直さない）。
    pub fn of_decoded(stamp: &DecodeStamp) -> Self {
        Self(stamp.value_digest)
    }

    /// 親の指紋から派生した指紋（縮小したレベルの入力・アンカーから読んだ値など）。`domain` は用途、`args` は用途の引数。
    pub fn derive(domain: &str, parent: Fingerprint, args: &[u8]) -> Self {
        Self(
            Hasher::new("kura-fp-derived-v1")
                .bytes_with_len(domain.as_bytes())
                .raw(&parent.0.0)
                .bytes_with_len(args)
                .finish(),
        )
    }

    /// 画素値・メタデータを一切混ぜず、`Shape`（種類・寸法・形式）のみから導出する指紋（M21 段 1）。
    /// `node.enabled && reach_for(k) == Reach::Empty && Dim::Exact` 確定寸法の画像ポートに限り使う。
    pub fn of_shape(shape: Shape) -> Self {
        let mut h = Hasher::new("kura-fp-shape-v1");
        let hash_dim = |h: &mut Hasher, d: Dim| match d {
            Dim::Exact(n) => {
                h.u8(0).u64(n);
            }
            Dim::AtMost(n) => {
                h.u8(1).u64(n);
            }
        };
        match shape {
            Shape::Image { w, h: height, fmt } => {
                h.u8(1);
                hash_dim(&mut h, w);
                hash_dim(&mut h, height);
                h.u8(fmt.code());
            }
            Shape::Frames {
                count,
                w,
                h: height,
                fmt,
                full,
            } => {
                h.u8(2);
                hash_dim(&mut h, count);
                hash_dim(&mut h, w);
                hash_dim(&mut h, height);
                h.u8(fmt.code());
                let ftag = match full {
                    Fullness::Full => 0,
                    Fullness::Trimmed => 1,
                    Fullness::Unknown => 2,
                };
                h.u8(ftag);
            }
            Shape::Audio {
                rate,
                channels,
                frames,
            } => {
                h.u8(3).u32(rate).u32(u32::from(channels));
                hash_dim(&mut h, frames);
            }
            Shape::Font { bytes, faces } => {
                h.u8(4).u64(bytes).u32(faces);
            }
            Shape::Lut { bytes, size } => {
                h.u8(5).u64(bytes).u32(size);
            }
        }
        Self(h.finish())
    }
}

impl std::fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// 有効なノードの指紋：blake3("kura-fp-node-v1" ‖ ノードのキー ‖ 規則 ‖ 派生したシード ‖ レベル ‖ 入力の数 ‖ 入力の指紋（順）)。
/// 派生したシードは操作に渡すシード（`determinism::seed(ノードの種, 元, 操作 ID)`）。ノード ID は入れない（末尾への連結でずれる）。
pub fn node_fingerprint(
    key: &Digest,
    rules: u32,
    seed: u64,
    level: u8,
    inputs: &[Fingerprint],
) -> Fingerprint {
    let mut h = Hasher::new("kura-fp-node-v1");
    h.raw(&key.0)
        .u32(rules)
        .u64(seed)
        .u8(level)
        .u32(u32::try_from(inputs.len()).unwrap_or(u32::MAX));
    for i in inputs {
        h.raw(&i.0.0);
    }
    Fingerprint(h.finish())
}

/// 量子化した出力の指紋：blake3("kura-fp-out-v1" ‖ 出力のノードの指紋 ‖ 量子化のバージョン・ビット・ディザ・シード ‖ 元のハッシュ)。
/// 量子化は元のハッシュを直接使う（ディザの乱数）ので元を足す。
pub fn quantized_fingerprint(node: Fingerprint, q: &Quantize, source: &Digest) -> Fingerprint {
    let dither = match q.dither {
        crate::doc::Dither::None => 0,
        crate::doc::Dither::Tpdf => 1,
    };
    Fingerprint(
        Hasher::new("kura-fp-out-v1")
            .raw(&node.0.0)
            .u32(u32::from(q.v))
            .u32(u32::from(q.bits))
            .u8(dither)
            .u64(q.seed)
            .raw(&source.0)
            .finish(),
    )
}

/// 申告した解析のキー：blake3("kura-fp-analysis-v1" ‖ 入力の指紋 ‖ 解析の ID ‖ バージョン ‖ 正規の引数のバイト列)。
pub fn analysis_fingerprint(
    input: Fingerprint,
    id: &str,
    v: u16,
    params: &serde_json::Value,
) -> Result<Fingerprint, EngineError> {
    let bytes = canonical_json(params)?;
    Ok(Fingerprint(
        Hasher::new("kura-fp-analysis-v1")
            .raw(&input.0.0)
            .bytes_with_len(id.as_bytes())
            .u32(u32::from(v))
            .bytes_with_len(&bytes)
            .finish(),
    ))
}

/// 指紋の付いた入力（`render_cached` に渡す）。`source` は元のファイルの内容のハッシュ（乱数のシードに使う）。
#[derive(Debug, Clone)]
pub struct FingerprintedInput {
    pub value: Value,
    pub source: Digest,
    pub fingerprint: Fingerprint,
}

impl FingerprintedInput {
    /// 値のダイジェストを指紋にした入力（テスト・合成の値）。
    pub fn new(value: Value, source: Digest) -> Result<Self, EngineError> {
        let fingerprint = Fingerprint::of_value(&value)?;
        Ok(Self {
            value,
            source,
            fingerprint,
        })
    }

    /// 読み取りの記録の値のダイジェストを指紋にした入力（`stamp` はこの値を読んだときの記録であること）。
    pub fn decoded(value: Value, source: Digest, stamp: &DecodeStamp) -> Self {
        Self {
            value,
            source,
            fingerprint: Fingerprint::of_decoded(stamp),
        }
    }
}

/// `render_cached` の選び。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderOptions {
    /// 出力のダイジェストを取る（保存・一括・照合。プレビューでは取らない）。取ったものは出力の指紋ごとに保持する。
    pub digests: bool,
    /// 編集中のノード。その入力と出力を固定する（追い出さない）。
    pub focus: Option<NodeId>,
    /// ヒットしても描き直してダイジェストと警告を照合し、違えば `Internal`（指紋の抜けを見つける。テストとファズ用）。
    pub verify_hits: bool,
}

/// 項目の由来。ヒット・差分の適用・解析・スポイトに使うのは `Exact` だけ（プレビューのレベルの計画のノードの値も、指紋のレベルで
/// 等倍と分かれるので `Exact` で入る。レベルの値が等倍の指紋にヒットすることはない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// 等倍で全体を描いた値。
    Exact,
    /// 前のバージョンの値に、変わった範囲だけを描き直して継ぎはぎした値（配信にだけ使う）。
    Patched,
    /// 範囲だけを描いた値（配信にだけ使う）。
    Partial,
    /// プレビューのレベル（1〜）で描いた値（近似。配信にだけ使う。段 10。render/preview.rs）。キャッシュには入れない（レベルの計画の
    /// ノードの値は、指紋のレベルで等倍と分かれるので `Exact` で入る）。
    Scaled,
}

/// キャッシュの数（累計。`CachedRender::stats` は 1 回の描画の使用量）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// 値がヒットしたノード。
    pub hits: u64,
    /// 値が外れて描いたノード。
    pub misses: u64,
    /// 入れた項目（値・解析）。
    pub inserted: u64,
    /// 共有を除いた大きさが上限を超えて入れなかった項目。
    pub refused: u64,
    /// 追い出した項目。
    pub evicted: u64,
    /// ヒットした解析。
    pub analysis_hits: u64,
    /// 解いた解析。
    pub analysis_solved: u64,
    /// ヒットを描き直して照合した数（`verify_hits`）。
    pub verified: u64,
    /// 保持していた出力のダイジェストを使った数。
    pub digest_hits: u64,
    /// 外れたノードのうち、前の出力に差分の適用（`Op::apply_appended`）で描いた数。
    pub appended: u64,
    /// 外れた継ぎ目の縮小（プレビューのレベル）のうち、変わったタイルだけを縮め直した数。
    pub rescaled: u64,
}

impl CacheStats {
    /// `before` からの増え分。
    pub fn since(&self, before: &CacheStats) -> CacheStats {
        CacheStats {
            hits: self.hits.saturating_sub(before.hits),
            misses: self.misses.saturating_sub(before.misses),
            inserted: self.inserted.saturating_sub(before.inserted),
            refused: self.refused.saturating_sub(before.refused),
            evicted: self.evicted.saturating_sub(before.evicted),
            analysis_hits: self.analysis_hits.saturating_sub(before.analysis_hits),
            analysis_solved: self.analysis_solved.saturating_sub(before.analysis_solved),
            verified: self.verified.saturating_sub(before.verified),
            digest_hits: self.digest_hits.saturating_sub(before.digest_hits),
            appended: self.appended.saturating_sub(before.appended),
            rescaled: self.rescaled.saturating_sub(before.rescaled),
        }
    }
}

/// ノード ID ごとの前回の描画（差分の適用で、前の引数と前の出力を引くため。§10）。前の出力の値は `output` の指紋で
/// キャッシュから引く（`Exact` だけ）。
#[derive(Clone)]
pub struct LastRun {
    /// 描いた実装（解決したバージョン）。
    pub op: Arc<dyn DynOp>,
    /// 型付きの引数（計画と共有する）。
    pub params: Arc<AnyParams>,
    /// ノードのキー。
    pub key: Digest,
    /// 入力の指紋（計画の順）。
    pub inputs: Vec<Fingerprint>,
    /// 文書の規則のバージョン。
    pub rules: u32,
    /// 操作に渡したシード（派生したシード）。
    pub seed: u64,
    /// 解像度のレベル。
    pub level: u8,
    /// 出力の指紋。
    pub output: Fingerprint,
    /// 操作の警告（ノードを付ける前）。
    pub apply_warnings: Vec<Issue>,
    /// メタデータを写像したときの警告（ノードを付ける前）。
    pub map_warnings: Vec<Issue>,
}

/// [`NodeCache::take_last`] で退避した前回の描画（不透明なハンドル）。
pub struct SavedLast(LastRun);

/// 項目の内容。
enum Stored {
    Value(Value),
    Analysis(AnyOutput),
}

struct Entry {
    stored: Stored,
    /// キャッシュ随伴内部状態（[`OpState`]。M24 段 3。`chunks`・`own` に合算計上される）。
    state: Option<Arc<dyn OpState>>,
    origin: Origin,
    apply_warnings: Vec<Issue>,
    map_warnings: Vec<Issue>,
    /// 出力のダイジェスト（取ったときだけ）。
    digest: Option<Digest>,
    tick: u64,
    /// この項目が数えている実体の番地（`Value` と `OpState` の合併。重なりなし）。
    chunks: Vec<usize>,
    /// 実体の外で数えるバイト数（解析の結果・`OpState::own_bytes` の合算）。
    own: u64,
}

/// ヒットした値と警告。
struct Hit {
    value: Value,
    apply_warnings: Vec<Issue>,
    map_warnings: Vec<Issue>,
}

/// キャッシュの項目数の安全上限（全ゼロ画像など 0 バイト計上の項目が無制限に溜まるのを防ぐ。M20 段 1）。
const MAX_ENTRIES: usize = 4096;

/// ノードのキャッシュ。エディタのセッションごとに 1 つ（`Send`。同時に 2 つの描画で使わない）。
pub struct NodeCache {
    engine: Option<u64>,
    entries: BTreeMap<Fingerprint, Entry>,
    /// 使った順の番号 → 指紋（小さいほど古い）。
    lru: BTreeMap<u64, Fingerprint>,
    tick: u64,
    /// 実体の番地 → (数えている項目・外の値の数, バイト数)。
    chunks: BTreeMap<usize, (u32, u64)>,
    /// 呼び出し側が持つ値（エディタの入力・配信のために持つ全体の値など）。数えるが追い出さない。登録した順。
    externals: Vec<(Value, Vec<usize>)>,
    /// 呼び出し側が持つ解析の結果（エディタが保持用の計画の状態の表など。M17 段 3）：キー → (結果, 数えるバイト数)。数えるが追い出さ
    /// ない。項目（`entries`）と同じキーは持たない（登録すると項目から移す）。
    external_analyses: BTreeMap<Fingerprint, (AnyOutput, u64)>,
    bytes: u64,
    capacity: u64,
    pins: BTreeSet<Fingerprint>,
    pub(super) stats: CacheStats,
    last: BTreeMap<NodeId, LastRun>,
    /// 前回の `render_cached`（変わった範囲を求めるため。段 10。delta.rs）。数えない。
    prev: Option<super::delta::PrevRender>,
}

impl NodeCache {
    /// 上限 `capacity` バイトの空のキャッシュ（0 なら何も保持しない）。
    pub fn new(capacity: u64) -> Self {
        Self {
            engine: None,
            entries: BTreeMap::new(),
            lru: BTreeMap::new(),
            tick: 0,
            chunks: BTreeMap::new(),
            externals: Vec::new(),
            external_analyses: BTreeMap::new(),
            bytes: 0,
            capacity,
            pins: BTreeSet::new(),
            stats: CacheStats::default(),
            last: BTreeMap::new(),
            prev: None,
        }
    }

    /// 上限（バイト）。
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// 上限を変える（下げたら、固定していないものを古い順に追い出す）。
    pub fn set_capacity(&mut self, capacity: u64) {
        self.capacity = capacity;
        self.evict_to(capacity);
    }

    /// 数えているバイト数（共有した実体は 1 度だけ。外の値を含む）。
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// 固定した項目のバイト数（固定したものどうしの共有は 1 度だけ）。
    pub fn pinned_bytes(&self) -> u64 {
        let mut seen = BTreeSet::new();
        let mut total = 0u64;
        for e in self.pins.iter().filter_map(|fp| self.entries.get(fp)) {
            total = total.saturating_add(e.own);
            for a in &e.chunks {
                if seen.insert(*a) {
                    total = total.saturating_add(self.chunks.get(a).map_or(0, |c| c.1));
                }
            }
        }
        total
    }

    /// 固定していないものを古い順に追い出して、`target` バイト以下にする（固定と外の値は残る）。残ったバイト数を返す。
    pub fn shrink_to(&mut self, target: u64) -> u64 {
        self.evict_to(target);
        self.bytes
    }

    /// 項目（値・解析）の数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 項目がなければ true。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 等倍で全体を描いた値（ヒットに使えるもの）を持っていれば true。
    pub fn contains(&self, fp: &Fingerprint) -> bool {
        self.entries
            .get(fp)
            .is_some_and(|e| e.origin == Origin::Exact && matches!(e.stored, Stored::Value(_)))
    }

    /// 申告した解析の結果（キーは `analysis_fingerprint`）を持っていれば true（使った順は変えない。範囲の描画の見積もりと、
    /// ストリーミング求解が要るかの判断に使う。M13 段 1）。
    pub fn contains_analysis(&self, fp: &Fingerprint) -> bool {
        self.external_analyses.contains_key(fp)
            || self
                .entries
                .get(fp)
                .is_some_and(|e| matches!(e.stored, Stored::Analysis(_)))
    }

    /// 申告した解析の結果（キーは `analysis_fingerprint`）を、使った順を変えずに引く（呼び出し側が保持するため。M17 段 3）。
    pub fn peek_analysis(&self, fp: &Fingerprint) -> Option<AnyOutput> {
        if let Some((out, _)) = self.external_analyses.get(fp) {
            return Some(out.clone());
        }
        match self.entries.get(fp) {
            Some(Entry {
                stored: Stored::Analysis(a),
                ..
            }) => Some(a.clone()),
            _ => None,
        }
    }

    /// 等倍で全体を描いた値（由来 Exact）を使った順を変えずに引く（エディタの［自動］など）。
    pub fn peek_value(&self, fp: &Fingerprint) -> Option<Value> {
        self.exact_value(fp)
    }

    /// 解析の結果をキャッシュへ入れる（エディタの［自動］で前段の入力を解析した結果を共有するため）。
    pub fn put_analysis(&mut self, key: Fingerprint, out: AnyOutput, bytes: u64) {
        self.insert(
            key,
            Stored::Analysis(out),
            Origin::Exact,
            Vec::new(),
            Vec::new(),
            bytes,
        );
    }

    /// 呼び出し側が持つ解析の結果（エディタが保持用の計画の状態の表など。M17 段 3）を、キー `key`・大きさ `bytes` で数えに入れる
    /// （追い出さない。同じキーの項目があれば項目から移す。同じキーの外の解析があれば入れ替える）。[`NodeCache::clear`] で
    /// 外れる。数えに足したバイト数を返す。
    pub fn register_external_analysis(
        &mut self,
        key: Fingerprint,
        out: AnyOutput,
        bytes: u64,
    ) -> u64 {
        self.remove(&key);
        if let Some((_, old)) = self.external_analyses.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old);
        }
        self.external_analyses.insert(key, (out, bytes));
        self.bytes = self.bytes.saturating_add(bytes);
        self.evict_to(self.capacity);
        bytes
    }

    /// 外の解析を外す（数えなくなったバイト数。登録していなければ None）。
    pub fn unregister_external_analysis(&mut self, key: &Fingerprint) -> Option<u64> {
        let (out, bytes) = self.external_analyses.remove(key)?;
        self.bytes = self.bytes.saturating_sub(bytes);
        drop(out);
        Some(bytes)
    }

    /// 外の解析を、ふつうの項目に戻す（使った順のいちばん新しいものとして入れ、上限を超えれば古い順に追い出す。上限より
    /// 大きければ入れない）。取り消しで前の計画に戻ったとき、残っていれば解き直さない。登録していなければ false。
    pub fn demote_external_analysis(&mut self, key: &Fingerprint) -> bool {
        let Some((out, bytes)) = self.external_analyses.remove(key) else {
            return false;
        };
        self.bytes = self.bytes.saturating_sub(bytes);
        self.insert(
            *key,
            Stored::Analysis(out),
            Origin::Exact,
            Vec::new(),
            Vec::new(),
            bytes,
        );
        true
    }

    /// 外の解析のキー（登録したキーの順）。
    pub fn external_analysis_keys(&self) -> Vec<Fingerprint> {
        self.external_analyses.keys().copied().collect()
    }

    /// 固定している指紋。
    pub fn pins(&self) -> &BTreeSet<Fingerprint> {
        &self.pins
    }

    /// 累計の数。
    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    /// ノードの前回の描画（差分の適用に使う）。
    pub fn last(&self, id: NodeId) -> Option<&LastRun> {
        self.last.get(&id)
    }

    /// ノードの前回の描画を一時退避する（表示用ヒストグラム等の別のレベルの描画が `SEAM_NODE` の前回レベルを上書きして
    /// 差分再縮小が外れるのを防ぐ）。
    pub fn take_last(&mut self, id: NodeId) -> Option<SavedLast> {
        self.last.remove(&id).map(SavedLast)
    }

    /// 退避したノードの前回の描画を戻す。
    pub fn restore_last(&mut self, id: NodeId, saved: SavedLast) {
        self.last.insert(id, saved.0);
    }

    /// `last` に記録されているすべての合成 `Downscale` 継ぎ目ノードの ID（M20 段 3 の複数継ぎ目保護用）。
    pub fn seam_last_ids(&self) -> Vec<NodeId> {
        self.last
            .iter()
            .filter(|(_, run)| run.op.id() == super::preview::DOWNSCALE_ID)
            .map(|(id, _)| *id)
            .collect()
    }

    /// 呼び出し側が持つ値（エディタの入力・配信のために持つ全体の値など）を数えに入れる（追い出さない。それと共有する項目は、
    /// 共有分を数え直さない。表示の値 `View` からは、由来 Exact のときのほかは `&Value` を取れない）。コピーを持ち、
    /// [`NodeCache::unregister_external`] か [`NodeCache::clear_externals`] で外すまで数える。足したバイト数を返す。
    pub fn register_external(&mut self, v: &Value) -> u64 {
        let chunks = unique_chunks(v);
        let added = self.add_chunks(&chunks);
        self.externals
            .push((v.clone(), chunks.into_iter().map(|(a, _)| a).collect()));
        self.evict_to(self.capacity);
        added
    }

    /// 外の値を 1 つ外す（入力や配信のために持つ値を入れ替えるとき）。`v` と同じ実体（同じ `Arc`、または実体チャンクが
    /// 空でないときはタイル・チャンネルの番地がすべて同じ）の外の値のうち、最後に登録したものを外してコピーを手放し、数えなく
    /// なったバイト数（ほかの外の値・項目と共有する部分は残るので含まない）を返す。登録していなければ `None`。
    pub fn unregister_external(&mut self, v: &Value) -> Option<u64> {
        let at = self
            .externals
            .iter()
            .rposition(|(held, _)| same_value_arc(held, v))
            .or_else(|| {
                let chunks: Vec<usize> = unique_chunks(v).into_iter().map(|(a, _)| a).collect();
                (!chunks.is_empty())
                    .then(|| self.externals.iter().rposition(|(_, c)| *c == chunks))
                    .flatten()
            })?;
        let (value, held) = self.externals.remove(at);
        let before = self.bytes;
        // 数を減らしてからコピーを落とす（番地はコピーを落とすまで使い回されない）
        self.release_chunks(&held);
        drop(value);
        Some(before.saturating_sub(self.bytes))
    }

    /// 外の値をすべて外す。
    pub fn clear_externals(&mut self) {
        for (_, chunks) in std::mem::take(&mut self.externals) {
            self.release_chunks(&chunks);
        }
    }

    /// すべてを捨てる（エンジンへの縛りも解く）。
    pub fn clear(&mut self) {
        let keep = self.capacity;
        let stats = self.stats;
        *self = Self::new(keep);
        self.stats = stats;
    }

    /// テスト用：指紋に値を直接入れる（`verify_hits` が指紋の抜けを見つけるか・`Exact` 以外をヒットに使わないかの確認）。
    /// 上限に収まらなければ入れない（false）。
    #[doc(hidden)]
    pub fn insert_raw(&mut self, fp: Fingerprint, value: Value, origin: Origin) -> bool {
        self.insert(fp, Stored::Value(value), origin, Vec::new(), Vec::new(), 0)
    }

    /// テスト用：指紋に値と随伴状態 [`OpState`] を直接入れる（M24 段 3 の計上・CoW 共有・容量フォールバック検証用）。
    #[doc(hidden)]
    pub fn insert_raw_with_state(
        &mut self,
        fp: Fingerprint,
        value: Value,
        state: Option<Arc<dyn OpState>>,
        origin: Origin,
    ) -> bool {
        self.insert_with_state(
            fp,
            Stored::Value(value),
            state,
            origin,
            Vec::new(),
            Vec::new(),
            0,
        )
    }

    /// テスト用：指定指紋の項目が随伴状態 [`OpState`] を保持しているか（容量フォールバックで脱落したかの検証用）。
    #[doc(hidden)]
    pub fn has_state(&self, fp: &Fingerprint) -> bool {
        self.entries.get(fp).is_some_and(|e| e.state.is_some())
    }

    /// エンジンに縛る（初めて使ったエンジン以外は `Internal`）。
    fn bind(&mut self, token: u64) -> Result<(), EngineError> {
        match self.engine {
            None => {
                self.engine = Some(token);
                Ok(())
            }
            Some(t) if t == token => Ok(()),
            Some(_) => Err(EngineError::Internal(
                "このキャッシュは別のエンジンで使ったものです（登録表・上限の違う値を混ぜない）"
                    .into(),
            )),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    /// 項目を使ったことにする（使った順の番号を新しくする）。
    fn touch(&mut self, fp: &Fingerprint) {
        let tick = self.next_tick();
        if let Some(e) = self.entries.get_mut(fp) {
            self.lru.remove(&e.tick);
            e.tick = tick;
            self.lru.insert(tick, *fp);
        }
    }

    /// 等倍で全体を描いた値を引く（使った順を新しくする）。
    fn get_value(&mut self, fp: &Fingerprint) -> Option<Hit> {
        let hit = match self.entries.get(fp) {
            Some(Entry {
                stored: Stored::Value(v),
                origin: Origin::Exact,
                apply_warnings,
                map_warnings,
                ..
            }) => Hit {
                value: v.clone(),
                apply_warnings: apply_warnings.clone(),
                map_warnings: map_warnings.clone(),
            },
            _ => return None,
        };
        self.touch(fp);
        Some(hit)
    }

    /// 入力境界で作業色空間へ変換した値をキャッシュから静かに引く（`stats.hits` を数えない）。
    pub(super) fn get_value_silent(&mut self, fp: &Fingerprint) -> Option<Value> {
        self.get_value(fp).map(|h| h.value)
    }

    /// 入力境界で作業色空間へ変換した値をキャッシュへ静かに入れる（容量・LRU には計上し、`stats` は動かさない）。
    pub(super) fn insert_input_converted(&mut self, fp: Fingerprint, value: Value) {
        let before = self.stats;
        self.insert(
            fp,
            Stored::Value(value),
            Origin::Exact,
            Vec::new(),
            Vec::new(),
            0,
        );
        self.stats = before;
    }

    /// 等倍で全体を描いた値（差分の適用の前の出力）。使った順は変えない（差分の適用を使えなかったときに、追い出しの順を
    /// 変えないため。使えたら新しい値が入る）。
    pub(super) fn exact_value(&self, fp: &Fingerprint) -> Option<Value> {
        match self.entries.get(fp) {
            Some(Entry {
                stored: Stored::Value(v),
                origin: Origin::Exact,
                ..
            }) => Some(v.clone()),
            _ => None,
        }
    }

    /// 等倍で全体を描いた値と随伴状態 [`OpState`] を、使った順を変えずに引く（M24 段 3 の追記差分適用用）。
    pub(super) fn exact_value_and_state(
        &self,
        fp: &Fingerprint,
    ) -> Option<(Value, Option<Arc<dyn OpState>>)> {
        match self.entries.get(fp) {
            Some(Entry {
                stored: Stored::Value(v),
                state,
                origin: Origin::Exact,
                ..
            }) => Some((v.clone(), state.clone())),
            _ => None,
        }
    }

    /// 解析の結果を引く（外の解析を含む）。
    pub(super) fn get_analysis(&mut self, fp: &Fingerprint) -> Option<AnyOutput> {
        if let Some((out, _)) = self.external_analyses.get(fp) {
            return Some(out.clone());
        }
        let out = match self.entries.get(fp) {
            Some(Entry {
                stored: Stored::Analysis(a),
                ..
            }) => a.clone(),
            _ => return None,
        };
        self.touch(fp);
        Some(out)
    }

    /// 保持した出力のダイジェスト。
    fn digest_of(&self, fp: &Fingerprint) -> Option<Digest> {
        self.entries.get(fp).and_then(|e| e.digest)
    }

    /// 出力のダイジェストを保持する（項目があるときだけ）。
    fn set_digest(&mut self, fp: &Fingerprint, d: Digest) {
        if let Some(e) = self.entries.get_mut(fp) {
            e.digest = Some(d);
        }
    }

    /// 実体を数えに足す（すでに数えている番地は数だけ増やす）。足したバイト数を返す。
    fn add_chunks(&mut self, chunks: &[(usize, u64)]) -> u64 {
        let mut added = 0u64;
        for (a, b) in chunks {
            let c = self.chunks.entry(*a).or_insert((0, *b));
            if c.0 == 0 {
                added = added.saturating_add(*b);
            }
            c.0 = c.0.saturating_add(1);
        }
        self.bytes = self.bytes.saturating_add(added);
        added
    }

    /// 実体の数を減らし、どこからも数えなくなった番地を消す。
    fn release_chunks(&mut self, chunks: &[usize]) {
        for a in chunks {
            if let Some(c) = self.chunks.get_mut(a) {
                c.0 = c.0.saturating_sub(1);
                if c.0 == 0 {
                    let b = c.1;
                    self.chunks.remove(a);
                    self.bytes = self.bytes.saturating_sub(b);
                }
            }
        }
    }

    /// 追い出せない項目（`externals`・`external_analyses`・`pins` に載る項目）へ `chunks`・`own` を足した最小総バイト数。
    /// `OpState` 同梱時に固定分＋新項目が容量を圧迫するかを正確に判定するために使う（M24 段 3）。
    fn floor_bytes_with(&self, chunks: &[(usize, u64)], own: u64) -> u64 {
        let mut seen = BTreeSet::new();
        let mut total = own;
        for (_, bytes) in self.external_analyses.values() {
            total = total.saturating_add(*bytes);
        }
        for (_, ext_chunks) in &self.externals {
            for a in ext_chunks {
                if seen.insert(*a) {
                    total = total.saturating_add(self.chunks.get(a).map_or(0, |c| c.1));
                }
            }
        }
        for e in self.pins.iter().filter_map(|p| self.entries.get(p)) {
            total = total.saturating_add(e.own);
            for a in &e.chunks {
                if seen.insert(*a) {
                    total = total.saturating_add(self.chunks.get(a).map_or(0, |c| c.1));
                }
            }
        }
        for &(a, b) in chunks {
            if seen.insert(a) {
                total = total.saturating_add(b);
            }
        }
        total
    }

    /// 項目を入れる（随伴状態なし）。
    fn insert(
        &mut self,
        fp: Fingerprint,
        stored: Stored,
        origin: Origin,
        apply_warnings: Vec<Issue>,
        map_warnings: Vec<Issue>,
        own: u64,
    ) -> bool {
        self.insert_with_state(fp, stored, None, origin, apply_warnings, map_warnings, own)
    }

    /// 項目と任意の随伴状態 [`OpState`] を入れる（同じ指紋があれば入れ替える）。
    ///
    /// - `Value + OpState` の増分（または固定分との合算）が上限を超える場合、**`OpState` のみを落として `Value` 単独で
    ///   格納するフォールバック**を行う（M24 段 3。docs/editing.md §24.4）。
    /// - `Value` 単独でも共有を除いた大きさが上限を超えるものは入れない（`stats.refused += 1`）。
    /// - 入れたあと、上限まで固定していないものを古い順に追い出す。残っていれば true。
    #[allow(clippy::too_many_arguments)]
    fn insert_with_state(
        &mut self,
        fp: Fingerprint,
        stored: Stored,
        mut state: Option<Arc<dyn OpState>>,
        origin: Origin,
        apply_warnings: Vec<Issue>,
        map_warnings: Vec<Issue>,
        own: u64,
    ) -> bool {
        // 範囲の描画で作った値（無効なタイルのある値）は入れない（ヒットに使えないため）
        if let Stored::Value(v) = &stored
            && !v.is_complete()
        {
            self.stats.refused += 1;
            return false;
        }
        // 呼び出し側が持つ解析と同じキーは入れない（同じ結果を二重に数えない）
        if matches!(stored, Stored::Analysis(_)) && self.external_analyses.contains_key(&fp) {
            return true;
        }
        self.remove(&fp);
        if self.capacity == 0 {
            self.stats.refused += 1;
            return false;
        }
        let val_chunks = match &stored {
            Stored::Value(v) => unique_chunks(v),
            Stored::Analysis(_) => Vec::new(),
        };
        let (chunks, total_own) = if let Some(ref st) = state {
            let mut merged: BTreeMap<usize, u64> = val_chunks.iter().copied().collect();
            for (a, b) in st.chunks() {
                merged.entry(a).or_insert(b);
            }
            let all_chunks: Vec<(usize, u64)> = merged.into_iter().collect();
            let combined_own = own.saturating_add(st.own_bytes());
            let new_bytes_with_state = all_chunks
                .iter()
                .filter(|(a, _)| !self.chunks.contains_key(a))
                .fold(combined_own, |acc, (_, b)| acc.saturating_add(*b));
            let fits_with_state = new_bytes_with_state <= self.capacity
                && (self.bytes.saturating_add(new_bytes_with_state) <= self.capacity
                    || self.floor_bytes_with(&all_chunks, combined_own) <= self.capacity);
            if fits_with_state {
                (all_chunks, combined_own)
            } else {
                // `Value + OpState` が上限を超えるため `OpState` を落とし、`Value` 単独格納を試みる
                state = None;
                (val_chunks, own)
            }
        } else {
            (val_chunks, own)
        };
        let new_bytes = chunks
            .iter()
            .filter(|(a, _)| !self.chunks.contains_key(a))
            .fold(total_own, |acc, (_, b)| acc.saturating_add(*b));
        if new_bytes > self.capacity {
            self.stats.refused += 1;
            return false;
        }
        self.add_chunks(&chunks);
        self.bytes = self.bytes.saturating_add(total_own);
        let tick = self.next_tick();
        self.lru.insert(tick, fp);
        self.entries.insert(
            fp,
            Entry {
                stored,
                state,
                origin,
                apply_warnings,
                map_warnings,
                digest: None,
                tick,
                chunks: chunks.into_iter().map(|(a, _)| a).collect(),
                own: total_own,
            },
        );
        self.stats.inserted += 1;
        self.evict_to(self.capacity);
        self.entries.contains_key(&fp)
    }

    /// 項目を消す（数を減らしてから値を落とす。番地は値を落とすまで使い回されない）。
    fn remove(&mut self, fp: &Fingerprint) -> bool {
        let Some(entry) = self.entries.remove(fp) else {
            return false;
        };
        self.lru.remove(&entry.tick);
        self.release_chunks(&entry.chunks);
        self.bytes = self.bytes.saturating_sub(entry.own);
        drop(entry);
        true
    }

    /// 固定していないものを古い順に追い出して、`limit` バイト以下・項目数上限以下にする（`limit == 0` なら固定外をすべて
    /// 追い出す）。
    fn evict_to(&mut self, limit: u64) {
        while self.bytes > limit || limit == 0 || self.entries.len() > MAX_ENTRIES {
            let victim = self
                .lru
                .values()
                .find(|fp| !self.pins.contains(fp))
                .copied();
            let Some(fp) = victim else { break };
            self.remove(&fp);
            self.stats.evicted += 1;
        }
    }

    // 段 10：範囲の描画（area.rs）と変わった範囲（delta.rs）が使う API

    /// エンジンに縛る（`bind`）。
    pub(crate) fn bind_engine(&mut self, token: u64) -> Result<(), EngineError> {
        self.bind(token)
    }

    /// 等倍で全体を描いた値を引く（値・操作の警告・写像の警告）。ヒットの数を数える。
    pub(crate) fn hit(&mut self, fp: &Fingerprint) -> Option<(Value, Vec<Issue>, Vec<Issue>)> {
        let hit = self.get_value(fp)?;
        self.stats.hits += 1;
        Some((hit.value, hit.apply_warnings, hit.map_warnings))
    }

    /// 前回の `render_cached` を取り出す。
    pub(crate) fn take_prev(&mut self) -> Option<super::delta::PrevRender> {
        self.prev.take()
    }

    /// 今回の `render_cached` を前回として保持する。
    pub(crate) fn set_prev(&mut self, prev: super::delta::PrevRender) {
        self.prev = Some(prev);
    }

    /// 等倍で全体を描いた（かヒットした）ノードの、今回の描画を前回として保持する（次の差分の適用・継ぎ目の縮小の差分に使う）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_last(
        &mut self,
        plan: &Plan,
        node: &PlannedNode,
        in_fps: Vec<Fingerprint>,
        source: &Digest,
        output: Fingerprint,
        apply_warnings: &[Issue],
        map_warnings: &[Issue],
    ) {
        self.last.insert(
            node.id,
            LastRun {
                op: node.op.clone(),
                params: node.params.clone(),
                key: node.key,
                inputs: in_fps,
                rules: plan.rules,
                seed: node_seed(node, source),
                level: node.level,
                output,
                apply_warnings: apply_warnings.to_vec(),
                map_warnings: map_warnings.to_vec(),
            },
        );
    }

    /// 描く前の固定：描いている途中の追い出しでヒットが外れないように、ヒットする予定のもの（等倍で全体を描いた値を持つノード・
    /// 出力）と focus のピン集合（自身の入出力・解析 ＋ 出力経路上の合流先の不変側入力［容量安全弁つき］）を固定する。
    pub(super) fn pin_before(
        &mut self,
        plan: &Plan,
        fps: &Fingerprints,
        input_fps: &BTreeMap<InputId, Fingerprint>,
        focus: Option<NodeId>,
    ) {
        let mut pins = self.select_focus_pins(plan, fps, input_fps, focus, true);
        for node in plan.nodes.iter().filter(|n| n.enabled) {
            if let Some(fp) = fps.nodes.get(&node.id)
                && self.contains(fp)
            {
                pins.insert(*fp);
            }
            for (need, port) in node.needs.iter().zip(&node.need_ports) {
                if let Some(port_fp) = lookup(&fps.nodes, input_fps, port)
                    && let Ok(key) = analysis_fingerprint(port_fp, need.id, need.v, &need.params)
                    && self.contains_analysis(&key)
                {
                    pins.insert(key);
                }
            }
        }
        for fp in input_fps.values() {
            if self.contains(fp) {
                pins.insert(*fp);
            }
        }
        for (_, fp) in &fps.outputs {
            if self.contains(fp) {
                pins.insert(*fp);
            }
        }
        self.pins = pins;
    }

    /// 描いたあと：focus のピン集合（描画後の実チャンク量に対して容量安全弁を再適用したもの）だけを固定し、
    /// 上限まで追い出し、今の計画にないノードの前回の描画を捨てる。
    pub(super) fn unpin_after(
        &mut self,
        plan: &Plan,
        fps: &Fingerprints,
        input_fps: &BTreeMap<InputId, Fingerprint>,
        focus: Option<NodeId>,
    ) {
        self.pins = self.select_focus_pins(plan, fps, input_fps, focus, false);
        self.evict_to(self.capacity);
        let live: BTreeSet<NodeId> = plan.nodes.iter().map(|n| n.id).collect();
        self.last.retain(|id, _| live.contains(id));
    }

    /// focus の基本ピン（自身の入出力・申告解析）に加え、focus から出力へ至る経路上にある合流ノードの
    /// 非編集側入力（メインチェーン合成結果・固定マスク等）と、作業色空間の変換済み入力（`self.entries` に実在するもの）を
    /// 優先して固定する（M20 段 4・段 6。docs/editing.md §20.4・§20.6）。
    /// レベル 0 はキャッシュ上限の 50%、レベル 1〜3 は上限の 75% を追加ピンの安全弁とし、キャッシュ圧迫による `Limit` 破綻を防ぐ。
    ///
    /// - `before_render == true`（`pin_before`）：未登録のノードも `Op::output_bytes`（全ゼロ `image.blank` は 0 B）で保守的に見積もる。
    /// - `before_render == false`（`unpin_after`）：描画完了後に `self.entries` に載っていない指紋（レベル 0 部分表示の
    ///   `Origin::Partial` 等）は実占有 0 B かつ追い出し対象外なので架空計上せず、実在エントリだけを実チャンク重複除外量で収める。
    fn select_focus_pins(
        &self,
        plan: &Plan,
        fps: &Fingerprints,
        input_fps: &BTreeMap<InputId, Fingerprint>,
        focus: Option<NodeId>,
        before_render: bool,
    ) -> BTreeSet<Fingerprint> {
        let mut pins = focus_pins(plan, fps, input_fps, focus);
        if self.capacity == 0 {
            return pins;
        }
        let candidates = focus
            .map(|focus_id| merge_pin_candidates(plan, fps, focus_id))
            .unwrap_or_default();
        let converted_inputs: Vec<Fingerprint> = if plan.working_color_space.is_some() {
            input_fps
                .values()
                .copied()
                .filter(|fp| self.entries.contains_key(fp))
                .collect()
        } else {
            Vec::new()
        };
        if candidates.is_empty() && converted_inputs.is_empty() {
            return pins;
        }
        let cap = if plan.level == 0 {
            self.capacity / 2
        } else {
            self.capacity.saturating_mul(3) / 4
        };
        let mut seen_chunks: BTreeSet<usize> = BTreeSet::new();
        let mut pinned_total = 0u64;
        for fp in &pins {
            if let Some(e) = self.entries.get(fp) {
                pinned_total = pinned_total.saturating_add(e.own);
                for a in &e.chunks {
                    if seen_chunks.insert(*a) {
                        pinned_total =
                            pinned_total.saturating_add(self.chunks.get(a).map_or(0, |c| c.1));
                    }
                }
            }
        }
        // 描画前（pin_before）だけ、未登録の基本 focus ピンも Op::output_bytes で保守的に計上し、レベル 0 での過剰ピンを防ぐ
        if before_render
            && let Some(focus_id) = focus
            && let Some(focus_node) = plan.nodes.iter().find(|n| n.id == focus_id)
        {
            let mut counted_uncached: BTreeSet<Fingerprint> = BTreeSet::new();
            let focus_inputs: &[PortRef] = if focus_node.enabled {
                &focus_node.inputs
            } else {
                &focus_node.inputs[..focus_node.inputs.len().min(1)]
            };
            for r in focus_inputs
                .iter()
                .copied()
                .chain(std::iter::once(PortRef::Node { id: focus_id }))
            {
                if let PortRef::Node { id } = r
                    && let Some(fp) = fps.nodes.get(&id)
                    && !self.entries.contains_key(fp)
                    && counted_uncached.insert(*fp)
                {
                    pinned_total = pinned_total.saturating_add(plan_node_output_bytes(plan, id));
                }
            }
        }
        for (fp, node_id) in candidates {
            if pins.contains(&fp) {
                continue;
            }
            let (delta, new_chunks) = match self.entries.get(&fp) {
                Some(e) => {
                    let mut d = e.own;
                    let mut add = Vec::new();
                    for a in &e.chunks {
                        if !seen_chunks.contains(a) {
                            d = d.saturating_add(self.chunks.get(a).map_or(0, |c| c.1));
                            add.push(*a);
                        }
                    }
                    (d, add)
                }
                None => {
                    if !before_render {
                        continue;
                    }
                    (plan_node_output_bytes(plan, node_id), Vec::new())
                }
            };
            if pinned_total.saturating_add(delta) <= cap {
                pins.insert(fp);
                pinned_total = pinned_total.saturating_add(delta);
                seen_chunks.extend(new_chunks);
            }
        }
        // 作業色空間の変換済み入力（`self.entries` に実在するもの）も安全弁 `cap` の範囲内で優先ピン維持する。
        // レベル 0 パン（`focus == None`）や下流ノード編集中に 24MP 変換済み入力が追い出されて毎回再変換するのを防ぐ（M20 段 6）。
        for fp in converted_inputs {
            if pins.contains(&fp) {
                continue;
            }
            let Some(e) = self.entries.get(&fp) else {
                continue;
            };
            let mut delta = e.own;
            let mut add = Vec::new();
            for a in &e.chunks {
                if !seen_chunks.contains(a) {
                    delta = delta.saturating_add(self.chunks.get(a).map_or(0, |c| c.1));
                    add.push(*a);
                }
            }
            if pinned_total.saturating_add(delta) <= cap {
                pins.insert(fp);
                pinned_total = pinned_total.saturating_add(delta);
                seen_chunks.extend(add);
            }
        }
        pins
    }
}

/// 計画内のノード `id` の出力値ヒープ見積もり（`Op::output_bytes` に委譲し、全ゼロ `image.blank` 等は 0 B とする）。
/// 無効ノードは入力 0 をそのまま通すため、辿った先の有効ノードまたは入力の大きさを返す。
fn plan_node_output_bytes(plan: &Plan, mut id: NodeId) -> u64 {
    for _ in 0..=plan.nodes.len() {
        let Some(node) = plan.nodes.iter().find(|n| n.id == id) else {
            return 0;
        };
        if !node.enabled {
            match node.inputs.first() {
                Some(PortRef::Node { id: prev }) => {
                    id = *prev;
                    continue;
                }
                Some(PortRef::Input { id: inp }) => {
                    return plan.inputs.get(inp).map_or(0, Shape::value_bytes);
                }
                None => return 0,
            }
        }
        if node.lifted {
            return node.inferred.shape.value_bytes();
        }
        let in_shapes: Option<Vec<Shape>> = node
            .inputs
            .iter()
            .map(|r| match r {
                PortRef::Input { id } => plan.inputs.get(id).copied(),
                PortRef::Node { id } => plan.node_shape(*id),
            })
            .collect();
        if let Some(in_shapes) = in_shapes
            && let Ok(bytes) =
                node.op
                    .output_bytes(node.params.as_ref(), &in_shapes, &node.inferred.shape)
        {
            return bytes;
        }
        return node.inferred.shape.value_bytes();
    }
    0
}

/// 2 つの値が同じ `Arc` 実体を指しているか（全ゼロ画像など `chunks` が空になる値同士を取り違えないため）。
fn same_value_arc(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Image(x), Value::Image(y)) => Arc::ptr_eq(x, y),
        (Value::Frames(x), Value::Frames(y)) => Arc::ptr_eq(x, y),
        (Value::Audio(x), Value::Audio(y)) => Arc::ptr_eq(x, y),
        _ => false,
    }
}

/// 値の実体の（番地, バイト数）。同じ番地は 1 つにする。
fn unique_chunks(v: &Value) -> Vec<(usize, u64)> {
    let mut list = Vec::new();
    v.chunks(&mut list);
    let unique: BTreeMap<usize, u64> = list.into_iter().collect();
    unique.into_iter().collect()
}

/// ノードと出力の指紋。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprints {
    /// 入力の実効指紋（作業色空間が指定されていれば派生指紋）。
    pub inputs: BTreeMap<InputId, Fingerprint>,
    /// ノードの出力の指紋（外したノードは入力 0 の指紋）。
    pub nodes: BTreeMap<NodeId, Fingerprint>,
    /// 出力の指紋（量子化した出力は量子化の指紋）。
    pub outputs: Vec<(OutputId, Fingerprint)>,
}

impl Fingerprints {
    /// ポートの指紋を引く（入力ポートは作業色空間を反映した実効指紋）。
    pub fn port(&self, port: PortRef) -> Option<Fingerprint> {
        lookup(&self.nodes, &self.inputs, &port)
    }
}

/// `render_cached` の出力 1 つ。
#[derive(Debug, Clone)]
pub struct CachedOutput {
    pub id: OutputId,
    pub value: Value,
    /// 出力の指紋。
    pub fingerprint: Fingerprint,
    /// ダイジェスト（`RenderOptions::digests` のときだけ）。
    pub digest: Option<Digest>,
}

/// `render_cached` の結果。値・警告は `Engine::render` と同じ。
#[derive(Debug, Clone)]
pub struct CachedRender {
    pub outputs: Vec<CachedOutput>,
    pub warnings: Vec<Issue>,
    /// この描画の数（ヒット・外れ・解析など）。
    pub stats: CacheStats,
    /// 前回の `render_cached`（同じキャッシュ）から変わった範囲（段 10。前回がなければ全体）。
    pub changed: super::delta::Changed,
}

impl Engine {
    /// ノードと出力の指紋（描かない）。入力の指紋は `inputs` のもの。外したノードは入力 0 の指紋。
    pub fn fingerprints(
        &self,
        plan: &Plan,
        inputs: &BTreeMap<InputId, FingerprintedInput>,
    ) -> Result<Fingerprints, EngineError> {
        let source = primary_source(plan, inputs);
        let input_fps = effective_input_fps(plan, inputs);
        let node_shapes: BTreeMap<NodeId, Shape> = plan
            .nodes
            .iter()
            .map(|n| (n.id, n.inferred.shape))
            .collect();
        let mut nodes: BTreeMap<NodeId, Fingerprint> = BTreeMap::new();
        for node in &plan.nodes {
            let ins =
                node_input_fingerprints_with_shapes(plan, &node_shapes, node, &nodes, &input_fps)?;
            let fp = if node.enabled && node.op.id() == super::preview::DOWNSCALE_ID {
                // プレビューのレベルの継ぎ目の縮小：レベルの入力の派生の指紋
                let seam = ins.first().ok_or_else(|| {
                    EngineError::Internal("継ぎ目の縮小に入力がありません".into())
                })?;
                super::preview::level_fingerprint(*seam, node.level, plan.rules)
            } else if node.enabled {
                node_fingerprint(
                    &node.key,
                    plan.rules,
                    node_seed(node, &source),
                    node.level,
                    &ins,
                )
            } else {
                *ins.first()
                    .ok_or_else(|| EngineError::Internal("外したノードに入力がありません".into()))?
            };
            nodes.insert(node.id, fp);
        }
        let outputs = plan
            .outputs
            .iter()
            .map(|(id, from, _, q)| {
                let fp = lookup(&nodes, &input_fps, from)
                    .ok_or_else(|| bad_input("出力の入力がありません"))?;
                Ok((
                    *id,
                    match q {
                        Some(q) => quantized_fingerprint(fp, q, &source),
                        None => fp,
                    },
                ))
            })
            .collect::<Result<Vec<_>, EngineError>>()?;
        Ok(Fingerprints {
            inputs: input_fps,
            nodes,
            outputs,
        })
    }

    /// キャッシュを引きながら描く（エディタの経路。値・警告は `render` と同じ）。ヒットしたノードは値と警告を再生し、外れたノードは
    /// 描いて入れる。申告した解析も (入力の指紋, ID, バージョン, 引数) で引く。エラー・中止は入れない（中止までに描き終えたノードの
    /// 値は残る）。解析は既定の解き方（`Solve`）で解く。別のエンジンのキャッシュ・計画は `Internal`。
    pub fn render_cached(
        &self,
        plan: &Plan,
        inputs: &BTreeMap<InputId, FingerprintedInput>,
        cache: &mut NodeCache,
        opts: &RenderOptions,
        mon: &dyn Monitor,
    ) -> Result<CachedRender, EngineError> {
        if plan.engine != self.token {
            return Err(EngineError::Internal(
                "別のエンジンで作った計画です（キャッシュの指紋が登録表に縛られないため）".into(),
            ));
        }
        if plan.level != 0 && opts.digests {
            return Err(EngineError::Unsupported(
                "縮小のレベルの値のダイジェストは取りません（レベルの値は保存・照合に使いません）"
                    .into(),
            ));
        }
        cache.bind(self.token)?;
        if inputs.len() != plan.inputs.len() {
            return Err(bad_input("入力の数が計画と違います"));
        }
        self.check_inputs(plan, |id| inputs.get(&id).map(|v| &v.value))?;
        let fps = self.fingerprints(plan, inputs)?;
        let input_fps = fps.inputs.clone();
        cache.pin_before(plan, &fps, &input_fps, opts.focus);
        let before = cache.stats;
        let result = self.render_cached_inner(plan, inputs, &fps, &input_fps, cache, opts, mon);
        cache.unpin_after(plan, &fps, &input_fps, opts.focus);
        let (outputs, warnings) = result?;
        let changed = super::delta::track(plan, inputs, cache, &outputs);
        Ok(CachedRender {
            outputs,
            warnings,
            stats: cache.stats.since(&before),
            changed,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_cached_inner(
        &self,
        plan: &Plan,
        inputs: &BTreeMap<InputId, FingerprintedInput>,
        fps: &Fingerprints,
        input_fps: &BTreeMap<InputId, Fingerprint>,
        cache: &mut NodeCache,
        opts: &RenderOptions,
        mon: &dyn Monitor,
    ) -> Result<(Vec<CachedOutput>, Vec<Issue>), EngineError> {
        let source = primary_source(plan, inputs);
        // 縮小レベルの計画（!verify_hits）では、SEAM_NODE ヒット＋解析キャッシュヒットのときに
        // 追い出された等倍上流ノードを描き直さない（レベルの警告は保証しない。docs/editing.md §12.7）
        let needed = if plan.level != 0 && !opts.verify_hits {
            let cache_ref = &*cache;
            Some(needed_for_outputs(
                plan,
                &|n| {
                    fps.nodes
                        .get(&n.id)
                        .is_some_and(|fp| cache_ref.contains(fp))
                },
                &|n, k| {
                    let (Some(need), Some(port)) = (n.needs.get(k), n.need_ports.get(k)) else {
                        return Ok(false);
                    };
                    let Some(port_fp) = lookup(&fps.nodes, input_fps, port) else {
                        return Ok(false);
                    };
                    let key = analysis_fingerprint(port_fp, need.id, need.v, &need.params)?;
                    Ok(cache_ref.contains_analysis(&key))
                },
            )?)
        } else {
            None
        };
        let needed_inputs: Option<BTreeSet<InputId>> = if plan.working_color_space.is_some() {
            let mut set = BTreeSet::new();
            for (_, from, _, _) in &plan.outputs {
                if let PortRef::Input { id } = *from {
                    set.insert(id);
                }
            }
            for node in &plan.nodes {
                if needed.as_ref().is_some_and(|s| !s.contains(&node.id)) {
                    continue;
                }
                if !node.enabled {
                    if let Some(PortRef::Input { id }) = node.inputs.first() {
                        set.insert(*id);
                    }
                    continue;
                }
                let hit = !opts.verify_hits
                    && fps.nodes.get(&node.id).is_some_and(|fp| cache.contains(fp));
                if !hit {
                    for r in node.inputs.iter().chain(&node.need_ports) {
                        if let PortRef::Input { id } = *r {
                            set.insert(id);
                        }
                    }
                }
            }
            Some(set)
        } else {
            None
        };
        let raw_values: BTreeMap<InputId, Value> =
            inputs.iter().map(|(k, v)| (*k, v.value.clone())).collect();
        let (input_values, mut warnings) = prepare_inputs_cached(
            plan,
            &raw_values,
            input_fps,
            needed_inputs.as_ref(),
            cache,
            mon,
        )?;
        let mut values: BTreeMap<NodeId, Value> = BTreeMap::new();
        let mut progress = super::Progress::start(plan, mon);
        for (i, node) in plan.nodes.iter().enumerate() {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            if needed.as_ref().is_some_and(|s| !s.contains(&node.id)) {
                progress.node_done(node);
                continue;
            }
            let fp = *fps
                .nodes
                .get(&node.id)
                .ok_or_else(|| EngineError::Internal("ノードの指紋がありません".into()))?;
            let (out, apply_warnings, map_warnings) = if !node.enabled {
                (
                    pass_through_port(node, &values, &input_values)?,
                    Vec::new(),
                    Vec::new(),
                )
            } else {
                let in_fps = node_input_fingerprints(plan, node, &fps.nodes, input_fps)?;
                let (value, apply_warnings, map_warnings) = match cache.get_value(&fp) {
                    Some(hit) => {
                        cache.stats.hits += 1;
                        if opts.verify_hits {
                            let ins = node_inputs(node, &values, &input_values)?;
                            let need_vals = node_need_values(node, &values, &input_values);
                            self.verify_hit(plan, node, &ins, &need_vals, &source, mon, &hit, fp)?;
                            cache.stats.verified += 1;
                        }
                        (hit.value, hit.apply_warnings, hit.map_warnings)
                    }
                    None => {
                        let ins = node_inputs(node, &values, &input_values)?;
                        let need_fps = node_need_fingerprints(node, &fps.nodes, input_fps)?;
                        let need_vals = node_need_values(node, &values, &input_values);
                        let run = self.draw_miss(
                            plan, node, &ins, &in_fps, &need_vals, &need_fps, &source, fp, cache,
                            opts, None, mon,
                        )?;
                        (run.value, run.apply_warnings, run.map_warnings)
                    }
                };
                cache.record_last(
                    plan,
                    node,
                    in_fps,
                    &source,
                    fp,
                    &apply_warnings,
                    &map_warnings,
                );
                (value, apply_warnings, map_warnings)
            };
            check_node_shape(node, &out)?;
            let mut all = apply_warnings;
            all.extend(map_warnings);
            push_warnings(&mut warnings, node.id, all);
            values.insert(node.id, out);
            for id in plan.released_after(i) {
                values.remove(id);
            }
            progress.node_done(node);
        }
        let mut outputs = Vec::with_capacity(plan.outputs.len());
        for ((id, from, _, quantize), (_, out_fp)) in plan.outputs.iter().zip(&fps.outputs) {
            let mut value = lookup(&values, &input_values, from)
                .ok_or_else(|| EngineError::Internal("出力の値がありません".into()))?;
            if let (Some(q), Value::Audio(a)) = (quantize, &value) {
                value = quantized_output(cache, a, q, *out_fp, &source, opts.verify_hits, mon)?;
            }
            let digest = if opts.digests {
                Some(match cache.digest_of(out_fp) {
                    Some(d) => {
                        cache.stats.digest_hits += 1;
                        if opts.verify_hits && value.digest()? != d {
                            return Err(EngineError::Internal(format!(
                                "保持した出力のダイジェストが値と違います（指紋 {out_fp}）"
                            )));
                        }
                        d
                    }
                    None => {
                        let d = value.digest()?;
                        cache.set_digest(out_fp, d);
                        d
                    }
                })
            } else {
                None
            };
            outputs.push(CachedOutput {
                id: *id,
                value,
                fingerprint: *out_fp,
                digest,
            });
        }
        Ok((outputs, warnings))
    }

    /// 外れたノードを描いて、由来 Exact で入れる（`render_cached` と `render_area` の外れの経路。外れの数を数える）。継ぎ目の縮小は
    /// 変わったタイルだけ縮め直し（preview.rs）、前回の出力に差分の適用で描けるなら描き（incremental.rs）、描けなければ全体で
    /// 描く（申告した解析はキャッシュから引く）。`ins` は等倍で全体を描いた値（指紋 `in_fps` の値）であること。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_miss(
        &self,
        plan: &Plan,
        node: &PlannedNode,
        ins: &[Value],
        in_fps: &[Fingerprint],
        need_vals: &[Option<Value>],
        need_fps: &[Fingerprint],
        source: &Digest,
        fp: Fingerprint,
        cache: &mut NodeCache,
        opts: &RenderOptions,
        mut presolved: Option<&mut super::area::Presolved>,
        mon: &dyn Monitor,
    ) -> Result<super::NodeRun, EngineError> {
        cache.stats.misses += 1;
        let appended = if node.op.id() == super::preview::DOWNSCALE_ID {
            let run = self.render_rescaled(plan, node, ins, cache, opts.verify_hits, mon)?;
            if run.is_some() {
                cache.stats.rescaled += 1;
            }
            run
        } else {
            self.render_appended(plan, node, ins, in_fps, source, cache, opts, mon)?
        };
        let run = match appended {
            Some(run) => run,
            // 範囲の描画の中（`presolved` がある）では、解いた解析をこの描画の表にも入れて引く（キャッシュの上限が 0 でも、
            // ストリーミング求解の窓・下流の範囲の描画で同じ表を解き直さない。M17 段 1）
            None => self.run_node(
                plan,
                node,
                ins,
                need_vals,
                source,
                mon,
                &mut |k, need, v, a, acx| {
                    let key = match (presolved.is_some(), need_fps.get(k)) {
                        (true, Some(fp)) => {
                            Some(analysis_fingerprint(*fp, need.id, need.v, &need.params)?)
                        }
                        _ => None,
                    };
                    if let (Some(p), Some(k)) = (presolved.as_deref(), key.as_ref())
                        && let Some(out) = p.get(k)
                    {
                        return Ok(out.clone());
                    }
                    let out = solve_cached(cache, need_fps, k, need, v, a, acx, opts.verify_hits)?;
                    if let (Some(p), Some(k)) = (presolved.as_deref_mut(), key) {
                        p.insert(k, out.clone());
                    }
                    Ok(out)
                },
            )?,
        };
        // `area.rs` から `Reach::Empty` 確定形ポート経由で未完成の入力が渡ったとき、万一その操作が穴タイルを読んだ
        // 場合は汚染された値をキャッシュへ登録しない（呼び出し元の `holes_read` 検査で全体描画へ戻す）。
        if !ins.iter().any(Value::holes_read) {
            cache.insert_with_state(
                fp,
                Stored::Value(run.value.clone()),
                run.state.clone(),
                Origin::Exact,
                run.apply_warnings.clone(),
                run.map_warnings.clone(),
                0,
            );
        }
        Ok(run)
    }

    /// ヒットした値を描き直して照合する（`verify_hits`）。解析も解き直す（キャッシュを使わない）。
    #[allow(clippy::too_many_arguments)]
    fn verify_hit(
        &self,
        plan: &Plan,
        node: &PlannedNode,
        ins: &[Value],
        need_vals: &[Option<Value>],
        source: &Digest,
        mon: &dyn Monitor,
        hit: &Hit,
        fp: Fingerprint,
    ) -> Result<(), EngineError> {
        let fresh = self.run_node(
            plan,
            node,
            ins,
            need_vals,
            source,
            mon,
            &mut |_k, need, v, a, acx| {
                let v = v.ok_or_else(|| {
                    EngineError::Internal("解析を照合する入力の値がありません".into())
                })?;
                a.run_any(&need.params, v, acx)
            },
        )?;
        if fresh.value.digest()? != hit.value.digest()?
            || fresh.apply_warnings != hit.apply_warnings
            || fresh.map_warnings != hit.map_warnings
        {
            return Err(EngineError::Internal(format!(
                "{} のキャッシュの値が描き直したものと違います（指紋 {fp} の抜け）",
                node.op.id()
            ))
            .at(node.id));
        }
        Ok(())
    }
}

/// 量子化した出力（`render_cached` と `render_area` の同じ経路）：量子化の指紋 `out_fp` でキャッシュを引き、なければ等倍で全体を
/// 描いた音声 `a` を量子化して由来 Exact で入れる。`verify` ならヒットしても量子化し直して照合する。
pub(super) fn quantized_output(
    cache: &mut NodeCache,
    a: &crate::value::Audio,
    q: &Quantize,
    out_fp: Fingerprint,
    source: &Digest,
    verify: bool,
    mon: &dyn Monitor,
) -> Result<Value, EngineError> {
    if let Some(hit) = cache.get_value(&out_fp) {
        if verify {
            let fresh = crate::audio::quantize(a, q, source, None, mon)?;
            if fresh.digest()? != hit.value.digest()? {
                return Err(EngineError::Internal(format!(
                    "キャッシュの量子化した出力が描き直したものと違います（指紋 {out_fp}）"
                )));
            }
            cache.stats.verified += 1;
        }
        return Ok(hit.value);
    }
    let v = crate::audio::quantize(a, q, source, None, mon)?;
    cache.insert(
        out_fp,
        Stored::Value(v.clone()),
        Origin::Exact,
        Vec::new(),
        Vec::new(),
        0,
    );
    Ok(v)
}

/// ストリーミングで解いた解析の結果を入れる（範囲の描画のストリーミング求解。大きさは解析の見積もり。M13 段 1）。
pub(super) fn insert_analysis(cache: &mut NodeCache, key: Fingerprint, out: AnyOutput, bytes: u64) {
    cache.stats.analysis_solved += 1;
    cache.insert(
        key,
        Stored::Analysis(out),
        Origin::Exact,
        Vec::new(),
        Vec::new(),
        bytes,
    );
}

/// 申告した解析をキャッシュから引き、なければ既定の解き方で解いて入れる。`verify` ならヒットしても解き直して照合する。
/// キーは `need_fps[k]`（等倍ポートの指紋）から作り、キャッシュヒット＆`!verify` なら `v` が `None` でも解を返す。
#[allow(clippy::too_many_arguments)]
pub(super) fn solve_cached(
    cache: &mut NodeCache,
    need_fps: &[Fingerprint],
    k: usize,
    need: &Need,
    v: Option<&Value>,
    a: &dyn DynAnalysis,
    acx: &crate::analysis::AnalyzeCx<'_>,
    verify: bool,
) -> Result<AnyOutput, EngineError> {
    let input = need_fps
        .get(k)
        .ok_or_else(|| EngineError::Internal("解析する入力の指紋がありません".into()))?;
    let key = analysis_fingerprint(*input, need.id, need.v, &need.params)?;
    if let Some(out) = cache.get_analysis(&key) {
        cache.stats.analysis_hits += 1;
        if verify {
            let v = v.ok_or_else(|| {
                EngineError::Internal("解析を照合する入力の値がありません".into())
            })?;
            let fresh = a.run_any(&need.params, v, acx)?;
            if a.encode_any(&fresh)? != a.encode_any(&out)? {
                return Err(EngineError::Internal(format!(
                    "キャッシュの解析 {} v{} が解き直したものと違います（指紋 {key}）",
                    need.id, need.v
                )));
            }
            cache.stats.verified += 1;
        }
        return Ok(out);
    }
    let v = v.ok_or_else(|| EngineError::Internal("解析する入力の値がありません".into()))?;
    let out = a.run_any(&need.params, v, acx)?;
    cache.stats.analysis_solved += 1;
    // 大きさは解析の見積もり（正規の形の上の見積もり）で数える
    let bytes = a.estimate(&need.params, &v.shape()).map_or(0, |e| e.bytes);
    cache.insert(
        key,
        Stored::Analysis(out.clone()),
        Origin::Exact,
        Vec::new(),
        Vec::new(),
        bytes,
    );
    Ok(out)
}

/// 主の入力の元のハッシュ（なければ 0）。
fn primary_source(plan: &Plan, inputs: &BTreeMap<InputId, FingerprintedInput>) -> Digest {
    plan.primary
        .and_then(|id| inputs.get(&id))
        .map(|v| v.source)
        .unwrap_or_default()
}

/// 入力ポート `port` が画素値・メタデータに一切依らず `Dim::Exact` 確定寸法の画像 `Shape` のみに依るなら true（M21 段 1）。
/// - 有効ノード（`node.enabled == true`）かつ持ち上げなし（`!node.lifted`）
/// - `in_shapes[port]` が `Dim::Exact` 確定寸法の画像（`Dim::AtMost` を含むときは false）
/// - `port > 0` または `MetaAccess::Write`（`MetaAccess::Map` のポート 0 はメタデータ依存を保つ）
/// - `node.op.reach_for(node.params, in_shapes, port) == Reach::Empty`
pub(super) fn is_shape_only_empty_port(
    node: &PlannedNode,
    in_shapes: &[Shape],
    port: usize,
) -> Result<bool, EngineError> {
    if !node.enabled || node.lifted {
        return Ok(false);
    }
    let Some(Shape::Image {
        w: Dim::Exact(_),
        h: Dim::Exact(_),
        ..
    }) = in_shapes.get(port)
    else {
        return Ok(false);
    };
    if port == 0 && node.op.signature().meta != MetaAccess::Write {
        return Ok(false);
    }
    Ok(node.op.reach_for(node.params.as_ref(), in_shapes, port)? == Reach::Empty)
}

/// ノードの入力の指紋（計画の順）。`is_shape_only_empty_port` が真のポートは親画素指紋ではなく
/// [`Fingerprint::of_shape`] を返す（M21 段 1）。
pub(super) fn node_input_fingerprints(
    plan: &Plan,
    node: &PlannedNode,
    nodes: &BTreeMap<NodeId, Fingerprint>,
    inputs: &BTreeMap<InputId, Fingerprint>,
) -> Result<Vec<Fingerprint>, EngineError> {
    let in_shapes: Option<Vec<Shape>> = if node.enabled && !node.lifted {
        node.inputs
            .iter()
            .map(|r| match r {
                PortRef::Input { id } => plan.inputs.get(id).copied(),
                PortRef::Node { id } => plan.node_shape(*id),
            })
            .collect()
    } else {
        None
    };
    node_input_fingerprints_inner(node, in_shapes.as_deref(), nodes, inputs)
}

fn node_input_fingerprints_with_shapes(
    plan: &Plan,
    node_shapes: &BTreeMap<NodeId, Shape>,
    node: &PlannedNode,
    nodes: &BTreeMap<NodeId, Fingerprint>,
    inputs: &BTreeMap<InputId, Fingerprint>,
) -> Result<Vec<Fingerprint>, EngineError> {
    let in_shapes: Option<Vec<Shape>> = if node.enabled && !node.lifted {
        node.inputs
            .iter()
            .map(|r| match r {
                PortRef::Input { id } => plan.inputs.get(id).copied(),
                PortRef::Node { id } => node_shapes.get(id).copied(),
            })
            .collect()
    } else {
        None
    };
    node_input_fingerprints_inner(node, in_shapes.as_deref(), nodes, inputs)
}

fn node_input_fingerprints_inner(
    node: &PlannedNode,
    in_shapes: Option<&[Shape]>,
    nodes: &BTreeMap<NodeId, Fingerprint>,
    inputs: &BTreeMap<InputId, Fingerprint>,
) -> Result<Vec<Fingerprint>, EngineError> {
    let mut out = Vec::with_capacity(node.inputs.len());
    for (k, r) in node.inputs.iter().enumerate() {
        if let Some(shapes) = in_shapes
            && is_shape_only_empty_port(node, shapes, k)?
        {
            out.push(Fingerprint::of_shape(shapes[k]));
            continue;
        }
        let fp =
            lookup(nodes, inputs, r).ok_or_else(|| bad_input("ノードの入力の指紋がありません"))?;
        out.push(fp);
    }
    Ok(out)
}

/// 申告した解析の入力ポートの指紋（`node.need_ports` の順）。
pub(super) fn node_need_fingerprints(
    node: &PlannedNode,
    nodes: &BTreeMap<NodeId, Fingerprint>,
    inputs: &BTreeMap<InputId, Fingerprint>,
) -> Result<Vec<Fingerprint>, EngineError> {
    node.need_ports
        .iter()
        .map(|r| lookup(nodes, inputs, r))
        .collect::<Option<_>>()
        .ok_or_else(|| bad_input("解析する入力の指紋がありません"))
}

/// 縮小レベルの計画で、出力を作るために実際に値が必要なノードの集合を後ろ向きに求める（`render_cached` と `estimate` が共有）。
/// キャッシュにヒットするノードで止め、外れるノードは `inputs` と「解析キャッシュにない `need_ports`」だけを要求する。
pub(super) fn needed_for_outputs(
    plan: &Plan,
    is_node_hit: &dyn Fn(&PlannedNode) -> bool,
    is_analysis_hit: &dyn Fn(&PlannedNode, usize) -> Result<bool, EngineError>,
) -> Result<BTreeSet<NodeId>, EngineError> {
    let mut needed: BTreeSet<NodeId> = BTreeSet::new();
    for (_, from, _, _) in &plan.outputs {
        if let PortRef::Node { id } = from {
            needed.insert(*id);
        }
    }
    for node in plan.nodes.iter().rev() {
        if !needed.contains(&node.id) {
            continue;
        }
        if !node.enabled {
            if let Some(PortRef::Node { id }) = node.inputs.first() {
                needed.insert(*id);
            }
            continue;
        }
        if is_node_hit(node) {
            continue;
        }
        for r in &node.inputs {
            if let PortRef::Node { id } = r {
                needed.insert(*id);
            }
        }
        for (k, r) in node.need_ports.iter().enumerate() {
            if let PortRef::Node { id } = r
                && !is_analysis_hit(node, k)?
            {
                needed.insert(*id);
            }
        }
    }
    Ok(needed)
}

/// focus のノードの入力・出力・申告した解析の指紋。
fn focus_pins(
    plan: &Plan,
    fps: &Fingerprints,
    inputs: &BTreeMap<InputId, Fingerprint>,
    focus: Option<NodeId>,
) -> BTreeSet<Fingerprint> {
    let mut pins = BTreeSet::new();
    let Some(node) = focus.and_then(|id| plan.nodes.iter().find(|n| n.id == id)) else {
        return pins;
    };
    for r in &node.inputs {
        let fp = match r {
            PortRef::Input { id } => inputs.get(id),
            PortRef::Node { id } => fps.nodes.get(id),
        };
        pins.extend(fp.copied());
    }
    for (need, port) in node.needs.iter().zip(&node.need_ports) {
        if let Some(port_fp) = lookup(&fps.nodes, inputs, port)
            && let Ok(key) = analysis_fingerprint(port_fp, need.id, need.v, &need.params)
        {
            pins.insert(key);
        }
    }
    pins.extend(fps.nodes.get(&node.id).copied());
    pins
}

/// `focus_id` から出力へ至る経路上にある有効な多入力合流ノードについて、`focus_id` の影響を受けない側の
/// 入力ポート（メインチェーン合成結果・不変マスク・他ブランチ出力）を、`focus_id` からの最短ホップ数昇順・ポート番号昇順で返す。
fn merge_pin_candidates(
    plan: &Plan,
    fps: &Fingerprints,
    focus_id: NodeId,
) -> Vec<(Fingerprint, NodeId)> {
    if !plan.nodes.iter().any(|n| n.id == focus_id) {
        return Vec::new();
    }
    // 1. 順方向グラフ（有効ノードは inputs + need_ports、無効ノードは inputs[0] のみ）
    let mut consumers: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
    for n in &plan.nodes {
        if n.enabled {
            for r in n.inputs.iter().chain(&n.need_ports) {
                if let PortRef::Node { id } = *r {
                    consumers.entry(id).or_default().push(n.id);
                }
            }
        } else if let Some(PortRef::Node { id }) = n.inputs.first() {
            consumers.entry(*id).or_default().push(n.id);
        }
    }
    // 2. focus_id からの順方向 BFS で影響集合 affected と最短距離 dist を同時に求める
    let mut dist: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut queue = std::collections::VecDeque::new();
    dist.insert(focus_id, 0);
    queue.push_back(focus_id);
    while let Some(cur) = queue.pop_front() {
        let d = dist[&cur];
        if let Some(nexts) = consumers.get(&cur) {
            for &nxt in nexts {
                if let std::collections::btree_map::Entry::Vacant(e) = dist.entry(nxt) {
                    e.insert(d + 1);
                    queue.push_back(nxt);
                }
            }
        }
    }
    // 3. 出力から逆向きに到達可能なノード集合（死んだブランチに無駄ピンを張らない）
    let mut reaches_output: BTreeSet<NodeId> = BTreeSet::new();
    for (_, from, _, _) in &plan.outputs {
        if let PortRef::Node { id } = *from {
            reaches_output.insert(id);
        }
    }
    for n in plan.nodes.iter().rev() {
        if !reaches_output.contains(&n.id) {
            continue;
        }
        if n.enabled {
            for r in n.inputs.iter().chain(&n.need_ports) {
                if let PortRef::Node { id } = *r {
                    reaches_output.insert(id);
                }
            }
        } else if let Some(PortRef::Node { id }) = n.inputs.first() {
            reaches_output.insert(*id);
        }
    }
    // 4. focus から出力への経路上の多入力合流ノードを最短距離順（同距離は計画の位相順）に並べる
    let mut merges: Vec<(usize, usize, &Arc<PlannedNode>)> = plan
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(topo, n)| {
            if n.id == focus_id || !n.enabled || n.inputs.len() < 2 {
                return None;
            }
            if !reaches_output.contains(&n.id) {
                return None;
            }
            dist.get(&n.id).map(|&d| (d, topo, n))
        })
        .collect();
    merges.sort_by_key(|&(d, topo, _)| (d, topo));

    // 5. 各合流ノードの入力ポート（port 0 = メインチェーンが最優先）から affected 外のポートを重複除去して収集
    let mut seen_fps: BTreeSet<Fingerprint> = BTreeSet::new();
    let mut out: Vec<(Fingerprint, NodeId)> = Vec::new();
    for (_, _, m) in merges {
        for r in &m.inputs {
            if let PortRef::Node { id } = *r
                && !dist.contains_key(&id)
                && let Some(&fp) = fps.nodes.get(&id)
                && seen_fps.insert(fp)
            {
                out.push((fp, id));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{AudioMeta, Image, ImageMeta, PixelFormat, Raster};

    fn image(w: u32, h: u32, v: u8) -> Value {
        Value::Image(Arc::new(Image {
            px: Raster::filled(w, h, PixelFormat::Gray8, None, &[v]).unwrap(),
            meta: ImageMeta::default(),
        }))
    }

    fn fp(n: u8) -> Fingerprint {
        Fingerprint(Digest([n; 32]))
    }

    /// 同じ実体は 1 度だけ数え、項目を消したときに同じ処理の中で減らす。上限を超えたら古い順に、固定を除いて追い出す。
    #[test]
    fn counts_shared_chunks_once_and_evicts_oldest_unpinned() {
        let a = image(512, 512, 1); // 4 タイル × 64 KiB
        let tile = 256 * 256;
        let mut c = NodeCache::new(10 * tile);
        for i in 0..100 {
            assert!(c.insert_raw(fp(i), a.clone(), Origin::Exact));
        }
        assert_eq!(c.bytes(), 4 * tile);
        assert_eq!(c.len(), 100);
        // 1 タイルだけ違う値は 1 タイル分だけ増える
        let Value::Image(img) = &a else { panic!() };
        let mut px = img.px.clone();
        px.tile_mut(1, 1)[0] = 9;
        let b = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        assert!(c.insert_raw(fp(200), b.clone(), Origin::Exact));
        assert_eq!(c.bytes(), 5 * tile);
        // 全部消すと 0
        for i in 0..100 {
            assert!(c.remove(&fp(i)));
        }
        assert_eq!(c.bytes(), 4 * tile);
        assert!(c.remove(&fp(200)));
        assert_eq!(c.bytes(), 0);
        assert!(c.chunks.is_empty());
        // 上限：別々の値 3 つ（各 4 タイル）で 10 タイルの上限 → 古い 1 つを追い出す。固定は残る
        let vals: Vec<Value> = (0..3).map(|i| image(512, 512, 10 + i)).collect();
        c.pins.insert(fp(1));
        for (i, v) in vals.iter().enumerate() {
            c.insert_raw(fp(i as u8 + 1), v.clone(), Origin::Exact);
        }
        assert!(c.contains(&fp(1)) && !c.contains(&fp(2)) && c.contains(&fp(3)));
        assert_eq!(c.bytes(), 8 * tile);
        assert_eq!(c.pinned_bytes(), 4 * tile);
        // 上限より大きいものは入れない
        assert!(!c.insert_raw(fp(9), image(1024, 1024, 3), Origin::Exact));
        assert_eq!(c.stats().refused, 1);
        // 外の値は追い出さず、共有分は数え直さない
        let mut c = NodeCache::new(5 * tile);
        assert_eq!(c.register_external(&a), 4 * tile);
        assert!(c.insert_raw(fp(1), b, Origin::Exact));
        assert_eq!(c.bytes(), 5 * tile);
        c.clear_externals();
        assert_eq!(c.bytes(), 4 * tile);
        // 上限 0 は何も保持しない
        let mut z = NodeCache::new(0);
        assert!(!z.insert_raw(fp(1), a, Origin::Exact));
        assert!(z.is_empty() && z.bytes() == 0);
    }

    /// 外の値は 1 つずつ外せる（配信のために持つ表示の値を、編集操作ごとに入れ替えて数える）。外すと、ほかの外の値・項目と共有して
    /// いない実体の範囲だけ減り、コピーを手放す。登録していない値は None。同じ値を 2 度登録したら、2 度外すまで数える。
    #[test]
    fn externals_can_be_unregistered_one_by_one() {
        let tile = 256 * 256;
        let a = image(512, 512, 1); // 4 タイル
        let Value::Image(img) = &a else { panic!() };
        let mut px = img.px.clone();
        px.tile_mut(1, 1)[0] = 9;
        let b = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        })); // a と 3 タイルを共有
        let c = image(256, 256, 7); // 1 タイル
        let mut cache = NodeCache::new(10 * tile);
        assert_eq!(cache.register_external(&a), 4 * tile);
        assert_eq!(cache.register_external(&b), tile);
        assert!(cache.insert_raw(fp(1), c.clone(), Origin::Exact));
        assert_eq!(cache.bytes(), 6 * tile);
        let strong = |v: &Value| match v {
            Value::Image(i) => Arc::strong_count(i),
            _ => 0,
        };
        assert_eq!(strong(&a), 2, "キャッシュがコピーを持つ");
        // a を外す：b と共有する 3 タイルは残り、a だけのタイル 1 つ分が減る
        assert_eq!(cache.unregister_external(&a), Some(tile));
        assert_eq!(cache.bytes(), 5 * tile);
        assert_eq!(strong(&a), 1, "コピーを手放す");
        assert_eq!(cache.unregister_external(&a), None, "もう登録していない");
        // 項目と共有する外の値を外しても、項目の部分は残る
        assert_eq!(cache.register_external(&c), 0);
        assert_eq!(cache.unregister_external(&c), Some(0));
        assert_eq!(cache.bytes(), 5 * tile);
        // 同じ値を 2 度登録したら 2 度外すまで数える
        assert_eq!(cache.register_external(&b), 0);
        assert_eq!(cache.unregister_external(&b), Some(0));
        assert_eq!(cache.bytes(), 5 * tile);
        assert_eq!(cache.unregister_external(&b), Some(4 * tile));
        assert_eq!(cache.bytes(), tile, "項目だけ");
        // 外した値のコピーは手放して数えない。共有していた項目の部分は、ほかの項目と同じく追い出せる（追い出しは外の値を見ない）
        cache.set_capacity(0);
        assert_eq!((cache.bytes(), cache.len()), (0, 0));
    }

    /// 由来が Exact でないもの・解析は、値のヒットに使わない。
    #[test]
    fn only_exact_values_hit() {
        let mut c = NodeCache::new(1 << 30);
        c.insert_raw(fp(1), image(4, 4, 1), Origin::Patched);
        c.insert_raw(fp(2), image(4, 4, 1), Origin::Partial);
        c.insert(
            fp(3),
            Stored::Analysis(Arc::new(1u32)),
            Origin::Exact,
            Vec::new(),
            Vec::new(),
            8,
        );
        assert!(c.get_value(&fp(1)).is_none());
        assert!(c.get_value(&fp(2)).is_none());
        assert!(c.get_value(&fp(3)).is_none());
        assert!(c.get_analysis(&fp(3)).is_some());
        assert!(!c.contains(&fp(1)));
        // 音声のチャンネルも実体として数える
        let audio = Value::Audio(Arc::new(
            crate::value::Audio::new(48_000, vec![Arc::new(vec![0.0; 100])], AudioMeta::default())
                .unwrap(),
        ));
        let before = c.bytes();
        c.insert_raw(fp(4), audio.clone(), Origin::Exact);
        c.insert_raw(fp(5), audio, Origin::Exact);
        assert_eq!(c.bytes(), before + 400);
    }

    /// 派生の指紋は、用途・親・引数のどれでも変わる。
    #[test]
    fn derived_fingerprints_differ() {
        let base = Fingerprint::derive("level", fp(1), &[1]);
        assert_eq!(base, Fingerprint::derive("level", fp(1), &[1]));
        for other in [
            Fingerprint::derive("anchor", fp(1), &[1]),
            Fingerprint::derive("level", fp(2), &[1]),
            Fingerprint::derive("level", fp(1), &[2]),
            Fingerprint::derive("level", fp(1), &[]),
        ] {
            assert_ne!(base, other);
        }
    }

    /// 0 バイト計上の全ゼロ画像は `NodeCache::new(0)` に保存されず、`set_capacity(0)` で追い出され、
    /// `capacity > 0` でも `MAX_ENTRIES` を超えて蓄積しない（M20 段 1）。
    #[test]
    fn zero_byte_values_respect_capacity_zero_eviction_and_entry_limit() {
        let zero = Value::Image(Arc::new(Image {
            px: Raster::zeroed(512, 512, PixelFormat::Rgba8, None).unwrap(),
            meta: ImageMeta::default(),
        }));
        assert!(unique_chunks(&zero).is_empty());

        // capacity == 0 には保存しない
        let mut z = NodeCache::new(0);
        assert!(!z.insert_raw(fp(1), zero.clone(), Origin::Exact));
        assert_eq!((z.bytes(), z.len(), z.stats().refused), (0, 0, 1));
        assert!(!z.contains(&fp(1)));

        // capacity > 0 に入れてから set_capacity(0) で全追い出し
        let mut c = NodeCache::new(1 << 20);
        assert!(c.insert_raw(fp(1), zero.clone(), Origin::Exact));
        assert!(c.insert_raw(fp(2), zero.clone(), Origin::Exact));
        assert_eq!((c.bytes(), c.len()), (0, 2));
        c.set_capacity(0);
        assert_eq!((c.bytes(), c.len()), (0, 0));
        assert_eq!(c.stats().evicted, 2);

        // 0 バイト項目を MAX_ENTRIES 超投入しても上限以下に保たれ、古い順から追い出される
        let mut bounded = NodeCache::new(1 << 20);
        let extra = 50usize;
        let total = MAX_ENTRIES + extra;
        for i in 0..total {
            let key = Fingerprint::derive("zero-entry", fp(0), &(i as u64).to_le_bytes());
            assert!(bounded.insert_raw(key, zero.clone(), Origin::Exact));
        }
        assert_eq!(bounded.bytes(), 0);
        assert_eq!(bounded.len(), MAX_ENTRIES);
        assert_eq!(bounded.stats().evicted, extra as u64);
        let oldest = Fingerprint::derive("zero-entry", fp(0), &0u64.to_le_bytes());
        let newest = Fingerprint::derive("zero-entry", fp(0), &((total - 1) as u64).to_le_bytes());
        assert!(!bounded.contains(&oldest));
        assert!(bounded.contains(&newest));
    }

    /// `unregister_external` は全ゼロ（`chunks == []`）の別インスタンス同士を取り違えない（M20 段 1）。
    #[test]
    fn zero_byte_externals_distinguish_distinct_instances() {
        let make_zero = || {
            Value::Image(Arc::new(Image {
                px: Raster::zeroed(256, 256, PixelFormat::Rgba8, None).unwrap(),
                meta: ImageMeta::default(),
            }))
        };
        let strong = |v: &Value| match v {
            Value::Image(i) => Arc::strong_count(i),
            _ => 0,
        };
        let a = make_zero();
        let b = make_zero();
        assert!(unique_chunks(&a).is_empty() && unique_chunks(&b).is_empty());

        let mut cache = NodeCache::new(1 << 20);
        // 1. a のみ登録中に未登録の b を外そうとしても None で、a は残る
        assert_eq!(cache.register_external(&a), 0);
        assert_eq!((strong(&a), strong(&b)), (2, 1));
        assert_eq!(cache.unregister_external(&b), None);
        assert_eq!((strong(&a), strong(&b)), (2, 1));

        // 2. a -> b の順で登録後に a を外すと、a の参照数だけが減り b は保持されたまま
        assert_eq!(cache.register_external(&b), 0);
        assert_eq!((strong(&a), strong(&b)), (2, 2));
        assert_eq!(cache.unregister_external(&a), Some(0));
        assert_eq!((strong(&a), strong(&b)), (1, 2));
        assert_eq!(cache.unregister_external(&a), None);
        assert_eq!(strong(&b), 2);

        // 3. 最後に b も正しく外せる
        assert_eq!(cache.unregister_external(&b), Some(0));
        assert_eq!((strong(&a), strong(&b)), (1, 1));
    }
}
