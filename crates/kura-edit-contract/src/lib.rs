//! Kura のエディタ実行層（`kura-editor-runtime`）とコア（`kura-core`）が共有する
//! ゼロ DB・ゼロ OS 依存の契約型および純粋ヘルパ（ADR-301）。
//!
//! - `kura-core` は本クレートと `kura-engine` にのみ依存し、`kura-editor-runtime` へは一切依存しない。
//! - [`ActiveEditor`] により `EngineServices` は具象 `Editor` 型を知らずにセッションの保持・終了・排他を行う。

#![forbid(unsafe_code)]

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use kura_engine::analysis::audio::peaks::PEAK_BINS;
use kura_engine::analysis::audio::silence::SilenceReport;
use kura_engine::audio::spec::SpecChannel;
use kura_engine::budget::MemoryBudget;
use kura_engine::doc::{InputId, NodeId, PortRef};
use kura_engine::geom::IPoint;
use kura_engine::ops::layer::blend::LayerBlendMode;
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::{EngineError, Issue, Plan, Shape};

/// 音声エディタ表示区間の最大チャンク数。
pub const MAX_VIEW_CHUNKS: usize = kura_engine::audio::source::KEPT_VIEW_CHUNKS as usize;
/// ストリーム解析（ラウドネス・無音検出）の窓サイズ（チャンク数）。
pub const MEASURE_WINDOW_CHUNKS: u64 = 4;
/// ダイナミクスレベルのビン（フレーム。波形のレベルと同じ）。
pub const DYN_BINS: [u32; 5] = PEAK_BINS;
/// グループ・クリッピングの入れ子深さ上限（docs/editing.md §22.3・§22.4）。
pub const MAX_LAYER_DEPTH: u8 = 64;

/// `EngineServices` が具象 `Editor` に依存せず保持・排他・終了するための契約トレイト。
pub trait ActiveEditor: Any + Send + Sync + std::fmt::Debug {
    /// このエディタのセッション ID。
    fn id(&self) -> &str;
    /// 編集中のアイテム ID。
    fn item_id(&self) -> i64;
    /// 開いている途中か（開き終えていない間は true）。
    fn is_opening(&self) -> bool;
    /// 中止 → キャッシュ解放 → 予算解放 → 予約枠解除を実行する。
    fn shutdown(&self);
    /// `Arc<dyn ActiveEditor>` から具象 `Arc<Editor>` を復元するための所有権付きアップキャスト。
    fn into_any_arc(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;
}

/// エディタの予約枠（`default_reserved`）の持ち主（エディタのセッション。ライブラリに 1 つ。`EngineServices` が持つ）。
/// 立てる・外すはこのロックの中で行い、外すのは持ち主のときだけ（閉じ終わる前に別のアイテムを開いたとき、古いエディタの閉じ
/// 終わりが新しいエディタの予約枠を消さないように）。
#[derive(Debug, Default)]
pub struct Reservation(Mutex<Option<String>>);

impl Reservation {
    /// 新しい空の予約枠を作る。
    pub fn new() -> Self {
        Self(Mutex::new(None))
    }

    fn lock(&self) -> MutexGuard<'_, Option<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// エディタ `owner` の予約枠 `bytes` を立てる（持ち主を `owner` にする）。
    pub fn hold(&self, budget: &MemoryBudget, owner: &str, bytes: u64) -> Result<(), EngineError> {
        let mut slot = self.lock();
        budget.set_reserved(bytes)?;
        *slot = Some(owner.to_string());
        Ok(())
    }

    /// エディタ `owner` が持ち主なら、予約枠を 0 にして持ち主をなくす（ほかのエディタが持っていれば何もしない）。
    pub fn release(&self, budget: &MemoryBudget, owner: &str) {
        let mut slot = self.lock();
        if slot.as_deref() != Some(owner) {
            return;
        }
        if let Err(err) = budget.set_reserved(0) {
            tracing::warn!(%err, "エディタの予約枠を外せませんでした");
        }
        *slot = None;
    }
}

/// 拒否・失敗の種類（src-tauri の `AppErrorCode` に変換する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemCode {
    Invalid,
    TooLarge,
    Busy,
    ToolMissing,
    ModelUnavailable,
    Conflict,
    Failed,
}

/// 結果に入れる拒否・失敗（指摘はノード・引数つき）。
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    pub code: ProblemCode,
    pub message: String,
    pub issues: Vec<Issue>,
}

/// タイルの内容の形。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileFormat {
    /// 行を詰めた RGBA8（非圧縮）。
    Rgba,
    /// PNG（RGBA8・速い圧縮）。
    Png,
}

/// タイルの要求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileRequest<'a> {
    pub session: &'a str,
    pub rev: u64,
    pub level: u8,
    pub frame: u32,
    pub tx: u32,
    pub ty: u32,
    pub format: TileFormat,
}

/// 比較表示タイルの要求（M19 段 7。`/edit/{session}/compare/{key}/{level}/{frame}/{tx}/{ty}`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompareTileRequest<'a> {
    pub session: &'a str,
    pub key: &'a str,
    pub level: u8,
    pub frame: u32,
    pub tx: u32,
    pub ty: u32,
    pub format: TileFormat,
}

/// 選択範囲マスクタイルの要求（M21 段 4。`/edit/{session}/selection/{gen}/{level}/{tx}/{ty}`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionTileRequest<'a> {
    pub session: &'a str,
    pub generation: u64,
    pub level: u8,
    pub tx: u32,
    pub ty: u32,
}

/// 確定済みマスクブランチタイルの要求（M21 段 4・段 6。`/edit/{session}/mask/{key}/{level}/{tx}/{ty}`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaskTileRequest<'a> {
    pub session: &'a str,
    pub key: &'a str,
    pub level: u8,
    pub tx: u32,
    pub ty: u32,
}

/// レイヤーサムネイルタイルの要求（M22 段 2。`/edit/{session}/layer/{key}/{level}/{tx}/{ty}`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerTileRequest<'a> {
    pub session: &'a str,
    pub key: &'a str,
    pub level: u8,
    pub tx: u32,
    pub ty: u32,
}

/// タイルを返せない理由。
#[derive(Debug, thiserror::Error)]
pub enum TileError {
    /// エディタ・表示・タイルがない（閉じた・古い rev やレベル・有効でないタイル）。
    #[error("タイルがありません: {0}")]
    NotFound(String),
    /// エンジンを使えない。
    #[error("エンジンを使えません: {0}")]
    Unavailable(String),
    /// 内容を作れない。
    #[error("タイルを作れません: {0}")]
    Failed(String),
}

impl TileError {
    /// HTTP の状態（404・503・500）。
    pub fn status(&self) -> u16 {
        match self {
            Self::NotFound(_) => 404,
            Self::Unavailable(_) => 503,
            Self::Failed(_) => 500,
        }
    }
}

/// セッションの値として受け付ける綴り（kura:// のパス。小文字の 16 進、1〜64 文字）。
pub fn is_session_id(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 形の大きさ（決まっていない軸は上限）。
pub fn shape_size(s: &Shape) -> (u64, u64) {
    match *s {
        Shape::Image { w, h, .. } | Shape::Frames { w, h, .. } => (w.max(), h.max()),
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => (0, 0),
    }
}

/// 計画 `plan` が持つ入力スロット ID だけに `inputs` を射影する（部分計画の複数入力整合。M20 段 3）。
pub fn plan_inputs(
    plan: &Plan,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
) -> BTreeMap<InputId, FingerprintedInput> {
    let mut out = BTreeMap::new();
    for id in plan.input_ids() {
        if let Some(v) = inputs.get(&id) {
            out.insert(id, v.clone());
        }
    }
    out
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

/// レイヤーの種類。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayerKind {
    /// 空の透明下地（または結合後の固定素材）から描く画素レイヤー。
    Pixel,
    /// 固定の素材（または展開済み追加主入力）を読む画像レイヤー。
    #[default]
    Image,
    /// 調整・効果レイヤー（マスク付きダイヤモンドまたは既存線形単独操作）。
    Adjustment,
    /// 分離グループ（グループ内透明下地に閉じた合成）。
    IsolatedGroup,
    /// 通過グループ（親のチェーンへ透過的に効く `composite = "mix"` グループ）。
    PassThroughGroup,
    /// 文字レイヤー（`text.render` 起点。M25 段 4）。
    Text,
    /// 図形レイヤー（`shape.render` 起点。M25 段 4）。
    Shape,
}

/// 拡大縮小の補間方法（`Step::SetLayerTransform`・[`LayerSummary`]）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayerInterpolation {
    /// 自動（ドット絵は最近傍、それ以外は Lanczos3）。
    #[default]
    Auto,
    /// 滑らか（Lanczos3）。
    Smooth,
    /// 最近傍（Nearest）。
    Nearest,
}

/// レイヤーの合成モード（`layer.blend` v2 全 20 種＋グループ専用 `PassThrough`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerMode {
    Blend(LayerBlendMode),
    PassThrough,
}

/// 描画・修正の書き込み先（`Step::Paint` / `Step::PaintStream`。M23 段 4。docs/editing.md §23.6）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PaintTarget {
    /// 非レイヤー平坦文書（従来互換：メインチェーン末尾 `st.output` へ追記・追加）。
    #[default]
    BackboneTail,
    /// レイヤー文書の背景（`ParsedTree.root_paint_node` へ追記、初回は `true_root` 直後へ挿入し `Root.items[0].entry_ports` 全体を繋ぎ替える）。
    Background,
    /// 指定レイヤー（`LayerKind::Pixel` または `LayerKind::Image`）のブランチ末尾へ累積 `offset` 逆写像して追記・追加。
    Layer(NodeId),
}

/// 編集対象となるチェーン（親メインチェーン・グループ内子チェーン・クリッピングチェーン）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainTarget {
    /// 出力 0 の親メインチェーン。
    Root,
    /// 分離／通過グループ `group` の子チェーン。
    Group(NodeId),
    /// クリッピング基底 `base` にぶら下がる `atop` クリッピングチェーン。
    Clip(NodeId),
}

/// 軸平行拡大縮小の指定（`Step::SetLayerTransform`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerResizeSpec {
    pub width: u32,
    pub height: u32,
    pub interpolation: LayerInterpolation,
}

/// レイヤーマスク新規追加時の初期内容（`Step::AddLayerMask`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayerMaskInit {
    /// 全白（全体を表示）。
    #[default]
    RevealAll,
    /// 全黒（全体を隠す・疎 `Tile::Zero`）。
    HideAll,
    /// 現在の画面状態選択範囲（`SelectionState`）から作成して選択を解除する。
    FromSelection,
}

/// レイヤー展開読み込み時に検出した未対応要素の警告 1 件（M22 段 3。docs/editing.md §22.4）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerImportWarning {
    /// 未対応要素の種別コード。
    pub kind: String,
    /// 対象レイヤー名（文書全体に関わる場合は `None`）。
    pub layer_name: Option<String>,
    /// 利用者向けの日本語説明。
    pub message: String,
}

/// レイヤー 1 行の要約（フロントの右パネル・移動ツール・描画ルーティング用）。
#[derive(Debug, Clone, PartialEq)]
pub struct LayerSummary {
    pub id: NodeId,
    pub kind: LayerKind,
    pub parent: Option<NodeId>,
    pub chain: ChainTarget,
    pub index_in_chain: usize,
    pub clipped: bool,
    pub clipped_base: bool,
    pub depth: u8,
    pub name: Option<String>,
    pub locked: bool,
    pub visible: bool,
    pub mode: LayerMode,
    pub opacity: f64,
    pub offset: IPoint,
    pub width: Option<u64>,
    pub height: Option<u64>,
    pub format: Option<String>,
    pub op_node: Option<NodeId>,
    pub op_name: Option<String>,
    pub mask_node: Option<NodeId>,
    pub has_mask: bool,
    pub mask_reads_prev_pixels: bool,
    pub resize_node: Option<NodeId>,
    pub interpolation: Option<LayerInterpolation>,
    pub transform_node: Option<NodeId>,
    pub warp_node: Option<NodeId>,
    pub liquify_node: Option<NodeId>,
    pub transform_base_width: Option<u64>,
    pub transform_base_height: Option<u64>,
    pub paint_node: Option<NodeId>,
    pub fixed_input: Option<InputId>,
    pub standalone: bool,
    pub text_node: Option<NodeId>,
    pub shape_node: Option<NodeId>,
    pub effects_node: Option<NodeId>,
    pub effects_enabled: bool,
    pub effects_pad: Option<[u32; 4]>,
    pub text_origin: Option<[i64; 2]>,
    pub text_font_hashes: Option<Vec<String>>,
    pub shape_origin: Option<[i64; 2]>,
    pub has_downstream_transform: bool,
    pub ml_mask_generator: Option<String>,
    pub ml_mask_stale: bool,
    pub ml_patch_generator: Option<String>,
    pub ml_patch_stale: bool,
}

/// 文書全体のレイヤー木要約。
#[derive(Debug, Clone, PartialEq)]
pub struct LayerTree {
    pub root_input: PortRef,
    pub root_paint_node: Option<NodeId>,
    pub root_transform_node: Option<NodeId>,
    pub root_warp_node: Option<NodeId>,
    pub root_liquify_node: Option<NodeId>,
    pub root_has_alpha: bool,
    pub root_format: Option<String>,
    pub canvas: (u64, u64),
    pub layers: Vec<LayerSummary>,
}

/// ミリ秒をサンプルレート `rate`（Hz）のフレーム数へ変換する（偶数丸め、`u128` でオーバーフロー防止）。
pub fn ms_to_frames(ms: u32, rate: u32) -> u64 {
    let num = u128::from(ms) * u128::from(rate);
    let q = num / 1_000;
    let r = num % 1_000;
    let rounded = if r > 500 || (r == 500 && q % 2 == 1) {
        q + 1
    } else {
        q
    };
    rounded as u64
}

/// 無音解析の報告からトリム区間 `[start, end)` を決める中間判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimDecision {
    AllSilent,
    NoChange,
    Trim { start: u64, end: u64 },
}

/// `audio.silence` v1 の報告・サンプルレート・`min_ms`・`pad_ms` から安全で確定的なトリム区間を決める。
pub fn decide_trim(report: &SilenceReport, rate: u32, min_ms: u32, pad_ms: u32) -> TrimDecision {
    let total = report.frames;
    let Some(content) = report.content else {
        return TrimDecision::AllSilent;
    };
    if total == 0 || content.start >= content.end || content.end > total {
        return TrimDecision::AllSilent;
    }
    let min_frames = ms_to_frames(min_ms, rate);
    let pad_frames = ms_to_frames(pad_ms, rate);

    let start = if report.lead > 0 && report.lead >= min_frames {
        content.start.saturating_sub(pad_frames)
    } else {
        0
    };
    let end = if report.trail > 0 && report.trail >= min_frames {
        content.end.saturating_add(pad_frames).min(total)
    } else {
        total
    };
    debug_assert!(start < end && end <= total);
    if start == 0 && end == total {
        TrimDecision::NoChange
    } else {
        TrimDecision::Trim { start, end }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct DummyEditor(&'static str, i64);

    impl ActiveEditor for DummyEditor {
        fn id(&self) -> &str {
            self.0
        }
        fn item_id(&self) -> i64 {
            self.1
        }
        fn is_opening(&self) -> bool {
            false
        }
        fn shutdown(&self) {}
        fn into_any_arc(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
            self
        }
    }

    #[test]
    fn active_editor_into_any_arc_recovers_owned_arc() {
        let active: Arc<dyn ActiveEditor> = Arc::new(DummyEditor("abcd", 42));
        assert_eq!(active.id(), "abcd");
        assert_eq!(active.item_id(), 42);
        let recovered = Arc::downcast::<DummyEditor>(active.into_any_arc()).unwrap();
        assert_eq!(recovered.1, 42);
    }

    #[test]
    fn token_and_hex_validators_match_contract() {
        assert!(is_session_id("0123abcdef"));
        assert!(!is_session_id(""));
        assert!(!is_session_id("ABCDEF"));
        assert_eq!(parse_chan_token("0"), Some(SpecChannel::Index(0)));
        assert_eq!(parse_chan_token("01"), None);
        assert_eq!(parse_chan_token("m"), Some(SpecChannel::Mid));
        assert_eq!(parse_chan_token("sum"), Some(SpecChannel::Sum));
        assert_eq!(
            parse_key_hex("00112233445566778899aabbccddeeff"),
            Some([
                0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff
            ])
        );
        assert_eq!(parse_key_hex("0011"), None);
    }
}
