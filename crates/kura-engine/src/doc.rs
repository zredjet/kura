//! 文書（docs/editing.md §4）。元に適用する操作のノードの並び。
//!
//! - ノードは位相順に並べ、入力は前のノードか文書の入力だけを指せる（循環しない）。
//! - 文書は常に「元」に対する累積で持つ（§4.2）。
//! - 保存は JSON。シード（u64）は JS で精度が落ちないよう 10 進の文字列にする。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::digest::{Digest, hash_canonical};
use crate::error::{EngineError, Issue, IssueCode, Issues};

/// 今の文書のスキーマのバージョン。文書の型（項目）を変えたときに上げ、`SCHEMA_STEPS` に移行を 1 つ足す（§8.4）。
/// 文書の型は知らない項目を受け付けないので、新しいバージョンの文書を古いバージョンの Kura が通知なしに別の意味で読むことはない。
/// - 2：`rules`（全体の規則のバージョン）を足した。1 の文書は `rules: 1` として読む。
/// - 3：出力の量子化（`OutputSpec.quantize`。整数への丸めとディザ）を足した。2 の文書は量子化なしとして読む。
/// - 4：作業の色空間（`Graph.working_color_space`）を足した。3 の文書は無変換（`None`）として読む（M20 段 6）。
/// - 5：ノードの非描画メタデータ（`Node.meta`）を足した。4 の文書は `meta: None` として読む（M22 段 1）。
/// - 6：`LayerRole::{Text, Shape}`（`"text"`・`"shape"`）を足した。5 の文書は形を変えずそのまま読む（M25 段 4）。
pub const SCHEMA: u32 = 6;

/// 出力の量子化の今の規約のバージョン（`Quantize.v`。式は `audio::quantize`。変えるなら上げ、旧バージョンの式を残す）。
pub const QUANTIZE_VERSION: u16 = 1;

/// 今の全体の規則のバージョン（メタデータの写像方法・丸め・量子化など、どの操作にも効く規約。§8.4）。
/// 全体の規則を変えたら上げ、古い規則の実装も残す（`render` が文書の `rules` で選ぶ）。
/// スキーマの移行は文書の形だけを移し、この値は変えない（古い文書は古い規則で作り直す）。
pub const RULES: u32 = 1;

/// ノードの ID。文書の中で一意。消しても使い回さない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(transparent)]
pub struct NodeId(pub u32);

/// 文書の入力の ID。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(transparent)]
pub struct InputId(pub u16);

/// 文書の出力の ID。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(transparent)]
pub struct OutputId(pub u16);

/// 入力の役割。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", tag = "type", deny_unknown_fields)]
pub enum InputRole {
    /// 編集・一括の対象。アイテムの元に結び付く。
    Primary,
    /// 内容を固定した素材（透かし・パレットの元など）。
    Fixed { hash: Digest },
    /// 一括の選択全体（N → 1 の結合）。
    Selection,
}

/// レイヤー読み出しで取り出すチャンネル（M22 段 3。docs/editing.md §22.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum LayerChannel {
    /// レイヤーのカラー＋透明チャンネル（`Rgba*`/`Rgb*`/`GrayA*`/`Gray*`）。
    Color,
    /// ユーザーレイヤーマスク（PSD チャンネル `-2`。キャンバス寸法の `Gray8`/`Gray16`）。
    Mask,
}

/// 同一ファイル内の特定レイヤー（およびチャンネル）を指定して読み出す設定（M22 段 3。docs/editing.md §22.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerDecode {
    /// ファイル内の 0 始まりレイヤー番号（PSD は Layer Info / `Lr16` の記録順、Aseprite はレイヤーチャンク順）。
    pub index: u32,
    /// 取り出すチャンネル（カラー画像またはユーザーマスク）。
    pub channel: LayerChannel,
}

/// 読み方の設定（出力に効くので文書に入れる）。
/// 既定値（`layer: None`）の正規 JSON は `{}` のまま不変（M22 段 3 後方互換）。
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct DecodeOptions {
    /// レイヤー展開読み込み用の個別レイヤー指定（`None` は従来の合成済み平坦デコード）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "specta", specta(optional))]
    pub layer: Option<LayerDecode>,
}

/// 文書の入力。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InputSlot {
    pub id: InputId,
    pub role: InputRole,
    #[serde(default)]
    pub decode: DecodeOptions,
}

/// ノードの入力の参照。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", tag = "from", deny_unknown_fields)]
pub enum PortRef {
    /// 文書の入力。
    Input { id: InputId },
    /// 前のノードの出力（出力の API は 1 つ。複数の結果は値の中の数で表す）。
    Node { id: NodeId },
}

fn yes() -> bool {
    true
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// `NodeMeta.name` の文字数上限（Unicode スカラー値。docs/editing.md §22.2）。
pub const MAX_NODE_META_NAME_CHARS: usize = 128;

/// `NodeMeta.name` の UTF-8 バイト数上限（docs/editing.md §22.2）。
pub const MAX_NODE_META_NAME_BYTES: usize = 512;

/// ノードのレイヤー構造上の役割ヒント（M22 段 1。docs/editing.md §22.2・ADR-264）。
/// 描画結果・キャッシュ指紋には一切影響しない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum LayerRole {
    /// 空から描く画素レイヤー。
    Pixel,
    /// 固定素材や展開レイヤーを読む画像レイヤー。
    Image,
    /// 調整・効果レイヤー。
    Adjustment,
    /// 分離グループ。
    IsolatedGroup,
    /// 通過グループ。
    PassThroughGroup,
    /// クリッピング基底レイヤー。
    ClippedBase,
    /// 背景レイヤー。
    Background,
    /// 選択範囲内の画素を切り出して自由変形する 1 単位ダイヤモンドの外殻 `layer.blend(..., composite = "mix")`（M24 段 4）。
    SelectionTransform,
    /// 文字レイヤー（`text.render` 起点。M25 段 4）。
    Text,
    /// 図形レイヤー（`shape.render` 起点。M25 段 4）。
    Shape,
}

/// ノードの非描画メタデータ（M22 段 1。docs/editing.md §22.2・ADR-264）。
/// すべて既定値（`name: None, locked: false, role: None`）のときは `None` へ正規化する。
/// `Engine::fingerprints`・`Plan`・`Render`・`Estimate` に一切混ぜない。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeMeta {
    /// レイヤー名（空文字列は `None` 正規化。最大 128 文字かつ最大 512 UTF-8 バイト。制御文字不可）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "specta", specta(optional))]
    pub name: Option<String>,
    /// UI 編集保護フラグ（既定 `false`）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub locked: bool,
    /// レイヤー構造上の役割ヒント。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "specta", specta(optional))]
    pub role: Option<LayerRole>,
}

impl NodeMeta {
    /// すべての項目が既定値なら `true`。
    pub fn is_empty(&self) -> bool {
        self.name.is_none() && !self.locked && self.role.is_none()
    }

    /// `name` の文字数・バイト数・制御文字を検証する（空文字列は正規化対象のため通す）。
    pub fn validate(&self, node: NodeId) -> Result<(), Issue> {
        if let Some(name) = &self.name {
            if name.chars().any(char::is_control) {
                return Err(Issue::error(
                    IssueCode::BadGraph,
                    "ノードの名前に制御文字は使えません",
                )
                .at(node));
            }
            if name.chars().count() > MAX_NODE_META_NAME_CHARS {
                return Err(Issue::error(
                    IssueCode::BadGraph,
                    format!("ノードの名前は {MAX_NODE_META_NAME_CHARS} 文字までです"),
                )
                .at(node));
            }
            if name.len() > MAX_NODE_META_NAME_BYTES {
                return Err(Issue::error(
                    IssueCode::BadGraph,
                    format!("ノードの名前は {MAX_NODE_META_NAME_BYTES} バイトまでです"),
                )
                .at(node));
            }
        }
        Ok(())
    }

    /// 検証したうえで空文字列 `name` および全項目既定の `NodeMeta` を `None` へ正規化する。
    pub fn normalize(meta: Option<Self>, node: NodeId) -> Result<Option<Self>, Issue> {
        let Some(mut m) = meta else {
            return Ok(None);
        };
        m.validate(node)?;
        if m.name.as_deref() == Some("") {
            m.name = None;
        }
        if m.is_empty() { Ok(None) } else { Ok(Some(m)) }
    }
}

/// 操作 1 つ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Node {
    pub id: NodeId,
    /// 操作の名前（例 `image.crop`）。
    pub op: String,
    /// 作ったときの操作のバージョン。勝手に上げない。
    pub v: u16,
    /// 引数（そのバージョンの型で読む）。
    #[serde(default)]
    #[cfg_attr(feature = "specta", specta(type = crate::specta_types::JsonValue))]
    pub params: serde_json::Value,
    pub inputs: Vec<PortRef>,
    /// 乱数を使う操作のシード。作るときに決め、移行しても変えない。
    #[serde(default, with = "u64_text")]
    #[cfg_attr(feature = "specta", specta(type = String))]
    pub seed: u64,
    /// false なら一時的に外す（入力 0 をそのまま通す）。
    #[serde(default = "yes")]
    pub enabled: bool,
    /// 非描画メタデータ（M22 段 1）。`None` は JSON へ書かず、スキーマ 4 以前の E34 部品ダイジェストを不変に保つ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "specta", specta(optional))]
    pub meta: Option<NodeMeta>,
}

/// 出力の形式。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", tag = "type", deny_unknown_fields)]
pub enum FormatChoice {
    /// 元と同じ形式。
    #[default]
    Keep,
    /// 形式を指定する（`options` はエンコーダの設定）。
    To {
        format: String,
        #[serde(default)]
        #[cfg_attr(feature = "specta", specta(type = crate::specta_types::JsonValue))]
        options: serde_json::Value,
    },
}

/// 出力をいくつのファイルにするか。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", tag = "type", deny_unknown_fields)]
pub enum Expand {
    /// 1 つのファイル。
    #[default]
    One,
    /// フレーム・クリップごとに 1 つ（例 `"{stem}_{index:03}"`）。
    PerElement { name: String },
}

/// ディザの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum Dither {
    /// 足さない（偶数への丸めだけ）。
    None,
    /// ±1 LSB の三角分布の雑音（TPDF）。
    Tpdf,
}

/// 出力の量子化（整数への丸めとディザ。docs/editing.md §4.1）。音声の出力だけに付けられる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Quantize {
    /// 規約のバージョン（`QUANTIZE_VERSION`。未対応のバージョンは計画を作るときに拒否する）。
    pub v: u16,
    /// ビット数（8・16・24）。
    pub bits: u16,
    pub dither: Dither,
    /// ディザの乱数のシード（作るときに決め、変えない）。
    #[serde(with = "u64_text")]
    #[cfg_attr(feature = "specta", specta(type = String))]
    pub seed: u64,
}

/// 文書の出力。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OutputSpec {
    pub id: OutputId,
    pub from: PortRef,
    #[serde(default)]
    pub format: FormatChoice,
    /// 整数への丸めとディザ（音声だけ）。なければ書かない（スキーマ 2 までの文書の正規の形を変えない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantize: Option<Quantize>,
    #[serde(default)]
    pub expand: Expand,
}

/// 文書の作業の色空間（M20 段 6。docs/editing.md §20.6・ADR-260）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum WorkingColorSpace {
    /// sRGB（D65・sRGB 原色＋sRGB 伝達関数）。
    Srgb,
    /// Display P3（D65・Display P3 原色＋sRGB 伝達関数）。
    DisplayP3,
}

/// 文書のユーザーノードが使える ID の上限（排他：`node.id.0 < MAX_USER_NODE_ID`、`next_id <= MAX_USER_NODE_ID`）。
/// `MAX_USER_NODE_ID..=u32::MAX`（末尾 65,536 個＋境界 1 個）はプレビューのレベルの合成継ぎ目ノード（`Downscale`）用に予約し、
/// 外部 JSON が大きい `next_id` を持っていても合成ノード ID と衝突しないことを構造的に保証する（M20 段 3。ADR-260）。
pub const MAX_USER_NODE_ID: u32 = u32::MAX - 0x10000;

/// 文書。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Graph {
    pub schema: u32,
    /// この文書を作ったときの全体の規則のバージョン。
    pub rules: u32,
    pub inputs: Vec<InputSlot>,
    pub nodes: Vec<Node>,
    pub outputs: Vec<OutputSpec>,
    /// 次に払い出すノード ID。
    pub next_id: u32,
    /// 作業の色空間（M20 段 6）。`None` は入力境界で色変換を行わない（スキーマ 3 互換）。
    /// なければ書かない（スキーマ 3 までの正規の形と E34 部品ダイジェストを変えない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_color_space: Option<WorkingColorSpace>,
}

impl Graph {
    /// 入力 1 つ（Primary）だけの空の文書。
    pub fn new_single() -> Self {
        Self {
            schema: SCHEMA,
            rules: RULES,
            inputs: vec![InputSlot {
                id: InputId(0),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            }],
            nodes: Vec::new(),
            outputs: vec![OutputSpec {
                id: OutputId(0),
                from: PortRef::Input { id: InputId(0) },
                format: FormatChoice::Keep,
                quantize: None,
                expand: Expand::One,
            }],
            next_id: 1,
            working_color_space: None,
        }
    }

    /// 最後の出力の前に操作を 1 つつなぐ（線形の列を作るときの補助）。足したノードの ID を返す。ID を使い切ったらエラー。
    pub fn push_linear(
        &mut self,
        op: &str,
        v: u16,
        params: serde_json::Value,
        seed: u64,
    ) -> Result<NodeId, EngineError> {
        if self.next_id >= MAX_USER_NODE_ID {
            return Err(EngineError::Invalid(Issues::one(Issue::error(
                IssueCode::TooLarge,
                "ノードの ID を使い切りました",
            ))));
        }
        let id = NodeId(self.next_id);
        self.next_id += 1;
        let from = self
            .outputs
            .first()
            .map(|o| o.from)
            .unwrap_or(PortRef::Input { id: InputId(0) });
        self.nodes.push(Node {
            id,
            op: op.to_string(),
            v,
            params,
            inputs: vec![from],
            seed,
            enabled: true,
            meta: None,
        });
        if let Some(out) = self.outputs.first_mut() {
            out.from = PortRef::Node { id };
        }
        Ok(id)
    }

    /// 形の正しさ（ID の重複、前にないものの参照、出力の参照、next_id）を確認する。
    pub fn check_structure(&self, max_nodes: u64) -> Issues {
        let mut issues = Issues::none();
        let bad = |msg: String| Issue::error(IssueCode::BadGraph, msg);
        if self.rules == 0 || self.rules > RULES {
            issues.push(Issue::error(
                IssueCode::SchemaTooNew,
                format!(
                    "このバージョンの Kura が対応していない規則のバージョンです（{}）",
                    self.rules
                ),
            ));
            return issues;
        }
        if self.nodes.len() as u64 > max_nodes {
            issues.push(Issue::error(
                IssueCode::TooLarge,
                format!("ノードが多すぎます（{}）", self.nodes.len()),
            ));
            return issues;
        }
        if self.next_id > MAX_USER_NODE_ID {
            issues.push(bad(format!(
                "next_id（{}）が予約領域（{MAX_USER_NODE_ID} 超過）に入っています",
                self.next_id
            )));
        }
        let mut input_ids: Vec<InputId> = self.inputs.iter().map(|i| i.id).collect();
        input_ids.sort();
        if input_ids.windows(2).any(|w| w[0] == w[1]) {
            issues.push(bad("入力の ID が重複しています".into()));
        }
        // 前のノードの ID（ツリーで引く。1 万ノードの文書で線形に探すと、レシピの結び付けの compile が重くなる）
        let mut seen: std::collections::BTreeSet<NodeId> = std::collections::BTreeSet::new();
        let known = |r: &PortRef, seen: &std::collections::BTreeSet<NodeId>| match r {
            PortRef::Input { id } => input_ids.contains(id),
            PortRef::Node { id } => seen.contains(id),
        };
        for node in &self.nodes {
            if seen.contains(&node.id) {
                issues.push(bad(format!("ノードの ID {} が重複しています", node.id.0)).at(node.id));
            }
            if node.id.0 >= MAX_USER_NODE_ID {
                issues.push(
                    bad(format!(
                        "ノードの ID {} が予約領域（{MAX_USER_NODE_ID} 以上）に入っています",
                        node.id.0
                    ))
                    .at(node.id),
                );
            }
            if node.id.0 >= self.next_id {
                issues.push(
                    bad(format!("ノードの ID {} が next_id 以上です", node.id.0)).at(node.id),
                );
            }
            for r in &node.inputs {
                if !known(r, &seen) {
                    issues
                        .push(bad("前にないノードか、ない入力を参照しています".into()).at(node.id));
                }
            }
            if let Some(meta) = &node.meta
                && let Err(issue) = meta.validate(node.id)
            {
                issues.push(issue);
            }
            seen.insert(node.id);
        }
        let mut out_ids: Vec<OutputId> = self.outputs.iter().map(|o| o.id).collect();
        out_ids.sort();
        if out_ids.windows(2).any(|w| w[0] == w[1]) {
            issues.push(bad("出力の ID が重複しています".into()));
        }
        if self.outputs.is_empty() {
            issues.push(bad("出力がありません".into()));
        }
        for out in &self.outputs {
            if !known(&out.from, &seen) {
                issues.push(bad("出力が、ないノードか入力を参照しています".into()));
            }
        }
        issues
    }

    /// 正規の JSON（キーを並べ、空白なし）。
    /// 大きさの上限（`MAX_DOC_BYTES`）を超える文書は、読み直せなくなるので書かずに `Limit` にする
    /// （エディタが追記した文書を保存して、開けなくなるのを防ぐ）。
    pub fn to_canonical_json(&self) -> Result<Vec<u8>, EngineError> {
        crate::digest::canonical_within(self, MAX_DOC_BYTES).map_err(too_large)
    }

    /// 正規の JSON の大きさ（バイト）。エディタが上限に近づいたことを通知するのに使う（書き出さずに数える）。
    pub fn encoded_len(&self) -> Result<usize, EngineError> {
        crate::digest::canonical_len_within(self, usize::MAX)
    }

    /// 文書のハッシュ。
    pub fn digest(&self) -> Result<Digest, EngineError> {
        hash_canonical("kura-doc-v1", self)
    }

    /// ノード列を決定的な出力順・入力順の後行 DFS トポロジ順へ並べ替える（M22 段 2。循環参照・未知ノード参照は `BadGraph`）。
    pub fn sort_dfs(&mut self) -> Result<(), EngineError> {
        let order = {
            let specs: Vec<(NodeId, &[PortRef])> = self
                .nodes
                .iter()
                .map(|n| (n.id, n.inputs.as_slice()))
                .collect();
            topo_dfs_indices(&specs, &self.outputs)?
        };
        let mut slots: Vec<Option<Node>> = self.nodes.drain(..).map(Some).collect();
        self.nodes
            .extend(order.into_iter().filter_map(|i| slots[i].take()));
        Ok(())
    }
}

impl Node {
    /// ノードのハッシュ（ノードの正規の JSON の `kura-node-v1`）。DB に文書を内容アドレスで置くときの部品のダイジェストは
    /// これではなく、本文だけから照合できる `doc_parts::part_digest`（M12 の段 2。docs/editing.md §4.4）。
    pub fn digest(&self) -> Result<Digest, EngineError> {
        hash_canonical("kura-node-v1", self)
    }
}

/// 文書の大きさの上限（バイト）。ストローク 1,000 本（各 50 点）の文書が約 0.3 MB なので、その 50 倍ほどの余裕を見る（ADR-147）。
pub const MAX_DOC_BYTES: usize = 16 << 20;

/// 保存の形（正規の JSON）で測った上限のエラーに、文書のことだと分かる文言を付ける。
fn too_large(e: EngineError) -> EngineError {
    match e {
        EngineError::Limit(m) => {
            EngineError::Limit(format!("文書を保存の形（正規の JSON）にできません：{m}"))
        }
        other => other,
    }
}

/// 文書を読む。大きすぎる・スキーマが新しすぎればエラー、古ければ今のスキーマへ移す。
/// 大きさは、読んだバイト列と、保存の形（正規の JSON。移行と既定値を入れたあと）の両方で確認する。保存の形の大きさと
/// 入れ子の深さ（`digest::MAX_DEPTH`）は、保存（`to_canonical_json`）と同じ数え方なので、読めた文書は必ず保存でき、
/// 保存できた文書は必ず読める。
pub fn load(raw: &[u8]) -> Result<Graph, EngineError> {
    if raw.len() > MAX_DOC_BYTES {
        return Err(EngineError::Limit(format!(
            "文書が大きすぎます（{} バイト。上限 {MAX_DOC_BYTES}）",
            raw.len()
        )));
    }
    let value: serde_json::Value = serde_json::from_slice(raw).map_err(|e| {
        EngineError::Invalid(Issues::one(Issue::error(
            IssueCode::BadGraph,
            format!("JSON が読めません: {e}"),
        )))
    })?;
    load_value(value)
}

/// 読んだ JSON の値から文書を読む（[`load`] の JSON を読んだあとの段。レシピのファイルの中の文書も同じ経路で読む）：スキーマが
/// 新しすぎればエラー、古ければ今のスキーマへ移し、型で読み、保存の形の大きさと深さを確認する。
pub fn load_value(value: serde_json::Value) -> Result<Graph, EngineError> {
    let schema = value
        .get("schema")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| {
            EngineError::Invalid(Issues::one(Issue::error(
                IssueCode::BadGraph,
                "schema がありません",
            )))
        })?;
    if schema > u64::from(SCHEMA) {
        return Err(EngineError::Invalid(Issues::one(Issue::error(
            IssueCode::SchemaTooNew,
            format!("このバージョンの Kura より新しい文書です（スキーマ {schema}）"),
        ))));
    }
    let value = migrate_schema(value, schema as u32)?;
    let mut graph: Graph = serde_json::from_value(value).map_err(|e| {
        EngineError::Invalid(Issues::one(Issue::error(
            IssueCode::BadGraph,
            format!("文書の構造が正しくありません: {e}"),
        )))
    })?;
    if graph.next_id > MAX_USER_NODE_ID {
        return Err(EngineError::Invalid(Issues::one(Issue::error(
            IssueCode::BadGraph,
            format!(
                "next_id（{}）が予約領域（{MAX_USER_NODE_ID} 超過）に入っています",
                graph.next_id
            ),
        ))));
    }
    for node in &mut graph.nodes {
        if node.id.0 >= MAX_USER_NODE_ID {
            return Err(EngineError::Invalid(Issues::one(
                Issue::error(
                    IssueCode::BadGraph,
                    format!(
                        "ノードの ID {} が予約領域（{MAX_USER_NODE_ID} 以上）に入っています",
                        node.id.0
                    ),
                )
                .at(node.id),
            )));
        }
        node.meta = NodeMeta::normalize(node.meta.take(), node.id)
            .map_err(|issue| EngineError::Invalid(Issues::one(issue)))?;
    }
    crate::digest::canonical_len_within(&graph, MAX_DOC_BYTES).map_err(too_large)?;
    Ok(graph)
}

/// スキーマを 1 段移す関数。
pub type SchemaStep = fn(serde_json::Value) -> Result<serde_json::Value, EngineError>;

/// スキーマの移行の表：`SCHEMA_STEPS[i]` はスキーマ `i + 1` の文書を `i + 2` へ移す。スキーマを上げたら 1 つ足す（消さない）。
const SCHEMA_STEPS: &[SchemaStep] = &[
    schema_1_to_2,
    schema_2_to_3,
    schema_3_to_4,
    schema_4_to_5,
    schema_5_to_6,
];

/// 1 → 2：`rules` を足す（1 の文書はすべて規則 1 で作った）。
fn schema_1_to_2(mut value: serde_json::Value) -> Result<serde_json::Value, EngineError> {
    if let Some(map) = value.as_object_mut()
        && !map.contains_key("rules")
    {
        map.insert("rules".into(), serde_json::Value::from(1));
    }
    Ok(value)
}

/// 2 → 3：形は変わらない（`quantize` がないのは量子化なし）。
fn schema_2_to_3(value: serde_json::Value) -> Result<serde_json::Value, EngineError> {
    Ok(value)
}

/// 3 → 4：形は変わらない（`workingColorSpace` がないのは入力境界での色変換なし）。
fn schema_3_to_4(value: serde_json::Value) -> Result<serde_json::Value, EngineError> {
    Ok(value)
}

/// 4 → 5：形は変わらない（`meta` がないノードは非描画メタデータなし `None`）。
fn schema_4_to_5(value: serde_json::Value) -> Result<serde_json::Value, EngineError> {
    Ok(value)
}

/// 5 → 6：形は変わらない（`LayerRole::{Text, Shape}` 追加。既存スキーマ 5 文書は 1 ビット不変で読む）。
fn schema_5_to_6(value: serde_json::Value) -> Result<serde_json::Value, EngineError> {
    Ok(value)
}

/// 古いスキーマの文書を今のスキーマへ移す。結果（出力）を変える移行は作らない（§8.4）。
fn migrate_schema(value: serde_json::Value, from: u32) -> Result<serde_json::Value, EngineError> {
    migrate_with(value, from, SCHEMA, SCHEMA_STEPS)
}

/// `from` から `to` まで、表の関数で 1 段ずつ移す（段ごとに `schema` も書き換える）。
pub fn migrate_with(
    mut value: serde_json::Value,
    from: u32,
    to: u32,
    steps: &[SchemaStep],
) -> Result<serde_json::Value, EngineError> {
    let bad =
        |msg: String| EngineError::Invalid(Issues::one(Issue::error(IssueCode::BadGraph, msg)));
    if from == 0 || from > to {
        return Err(bad(format!("スキーマ {from} の文書は読めません")));
    }
    for v in from..to {
        let step = steps
            .get((v - 1) as usize)
            .ok_or_else(|| bad(format!("スキーマ {v} から移す方法がありません")))?;
        value = step(value)?;
        match value.as_object_mut() {
            Some(map) => {
                map.insert("schema".into(), serde_json::Value::from(v + 1));
            }
            None => return Err(bad("文書がオブジェクトではありません".into())),
        }
    }
    Ok(value)
}

/// 出力ポート順・入力ポート順の決定的反復後行 DFS トポロジ順（元の添字列）を返す。
/// 循環参照や存在しないノード参照があれば `BadGraph` を返す。
pub(crate) fn topo_dfs_indices(
    nodes: &[(NodeId, &[PortRef])],
    outputs: &[OutputSpec],
) -> Result<Vec<usize>, EngineError> {
    let bad =
        |msg: String| EngineError::Invalid(Issues::one(Issue::error(IssueCode::BadGraph, msg)));
    let n = nodes.len();
    let index_of: BTreeMap<NodeId, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, (id, _))| (*id, i))
        .collect();
    // 0: 未訪問, 1: スタック上（展開中）, 2: 排出済み
    let mut state = vec![0u8; n];
    let mut order = Vec::with_capacity(n);
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let visit_root = |root: usize,
                      state: &mut [u8],
                      order: &mut Vec<usize>,
                      stack: &mut Vec<(usize, usize)>|
     -> Result<(), EngineError> {
        if state[root] != 0 {
            return Ok(());
        }
        state[root] = 1;
        stack.push((root, 0));
        while let Some((idx, dep_pos)) = stack.last_mut() {
            let cur = *idx;
            let inputs = nodes[cur].1;
            if *dep_pos < inputs.len() {
                let port = inputs[*dep_pos];
                *dep_pos += 1;
                if let PortRef::Node { id: dep_id } = port {
                    let Some(&dep_idx) = index_of.get(&dep_id) else {
                        return Err(bad(format!(
                            "ノード {} が存在しないノード {} を参照しています",
                            nodes[cur].0.0, dep_id.0
                        )));
                    };
                    match state[dep_idx] {
                        0 => {
                            state[dep_idx] = 1;
                            stack.push((dep_idx, 0));
                        }
                        1 => {
                            return Err(bad(format!(
                                "ノード {} の接続に循環参照があります",
                                nodes[cur].0.0
                            )));
                        }
                        _ => {}
                    }
                }
            } else {
                state[cur] = 2;
                order.push(cur);
                stack.pop();
            }
        }
        Ok(())
    };
    for out in outputs {
        if let PortRef::Node { id } = out.from {
            let Some(&root) = index_of.get(&id) else {
                return Err(bad(format!(
                    "出力 {} が存在しないノード {} を参照しています",
                    out.id.0, id.0
                )));
            };
            visit_root(root, &mut state, &mut order, &mut stack)?;
        }
    }
    for i in 0..n {
        visit_root(i, &mut state, &mut order, &mut stack)?;
    }
    Ok(order)
}

/// メインチェーン単位（`BackboneUnit`）の代表になりうる合流操作か（docs/editing.md §21.4）。
pub(crate) fn is_unit_merge_op(op: &str) -> bool {
    matches!(op, "layer.blend" | "mask.fill" | "mask.erase")
}

/// メインチェーン（出力 0 から各ノードの入力 0 をたどる主チェーン）上の 1 つの編集単位（docs/editing.md §21.4）。
#[derive(Debug, Clone)]
pub(crate) struct BackboneUnit {
    /// 直前のメインチェーンポート（先頭単位はメインチェーンの起点入力、それ以外は直前のメインチェーンノード）。
    pub prev: PortRef,
    /// `{rep} ∪ P(rep)`（代表ノードと、他単位・出力から共有されないプライベートブランチノード群）。
    pub nodes: BTreeSet<NodeId>,
    /// `nodes` に属するノードのうち `prev` を読む全 `(node_id, port_index)`（常に `(rep, 0)` を含む）。
    pub entry_ports: Vec<(NodeId, usize)>,
}

/// メインチェーン（出力 0 から各ノードの入力 0 をたどって文書の入力または 0 入力の `image.blank` キャンバス起点に着く主チェーン）を
/// `(起点のポート, 起点側 → 出力 0 側のノード ID 列)` で返す。
///
/// 0 入力の `image.blank`（レイヤー展開文書のキャンバス下地）は `chain` には追加せずに起点 `source` として返すため、
/// `RemoveNode(canvas_blank)` / `MoveNode(canvas_blank)` は引き続き拒否されつつ、メインチェーン上への操作追加・削除・移動・
/// プリセット挿入が一貫して動作する（M22 段 3）。
pub(crate) fn backbone_chain_refs(
    inputs: &[InputSlot],
    nodes: &[(NodeId, &str, &[PortRef])],
    outputs: &[OutputSpec],
) -> Result<(PortRef, Vec<NodeId>), EngineError> {
    let not_backbone = || {
        EngineError::Invalid(Issues::one(Issue::error(
            IssueCode::BadGraph,
            "出力 0 から入力 0 をたどって文書の入力またはキャンバス下地に着かない文書には、メインチェーンの構造の編集操作を適用できません",
        )))
    };
    let out0 = outputs.first().ok_or_else(not_backbone)?;
    let by_id: BTreeMap<NodeId, (&str, &[PortRef])> =
        nodes.iter().map(|&(id, op, ins)| (id, (op, ins))).collect();
    let mut at = out0.from;
    let mut chain = Vec::new();
    for _ in 0..=nodes.len() {
        match at {
            PortRef::Input { id } => {
                if !inputs.iter().any(|s| s.id == id) {
                    return Err(not_backbone());
                }
                chain.reverse();
                return Ok((at, chain));
            }
            PortRef::Node { id } => {
                let Some(&(op, ins)) = by_id.get(&id) else {
                    return Err(not_backbone());
                };
                let Some(&first_in) = ins.first() else {
                    if op == "image.blank" {
                        chain.reverse();
                        return Ok((PortRef::Node { id }, chain));
                    }
                    return Err(not_backbone());
                };
                chain.push(id);
                at = first_in;
            }
        }
    }
    Err(not_backbone())
}

/// メインチェーンの `idx` 番目（`chain[idx]`）の `BackboneUnit` を抽出・検証する（docs/editing.md §21.4）。
///
/// - 代表ノード `R = chain[idx]` が通常操作（`!is_unit_merge_op`）なら `{R}` 単独・`entry_ports = [(R, 0)]`。
/// - `R` が合流操作（`layer.blend`・`mask.fill`・`mask.erase`）なら、`R.inputs[1..]` から `prev` で止めて
///   上流へたどったプライベートブランチ `P(R)` が、他のメインチェーンノード・古いメインチェーン境界（`idx > 0` の `source` 含む）を
///   直接参照せず、単位外のノードや出力からも共有参照されていないことを検証し、`{R} ∪ P(R)` と全 `prev` 参照ポート群を返す。
pub(crate) fn backbone_unit_refs(
    nodes: &[(NodeId, &str, &[PortRef])],
    outputs: &[OutputSpec],
    source: PortRef,
    chain: &[NodeId],
    idx: usize,
) -> Result<BackboneUnit, EngineError> {
    let bad =
        |msg: String| EngineError::Invalid(Issues::one(Issue::error(IssueCode::BadGraph, msg)));
    let Some(&rep) = chain.get(idx) else {
        return Err(bad("メインチェーンの添字が範囲の外です".into()));
    };
    let prev = if idx == 0 {
        source
    } else {
        PortRef::Node { id: chain[idx - 1] }
    };
    let index: BTreeMap<NodeId, (&str, &[PortRef])> =
        nodes.iter().map(|&(id, op, ins)| (id, (op, ins))).collect();
    let Some(&(rep_op, rep_inputs)) = index.get(&rep) else {
        return Err(bad(format!("ノード {} が文書にありません", rep.0)));
    };
    if !is_unit_merge_op(rep_op) {
        return Ok(BackboneUnit {
            prev,
            nodes: BTreeSet::from([rep]),
            entry_ports: vec![(rep, 0)],
        });
    }

    let backbone_set: BTreeSet<NodeId> = chain.iter().copied().collect();
    let mut private: BTreeSet<NodeId> = BTreeSet::new();
    let mut stack: Vec<NodeId> = Vec::new();

    let visit_port = |port: PortRef,
                      private: &mut BTreeSet<NodeId>,
                      stack: &mut Vec<NodeId>|
     -> Result<(), EngineError> {
        if port == prev {
            return Ok(());
        }
        if idx > 0 && port == source {
            return Err(bad(format!(
                "ノード {} のブランチが先頭の入力を直接跨いでいるため、メインチェーンの単位として扱えません",
                rep.0
            )));
        }
        if let PortRef::Node { id } = port {
            if backbone_set.contains(&id) {
                return Err(bad(format!(
                    "ノード {} のブランチが別のメインチェーンノード {} を参照しているため、メインチェーンの単位として扱えません",
                    rep.0, id.0
                )));
            }
            if !index.contains_key(&id) {
                return Err(bad(format!(
                    "ノード {} のブランチが存在しないノード {} を参照しています",
                    rep.0, id.0
                )));
            }
            if private.insert(id) {
                stack.push(id);
            }
        }
        Ok(())
    };

    for &port in rep_inputs.iter().skip(1) {
        visit_port(port, &mut private, &mut stack)?;
    }
    while let Some(cur_id) = stack.pop() {
        if let Some(&(_, ins)) = index.get(&cur_id) {
            for &port in ins {
                visit_port(port, &mut private, &mut stack)?;
            }
        }
    }

    let mut unit_nodes = private.clone();
    unit_nodes.insert(rep);

    // プライベートブランチが単位外ノードや出力から共有参照されていないことを検証
    if !private.is_empty() {
        for &(nid, _, ins) in nodes {
            if unit_nodes.contains(&nid) {
                continue;
            }
            if ins
                .iter()
                .any(|p| matches!(*p, PortRef::Node { id } if private.contains(&id)))
            {
                return Err(bad(format!(
                    "ノード {} のブランチが他のノード {} から共有参照されているため、メインチェーンの単位として扱えません",
                    rep.0, nid.0
                )));
            }
        }
        for out in outputs {
            if matches!(out.from, PortRef::Node { id } if private.contains(&id)) {
                return Err(bad(format!(
                    "ノード {} のブランチが出力 {} から直接参照されているため、メインチェーンの単位として扱えません",
                    rep.0, out.id.0
                )));
            }
        }
    }

    let mut entry_ports = Vec::new();
    for &nid in &unit_nodes {
        if let Some(&(_, ins)) = index.get(&nid) {
            for (k, &p) in ins.iter().enumerate() {
                if p == prev {
                    entry_ports.push((nid, k));
                }
            }
        }
    }

    Ok(BackboneUnit {
        prev,
        nodes: unit_nodes,
        entry_ports,
    })
}

/// メインチェーン代表ノード `rep` への単位外からの参照が、直後単位の `entry_ports`（または末尾なら `outputs[0]`）
/// だけに限られていることを検証する。他のブランチ・2 つ目以降の入力・他の出力から共有参照されていれば `BadGraph`。
pub(crate) fn check_exclusive_backbone_consumer(
    nodes: &[(NodeId, &str, &[PortRef])],
    outputs: &[OutputSpec],
    unit_nodes: &BTreeSet<NodeId>,
    rep: NodeId,
    succ_entry_ports: Option<&[(NodeId, usize)]>,
) -> Result<(), EngineError> {
    let target = PortRef::Node { id: rep };
    let allowed: BTreeSet<(NodeId, usize)> = succ_entry_ports
        .map(|ps| ps.iter().copied().collect())
        .unwrap_or_default();
    let read_elsewhere = nodes.iter().any(|&(nid, _, ins)| {
        !unit_nodes.contains(&nid)
            && ins
                .iter()
                .enumerate()
                .any(|(k, &p)| p == target && !allowed.contains(&(nid, k)))
    }) || outputs
        .iter()
        .enumerate()
        .any(|(oi, o)| o.from == target && !(oi == 0 && succ_entry_ports.is_none()));
    if read_elsewhere {
        return Err(EngineError::Invalid(Issues::one(Issue::error(
            IssueCode::BadGraph,
            format!(
                "ノード {} は、ほかのブランチ・2 つ目からの入力・ほかの出力から参照されているため操作できません",
                rep.0
            ),
        ))));
    }
    Ok(())
}

/// メインチェーン添字 `at`（`0..backbone.len()`）の途中境界で、`base_port` の全消費先が直後 `BackboneUnit` の
/// `entry_ports` と完全一致すること（単一出力・直後単位の健全性・他枝／孤立ノード／別出力への非共有）を検証し、
/// 挿入起点となる `base_port` を返す（`SubgraphSplice::ReplaceConsumers` による安全な 1 手途中挿入用。M21 段 4）。
pub fn check_backbone_insert_exclusive(graph: &Graph, at: usize) -> Result<PortRef, EngineError> {
    let bad =
        |msg: String| EngineError::Invalid(Issues::one(Issue::error(IssueCode::BadGraph, msg)));
    if graph.outputs.len() != 1 {
        return Err(bad("途中挿入できる文書は出力が 1 つだけです".into()));
    }
    let refs: Vec<(NodeId, &str, &[PortRef])> = graph
        .nodes
        .iter()
        .map(|n| (n.id, n.op.as_str(), n.inputs.as_slice()))
        .collect();
    let (source, chain) = backbone_chain_refs(&graph.inputs, &refs, &graph.outputs)?;
    if at >= chain.len() {
        return Err(bad("途中挿入の位置がメインチェーンの範囲の外です".into()));
    }
    let succ_unit = backbone_unit_refs(&refs, &graph.outputs, source, &chain, at)?;
    let base_port = succ_unit.prev;
    let allowed: BTreeSet<(NodeId, usize)> = succ_unit.entry_ports.iter().copied().collect();
    let read_elsewhere = refs.iter().any(|&(nid, _, ins)| {
        ins.iter()
            .enumerate()
            .any(|(k, &p)| p == base_port && !allowed.contains(&(nid, k)))
    }) || graph.outputs.iter().any(|o| o.from == base_port);
    if read_elsewhere {
        return Err(bad(
            "この挿入位置は他のブランチや出力からも参照されているため、途中へ選択範囲を適用できません（末尾へ追加してください）"
                .into(),
        ));
    }
    Ok(base_port)
}

/// 文書 `base` のメインチェーン添字 `at`（`0..=backbone.len()`）の直前までの前置サブグラフを切り出す（M21 段 3）。
///
/// - プリセット適用（`Step::ApplyPreset`）で結び付け前の空間・時刻変化を確認するために使う。
/// - `at < backbone.len()` では直後単位が有効な `BackboneUnit` であることも検証する。
/// - `next_id` は `base.next_id` を保ち、出力 0 は `Keep`・量子化なし・`Expand::One` に揃える。
pub fn backbone_prefix(base: &Graph, at: usize) -> Result<Graph, EngineError> {
    let bad = |msg: &str| EngineError::Invalid(Issues::one(Issue::error(IssueCode::BadGraph, msg)));
    let [head] = base.outputs.as_slice() else {
        return Err(bad("つなぐ先の文書の出力は 1 つだけです"));
    };
    let refs: Vec<(NodeId, &str, &[PortRef])> = base
        .nodes
        .iter()
        .map(|n| (n.id, n.op.as_str(), n.inputs.as_slice()))
        .collect();
    let (source, chain) = backbone_chain_refs(&base.inputs, &refs, &base.outputs)?;
    if at > chain.len() {
        return Err(bad("挿入位置がメインチェーンの範囲の外です"));
    }
    if at < chain.len() {
        backbone_unit_refs(&refs, &base.outputs, source, &chain, at)?;
    }
    let attach = if at == 0 {
        source
    } else {
        PortRef::Node { id: chain[at - 1] }
    };
    let mut keep: BTreeSet<NodeId> = BTreeSet::new();
    let mut stack: Vec<NodeId> = Vec::new();
    if let PortRef::Node { id } = attach {
        keep.insert(id);
        stack.push(id);
    }
    let by_id: BTreeMap<NodeId, &Node> = base.nodes.iter().map(|n| (n.id, n)).collect();
    while let Some(id) = stack.pop() {
        if let Some(n) = by_id.get(&id) {
            for &r in &n.inputs {
                if let PortRef::Node { id: dep } = r
                    && keep.insert(dep)
                {
                    stack.push(dep);
                }
            }
        }
    }
    let nodes: Vec<Node> = base
        .nodes
        .iter()
        .filter(|n| keep.contains(&n.id))
        .cloned()
        .collect();
    let mut used_inputs: BTreeSet<InputId> = BTreeSet::new();
    for n in &nodes {
        for &r in &n.inputs {
            if let PortRef::Input { id } = r {
                used_inputs.insert(id);
            }
        }
    }
    if let PortRef::Input { id } = attach {
        used_inputs.insert(id);
    }
    let inputs = retain_used_inputs(&base.inputs, &used_inputs);
    Ok(Graph {
        schema: base.schema,
        rules: base.rules,
        inputs,
        nodes,
        outputs: vec![OutputSpec {
            id: head.id,
            from: attach,
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: base.next_id,
        working_color_space: base.working_color_space,
    })
}

/// レシピ末尾に連結し時の出力形式の扱い（[`compose_at`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeOutput {
    /// 従来の [`compose`]：レシピが `To` ならレシピの形式・量子化、`Keep` なら base の形式・量子化。
    FollowRecipe,
    /// プリセット挿入用：レシピの形式・展開によらず、常に base の出力形式・設定・量子化・展開を保つ。
    KeepBase,
}

/// 参照中（`used` に含まれる）の入力スロットを残し、未使用のスロットを剪定する（M22 段 3）。
/// ただし主入力（[`InputRole::Primary`]）が 1 つも参照されていない場合でも、
/// 文書の「主入力が 1 つ以上」不変条件を保つため先頭の `Primary` スロット 1 つを保護する。
pub fn retain_used_inputs(inputs: &[InputSlot], used: &BTreeSet<InputId>) -> Vec<InputSlot> {
    let has_used_primary = inputs
        .iter()
        .any(|s| s.role == InputRole::Primary && used.contains(&s.id));
    let fallback_primary = if has_used_primary {
        None
    } else {
        inputs
            .iter()
            .find(|s| s.role == InputRole::Primary)
            .map(|s| s.id)
    };
    inputs
        .iter()
        .filter(|s| used.contains(&s.id) || fallback_primary == Some(s.id))
        .cloned()
        .collect()
}

/// 編集済みの文書（`base`）の出力 0 の後ろに、レシピ（`recipe`）の操作をつなぐ（docs/editing.md §4.3。一括加工の末尾に連結し）。
/// - レシピは入力 1 つ（Primary・読み方は既定）の文書。その入力を `base` の出力 0 に結び付ける。継いだ文書の入力（と読み方）は
///   `base` のもの。
/// - レシピのノード ID は `base.next_id` だけずらす。シードはそのまま（元のハッシュと合わせて乱数が決まるので、結果は末尾に連結しても変わらない）。
/// - 出力：レシピの形式が `Keep`（元と同じ）なら `base` の出力 0 の形式・設定・量子化を継ぐ（エディタでヘッドを開いて同じ操作を
///   足したときと同じ文書になる）。`To` ならレシピの形式・設定・量子化（`base` の量子化は捨てる）。`Keep` に量子化を付けた
///   レシピは拒否する。展開はレシピのもの。出力の ID は `base` のもの（レシピの出力の ID によらない）。`base`・レシピとも出力は
///   ちょうど 1 つで `Expand::One`（保存できる文書）。
/// - 継いだ文書の正規の JSON が `MAX_DOC_BYTES` を超えれば `Limit`（保存できず読めなくなる文書をつながない）。
/// - 結合的：`compose(compose(a, r1), r2) == compose(a, compose(r1, r2))`（E49）。
pub fn compose(base: &Graph, recipe: &Graph) -> Result<Graph, EngineError> {
    compose_tail(base, recipe, ComposeOutput::FollowRecipe, &BTreeMap::new()).map(|(g, _)| g)
}

/// 補助入力（ML 固定素材など）付きのレシピを `base` の出力 0 の後ろへ末尾に連結する（M32a）。
/// - `base` の既存入力 ID はそのまま保ち、`aux_inputs` の各補助スロットへ `max(base.inputs.id) + 1` 以降の
///   衝突しない新しい `InputId` を割り当てる。
/// - レシピ内のすべての補助入力参照を割り当て後の `InputId` へ張り替える。
pub fn compose_with_inputs(
    base: &Graph,
    recipe: &Graph,
    aux_inputs: &BTreeMap<InputId, (InputRole, DecodeOptions)>,
) -> Result<Graph, EngineError> {
    compose_tail(base, recipe, ComposeOutput::FollowRecipe, aux_inputs).map(|(g, _)| g)
}

/// 文書 `base` のメインチェーン単位列の `at` 番目（`0..=backbone.len()`）の境界に、1 入力 1 出力のレシピ `recipe` を末尾に連結する（M19 段 7・M21 段 3）。
///
/// - `at == backbone.len()` は末尾への末尾への連結（`compose` と同じく末尾へ追記する）。
/// - `at < backbone.len()` の途中挿入は、直後のメインチェーン単位 `backbone[at]` が有効な `BackboneUnit` であることを確認し、
///   その単位の全入口ポート（`entry_ports`）をレシピ出力へ一括張り替えして決定的 DFS 後行順に整列する。
/// - 戻り値は合成後の文書と、挿入されたレシピノードの新しい ID 列（元のレシピ順）。
pub fn compose_at(
    base: &Graph,
    recipe: &Graph,
    at: usize,
    output: ComposeOutput,
) -> Result<(Graph, Vec<NodeId>), EngineError> {
    compose_at_with_inputs(base, recipe, at, output, &BTreeMap::new())
}

/// 補助入力（ML 固定素材など）付きのレシピを `base` のメインチェーン単位添字 `at` へ差し込む（M32a）。
pub fn compose_at_with_inputs(
    base: &Graph,
    recipe: &Graph,
    at: usize,
    output: ComposeOutput,
    aux_inputs: &BTreeMap<InputId, (InputRole, DecodeOptions)>,
) -> Result<(Graph, Vec<NodeId>), EngineError> {
    let bad = |msg: &str| EngineError::Invalid(Issues::one(Issue::error(IssueCode::BadGraph, msg)));
    let primary_slot = validate_compose_pair(base, recipe, output, aux_inputs)?;
    let refs: Vec<(NodeId, &str, &[PortRef])> = base
        .nodes
        .iter()
        .map(|n| (n.id, n.op.as_str(), n.inputs.as_slice()))
        .collect();
    let (source, chain) = backbone_chain_refs(&base.inputs, &refs, &base.outputs)?;
    if at > chain.len() {
        return Err(bad("挿入位置がメインチェーンの範囲の外です"));
    }
    if at == chain.len() {
        return compose_tail(base, recipe, output, aux_inputs);
    }
    let succ_unit = backbone_unit_refs(&refs, &base.outputs, source, &chain, at)?;
    let attach = succ_unit.prev;
    let [head] = base.outputs.as_slice() else {
        return Err(bad("つなぐ先の文書の出力は 1 つだけです"));
    };
    let [tail] = recipe.outputs.as_slice() else {
        return Err(bad("レシピの出力は 1 つだけです"));
    };
    let (inputs, aux_remap) = allocate_aux_inputs(&base.inputs, aux_inputs)?;
    let (shifted, inserted, recipe_out, next_id) = shift_recipe_nodes(
        base.next_id,
        recipe,
        primary_slot.id,
        attach,
        &aux_remap,
        tail.from,
    )?;

    let rewire_set: BTreeSet<(NodeId, usize)> = succ_unit.entry_ports.into_iter().collect();
    let mut nodes: Vec<Node> = Vec::with_capacity(base.nodes.len() + shifted.len());
    for n in &base.nodes {
        let mut cloned = n.clone();
        for (k, port) in cloned.inputs.iter_mut().enumerate() {
            if rewire_set.contains(&(cloned.id, k)) {
                *port = recipe_out;
            }
        }
        nodes.push(cloned);
    }
    nodes.extend(shifted);

    let outputs = vec![composed_output_spec(head, tail, head.from, output)];
    let order = {
        let specs: Vec<(NodeId, &[PortRef])> =
            nodes.iter().map(|n| (n.id, n.inputs.as_slice())).collect();
        topo_dfs_indices(&specs, &outputs)?
    };
    let mut slots: Vec<Option<Node>> = nodes.into_iter().map(Some).collect();
    let ordered: Vec<Node> = order.into_iter().filter_map(|i| slots[i].take()).collect();
    finish_composed(base, inputs, ordered, outputs, next_id, inserted)
}

/// 末尾への末尾への連結（任意の単一出力 `base` を受け付け、元のノード並びを保って結合則 E49 を維持する）。
fn compose_tail(
    base: &Graph,
    recipe: &Graph,
    output: ComposeOutput,
    aux_inputs: &BTreeMap<InputId, (InputRole, DecodeOptions)>,
) -> Result<(Graph, Vec<NodeId>), EngineError> {
    let bad = |msg: &str| EngineError::Invalid(Issues::one(Issue::error(IssueCode::BadGraph, msg)));
    let primary_slot = validate_compose_pair(base, recipe, output, aux_inputs)?;
    let [head] = base.outputs.as_slice() else {
        return Err(bad("つなぐ先の文書の出力は 1 つだけです"));
    };
    let [tail] = recipe.outputs.as_slice() else {
        return Err(bad("レシピの出力は 1 つだけです"));
    };
    let (inputs, aux_remap) = allocate_aux_inputs(&base.inputs, aux_inputs)?;
    let (shifted, inserted, recipe_out, next_id) = shift_recipe_nodes(
        base.next_id,
        recipe,
        primary_slot.id,
        head.from,
        &aux_remap,
        tail.from,
    )?;
    let mut nodes = Vec::with_capacity(base.nodes.len() + shifted.len());
    nodes.extend_from_slice(&base.nodes);
    nodes.extend(shifted);
    let outputs = vec![composed_output_spec(head, tail, recipe_out, output)];
    finish_composed(base, inputs, nodes, outputs, next_id, inserted)
}

fn validate_compose_pair<'a>(
    base: &Graph,
    recipe: &'a Graph,
    output: ComposeOutput,
    aux_inputs: &BTreeMap<InputId, (InputRole, DecodeOptions)>,
) -> Result<&'a InputSlot, EngineError> {
    let bad = |msg: &str| EngineError::Invalid(Issues::one(Issue::error(IssueCode::BadGraph, msg)));
    if base.schema != SCHEMA || recipe.schema != SCHEMA {
        return Err(bad("今のスキーマに移してからつなぎます"));
    }
    // 1 つの文書は 1 つの規則で描くので、規則のバージョンの違う文書はつなげない
    if base.rules != recipe.rules {
        return Err(bad("規則のバージョンの違う文書はつなげません"));
    }
    let mut primary: Option<&InputSlot> = None;
    let mut aux_ids = BTreeSet::new();
    for slot in &recipe.inputs {
        match slot.role {
            InputRole::Primary => {
                if primary.replace(slot).is_some() {
                    return Err(bad("レシピの主入力（Primary）は 1 つだけです"));
                }
            }
            InputRole::Fixed { .. } => {
                if !aux_inputs.contains_key(&slot.id) {
                    return Err(bad("レシピの補助入力が実体化されていません"));
                }
                aux_ids.insert(slot.id);
            }
            InputRole::Selection => {
                return Err(bad("レシピの入力は対象（Primary）です"));
            }
        }
    }
    let Some(primary) = primary else {
        return Err(bad("レシピの主入力（Primary）がありません"));
    };
    if primary.decode != DecodeOptions::default() {
        return Err(bad("レシピの入力の読み方は既定のものだけです"));
    }
    if aux_ids.len() != aux_inputs.len() {
        return Err(bad("レシピに存在しない補助入力が渡されました"));
    }
    let [head] = base.outputs.as_slice() else {
        return Err(bad("つなぐ先の文書の出力は 1 つだけです"));
    };
    if output == ComposeOutput::FollowRecipe && head.expand != Expand::One {
        return Err(bad("つなぐ先の文書の出力は 1 つのファイルだけです"));
    }
    let [tail] = recipe.outputs.as_slice() else {
        return Err(bad("レシピの出力は 1 つだけです"));
    };
    if output == ComposeOutput::FollowRecipe && tail.expand != Expand::One {
        return Err(bad("レシピの出力は 1 つのファイルだけです"));
    }
    if tail.format == FormatChoice::Keep && tail.quantize.is_some() {
        return Err(bad("形式を決めない出力に量子化は付けられません"));
    }
    Ok(primary)
}

fn allocate_aux_inputs(
    base_inputs: &[InputSlot],
    aux_inputs: &BTreeMap<InputId, (InputRole, DecodeOptions)>,
) -> Result<(Vec<InputSlot>, BTreeMap<InputId, PortRef>), EngineError> {
    let bad = |msg: &str| EngineError::Invalid(Issues::one(Issue::error(IssueCode::BadGraph, msg)));
    let mut inputs = base_inputs.to_vec();
    let mut remap = BTreeMap::new();
    if aux_inputs.is_empty() {
        return Ok((inputs, remap));
    }
    let mut next_id = base_inputs
        .iter()
        .map(|s| s.id.0)
        .max()
        .map_or(Some(0u16), |m| m.checked_add(1))
        .ok_or_else(|| bad("入力の ID を使い切りました"))?;
    for (recipe_id, (role, decode)) in aux_inputs {
        let new_id = InputId(next_id);
        next_id = next_id
            .checked_add(1)
            .ok_or_else(|| bad("入力の ID を使い切りました"))?;
        inputs.push(InputSlot {
            id: new_id,
            role: role.clone(),
            decode: decode.clone(),
        });
        remap.insert(*recipe_id, PortRef::Input { id: new_id });
    }
    Ok((inputs, remap))
}

fn shift_recipe_nodes(
    offset: u32,
    recipe: &Graph,
    recipe_input_id: InputId,
    attach: PortRef,
    aux_remap: &BTreeMap<InputId, PortRef>,
    tail_from: PortRef,
) -> Result<(Vec<Node>, Vec<NodeId>, PortRef, u32), EngineError> {
    let bad = |msg: &str| EngineError::Invalid(Issues::one(Issue::error(IssueCode::BadGraph, msg)));
    let shift = |id: NodeId| {
        id.0.checked_add(offset)
            .filter(|&v| v < MAX_USER_NODE_ID)
            .map(NodeId)
            .ok_or_else(|| bad("ノードの ID を使い切りました"))
    };
    let remap = |r: PortRef| -> Result<PortRef, EngineError> {
        match r {
            PortRef::Input { id } if id == recipe_input_id => Ok(attach),
            PortRef::Input { id } => aux_remap
                .get(&id)
                .copied()
                .ok_or_else(|| bad("レシピがない入力を参照しています")),
            PortRef::Node { id } => Ok(PortRef::Node { id: shift(id)? }),
        }
    };
    let mut inserted = Vec::with_capacity(recipe.nodes.len());
    let mut shifted = Vec::with_capacity(recipe.nodes.len());
    for n in &recipe.nodes {
        let inputs = n
            .inputs
            .iter()
            .map(|r| remap(*r))
            .collect::<Result<Vec<_>, _>>()?;
        let new_id = shift(n.id)?;
        inserted.push(new_id);
        shifted.push(Node {
            id: new_id,
            inputs,
            ..n.clone()
        });
    }
    let recipe_out = remap(tail_from)?;
    let next_id = offset
        .checked_add(recipe.next_id)
        .filter(|&v| v <= MAX_USER_NODE_ID)
        .ok_or_else(|| bad("ノードの ID を使い切りました"))?;
    Ok((shifted, inserted, recipe_out, next_id))
}

fn composed_output_spec(
    head: &OutputSpec,
    tail: &OutputSpec,
    from: PortRef,
    output: ComposeOutput,
) -> OutputSpec {
    // 「元と同じ」はヘッドの出力の形式・設定・量子化（KeepBase は常に base の形式・量子化・展開を保つ）
    let (format, quantize, expand) = match output {
        ComposeOutput::KeepBase => (head.format.clone(), head.quantize, head.expand.clone()),
        ComposeOutput::FollowRecipe => match tail.format {
            FormatChoice::Keep => (head.format.clone(), head.quantize, tail.expand.clone()),
            FormatChoice::To { .. } => (tail.format.clone(), tail.quantize, tail.expand.clone()),
        },
    };
    // 出力の ID はヘッドのもの（エディタでヘッドを開いて同じ操作を足した文書と同じにする。レシピの出力の ID によらない）
    OutputSpec {
        id: head.id,
        from,
        format,
        quantize,
        expand,
    }
}

fn finish_composed(
    base: &Graph,
    inputs: Vec<InputSlot>,
    nodes: Vec<Node>,
    outputs: Vec<OutputSpec>,
    next_id: u32,
    inserted: Vec<NodeId>,
) -> Result<(Graph, Vec<NodeId>), EngineError> {
    let g = Graph {
        schema: SCHEMA,
        rules: base.rules,
        inputs,
        nodes,
        outputs,
        next_id,
        working_color_space: base.working_color_space,
    };
    crate::digest::canonical_len_within(&g, MAX_DOC_BYTES).map_err(|e| match e {
        EngineError::Limit(m) => EngineError::Limit(format!(
            "継いだ文書を保存の形（正規の JSON）にできません：{m}"
        )),
        other => other,
    })?;
    Ok((g, inserted))
}

/// u64 を 10 進の文字列で書く（JS の数で精度が落ちないように）。読むときは数でも受け付ける。
mod u64_text {
    use super::*;

    pub fn serialize<S: Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&v.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Text {
            Str(String),
            Num(u64),
        }
        match Text::deserialize(d)? {
            Text::Str(s) => s.parse().map_err(serde::de::Error::custom),
            Text::Num(n) => Ok(n),
        }
    }
}

/// `Option<u64>` を 10 進の文字列（なければ null）で書く・文字列か数で読む（シード。JS の数は 2^53 を超える整数を表せない）。
pub(crate) mod opt_u64_text {
    use super::*;

    pub fn serialize<S: Serializer>(v: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(n) => s.serialize_some(&n.to_string()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Text {
            Str(String),
            Num(u64),
        }
        match Option::<Text>::deserialize(d)? {
            Some(Text::Str(s)) => s.parse().map(Some).map_err(serde::de::Error::custom),
            Some(Text::Num(n)) => Ok(Some(n)),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 上限を超える文書は保存の形にもしない（作れても読み直せなくなるため）。
    #[test]
    fn huge_documents_are_not_written() {
        let mut g = Graph::new_single();
        let big = "a".repeat(MAX_DOC_BYTES);
        g.push_linear("image.flip", 1, json!({ "axis": big }), 0)
            .unwrap();
        assert!(matches!(g.to_canonical_json(), Err(EngineError::Limit(_))));
        assert!(g.encoded_len().unwrap() > MAX_DOC_BYTES);
    }

    #[test]
    fn huge_documents_are_refused_before_parsing() {
        let mut raw = br#"{"schema":2,"rules":1,"pad":""#.to_vec();
        raw.resize(MAX_DOC_BYTES + 1, b'a');
        assert!(matches!(load(&raw), Err(EngineError::Limit(_))));
    }

    /// 保存の形で何十倍にも膨らむ文書（1e300 は正規の形で 301 桁）も、読むときに拒否する。読めた文書は必ず保存できる。
    #[test]
    fn documents_that_grow_when_written_are_refused() {
        let mut v: serde_json::Value =
            serde_json::from_slice(&sample().to_canonical_json().unwrap()).unwrap();
        let pad = format!("[{}]", vec!["1e300"; 60_000].join(","));
        v["nodes"][0]["params"]["pad"] = serde_json::from_str(&pad).unwrap();
        let raw = serde_json::to_vec(&v).unwrap();
        assert!(raw.len() < MAX_DOC_BYTES);
        assert!(matches!(load(&raw), Err(EngineError::Limit(_))));
        // 少なければ読めて、保存もできる
        let pad = format!("[{}]", vec!["1e300"; 100].join(","));
        v["nodes"][0]["params"]["pad"] = serde_json::from_str(&pad).unwrap();
        let g = load(&serde_json::to_vec(&v).unwrap()).unwrap();
        assert!(g.to_canonical_json().is_ok());
    }
    use serde_json::json;

    /// 入れ子の深さも、保存と読み込みで同じ数え方：保存できない深さの文書は読まない（serde_json の 128 段より浅くても）。
    #[test]
    fn deep_documents_are_refused_on_both_sides() {
        let mut deep = json!(1);
        for _ in 0..crate::digest::MAX_DEPTH {
            deep = json!([deep]);
        }
        let mut g = sample();
        g.nodes[0].params["pad"] = deep;
        assert!(matches!(g.to_canonical_json(), Err(EngineError::Limit(_))));
        let raw = serde_json::to_vec(&serde_json::to_value(&g).unwrap()).unwrap();
        assert!(matches!(load(&raw), Err(EngineError::Limit(_))));
        // 数段浅ければ、保存も読み込みもできる
        let mut shallow = json!(1);
        for _ in 0..crate::digest::MAX_DEPTH - 10 {
            shallow = json!([shallow]);
        }
        g.nodes[0].params["pad"] = shallow;
        let bytes = g.to_canonical_json().unwrap();
        assert_eq!(load(&bytes).unwrap().to_canonical_json().unwrap(), bytes);
    }

    fn sample() -> Graph {
        let mut g = Graph::new_single();
        g.push_linear(
            "image.crop",
            1,
            json!({ "rect": { "x": 1, "y": 1, "w": 2, "h": 2 } }),
            0,
        )
        .unwrap();
        g.push_linear("image.flip", 1, json!({ "axis": "horizontal" }), u64::MAX)
            .unwrap();
        g
    }

    #[test]
    fn json_round_trip_keeps_seed_exact() {
        let g = sample();
        let bytes = g.to_canonical_json().unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(text.contains("\"seed\":\"18446744073709551615\""), "{text}");
        let back = load(&bytes).unwrap();
        assert_eq!(back, g);
        assert_eq!(back.digest().unwrap(), g.digest().unwrap());
    }

    #[test]
    fn structure_is_checked() {
        let mut g = sample();
        assert!(g.check_structure(100).is_empty());
        g.nodes[0].inputs = vec![PortRef::Node { id: NodeId(2) }];
        assert!(g.check_structure(100).has_errors());
        let mut g = sample();
        g.next_id = 1;
        assert!(g.check_structure(100).has_errors());
        assert!(sample().check_structure(1).has_errors());
    }

    #[test]
    fn newer_or_broken_documents_are_rejected_without_panic() {
        let too_new =
            json!({ "schema": SCHEMA + 1, "inputs": [], "nodes": [], "outputs": [], "nextId": 1 });
        let err = load(too_new.to_string().as_bytes()).unwrap_err();
        assert!(
            matches!(&err, EngineError::Invalid(i) if i.0[0].code == IssueCode::SchemaTooNew),
            "{err}"
        );
        assert!(load(b"{").is_err());
        assert!(load(b"{}").is_err());
        assert!(load(br#"{"schema":1,"inputs":"x"}"#).is_err());
    }

    /// 未知の項目を含む文書は読み込みでエラーにする（新しいバージョンの項目を通知なしに捨てない）。
    #[test]
    fn unknown_fields_are_rejected() {
        let base = sample().to_canonical_json().unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&base).unwrap();
        assert!(load(&serde_json::to_vec(&v).unwrap()).is_ok());
        v["outputs"][0]["quantize"] =
            json!({ "v": 1, "bits": 16, "dither": "tpdf", "seed": "1", "noise": 1 });
        assert!(load(&serde_json::to_vec(&v).unwrap()).is_err());
        let mut v: serde_json::Value = serde_json::from_slice(&base).unwrap();
        v["outputs"][0]["future"] = json!(1);
        assert!(load(&serde_json::to_vec(&v).unwrap()).is_err());
        let mut v: serde_json::Value = serde_json::from_slice(&base).unwrap();
        v["inputs"][0]["decode"] = json!({ "scale": 2 });
        assert!(load(&serde_json::to_vec(&v).unwrap()).is_err());
        let mut v: serde_json::Value = serde_json::from_slice(&base).unwrap();
        v["future"] = json!(1);
        assert!(load(&serde_json::to_vec(&v).unwrap()).is_err());
        let mut v: serde_json::Value = serde_json::from_slice(&base).unwrap();
        v["nodes"][0]["inputs"][0]["port"] = json!(1);
        assert!(load(&serde_json::to_vec(&v).unwrap()).is_err());
    }

    /// スキーマ 1 の文書は規則 1 として読む。未知の規則のバージョンは形の確認で拒否する。
    #[test]
    fn schema_1_documents_get_rules_1_and_unknown_rules_are_rejected() {
        let mut v: serde_json::Value =
            serde_json::from_slice(&sample().to_canonical_json().unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("rules");
        // rules のないスキーマ 2 の文書は形が正しくない
        assert!(load(&serde_json::to_vec(&v).unwrap()).is_err());
        v["schema"] = json!(1);
        let g = load(&serde_json::to_vec(&v).unwrap()).unwrap();
        assert_eq!((g.schema, g.rules), (SCHEMA, 1));
        assert_eq!(g, sample());
        let mut g2 = g.clone();
        g2.rules = RULES + 1;
        assert!(g2.check_structure(100).has_errors());
        g2.rules = 0;
        assert!(g2.check_structure(100).has_errors());
    }

    #[test]
    fn node_ids_do_not_overflow() {
        let mut g = Graph::new_single();
        g.next_id = u32::MAX;
        assert!(g.push_linear("image.flip", 1, json!({}), 0).is_err());
    }

    /// スキーマの移行は 1 段ずつ、表の関数で行う（E7 の文書の側）。
    #[test]
    fn schema_migrations_chain_step_by_step() {
        fn v1_to_v2(mut v: serde_json::Value) -> Result<serde_json::Value, EngineError> {
            if let Some(m) = v.as_object_mut()
                && let Some(x) = m.remove("old")
            {
                m.insert("mid".into(), x);
            }
            Ok(v)
        }
        fn v2_to_v3(mut v: serde_json::Value) -> Result<serde_json::Value, EngineError> {
            if let Some(m) = v.as_object_mut()
                && let Some(x) = m.remove("mid")
            {
                m.insert("new".into(), x);
            }
            Ok(v)
        }
        let steps: &[SchemaStep] = &[v1_to_v2, v2_to_v3];
        let moved = migrate_with(json!({ "schema": 1, "old": 7 }), 1, 3, steps).unwrap();
        assert_eq!(moved, json!({ "schema": 3, "new": 7 }));
        assert_eq!(
            migrate_with(json!({ "schema": 2, "mid": 7 }), 2, 3, steps).unwrap(),
            json!({ "schema": 3, "new": 7 })
        );
        assert!(migrate_with(json!({}), 1, 4, steps).is_err());
        assert!(migrate_with(json!({}), 0, 1, steps).is_err());
        assert_eq!(
            migrate_with(json!({ "schema": 1 }), 1, 1, steps).unwrap(),
            json!({ "schema": 1 })
        );
    }

    /// 末尾に連結し：レシピのノードは ID をずらして base の出力 0 につながり、出力はレシピのもの。
    #[test]
    fn compose_appends_recipe_after_base() {
        let base = sample();
        let mut recipe = Graph::new_single();
        recipe
            .push_linear("image.flip", 1, json!({ "axis": "vertical" }), 9)
            .unwrap();
        recipe.outputs[0].format = FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        };
        let g = compose(&base, &recipe).unwrap();
        assert_eq!(g.nodes.len(), 3);
        assert_eq!(g.nodes[2].id, NodeId(base.next_id + 1));
        assert_eq!(g.nodes[2].inputs, vec![PortRef::Node { id: NodeId(2) }]);
        assert_eq!(g.nodes[2].seed, 9);
        assert_eq!(
            g.outputs[0].from,
            PortRef::Node {
                id: NodeId(base.next_id + 1)
            }
        );
        assert!(matches!(g.outputs[0].format, FormatChoice::To { .. }));
        assert!(g.check_structure(100).is_empty());
        // 空の文書にレシピをつなぐと、レシピと同じ形
        let empty = Graph::new_single();
        let g2 = compose(&empty, &recipe).unwrap();
        assert_eq!(g2.nodes[0].inputs, vec![PortRef::Input { id: InputId(0) }]);
        let mut two_inputs = recipe.clone();
        two_inputs.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Selection,
            decode: DecodeOptions::default(),
        });
        assert!(compose(&base, &two_inputs).is_err());
    }

    fn to(format: &str, options: serde_json::Value) -> FormatChoice {
        FormatChoice::To {
            format: format.into(),
            options,
        }
    }

    /// 末尾への連結の出力（E49 の表）：レシピが Keep ならヘッドの出力 0 の形式・設定・量子化を継ぎ、To ならレシピのもの（ヘッドの
    /// 量子化は捨てる）。展開はレシピのもの。
    #[test]
    fn compose_keeps_the_head_output_when_the_recipe_keeps() {
        let mut recipe = Graph::new_single();
        recipe
            .push_linear("image.flip", 1, json!({ "axis": "vertical" }), 0)
            .unwrap();
        // 画像：ヘッドが To{png}（jpg を png で保存したアイテム）＋ Keep → To{png}
        let mut base = sample();
        base.outputs[0].format = to("png", json!({}));
        let g = compose(&base, &recipe).unwrap();
        assert_eq!(g.outputs[0].format, to("png", json!({})));
        assert_eq!(g.outputs[0].expand, Expand::One);
        // ヘッドが Keep なら Keep のまま（元の形式）
        assert_eq!(
            compose(&sample(), &recipe).unwrap().outputs[0].format,
            FormatChoice::Keep
        );
        // 音声：ヘッドが To{wav,{bits:16}}＋量子化 Q ＋ Keep → 同じ形式・Q
        let q = Quantize {
            v: QUANTIZE_VERSION,
            bits: 16,
            dither: Dither::Tpdf,
            seed: 7,
        };
        let mut audio = Graph::new_single();
        audio
            .push_linear("audio.gain", 1, json!({ "db": -3.0 }), 0)
            .unwrap();
        audio.outputs[0].format = to("wav", json!({ "bits": 16 }));
        audio.outputs[0].quantize = Some(q);
        let mut gain = Graph::new_single();
        gain.push_linear("audio.gain", 1, json!({ "db": 1.0 }), 0)
            .unwrap();
        let g = compose(&audio, &gain).unwrap();
        assert_eq!(g.outputs[0].format, to("wav", json!({ "bits": 16 })));
        assert_eq!(g.outputs[0].quantize, Some(q));
        // ヘッドが Keep でも量子化は継ぐ（エディタでヘッドを開いて足したときと同じ）
        let mut keep_q = audio.clone();
        keep_q.outputs[0].format = FormatChoice::Keep;
        let g = compose(&keep_q, &gain).unwrap();
        assert_eq!(
            (g.outputs[0].format.clone(), g.outputs[0].quantize),
            (FormatChoice::Keep, Some(q))
        );
        // レシピが To{flac}・量子化なし → To{flac}・量子化なし（ヘッドの量子化は捨てる）
        let mut flac = gain.clone();
        flac.outputs[0].format = to("flac", json!({}));
        let g = compose(&audio, &flac).unwrap();
        assert_eq!(
            (g.outputs[0].format.clone(), g.outputs[0].quantize),
            (to("flac", json!({})), None)
        );
        // レシピが To＋量子化 → レシピの量子化
        let q2 = Quantize { bits: 24, ..q };
        let mut wav24 = gain.clone();
        wav24.outputs[0].format = to("wav", json!({ "bits": 24 }));
        wav24.outputs[0].quantize = Some(q2);
        assert_eq!(
            compose(&audio, &wav24).unwrap().outputs[0].quantize,
            Some(q2)
        );
        // Keep に量子化のレシピは拒否する
        let mut bad = gain.clone();
        bad.outputs[0].quantize = Some(q);
        assert!(compose(&audio, &bad).is_err());
    }

    /// ヘッドとレシピの出力はちょうど 1 つで `One`（保存できる文書）。違えば拒否する。
    #[test]
    fn compose_needs_one_saved_output_on_both_sides() {
        let recipe = Graph::new_single();
        let mut two = sample();
        let mut second = two.outputs[0].clone();
        second.id = OutputId(1);
        two.outputs.push(second);
        assert!(compose(&two, &recipe).is_err());
        assert!(compose(&sample(), &two_outputs_recipe()).is_err());
        let mut per = sample();
        per.outputs[0].expand = Expand::PerElement {
            name: "{stem}_{index:03}".into(),
        };
        assert!(compose(&per, &recipe).is_err());
        let mut per_recipe = recipe.clone();
        per_recipe.outputs[0].expand = Expand::PerElement {
            name: "{stem}_{index:03}".into(),
        };
        assert!(compose(&sample(), &per_recipe).is_err());
        let mut none = sample();
        none.outputs.clear();
        assert!(compose(&none, &recipe).is_err());
    }

    fn two_outputs_recipe() -> Graph {
        let mut g = Graph::new_single();
        let mut second = g.outputs[0].clone();
        second.id = OutputId(1);
        g.outputs.push(second);
        g
    }

    /// 継いだ文書が保存の形の上限（`MAX_DOC_BYTES`）を超えれば `Limit`（保存できず読めなくなる文書をつながない）。
    #[test]
    fn compose_refuses_documents_too_large_to_save() {
        let big = |n: usize| {
            let mut g = Graph::new_single();
            g.push_linear("image.flip", 1, json!({ "axis": "a".repeat(n) }), 0)
                .unwrap();
            g
        };
        let part = MAX_DOC_BYTES * 6 / 10;
        assert!(big(part).to_canonical_json().is_ok());
        assert!(compose(&big(part), &big(10)).is_ok());
        assert!(matches!(
            compose(&big(part), &big(part)),
            Err(EngineError::Limit(_))
        ));
    }

    /// 結合則：`compose(compose(a, r1), r2) == compose(a, compose(r1, r2))`（ID のずらしも形式の継ぎ方も結合的）。
    #[test]
    fn compose_is_associative() {
        let a = sample();
        let mut r1 = Graph::new_single();
        r1.push_linear("image.flip", 1, json!({ "axis": "vertical" }), 3)
            .unwrap();
        r1.push_linear("image.flip", 1, json!({ "axis": "horizontal" }), 4)
            .unwrap();
        let mut r2 = Graph::new_single();
        r2.push_linear("image.rotate90", 1, json!({ "turn": "cw" }), 5)
            .unwrap();
        for (f1, f2) in [
            (FormatChoice::Keep, FormatChoice::Keep),
            (to("png", json!({})), FormatChoice::Keep),
            (FormatChoice::Keep, to("webp", json!({}))),
            (to("png", json!({})), to("webp", json!({}))),
        ] {
            let (mut r1, mut r2) = (r1.clone(), r2.clone());
            r1.outputs[0].format = f1;
            r2.outputs[0].format = f2;
            let left = compose(&compose(&a, &r1).unwrap(), &r2).unwrap();
            let right = compose(&a, &compose(&r1, &r2).unwrap()).unwrap();
            assert_eq!(left, right);
            assert!(left.check_structure(100).is_empty());
            assert_eq!(left.next_id, a.next_id + r1.next_id + r2.next_id);
        }
        // 空のレシピを継ぐと base と同じ（next_id が 1 増えるだけ）
        let mut want = a.clone();
        want.next_id += 1;
        assert_eq!(compose(&a, &Graph::new_single()).unwrap(), want);
    }

    #[test]
    fn seed_accepts_numbers_too() {
        let raw = json!({
            "schema": 1, "inputs": [{ "id": 0, "role": { "type": "primary" } }],
            "nodes": [{ "id": 1, "op": "image.flip", "v": 1, "params": {}, "inputs": [{ "from": "input", "id": 0 }], "seed": 5 }],
            "outputs": [{ "id": 0, "from": { "from": "node", "id": 1 } }], "nextId": 2
        });
        let g = load(raw.to_string().as_bytes()).unwrap();
        assert_eq!(g.nodes[0].seed, 5);
        assert!(g.nodes[0].enabled);
    }

    /// `compose_at`：先頭・途中・末尾への挿入と `KeepBase`、非線形文書の途中挿入拒否、範囲外拒否。
    #[test]
    fn compose_at_inserts_in_order_and_preserves_base_output_format() {
        let mut base = Graph::new_single();
        let a = base
            .push_linear("adjust.exposure", 1, json!({ "ev": 0.5 }), 1)
            .unwrap();
        let b = base.push_linear("adjust.invert", 1, json!({}), 2).unwrap();
        base.outputs[0].format = to("png", json!({}));

        let mut recipe = Graph::new_single();
        recipe
            .push_linear("adjust.tone", 1, json!({ "contrast": 10 }), 7)
            .unwrap();
        recipe
            .push_linear("filter.vignette", 1, json!({ "amount": -20 }), 8)
            .unwrap();
        recipe.outputs[0].format = to("webp", json!({}));

        // 途中挿入（at = 1：a と b の間）
        let (mid, ids) = compose_at(&base, &recipe, 1, ComposeOutput::KeepBase).unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(
            mid.nodes.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![a, ids[0], ids[1], b]
        );
        assert_eq!(mid.nodes[1].inputs, vec![PortRef::Node { id: a }]);
        assert_eq!(mid.nodes[2].inputs, vec![PortRef::Node { id: ids[0] }]);
        assert_eq!(mid.nodes[3].inputs, vec![PortRef::Node { id: ids[1] }]);
        assert_eq!(mid.outputs[0].from, PortRef::Node { id: b });
        assert_eq!(mid.outputs[0].format, to("png", json!({})));
        assert!(mid.check_structure(100).is_empty());

        // 先頭挿入（at = 0）
        let (front, fids) = compose_at(&base, &recipe, 0, ComposeOutput::KeepBase).unwrap();
        assert_eq!(
            front.nodes.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![fids[0], fids[1], a, b]
        );
        assert_eq!(
            front.nodes[0].inputs,
            vec![PortRef::Input { id: InputId(0) }]
        );
        assert_eq!(front.nodes[2].inputs, vec![PortRef::Node { id: fids[1] }]);
        assert_eq!(front.outputs[0].from, PortRef::Node { id: b });
        assert!(front.check_structure(100).is_empty());

        // 範囲外
        assert!(compose_at(&base, &recipe, 3, ComposeOutput::KeepBase).is_err());

        // 非 BackboneUnit（共有ブランチを持つダイヤモンド）直前への途中挿入は拒否、末尾 compose は許容
        let mut shared = Graph::new_single();
        shared
            .push_linear("adjust.exposure", 1, json!({ "ev": 0.1 }), 1)
            .unwrap();
        shared.nodes.push(Node {
            id: NodeId(2),
            op: "image.blank".into(),
            v: 1,
            params: json!({ "width": 8, "height": 8, "format": "gray8" }),
            inputs: Vec::new(),
            seed: 2,
            enabled: true,
            meta: None,
        });
        shared.nodes.push(Node {
            id: NodeId(3),
            op: "mask.erase".into(),
            v: 1,
            params: json!({ "opacity": 0.5 }),
            inputs: vec![
                PortRef::Node { id: NodeId(1) },
                PortRef::Node { id: NodeId(2) },
            ],
            seed: 3,
            enabled: true,
            meta: None,
        });
        shared.nodes.push(Node {
            id: NodeId(4),
            op: "mask.erase".into(),
            v: 1,
            params: json!({ "opacity": 0.5 }),
            inputs: vec![
                PortRef::Node { id: NodeId(3) },
                PortRef::Node { id: NodeId(2) },
            ],
            seed: 4,
            enabled: true,
            meta: None,
        });
        shared.outputs[0].from = PortRef::Node { id: NodeId(4) };
        shared.next_id = 5;
        assert!(compose_at(&shared, &recipe, 1, ComposeOutput::KeepBase).is_err());
        assert!(compose(&shared, &recipe).is_ok());
    }

    /// `compose_at(..., KeepBase)` は `base` の `Expand::PerElement` を保持し、逆にレシピ側の `PerElement` を混入させない。
    #[test]
    fn compose_at_keep_base_preserves_expand_and_blocks_recipe_per_element() {
        let per = Expand::PerElement {
            name: "{stem}_{index:03}".into(),
        };
        let mut base_per = Graph::new_single();
        base_per
            .push_linear("adjust.exposure", 1, json!({ "ev": 0.2 }), 1)
            .unwrap();
        base_per.outputs[0].expand = per.clone();

        let mut recipe_one = Graph::new_single();
        recipe_one
            .push_linear("adjust.tone", 1, json!({ "contrast": 5 }), 2)
            .unwrap();

        // base が PerElement → KeepBase（末尾・途中とも）は PerElement を維持する
        let (tail_g, _) = compose_at(&base_per, &recipe_one, 1, ComposeOutput::KeepBase).unwrap();
        assert_eq!(tail_g.outputs[0].expand, per);
        let (mid_g, _) = compose_at(&base_per, &recipe_one, 0, ComposeOutput::KeepBase).unwrap();
        assert_eq!(mid_g.outputs[0].expand, per);
        // FollowRecipe（従来の compose）は従来どおり PerElement を拒否する
        assert!(compose_at(&base_per, &recipe_one, 1, ComposeOutput::FollowRecipe).is_err());

        // base が One でレシピ側が PerElement → KeepBase は One を維持し PerElement が混入しない
        let base_one = Graph::new_single();
        let mut recipe_per = recipe_one.clone();
        recipe_per.outputs[0].expand = per;
        let (kept, _) = compose_at(&base_one, &recipe_per, 0, ComposeOutput::KeepBase).unwrap();
        assert_eq!(kept.outputs[0].expand, Expand::One);
        assert!(compose_at(&base_one, &recipe_per, 0, ComposeOutput::FollowRecipe).is_err());
    }

    /// M25 段 4：スキーマ 5 → 6 の無変換移行と `LayerRole::{Text, Shape}` の JSON 名（`"text"`・`"shape"`）を検証する。
    #[test]
    fn schema_5_to_6_migration_and_text_shape_roles() {
        assert_eq!(SCHEMA, 6);
        assert_eq!(
            serde_json::to_value(LayerRole::Text).unwrap(),
            json!("text")
        );
        assert_eq!(
            serde_json::to_value(LayerRole::Shape).unwrap(),
            json!("shape")
        );

        let v5 = json!({
            "schema": 5,
            "rules": 1,
            "inputs": [{ "id": 0, "role": { "type": "primary" }, "decode": {} }],
            "nodes": [{
                "id": 1,
                "op": "adjust.exposure",
                "v": 1,
                "params": { "ev": 0.25 },
                "inputs": [{ "from": "input", "id": 0 }],
                "seed": "7",
                "enabled": true,
                "meta": { "name": "明るさ", "locked": true, "role": "adjustment" }
            }],
            "outputs": [{
                "id": 0,
                "from": { "from": "node", "id": 1 },
                "format": { "type": "keep" },
                "expand": { "type": "one" }
            }],
            "nextId": 2
        });
        let loaded = load(&serde_json::to_vec(&v5).unwrap()).unwrap();
        assert_eq!(loaded.schema, 6);
        assert_eq!(loaded.rules, 1);
        assert_eq!(
            loaded.nodes[0].meta.as_ref().and_then(|m| m.role),
            Some(LayerRole::Adjustment)
        );
        assert_eq!(
            loaded.nodes[0]
                .meta
                .as_ref()
                .and_then(|m| m.name.as_deref()),
            Some("明るさ")
        );
        assert!(loaded.nodes[0].meta.as_ref().is_some_and(|m| m.locked));

        let v6_text_shape = json!({
            "schema": 6,
            "rules": 1,
            "inputs": [{ "id": 0, "role": { "type": "primary" }, "decode": {} }],
            "nodes": [
                {
                    "id": 1,
                    "op": "adjust.exposure",
                    "v": 1,
                    "params": { "ev": 0.0 },
                    "inputs": [{ "from": "input", "id": 0 }],
                    "seed": "1",
                    "enabled": true,
                    "meta": { "role": "text" }
                },
                {
                    "id": 2,
                    "op": "adjust.exposure",
                    "v": 1,
                    "params": { "ev": 0.0 },
                    "inputs": [{ "from": "node", "id": 1 }],
                    "seed": "2",
                    "enabled": true,
                    "meta": { "role": "shape" }
                }
            ],
            "outputs": [{
                "id": 0,
                "from": { "from": "node", "id": 2 },
                "format": { "type": "keep" },
                "expand": { "type": "one" }
            }],
            "nextId": 3
        });
        let g6 = load(&serde_json::to_vec(&v6_text_shape).unwrap()).unwrap();
        assert_eq!(
            g6.nodes[0].meta.as_ref().and_then(|m| m.role),
            Some(LayerRole::Text)
        );
        assert_eq!(
            g6.nodes[1].meta.as_ref().and_then(|m| m.role),
            Some(LayerRole::Shape)
        );
    }
}
