//! レシピ（docs/editing.md §4.3。M14 段 1）：名前を付けて保存した文書と、結び付けの組。
//!
//! - 文書（`graph`）は今のスキーマの文書そのもの。ノードの引数は見本の値で、結び付けがなくても描ける。
//! - 結び付け（`bindings`）は、ノードの引数（区間なら片方）をアイテムの値（素材の設定・秒）で上書きする（bind.rs）。
//! - 共有のファイル `.kurarecipe`（file.rs）は封筒 `{ kura, schema, name, description, kind, requires, graph, bindings }` の
//!   正規の JSON。読むときは壊れたものより先に「新しい Kura が要る」ものを拒否し、旧バージョンの操作にはフラグを付ける。
//! - どの API も純粋（OS・DB を知らない）。レシピを適用する前には毎回 `Engine::check_recipe` を通す（DB から読んだものも）。

mod bind;
mod file;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub use bind::{
    BindError, BoundValue, Facts, Instance, MaterializedMl, MaterializedPreStep, PivotFact,
    bound_json,
};
pub use file::{
    LoadedRecipe, RecipeNote, bindings_from_json, bindings_json, ml_inputs_from_json,
    ml_inputs_json, pre_steps_from_json, pre_steps_json,
};

use crate::digest::{Digest, Hasher, canonical_len_within, canonical_within};
use crate::doc::{
    self, DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId,
    PortRef,
};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::limits::Limits;
use crate::render::Engine;
use crate::shape::Shape;
use crate::value::PixelFormat;

/// レシピのファイルの型（封筒）のバージョン。項目・列挙の値・結び付けの出どころを足したら上げ、`file::RECIPE_STEPS` に移行を足す。
/// - 2：`mlInputs`（記号 ML スロット）と `preSteps`（事前解析 `AudioTrimSilence`）を足した（M32a）。
///   どちらも空のレシピは旧互換のため `"schema": 1` で書き出す。
pub const RECIPE_SCHEMA: u32 = 2;
/// `.kurarecipe` の大きさの上限（バイト）。末尾に連結した文書が `doc::MAX_DOC_BYTES`（16 MiB）に収まる余地を残す。
pub const MAX_RECIPE_BYTES: usize = 4 << 20;
/// 名前の長さの上限（UTF-8 のバイト）。1 以上。
pub const MAX_NAME_BYTES: usize = 256;
/// 説明の長さの上限（UTF-8 のバイト）。0 でもよい。
pub const MAX_DESCRIPTION_BYTES: usize = 4096;
/// 結び付けの数の上限。
pub const MAX_BINDINGS: usize = 64;
/// 結び付け・出どころの記録の正規の JSON の上限（バイト。`bindings_json`・`bound_json`）。
pub const MAX_BINDINGS_BYTES: usize = 64 << 10;
/// 秒の結び付けの ms の上限（2^32。修正したフレームは引数の範囲（2^40）で確認する）。
pub const MAX_BIND_MS: u64 = 1 << 32;
/// ML 入力スロット数の上限。
pub const MAX_ML_INPUTS: usize = 8;
/// 事前解析ステップ数の上限。
pub const MAX_PRE_STEPS: usize = 4;
/// ML スロット名の長さ上限（ASCII バイト）。
pub const MAX_ML_SLOT_BYTES: usize = 64;
/// ML 生成器識別子の長さ上限（バイト）。
pub const MAX_ML_GENERATOR_BYTES: usize = 128;
/// ML スロット `params_json` の正規 JSON 上限（バイト）。
pub const MAX_ML_PARAMS_BYTES: usize = 4096;
/// `ml_inputs` 列・正規 JSON の上限（バイト）。
pub const MAX_ML_INPUTS_BYTES: usize = 64 << 10;
/// `pre_steps` 列・正規 JSON の上限（バイト）。
pub const MAX_PRE_STEPS_BYTES: usize = 16 << 10;
/// 事前解析 `AudioTrimSilence` の閾値下限（dBFS）。
pub const MIN_PRE_SILENCE_DB: f64 = -90.0;
/// 事前解析 `AudioTrimSilence` の閾値上限（dBFS）。
pub const MAX_PRE_SILENCE_DB: f64 = -10.0;
/// 事前解析 `AudioTrimSilence` の `min_silence_ms` / `pad_ms` 上限（ms）。
pub const MAX_PRE_SILENCE_MS: u32 = 60_000;
/// 受理する記号 ML 生成器識別子一覧（将来の `coreml.birefnet/1` もスキーマ変更なしで受理）。
pub const SUPPORTED_ML_GENERATORS: &[&str] = &[
    "vision.foreground/1",
    "vision.person/1",
    "coreml.birefnet/1",
];
/// 音声専用拡張子（`pre_steps` の空ノード出力形式検証に使う）。
const AUDIO_FORMAT_IDS: &[&str] = &["wav", "flac", "ogg", "mp3", "aac", "m4a", "aiff"];

fn empty_json_object() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

/// 記号 ML スロット名から、レシピ文書内の `InputRole::Fixed { hash }` プレースホルダ用の決定的ハッシュを導出する。
pub fn ml_slot_digest(slot: &str) -> Digest {
    Hasher::new("kura-ml-slot-v1")
        .bytes_with_len(slot.as_bytes())
        .finish()
}

/// レシピが宣言する記号 ML 入力スロット（`schema: 2`。実行時に実推論・キャッシュ解決して `Fixed` 入力へ置換する）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MlInputSlot {
    /// レシピ内で一意なスロット識別子（ASCII `[a-z0-9][a-z0-9_-]*`、1〜64 バイト）。
    pub slot: String,
    /// ML 生成器識別子（例：`"vision.foreground/1"`, `"vision.person/1"`, 将来の `"coreml.birefnet/1"`）。
    pub generator: String,
    /// 正規化した生成器引数 JSON オブジェクト（既定 `{}`）。
    #[serde(default = "empty_json_object")]
    #[cfg_attr(feature = "specta", specta(type = crate::specta_types::JsonValue))]
    pub params_json: serde_json::Value,
    /// 実体化後の `InputSlot` に保持するデコード設定。
    #[serde(default)]
    pub decode: DecodeOptions,
}

/// 音声レシピ等の実行前に有界ストリーミング解析を行って具体ノードを前置する事前解析ステップ（`schema: 2`）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "type",
    deny_unknown_fields
)]
pub enum PreAnalysisStep {
    /// `audio.silence` v1 の有界ストリーミング走査で前後無音を検出し、削る区間がある場合のみ
    /// 具体的な `Dim::Exact` の `audio.trim { start, end }` をレシピ本体の前に挿む。
    AudioTrimSilence {
        threshold_db: f64,
        min_silence_ms: u32,
        pad_ms: u32,
    },
}

/// スロット名の形式検証（ASCII `[a-z0-9][a-z0-9_-]*`、1〜64 バイト）。
fn valid_slot_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_ML_SLOT_BYTES
        && bytes[0].is_ascii_alphanumeric()
        && !bytes[0].is_ascii_uppercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

/// `ml_inputs` をスロット名で安定整列し、`params_json` を正規 JSON 往復で正規化する。
pub(crate) fn sort_ml_inputs(list: &mut [MlInputSlot]) {
    list.sort_by(|a, b| a.slot.cmp(&b.slot));
}

fn canonicalize_ml_inputs(list: &mut [MlInputSlot]) -> Result<(), EngineError> {
    for item in list.iter_mut() {
        let bytes =
            canonical_within(&item.params_json, MAX_ML_PARAMS_BYTES).map_err(|e| match e {
                EngineError::Limit(m) => EngineError::Limit(format!(
                    "ML スロット {} の引数が大きすぎます: {m}",
                    item.slot
                )),
                other => other,
            })?;
        item.params_json = serde_json::from_slice(&bytes).map_err(|e| {
            EngineError::Invalid(Issues::one(Issue::error(
                IssueCode::BadGraph,
                format!("ML スロット {} の引数が不正です: {e}", item.slot),
            )))
        })?;
    }
    sort_ml_inputs(list);
    Ok(())
}

/// レシピの種類。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RecipeKind {
    /// 1 件ずつ適用する（入力は Primary 1 つ。ヘッドの文書の末尾に連結する）。
    Each,
    /// N → 1（入力は Selection 1 つ。M14 段 6。段 1 は形の確認だけで、結び付けは持てない）。
    Merge,
}

/// レシピ（名前を付けて保存した文書と結び付け）。作るときは [`Recipe::new`]・[`Recipe::from_doc`]、適用する前は
/// [`Engine::check_recipe`] を通す。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq)]
pub struct Recipe {
    pub name: String,
    pub description: String,
    pub kind: RecipeKind,
    /// 今のスキーマの文書。ノードの引数は見本の値（そのままで描ける文書）。
    pub graph: Graph,
    /// `(node, param, part)` の順に並べて持つ（正規の形。`part` なしが先）。
    pub bindings: Vec<Binding>,
    /// 記号 ML 入力スロット（空なら `"schema": 1` 互換で書き出す）。
    pub ml_inputs: Vec<MlInputSlot>,
    /// 事前解析ステップ（空なら `"schema": 1` 互換で書き出す）。
    pub pre_steps: Vec<PreAnalysisStep>,
}

/// レシピが使う操作 1 つ（文書に書いたままのバージョン）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub op: String,
    pub v: u16,
}

/// レシピの結び付け 1 つ：ノード `node` の引数 `param`（区間なら片方 `part`）を、アイテムの値 `from` で上書きする。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Binding {
    /// レシピの文書のノード。
    pub node: NodeId,
    /// 引数の名前（`ParamSpec.key`）。
    pub param: String,
    /// 区間（`FrameRange`）の片方だけを結ぶとき。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<RangePart>,
    pub from: Source,
}

/// 結び付けの出どころ。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type", deny_unknown_fields)]
pub enum Source {
    /// 素材の設定（アイテムごとの利用者の設定。ヘッドの座標・フレーム）。`{"type":"setting","key":"grid"}`。
    Setting { key: SettingKey },
    /// 秒（ms）。そのノードの入力のレートでフレームに変換する。`anchor` が end なら終わりから。
    /// `{"type":"time","ms":2000,"anchor":"start"}`。
    Time { ms: u64, anchor: TimeAnchor },
}

/// 素材の設定の欄。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SettingKey {
    Grid,
    Pivot,
    Loop,
    FrameMs,
}

/// 秒を数える基準。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TimeAnchor {
    /// 先頭から。
    Start,
    /// 終わりから（入力の長さが決まっていること）。
    End,
}

/// 区間の片方。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RangePart {
    Start,
    End,
}

impl RangePart {
    /// 区間の JSON の項目の名前。
    pub fn key(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::End => "end",
        }
    }
}

impl Source {
    /// 引数の記述の `binds` に要る種類。
    pub fn bind_kind(&self) -> crate::op::BindKind {
        use crate::op::BindKind;
        match self {
            Self::Setting {
                key: SettingKey::Grid,
            } => BindKind::Grid,
            Self::Setting {
                key: SettingKey::Pivot,
            } => BindKind::Pivot,
            Self::Setting {
                key: SettingKey::Loop,
            } => BindKind::Loop,
            Self::Setting {
                key: SettingKey::FrameMs,
            } => BindKind::FrameMs,
            Self::Time { .. } => BindKind::Time,
        }
    }
}

/// 結び付けの並びのキー（`(node, param, part)`。`part` なしが先）。
fn binding_key(b: &Binding) -> (NodeId, &str, Option<RangePart>) {
    (b.node, b.param.as_str(), b.part)
}

/// 結び付けを正規の順に並べる（安定な並べ替え）。
pub(crate) fn sort_bindings(bindings: &mut [Binding]) {
    bindings.sort_by(|a, b| binding_key(a).cmp(&binding_key(b)));
}

/// 名前と説明の確認（長さはバイトで数え、制御文字もバイトで見る。多バイト文字のバイトは 0x80 以上なので混ざらない）。
/// 前後の空白の除き方と NFC への正規化は kura-core が行う（エンジンは Unicode の表を持たない）。kura-core がレシピの名前・
/// 説明だけを変えるときにも使う（M14 段 3）。
pub fn check_text(name: &str, description: &str) -> Result<(), EngineError> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_NAME_BYTES {
        return Err(EngineError::Invalid(Issues::one(
            Issue::error(
                IssueCode::BadGraph,
                format!(
                    "レシピの名前は 1〜{MAX_NAME_BYTES} バイトです（{} バイト）",
                    bytes.len()
                ),
            )
            .param("name"),
        )));
    }
    if bytes.iter().any(|b| *b < 0x20 || *b == 0x7f) {
        return Err(EngineError::Invalid(Issues::one(
            Issue::error(IssueCode::BadGraph, "レシピの名前に制御文字があります").param("name"),
        )));
    }
    let bytes = description.as_bytes();
    if bytes.len() > MAX_DESCRIPTION_BYTES {
        return Err(EngineError::Invalid(Issues::one(
            Issue::error(
                IssueCode::BadGraph,
                format!(
                    "レシピの説明は {MAX_DESCRIPTION_BYTES} バイトまでです（{} バイト）",
                    bytes.len()
                ),
            )
            .param("description"),
        )));
    }
    if bytes
        .iter()
        .any(|b| (*b < 0x20 && *b != b'\n' && *b != b'\t') || *b == 0x7f)
    {
        return Err(EngineError::Invalid(Issues::one(
            Issue::error(
                IssueCode::BadGraph,
                "レシピの説明に改行とタブのほかの制御文字があります",
            )
            .param("description"),
        )));
    }
    Ok(())
}

impl Recipe {
    /// レシピを作る：登録表の要らない確認（名前・説明・文書の形・入出力・結び付けの形・大きさ）をして、結び付けを
    /// 正規の順に並べる。操作のバージョンと引数・結び付ける引数の確認は [`Engine::check_recipe`]。
    pub fn new(
        name: String,
        description: String,
        kind: RecipeKind,
        graph: Graph,
        bindings: Vec<Binding>,
    ) -> Result<Self, EngineError> {
        Self::new_with_extensions(
            name,
            description,
            kind,
            graph,
            bindings,
            Vec::new(),
            Vec::new(),
        )
    }

    /// 記号 ML 入力スロットおよび事前解析ステップ付きのレシピを作る（`schema: 2`）。
    pub fn new_with_extensions(
        name: String,
        description: String,
        kind: RecipeKind,
        graph: Graph,
        mut bindings: Vec<Binding>,
        mut ml_inputs: Vec<MlInputSlot>,
        pre_steps: Vec<PreAnalysisStep>,
    ) -> Result<Self, EngineError> {
        check_text(&name, &description)?;
        sort_bindings(&mut bindings);
        canonicalize_ml_inputs(&mut ml_inputs)?;
        let recipe = Self {
            name,
            description,
            kind,
            graph,
            bindings,
            ml_inputs,
            pre_steps,
        };
        let issues = recipe.shape_issues(Limits::default().max_nodes);
        if issues.has_errors() {
            return Err(EngineError::Invalid(issues));
        }
        recipe.file_len()?;
        // 文書は保存の形に往復させて持つ（メモリ上の 16.0 と、ファイルから読んだ 16 を同じレシピにする）
        let graph = doc::load(&recipe.graph.to_canonical_json()?)?;
        Ok(Self { graph, ..recipe })
    }

    /// `schema: 2` 拡張（`ml_inputs` または `pre_steps`）を持つか。
    pub fn is_v2(&self) -> bool {
        !self.ml_inputs.is_empty() || !self.pre_steps.is_empty()
    }

    /// 記号 ML 入力スロットを持つか。
    pub fn has_ml_inputs(&self) -> bool {
        !self.ml_inputs.is_empty()
    }

    /// 事前解析ステップを持つか。
    pub fn has_pre_steps(&self) -> bool {
        !self.pre_steps.is_empty()
    }

    /// `graph.inputs` 上の記号 ML スロット `InputId` と [`MlInputSlot`] の対応表を返す。
    pub fn ml_slot_map(&self) -> BTreeMap<InputId, &MlInputSlot> {
        let by_digest: BTreeMap<Digest, &MlInputSlot> = self
            .ml_inputs
            .iter()
            .map(|m| (ml_slot_digest(&m.slot), m))
            .collect();
        let mut out = BTreeMap::new();
        for slot in &self.graph.inputs {
            if let InputRole::Fixed { hash } = slot.role
                && let Some(&m) = by_digest.get(&hash)
            {
                out.insert(slot.id, m);
            }
        }
        out
    }

    /// 事前チェック用の入力形マップを作る：主入力を `primary` とし、各記号 ML マスクスロットを
    /// 主入力と同寸法の `Gray8` 画像形へ解決する（主入力が静止画でない場合は ML スロットを埋めない）。
    pub fn precheck_shapes(&self, primary: &Shape) -> BTreeMap<InputId, Shape> {
        let mut out = BTreeMap::new();
        let mask_shape = match *primary {
            Shape::Image { w, h, .. } => Some(Shape::Image {
                w,
                h,
                fmt: PixelFormat::Gray8,
            }),
            _ => None,
        };
        let ml_map = self.ml_slot_map();
        for slot in &self.graph.inputs {
            match slot.role {
                InputRole::Primary | InputRole::Selection => {
                    out.insert(slot.id, *primary);
                }
                InputRole::Fixed { .. } => {
                    if ml_map.contains_key(&slot.id)
                        && let Some(ms) = mask_shape
                    {
                        out.insert(slot.id, ms);
                    }
                }
            }
        }
        out
    }

    /// エディタの文書からレシピを作る（段 7 の「レシピとして保存…」・M21 段 3 の DAG 未到達剪定）。種類は `Each`。
    /// 1. `keep` がダミーのノードを外す。入力 0 があるノードは、指していた入力・出力をその入力 0 へ付け替える（続けて外した
    ///    ノードは順にたどる）。0 入力ノードは未到達なら安全に剪定し、出力から到達可能なまま参照が残るときだけ `BadGraph` で拒否する。
    /// 2. 出力から逆向きに到達できない孤立ノード（外した合流ノードのプライベート調整・マスクブランチや 0 入力 `image.blank`）と
    ///    未使用の非主入力（外した固定素材など）を自動剪定する。
    /// 3. 残ったノードの ID を文書の順に 1, 2, … と付け直し、`next_id` を n + 1 にする（結び付けも付け直す。シードはそのまま）。
    /// 4. `with_format` が偽なら出力を `Keep`・量子化なしにする（真なら文書の出力の形式・量子化をそのまま）。
    /// 5. [`Recipe::new`] を通す。外す・剪定されるノードへの結び付けは拒否する（`BadParams`）。
    pub fn from_doc(
        name: String,
        description: String,
        doc: &Graph,
        keep: &dyn Fn(&Node) -> bool,
        with_format: bool,
        bindings: Vec<Binding>,
    ) -> Result<Self, EngineError> {
        Self::from_doc_with_extensions(
            name,
            description,
            doc,
            keep,
            with_format,
            bindings,
            &[],
            Vec::new(),
        )
    }

    /// 記号 ML スロット置換（`ml_replacements`）と事前解析ステップ（`pre_steps`）付きでエディタ文書からレシピを作る（M32a）。
    #[allow(clippy::too_many_arguments)]
    pub fn from_doc_with_extensions(
        name: String,
        description: String,
        doc: &Graph,
        keep: &dyn Fn(&Node) -> bool,
        with_format: bool,
        bindings: Vec<Binding>,
        ml_replacements: &[(InputId, MlInputSlot)],
        pre_steps: Vec<PreAnalysisStep>,
    ) -> Result<Self, EngineError> {
        // 外したノードの ID → 付け替える先（外していないノードの、付け直す前の参照）
        let mut replaced: BTreeMap<NodeId, PortRef> = BTreeMap::new();
        // 外した 0 入力ノード（出力から到達可能なまま残るときだけ BadGraph で拒否する）
        let mut removed_zero: BTreeSet<NodeId> = BTreeSet::new();
        let follow = |r: PortRef, replaced: &BTreeMap<NodeId, PortRef>| match r {
            PortRef::Node { id } => replaced.get(&id).copied().unwrap_or(r),
            other => other,
        };
        let mut kept: Vec<Node> = Vec::new();
        for node in &doc.nodes {
            if keep(node) {
                let mut n = node.clone();
                n.inputs = n.inputs.iter().map(|r| follow(*r, &replaced)).collect();
                kept.push(n);
            } else if let Some(first) = node.inputs.first() {
                let to = follow(*first, &replaced);
                replaced.insert(node.id, to);
            } else {
                removed_zero.insert(node.id);
            }
        }
        let mut outputs = doc.outputs.clone();
        for out in &mut outputs {
            out.from = follow(out.from, &replaced);
            if !with_format {
                out.format = FormatChoice::Keep;
                out.quantize = None;
            }
        }
        // 出力から逆向きに到達可能なノードだけを残して孤立枝を自動剪定する
        let kept_by_id: BTreeMap<NodeId, &Node> = kept.iter().map(|n| (n.id, n)).collect();
        let mut reachable: BTreeSet<NodeId> = BTreeSet::new();
        let mut stack: Vec<NodeId> = Vec::new();
        let visit_port = |r: PortRef,
                          reachable: &mut BTreeSet<NodeId>,
                          stack: &mut Vec<NodeId>|
         -> Result<(), EngineError> {
            if let PortRef::Node { id } = r {
                if removed_zero.contains(&id) {
                    return Err(EngineError::Invalid(Issues::one(
                        Issue::error(IssueCode::BadGraph, "入力のないノードは外せません").at(id),
                    )));
                }
                if kept_by_id.contains_key(&id) && reachable.insert(id) {
                    stack.push(id);
                }
            }
            Ok(())
        };
        for out in &outputs {
            visit_port(out.from, &mut reachable, &mut stack)?;
        }
        while let Some(id) = stack.pop() {
            if let Some(n) = kept_by_id.get(&id) {
                for &r in &n.inputs {
                    visit_port(r, &mut reachable, &mut stack)?;
                }
            }
        }
        kept.retain(|n| reachable.contains(&n.id));

        // 残ったノード・出力から参照されない入力（外した固定素材・削除済みレイヤーの Primary 等）を剪定する（M22 段 3）
        let mut used_inputs: BTreeSet<InputId> = BTreeSet::new();
        for n in &kept {
            for &r in &n.inputs {
                if let PortRef::Input { id } = r {
                    used_inputs.insert(id);
                }
            }
        }
        for out in &outputs {
            if let PortRef::Input { id } = out.from {
                used_inputs.insert(id);
            }
        }
        let used_primaries: Vec<&InputSlot> = doc
            .inputs
            .iter()
            .filter(|s| s.role == InputRole::Primary && used_inputs.contains(&s.id))
            .collect();
        let used_non_primaries: Vec<InputSlot> = doc
            .inputs
            .iter()
            .filter(|s| s.role != InputRole::Primary && used_inputs.contains(&s.id))
            .cloned()
            .collect();
        if used_primaries.len() > 1 {
            return Err(EngineError::Invalid(Issues::one(Issue::error(
                IssueCode::BadGraph,
                "複数の主入力（レイヤー展開済みファイルなど）を参照する文書はレシピにできません",
            ))));
        }
        if let Some(p) = used_primaries.first()
            && p.decode != DecodeOptions::default()
        {
            return Err(EngineError::Invalid(Issues::one(Issue::error(
                IssueCode::BadGraph,
                "特定のレイヤーだけを読む文書はレシピにできません",
            ))));
        }
        // 到達可能な主入力が 1 件（既定読み）なら InputId(0) へ正規化（非主入力がないとき）、
        // 0 件（image.blank 等のみ）なら既定の主入力 InputId(0) を 1 つ補う。
        let mut remap_primary: Option<InputId> = None;
        let mut ml_inputs = Vec::new();
        let ml_by_id: BTreeMap<InputId, &MlInputSlot> = ml_replacements
            .iter()
            .map(|(id, slot)| (*id, slot))
            .collect();
        let mut used_non_primaries_mapped: Vec<InputSlot> = Vec::new();
        for mut slot in used_non_primaries {
            if let Some(&ml) = ml_by_id.get(&slot.id) {
                let mut entry = ml.clone();
                entry.decode = slot.decode.clone();
                slot.role = InputRole::Fixed {
                    hash: ml_slot_digest(&entry.slot),
                };
                ml_inputs.push(entry);
            }
            used_non_primaries_mapped.push(slot);
        }
        let inputs: Vec<InputSlot> = if used_non_primaries_mapped.is_empty() {
            if let Some(p) = used_primaries.first()
                && p.id != InputId(0)
            {
                remap_primary = Some(p.id);
            }
            vec![InputSlot {
                id: InputId(0),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            }]
        } else {
            let mut list = Vec::with_capacity(1 + used_non_primaries_mapped.len());
            if let Some(p) = used_primaries.first() {
                list.push((*p).clone());
            } else if let Some(first_p) = doc.inputs.iter().find(|s| s.role == InputRole::Primary) {
                list.push(first_p.clone());
            }
            list.extend(used_non_primaries_mapped);
            list
        };

        // 文書の順に 1, 2, … と付け直す
        let renumber: BTreeMap<NodeId, NodeId> = kept
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id, NodeId(i as u32 + 1)))
            .collect();
        let new_id = |id: NodeId| renumber.get(&id).copied();
        let fix = |r: PortRef| match r {
            PortRef::Node { id } => new_id(id).map_or(r, |id| PortRef::Node { id }),
            PortRef::Input { id } if remap_primary == Some(id) => PortRef::Input { id: InputId(0) },
            other => other,
        };
        for n in &mut kept {
            n.id = new_id(n.id).unwrap_or(n.id);
            n.inputs = n.inputs.iter().map(|r| fix(*r)).collect();
        }
        for out in &mut outputs {
            out.from = fix(out.from);
        }
        let mut moved = Vec::with_capacity(bindings.len());
        for mut b in bindings {
            let Some(id) = new_id(b.node) else {
                return Err(EngineError::Invalid(Issues::one(
                    Issue::error(
                        IssueCode::BadParams,
                        "レシピに入れないノードには結び付けを置けません",
                    )
                    .at(b.node)
                    .param(b.param),
                )));
            };
            b.node = id;
            moved.push(b);
        }
        let graph = Graph {
            schema: doc.schema,
            rules: doc.rules,
            inputs,
            next_id: kept.len() as u32 + 1,
            nodes: kept,
            outputs,
            working_color_space: None,
        };
        Self::new_with_extensions(
            name,
            description,
            RecipeKind::Each,
            graph,
            moved,
            ml_inputs,
            pre_steps,
        )
    }

    /// 文書が使う操作（すべてのノード。外したノードも）：（操作, 文書に書いたままのバージョン）を `op` のバイト列の順・`v` の順に
    /// 並べ、重なりを除いたもの。
    pub fn requires(&self) -> Vec<Requirement> {
        let mut out: Vec<Requirement> = self
            .graph
            .nodes
            .iter()
            .map(|n| Requirement {
                op: n.op.clone(),
                v: n.v,
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// 文書のスキーマと形（ID・参照・規則のバージョン・ノードの数）の確認。
    fn structure_issues(&self, max_nodes: u64) -> Issues {
        if self.graph.schema != doc::SCHEMA {
            return Issues::one(Issue::error(
                IssueCode::BadGraph,
                "今のスキーマの文書ではありません",
            ));
        }
        self.graph.check_structure(max_nodes)
    }

    /// 登録表の要らない形の確認（文書のスキーマと形・種類と入力・出力・結び付けの形）。指摘を集めて返す。
    pub(crate) fn shape_issues(&self, max_nodes: u64) -> Issues {
        let g = &self.graph;
        let mut issues = Issues::none();
        let err = |code: IssueCode, msg: &str| Issue::error(code, msg);
        let structure = self.structure_issues(max_nodes);
        if structure.has_errors() {
            return structure;
        }
        // 記号 ML 入力スロット（`ml_inputs`）の検証
        if self.ml_inputs.len() > MAX_ML_INPUTS {
            issues.push(err(
                IssueCode::BadInput,
                &format!(
                    "ML 入力スロットが多すぎます（{} 個。上限 {MAX_ML_INPUTS}）",
                    self.ml_inputs.len()
                ),
            ));
            return issues;
        }
        if self.kind == RecipeKind::Merge && !self.ml_inputs.is_empty() {
            issues.push(err(
                IssueCode::BadInput,
                "N → 1 のレシピは ML 入力スロットを持てません",
            ));
        }
        let mut declared_ml: BTreeMap<Digest, &MlInputSlot> = BTreeMap::new();
        let mut seen_ml_names: BTreeSet<&str> = BTreeSet::new();
        for ml in &self.ml_inputs {
            if !valid_slot_name(&ml.slot) {
                issues.push(err(
                    IssueCode::BadInput,
                    &format!("ML スロット名 {:?} が不正です（英小文字・数字・_・-、1〜{MAX_ML_SLOT_BYTES} バイト）", ml.slot),
                ));
            } else if !seen_ml_names.insert(ml.slot.as_str()) {
                issues.push(err(
                    IssueCode::BadInput,
                    &format!("ML スロット名 {:?} が重複しています", ml.slot),
                ));
            }
            if ml.generator.len() > MAX_ML_GENERATOR_BYTES
                || !SUPPORTED_ML_GENERATORS.contains(&ml.generator.as_str())
            {
                issues.push(err(
                    IssueCode::BadInput,
                    &format!("未対応の ML 生成器 {:?} です", ml.generator),
                ));
            }
            if !ml.params_json.is_object() {
                issues.push(err(
                    IssueCode::BadInput,
                    &format!(
                        "ML スロット {:?} の引数は JSON オブジェクトである必要があります",
                        ml.slot
                    ),
                ));
            } else if canonical_len_within(&ml.params_json, MAX_ML_PARAMS_BYTES).is_err() {
                issues.push(err(
                    IssueCode::BadInput,
                    &format!("ML スロット {:?} の引数が大きすぎます（上限 {MAX_ML_PARAMS_BYTES} バイト）", ml.slot),
                ));
            }
            declared_ml.insert(ml_slot_digest(&ml.slot), ml);
        }

        // 参照されている入力 ID 集合（未使用の孤立 ML スロットを検出）
        let mut used_input_ids: BTreeSet<InputId> = BTreeSet::new();
        for n in &g.nodes {
            for &r in &n.inputs {
                if let PortRef::Input { id } = r {
                    used_input_ids.insert(id);
                }
            }
        }
        for out in &g.outputs {
            if let PortRef::Input { id } = out.from {
                used_input_ids.insert(id);
            }
        }

        // 種類と入力（主入力ちょうど 1 つ + 宣言済み記号 ML スロットのみ。一般的な固定素材は拒否）
        let want = match self.kind {
            RecipeKind::Each => InputRole::Primary,
            RecipeKind::Merge => InputRole::Selection,
        };
        let mut primary_count = 0usize;
        let mut matched_ml: BTreeSet<Digest> = BTreeSet::new();
        for slot in &g.inputs {
            match slot.role {
                InputRole::Fixed { hash } => {
                    if let Some(&ml) = declared_ml.get(&hash) {
                        if !matched_ml.insert(hash) {
                            issues.push(err(
                                IssueCode::BadInput,
                                &format!("ML スロット {:?} が文書の入力で重複しています", ml.slot),
                            ));
                        }
                        if slot.decode != ml.decode {
                            issues.push(err(
                                IssueCode::BadGraph,
                                &format!(
                                    "ML スロット {:?} の読み方設定が文書と一致しません",
                                    ml.slot
                                ),
                            ));
                        }
                        if !used_input_ids.contains(&slot.id) {
                            issues.push(err(
                                IssueCode::BadInput,
                                &format!("ML スロット {:?} が操作から参照されていません", ml.slot),
                            ));
                        }
                    } else {
                        issues.push(err(
                            IssueCode::BadInput,
                            "固定の素材を使うレシピは、このバージョンでは扱えません",
                        ));
                    }
                }
                ref role => {
                    if *role != want {
                        issues.push(err(
                            IssueCode::BadInput,
                            match self.kind {
                                RecipeKind::Each => "1 件ずつのレシピの入力は対象（Primary）です",
                                RecipeKind::Merge => "N → 1 のレシピの入力は選択（Selection）です",
                            },
                        ));
                    } else {
                        primary_count += 1;
                    }
                    if slot.decode != DecodeOptions::default() {
                        issues.push(err(
                            IssueCode::BadGraph,
                            "レシピの入力の読み方は既定のものだけです",
                        ));
                    }
                }
            }
        }
        if primary_count != 1 {
            issues.push(err(
                IssueCode::BadInput,
                if primary_count == 0 {
                    "レシピの主入力がありません"
                } else {
                    "レシピの主入力は 1 つだけです"
                },
            ));
        }
        for (digest, ml) in &declared_ml {
            if !matched_ml.contains(digest) {
                issues.push(err(
                    IssueCode::BadInput,
                    &format!("ML スロット {:?} が文書の入力に存在しません", ml.slot),
                ));
            }
        }

        // 事前解析ステップ（`pre_steps`）の検証
        if self.pre_steps.len() > MAX_PRE_STEPS {
            issues.push(err(
                IssueCode::BadGraph,
                &format!(
                    "事前解析ステップが多すぎます（{} 個。上限 {MAX_PRE_STEPS}）",
                    self.pre_steps.len()
                ),
            ));
            return issues;
        }
        if self.kind == RecipeKind::Merge && !self.pre_steps.is_empty() {
            issues.push(err(
                IssueCode::BadGraph,
                "N → 1 のレシピは事前解析ステップを持てません",
            ));
        }
        let mut silence_count = 0usize;
        for step in &self.pre_steps {
            match *step {
                PreAnalysisStep::AudioTrimSilence {
                    threshold_db,
                    min_silence_ms,
                    pad_ms,
                } => {
                    silence_count += 1;
                    if silence_count > 1 {
                        issues.push(err(
                            IssueCode::BadGraph,
                            "無音自動トリムの事前解析ステップは 1 つまでです",
                        ));
                    }
                    if !threshold_db.is_finite()
                        || !(MIN_PRE_SILENCE_DB..=MAX_PRE_SILENCE_DB).contains(&threshold_db)
                    {
                        issues.push(err(
                            IssueCode::OutOfRange,
                            &format!(
                                "無音トリムの閾値は {MIN_PRE_SILENCE_DB}〜{MAX_PRE_SILENCE_DB} dBFS の範囲です"
                            ),
                        ));
                    }
                    if min_silence_ms > MAX_PRE_SILENCE_MS || pad_ms > MAX_PRE_SILENCE_MS {
                        issues.push(err(
                            IssueCode::OutOfRange,
                            &format!(
                                "無音トリムの最小無音長・余白は {MAX_PRE_SILENCE_MS} ms までです"
                            ),
                        ));
                    }
                    if !self.ml_inputs.is_empty() {
                        issues.push(err(
                            IssueCode::BadInput,
                            "無音自動トリムと画像 ML スロットは同時に指定できません",
                        ));
                    }
                    if g.nodes.iter().any(|n| !n.op.starts_with("audio.")) {
                        issues.push(err(
                            IssueCode::BadInput,
                            "無音自動トリムは音声レシピだけに指定できます",
                        ));
                    } else if g.nodes.is_empty() {
                        let audio_out = matches!(
                            g.outputs.first().map(|o| &o.format),
                            Some(FormatChoice::To { format, .. }) if AUDIO_FORMAT_IDS.contains(&format.as_str())
                        );
                        if !audio_out {
                            issues.push(err(
                                IssueCode::BadInput,
                                "無音自動トリムは音声レシピだけに指定できます",
                            ));
                        }
                    }
                }
            }
        }
        // 出力
        match g.outputs.as_slice() {
            [out] => {
                if out.expand != Expand::One {
                    issues.push(err(
                        IssueCode::BadGraph,
                        "レシピの出力は 1 つのファイルだけです",
                    ));
                }
                if out.format == FormatChoice::Keep && out.quantize.is_some() {
                    issues.push(err(
                        IssueCode::BadGraph,
                        "形式を決めない出力に量子化は付けられません",
                    ));
                }
            }
            _ => issues.push(err(IssueCode::BadGraph, "レシピの出力は 1 つだけです")),
        }
        // 結び付けの形
        if self.bindings.len() > MAX_BINDINGS {
            issues.push(err(
                IssueCode::BadGraph,
                &format!(
                    "結び付けが多すぎます（{} 個。上限 {MAX_BINDINGS}）",
                    self.bindings.len()
                ),
            ));
            return issues;
        }
        if self.kind == RecipeKind::Merge && !self.bindings.is_empty() {
            issues.push(err(
                IssueCode::BadGraph,
                "N → 1 のレシピは結び付けを持てません",
            ));
        }
        let mut keys: Vec<(NodeId, &str, Option<RangePart>)> =
            self.bindings.iter().map(binding_key).collect();
        keys.sort();
        for w in keys.windows(2) {
            let same_param = w[0].0 == w[1].0 && w[0].1 == w[1].1;
            if same_param && w[0].2 == w[1].2 {
                issues.push(
                    err(IssueCode::BadGraph, "同じ引数への結び付けが 2 つあります")
                        .at(w[0].0)
                        .param(w[0].1),
                );
            } else if same_param && w[0].2.is_none() {
                issues.push(
                    err(
                        IssueCode::BadGraph,
                        "同じ引数に、全体と片方の結び付けを両方は置けません",
                    )
                    .at(w[0].0)
                    .param(w[0].1),
                );
            }
        }
        for b in &self.bindings {
            let at = |code: IssueCode, msg: &str| {
                Issue::error(code, msg).at(b.node).param(b.param.clone())
            };
            match g.nodes.iter().find(|n| n.id == b.node) {
                None => issues.push(at(IssueCode::BadGraph, "ないノードへの結び付けです")),
                Some(n) if !n.enabled => issues.push(at(
                    IssueCode::BadParams,
                    "外したノードには結び付けを置けません",
                )),
                Some(_) => {}
            }
            match b.from {
                Source::Time { ms, .. } if ms > MAX_BIND_MS => issues.push(at(
                    IssueCode::OutOfRange,
                    "秒の結び付けが長すぎます（2^32 ms まで）",
                )),
                Source::Setting { .. } if b.part.is_some() => issues.push(at(
                    IssueCode::BadParams,
                    "素材の設定は区間の片方には結び付けられません",
                )),
                _ => {}
            }
        }
        issues
    }
}

impl Engine {
    /// レシピを登録表で確認する（適用する前に毎回。DB から読んだものも）：名前・説明・形（[`Recipe::new`] と同じ）、
    /// ノードごとの操作のバージョンと引数（未対応の操作・新しすぎるバージョン・移せないバージョン・型と範囲）、結び付ける引数（そのバージョンの実装の
    /// 記述にあり、出どころの種類と引数の種類が合う）。指摘は集めて一度に返す。返すのは今のバージョンでないノードのフラグ。
    pub fn check_recipe(&self, recipe: &Recipe) -> Result<Vec<RecipeNote>, EngineError> {
        check_text(&recipe.name, &recipe.description)?;
        // 文書の形が壊れている（スキーマ・規則のバージョン・ノードの数・参照）なら、操作の確認はしない
        let structure = recipe.structure_issues(self.limits().max_nodes);
        if structure.has_errors() {
            return Err(EngineError::Invalid(structure));
        }
        let mut issues = recipe.shape_issues(self.limits().max_nodes);
        let registry = self.registry();
        let mut notes = Vec::new();
        // バージョンを解決できなかったノード（未対応の操作・新しすぎるバージョン・移せないバージョン）。結び付けの確認はしない（別の指摘を混ぜない）
        let mut unresolved: Vec<NodeId> = Vec::new();
        for node in &recipe.graph.nodes {
            match registry.resolve(&node.op, node.v, &node.params) {
                Ok(
                    crate::op::Resolved::Direct(imp, raw) | crate::op::Resolved::Migrated(imp, raw),
                ) => {
                    if let Err(found) = imp.parse(&raw) {
                        issues.extend(found.at(node.id));
                    }
                }
                Err(issue) => {
                    unresolved.push(node.id);
                    issues.push(issue.at(node.id));
                }
            }
            if let Ok(status) = registry.status(&node.op, node.v)
                && status != crate::op::OpStatus::Current
            {
                notes.push(RecipeNote {
                    node: node.id,
                    op: node.op.clone(),
                    v: node.v,
                    status,
                });
            }
        }
        for b in recipe
            .bindings
            .iter()
            .filter(|b| !unresolved.contains(&b.node))
        {
            bind::check_binding(registry, &recipe.graph, b, &mut issues);
        }
        if !recipe.ml_inputs.is_empty() && !issues.has_errors() {
            check_ml_space_identity(self, recipe, &mut issues);
        }
        if issues.has_errors() {
            return Err(EngineError::Invalid(issues));
        }
        recipe.file_len()?;
        Ok(notes)
    }
}

/// 記号 ML スロットが合流するすべてのノードについて、主入力から各非 ML 入力ポートまでの `SpaceMap` が
/// 恒等であることを検証する（M32a。前段に幾何変換があると、バッチ推論マスクと座標系がずれるため拒否）。
/// ML コンシューマごとに上流 `prefix_for` を個別検証し、コンパイル失敗時も fail-open しない。
pub(crate) fn check_ml_space_identity(engine: &Engine, recipe: &Recipe, issues: &mut Issues) {
    let ml_ids: BTreeSet<InputId> = recipe.ml_slot_map().keys().copied().collect();
    if ml_ids.is_empty() {
        return;
    }
    let dummy64 = Shape::Image {
        w: crate::shape::Dim::Exact(64),
        h: crate::shape::Dim::Exact(64),
        fmt: PixelFormat::Rgba8,
    };
    let shapes = recipe.precheck_shapes(&dummy64);
    check_ml_space_identity_by_prefix(engine, &recipe.graph, &ml_ids, &shapes, None, issues);
}

/// 各 ML スロットを個別に検査し、上流ブランチ `prefix_for(graph, inp)` をコンパイルして `SpaceMap::Identity`
/// を検証する。`64×64` で失敗した場合は `4096×4096` で再試行し、それでも検証不能なら fail-closed で拒否する。
pub(crate) fn check_ml_space_identity_by_prefix(
    engine: &Engine,
    graph: &Graph,
    ml_ids: &BTreeSet<InputId>,
    shapes: &BTreeMap<InputId, Shape>,
    min_node_id: Option<u32>,
    issues: &mut Issues,
) {
    if ml_ids.is_empty() {
        return;
    }
    let by_id: BTreeMap<NodeId, &Node> = graph.nodes.iter().map(|n| (n.id, n)).collect();
    let primary_ids: BTreeSet<InputId> = graph
        .inputs
        .iter()
        .filter(|s| s.role == InputRole::Primary)
        .map(|s| s.id)
        .collect();
    let reaches = |start: PortRef, target: InputId| -> bool {
        let mut stack = vec![start];
        let mut seen = BTreeSet::new();
        while let Some(port) = stack.pop() {
            match port {
                PortRef::Input { id } if id == target => return true,
                PortRef::Node { id } if seen.insert(id) => {
                    if let Some(n) = by_id.get(&id) {
                        stack.extend(n.inputs.iter().copied());
                    }
                }
                _ => {}
            }
        }
        false
    };
    let reaches_any = |start: PortRef, targets: &BTreeSet<InputId>| -> bool {
        targets.iter().any(|&t| reaches(start, t))
    };
    let mut reported: BTreeSet<NodeId> = BTreeSet::new();
    for &ml_id in ml_ids {
        for node in &graph.nodes {
            if min_node_id.is_some_and(|m| node.id.0 < m) {
                continue;
            }
            if !node.inputs.iter().any(|&p| reaches(p, ml_id)) {
                continue;
            }
            for &inp in &node.inputs {
                // 他 ML スロット経由でも、この `ml_id` 自身を含まず主入力へ到達する上流はすべて検査する
                if reaches(inp, ml_id) || !reaches_any(inp, &primary_ids) {
                    continue;
                }
                let prefix = bind::prefix_for(graph, inp);
                let plan = engine.compile(&prefix, shapes).or_else(|_| {
                    let mut large = shapes.clone();
                    for slot in &prefix.inputs {
                        if matches!(slot.role, InputRole::Primary) || ml_ids.contains(&slot.id) {
                            let fmt = if ml_ids.contains(&slot.id) {
                                PixelFormat::Gray8
                            } else {
                                PixelFormat::Rgba8
                            };
                            large.insert(
                                slot.id,
                                Shape::Image {
                                    w: crate::shape::Dim::Exact(4_096),
                                    h: crate::shape::Dim::Exact(4_096),
                                    fmt,
                                },
                            );
                        }
                    }
                    engine.compile(&prefix, &large)
                });
                let Ok(sub_plan) = plan else {
                    // 既に上流ノード自身に別エラーが記録されている場合は二重報告しない
                    let has_upstream_err = issues.0.iter().any(|i| {
                        i.severity == crate::error::Severity::Error
                            && i.node
                                .is_some_and(|nid| prefix.nodes.iter().any(|pn| pn.id == nid))
                    });
                    if !has_upstream_err && reported.insert(node.id) {
                        issues.push(
                            Issue::error(
                                IssueCode::BadGraph,
                                "ML マスク入力の上流ブランチの座標系を検証できませんでした（幾何変換がないか確認してください）",
                            )
                            .at(node.id),
                        );
                    }
                    continue;
                };
                let sub_ids: BTreeSet<NodeId> = prefix
                    .nodes
                    .iter()
                    .filter(|n| min_node_id.is_none_or(|m| n.id.0 >= m))
                    .map(|n| n.id)
                    .collect();
                let maps = sub_plan.nodes_maps(&sub_ids);
                if sub_ids.iter().any(|id| {
                    maps.get(id)
                        .is_none_or(|(space, _)| *space != crate::mapping::SpaceMap::Identity)
                }) && reported.insert(node.id)
                {
                    issues.push(
                        Issue::error(
                            IssueCode::BadGraph,
                            "ML マスク入力より前に幾何変換（反転・切り抜き・リサイズ等）は置けません",
                        )
                        .at(node.id),
                    );
                }
            }
        }
    }
}

/// 任意のグラフ（`base` に合成後も含む）と計画上で、各 ML スロットを個別に検査し、
/// それを消費する合流ノードの非 ML 入力ポート（主入力到達）に非恒等な `SpaceMap` が含まれていないか検証する。
pub(crate) fn check_ml_space_identity_with_plan(
    graph: &Graph,
    ml_ids: &BTreeSet<InputId>,
    plan: &crate::render::Plan,
    min_node_id: Option<u32>,
    issues: &mut Issues,
) {
    if ml_ids.is_empty() {
        return;
    }
    let by_id: BTreeMap<NodeId, &Node> = graph.nodes.iter().map(|n| (n.id, n)).collect();
    let primary_ids: BTreeSet<InputId> = graph
        .inputs
        .iter()
        .filter(|s| s.role == InputRole::Primary)
        .map(|s| s.id)
        .collect();
    let reaches = |start: PortRef, target: InputId| -> bool {
        let mut stack = vec![start];
        let mut seen = BTreeSet::new();
        while let Some(port) = stack.pop() {
            match port {
                PortRef::Input { id } if id == target => return true,
                PortRef::Node { id } if seen.insert(id) => {
                    if let Some(n) = by_id.get(&id) {
                        stack.extend(n.inputs.iter().copied());
                    }
                }
                _ => {}
            }
        }
        false
    };
    let reaches_any = |start: PortRef, targets: &BTreeSet<InputId>| -> bool {
        targets.iter().any(|&t| reaches(start, t))
    };
    let all_ids: BTreeSet<NodeId> = graph.nodes.iter().map(|n| n.id).collect();
    let maps = plan.nodes_maps(&all_ids);
    let mut reported: BTreeSet<NodeId> = BTreeSet::new();
    for &ml_id in ml_ids {
        for node in &graph.nodes {
            if min_node_id.is_some_and(|m| node.id.0 < m) {
                continue;
            }
            if !node.inputs.iter().any(|&p| reaches(p, ml_id)) {
                continue;
            }
            for &inp in &node.inputs {
                // 各 ML スロットを個別に判定するため、`ML_A → image.flip → ML_B` の間の幾何変換も検出する
                if reaches(inp, ml_id) || !reaches_any(inp, &primary_ids) {
                    continue;
                }
                let mut stack = vec![inp];
                let mut seen = BTreeSet::new();
                while let Some(port) = stack.pop() {
                    let PortRef::Node { id } = port else {
                        continue;
                    };
                    if min_node_id.is_some_and(|m| id.0 < m) || !seen.insert(id) {
                        continue;
                    }
                    let non_identity = maps
                        .get(&id)
                        .is_none_or(|(space, _)| *space != crate::mapping::SpaceMap::Identity);
                    if non_identity && reported.insert(node.id) {
                        issues.push(
                            Issue::error(
                                IssueCode::BadGraph,
                                "ML マスク入力より前に幾何変換（反転・切り抜き・リサイズ等）は置けません",
                            )
                            .at(node.id),
                        );
                    }
                    if let Some(n) = by_id.get(&id) {
                        for &up in &n.inputs {
                            stack.push(up);
                        }
                    }
                }
            }
        }
    }
}
