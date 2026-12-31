//! エディタの履歴（段 10。docs/editing.md §12 のセッション、ADR-141）。
//!
//! - 純粋な構造：OS・時刻・スレッドを使わず、描画・計画・キャッシュも持たない。状態を変える関数は `&Engine` を受け取り、
//!   登録表（操作のバージョンと、追記だけの引数）と上限だけを読む。
//! - 履歴は文書のスナップショット（`Snapshot`）の列。逆操作は持たない。ノードは編集操作のあいだで共有する。
//! - まとめ方に時刻を使わない：`CommitMode`（Step・Merge）と `seal`、履歴に入らない仮の値（`preview`）で表す。
//!   ドラッグは preview を繰り返して離したときに Step、キーボードの矢印・数値の入力は Merge、blur・Enter で seal。
//! - 番号（`Rev`）は新しい内容の状態ごとに振り、undo・redo は戻った先の編集操作の番号を返す（同じ編集操作には同じ番号。同じ内容でも、
//!   新しく追加した編集操作・出し直した仮の値には新しい番号を振る。内容の違う状態に同じ番号は振らない）。
//! - 履歴は 1,000 操作と、共有を除いた文書の 64 MiB の早いほうで、古い編集操作から捨てる。
//! - 下書きの形式は作らない（M12）。ヘッドの文書と土台のバージョンから作り直す API（`open`・`open_json`）だけを持つ。

mod edit;
pub mod log;
pub mod snapshot;

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::digest::Digest;
use crate::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, NodeId, NodeMeta,
    OutputId, PortRef, Quantize, WorkingColorSpace,
};
use crate::error::EngineError;
use crate::render::Engine;

pub use log::AppendLog;
pub use snapshot::{NodeChange, NodeView, ParamsView, Snapshot, SnapshotDiff};

fn default_true() -> bool {
    true
}

/// `Edit::InsertSubgraph` の新規ノードが参照する入力ポート。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "from", rename_all = "camelCase", deny_unknown_fields)]
pub enum SubgraphPort {
    /// 文書に既にある入力スロット。
    Input { id: InputId },
    /// 文書に既にあるノードの出力。
    Node { id: NodeId },
    /// この `InsertSubgraph` の `nodes` 配列内の `index` 番目（0 始まり）の新規ノードの出力。
    New { index: usize },
}

/// `Edit::InsertSubgraph` で追加する新規ノード 1 つの仕様。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubgraphNode {
    pub op: String,
    pub v: u16,
    #[serde(default)]
    #[cfg_attr(feature = "specta", specta(type = crate::specta_types::JsonValue))]
    pub params: serde_json::Value,
    #[serde(default)]
    pub inputs: Vec<SubgraphPort>,
    /// 乱数のシード（指定がなければ払い出したノード ID の値）。
    #[serde(default, with = "crate::doc::opt_u64_text")]
    #[cfg_attr(feature = "specta", specta(type = Option<String>))]
    pub seed: Option<u64>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// `Edit::InsertSubgraph` で追加した部分グラフの出力を既存文書へつなぎ込む先。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "target", rename_all = "camelCase", deny_unknown_fields)]
pub enum SubgraphSplice {
    /// 指定した出力スロットの `from` を `new_index` 番目の新規ノードへ差し替える。
    #[serde(rename_all = "camelCase")]
    Output { output: OutputId, new_index: usize },
    /// 既存ノード `node` の入力ポート `input_index` を `new_index` 番目の新規ノードへ差し替える
    /// （`input_index == node.inputs.len()` なら末尾の任意入力ポートとして追加する）。
    #[serde(rename_all = "camelCase")]
    NodeInput {
        node: NodeId,
        input_index: usize,
        new_index: usize,
    },
    /// 既存ポート `port` を読んでいる既存の全消費先（既存ノードの入力と出力。この編集操作で足す新規ノード自身は除く）
    /// を `new_index` 番目の新規ノードへまとめて差し替える。
    #[serde(rename_all = "camelCase")]
    ReplaceConsumers { port: PortRef, new_index: usize },
}

impl SubgraphSplice {
    pub(crate) fn new_index(self) -> usize {
        match self {
            Self::Output { new_index, .. }
            | Self::NodeInput { new_index, .. }
            | Self::ReplaceConsumers { new_index, .. } => new_index,
        }
    }
}

/// `Edit::SetMultiParams` の 1 項目：ノード `node` の引数項目 `key` を `value` へ替える（M22 段 1）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeParamUpdate {
    pub node: NodeId,
    pub key: String,
    #[cfg_attr(feature = "specta", specta(type = crate::specta_types::JsonValue))]
    pub value: serde_json::Value,
}

/// 今の文書（確定した編集操作か仮の値）の番号。単調に増やし、内容の違う状態に同じ番号を振らない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rev(pub u64);

/// 確定のしかた。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum CommitMode {
    /// 1 操作にする。
    Step,
    /// 同じ引数を続けて変える編集操作（キーボードの矢印・数値の入力）を 1 操作にまとめる。まとめられない編集操作は `Step` と同じ。
    Merge,
}

/// 文書への変更 1 つ。JSON（エディタとの通信。M12）では `type` で種類を分ける（`{"type":"appendItems","node":3,…}`。
/// 項目は camelCase、シードは 10 進の文字列）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Edit {
    /// メインチェーン（出力 0 から入力 0 をたどる主チェーン）の `at` 番目（0 が先頭、メインチェーンの長さなら末尾）にノードを足す。
    /// ID は `next_id` から払い出し、シードは `seed`（なければ ID の値）。`extra_inputs` は 2 つ目からの入力
    /// （文書の入力か、循環しない既存ノード）。
    #[serde(rename_all = "camelCase")]
    AddNode {
        at: usize,
        op: String,
        v: u16,
        #[cfg_attr(feature = "specta", specta(type = crate::specta_types::JsonValue))]
        params: serde_json::Value,
        #[serde(default, with = "crate::doc::opt_u64_text")]
        #[cfg_attr(feature = "specta", specta(type = Option<String>))]
        seed: Option<u64>,
        #[serde(default)]
        extra_inputs: Vec<PortRef>,
    },
    /// メインチェーンからノードを消し、前後をつなぎ直す（他枝・別出力から参照されているノードは拒否する）。
    RemoveNode { node: NodeId },
    /// メインチェーンの中でノードを `to` 番目へ動かし、つなぎ直す（ブランチを持つ合流ノードはブランチごと DFS 順を保って移動する）。
    MoveNode { node: NodeId, to: usize },
    /// 1 つ以上の連結ノード（新しいレイヤーブランチ、マスク付き調整ダイヤモンドなど）を 1 操作で挿入し、
    /// 必要なら既存文書へつなぎ込んで DFS トポロジ順へ整列する。`Committed.created` にはルート／合流ノード ID を返す。
    #[serde(rename_all = "camelCase")]
    InsertSubgraph {
        nodes: Vec<SubgraphNode>,
        #[serde(default)]
        splice: Option<SubgraphSplice>,
    },
    /// 指定ノードを削除し、必要なら下流参照を `replacement` へつなぎ直したうえで、
    /// ほかのノード・出力から参照されなくなったプライベートな上流枝ノードだけを一括回収する
    /// （共有メインチェーンや他枝から参照されている祖先は消さない）。
    #[serde(rename_all = "camelCase")]
    RemoveSubgraph {
        node: NodeId,
        #[serde(default)]
        replacement: Option<PortRef>,
    },
    /// 既存ノードの入力ポート列を差し替え（任意ポートの着脱・接続先変更など）、DFS トポロジ順へ再整列する。
    #[serde(rename_all = "camelCase")]
    RewireNode { node: NodeId, inputs: Vec<PortRef> },
    /// 文書に非 `Primary` 入力スロット（`InputRole::Fixed` 等）を追加する。
    /// `reuse_existing` が true で同一 `(role, decode)` のスロットが既にあれば新しく足さず noop。
    /// 新規スロットを追加する場合に限り、`promote_working_color_space` が `Some(ws)` なら
    /// 同じ 1 Undo 単位の中で作業の色空間も `Some(ws)` へ更新する（M20 段 7）。
    #[serde(rename_all = "camelCase")]
    AddInput {
        role: InputRole,
        #[serde(default)]
        decode: DecodeOptions,
        #[serde(default)]
        reuse_existing: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        promote_working_color_space: Option<WorkingColorSpace>,
    },
    /// どのノード・出力からも参照されていない入力スロット（未使用の追加 `Primary` を含む）を取り除く。
    /// ただし `Primary` が 1 つも参照されていない場合も先頭の `Primary` 1 つだけは保護する（M22 段 3）。
    RemoveUnusedInputs {},
    /// 有効か無効かを替える。
    SetEnabled { node: NodeId, enabled: bool },
    /// 引数をまとめて替える。
    SetParams {
        node: NodeId,
        #[cfg_attr(feature = "specta", specta(type = crate::specta_types::JsonValue))]
        params: serde_json::Value,
    },
    /// 引数の項目 1 つを替える。
    SetParam {
        node: NodeId,
        key: String,
        #[cfg_attr(feature = "specta", specta(type = crate::specta_types::JsonValue))]
        value: serde_json::Value,
    },
    /// 複数ノードの引数項目を 1 操作（1 プレビュー／1 Undo 単位）で原子的に替える（M22 段 1）。
    #[serde(rename_all = "camelCase")]
    SetMultiParams { updates: Vec<NodeParamUpdate> },
    /// ノードの非描画メタデータ（名前・ロック・役割ヒント）を替える（M22 段 1）。
    /// `meta` は空正規化され、現在値と同じなら履歴を追加しない。描画計画とキャッシュには影響しない。
    #[serde(rename_all = "camelCase")]
    SetNodeMeta {
        node: NodeId,
        #[serde(default)]
        meta: Option<NodeMeta>,
    },
    /// 追記だけの配列の引数（`field`）に要素を足す。
    AppendItems {
        node: NodeId,
        field: String,
        #[cfg_attr(feature = "specta", specta(type = Vec<crate::specta_types::JsonValue>))]
        items: Vec<serde_json::Value>,
    },
    /// 出力の形式・量子化・展開を替える（つなぐ先は変えない）。
    SetOutput {
        output: OutputId,
        format: FormatChoice,
        quantize: Option<Quantize>,
        expand: Expand,
    },
    /// 文書の作業の色空間を替える（M20 段 6。`None` は無変換）。同じ値なら履歴を追加しない。
    #[serde(rename_all = "camelCase")]
    SetWorkingColorSpace {
        color_space: Option<WorkingColorSpace>,
    },
    /// 文書を丸ごと替える（すべての操作を外す・レシピの読み込みなど。今のスキーマの文書）。
    Replace { graph: Graph },
}

/// まとめる編集操作のキー（同じキーの続く Merge を 1 操作にする）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum MergeKey {
    /// 引数の項目 1 つ（ノード, 名前）。
    Param(NodeId, String),
    /// 引数のまとめての変更（ノード）。
    Params(NodeId),
    /// 複数ノードの引数項目の同時変更（ソート・重複除去済みの `(NodeId, key)` 列）。
    MultiParams(Vec<(NodeId, String)>),
}

impl MergeKey {
    /// 編集操作のキー。まとめられない編集操作は None。
    fn of(edit: &Edit) -> Option<Self> {
        match edit {
            Edit::SetParam { node, key, .. } => Some(Self::Param(*node, key.clone())),
            Edit::SetParams { node, .. } => Some(Self::Params(*node)),
            Edit::SetMultiParams { updates } => {
                if updates.is_empty() {
                    None
                } else {
                    let mut keys: Vec<(NodeId, String)> =
                        updates.iter().map(|u| (u.node, u.key.clone())).collect();
                    keys.sort();
                    keys.dedup();
                    Some(Self::MultiParams(keys))
                }
            }
            _ => None,
        }
    }
}

/// 確定の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Committed {
    /// 確定したあとの文書の番号。
    pub rev: Rev,
    /// 足したノードの ID（`InsertSubgraph` はつなぎ先／末尾のルート・合流ノード ID）。
    pub created: Option<NodeId>,
    /// `AddInput` で新しく足した入力スロットの ID。
    pub created_input: Option<InputId>,
    /// いちばん上の編集操作にまとめた（編集操作の数を増やしていない）。
    pub merged: bool,
    /// 何も変えなかった（編集操作を追加しない）。
    pub noop: bool,
}

/// 履歴の上限。先に届いたほうで、古い編集操作から捨てる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryLimits {
    /// 取り消せる編集操作の数。
    pub max_steps: usize,
    /// 履歴が持つ文書のバイト数（共有を除いた正規の JSON の長さの見積もり）。
    pub max_bytes: u64,
}

impl Default for HistoryLimits {
    fn default() -> Self {
        Self {
            max_steps: 1_000,
            max_bytes: 64 << 20,
        }
    }
}

/// 直前に捨てた仮の値をいくつ引けるようにしておくか（描いている途中の要求のため）。
const RECENT: usize = 4;

/// 履歴の編集操作 1 つ。
struct Entry {
    rev: Rev,
    snap: Snapshot,
    /// この編集操作が持つバイトの見積もり：土台は文書の長さ、ほかは 1 つ前の編集操作と共有していない部分。
    bytes: u64,
}

/// 仮の値。
struct Provisional {
    rev: Rev,
    snap: Snapshot,
    merge: Option<MergeKey>,
    created: Option<NodeId>,
    created_input: Option<InputId>,
}

/// エディタの履歴。描くときは `snapshot(rev)` をコピーして（`Arc` なので軽い）描くスレッドへ渡す。
pub struct EditSession {
    entries: VecDeque<Entry>,
    cursor: usize,
    provisional: Option<Provisional>,
    recent: VecDeque<(Rev, Snapshot)>,
    open_merge: Option<MergeKey>,
    next_rev: u64,
    saved: Option<Rev>,
    base: Digest,
    limits: HistoryLimits,
    bytes: u64,
}

impl EditSession {
    /// ヘッドの文書（今のスキーマ）と土台のバージョンから作る。未対応の操作・新しすぎるバージョン（E8）・形のエラーは `Invalid`、
    /// 大きすぎる・深すぎる文書は `Limit`。開いた文書は保存したものとみなす（`is_dirty` は偽）。
    pub fn open(
        engine: &Engine,
        graph: &Graph,
        base: Digest,
        limits: HistoryLimits,
    ) -> Result<Self, EngineError> {
        let snap = edit::from_graph(engine, graph, None)?;
        let rev = Rev(0);
        let bytes = snap.encoded_len() as u64;
        Ok(Self {
            entries: VecDeque::from([Entry { rev, snap, bytes }]),
            cursor: 0,
            provisional: None,
            recent: VecDeque::new(),
            open_merge: None,
            next_rev: 1,
            saved: Some(rev),
            base,
            limits,
            bytes,
        })
    }

    /// ヘッドの文書の JSON（保存の形）と土台のバージョンから作る（`Engine::load` を通す。古いスキーマは移す）。
    pub fn open_json(
        engine: &Engine,
        raw: &[u8],
        base: Digest,
        limits: HistoryLimits,
    ) -> Result<Self, EngineError> {
        let g = engine.load(raw)?;
        Self::open(engine, &g, base, limits)
    }

    /// 土台のバージョン。
    pub fn base(&self) -> Digest {
        self.base
    }

    /// 履歴の上限。
    pub fn limits(&self) -> HistoryLimits {
        self.limits
    }

    fn entry(&self) -> &Entry {
        // カーソルはいつも履歴の中を指す（entries は空にならない）
        &self.entries[self.cursor]
    }

    /// 今の文書の番号（仮の値があればその番号）。
    pub fn rev(&self) -> Rev {
        self.provisional
            .as_ref()
            .map_or(self.entry().rev, |p| p.rev)
    }

    /// 確定したヘッドの番号。
    pub fn head_rev(&self) -> Rev {
        self.entry().rev
    }

    /// 今の文書（仮の値があればそれ）。
    pub fn current(&self) -> &Snapshot {
        self.provisional
            .as_ref()
            .map_or(&self.entry().snap, |p| &p.snap)
    }

    /// 確定したヘッド。
    pub fn head(&self) -> &Snapshot {
        &self.entry().snap
    }

    /// 仮の値を出しているか。
    pub fn is_provisional(&self) -> bool {
        self.provisional.is_some()
    }

    /// 履歴全体（Undo・現在・Redo・仮の値）のどのスナップショットからでも参照されうる入力スロット一覧を返す
    /// （呼び出し側の固定素材プール解放時に Undo/Redo 先の入力を誤って捨てないために使う。M20 段 7）。
    pub fn referenced_inputs(&self) -> Vec<InputSlot> {
        let mut out = Vec::new();
        for entry in &self.entries {
            out.extend(entry.snap.inputs().iter().cloned());
        }
        if let Some(p) = &self.provisional {
            out.extend(p.snap.inputs().iter().cloned());
        }
        out
    }

    /// 番号の文書（履歴の編集操作、今の仮の値、直前に捨てた仮の値 4 つまで）。それより古いものは None。
    pub fn snapshot(&self, rev: Rev) -> Option<&Snapshot> {
        self.entries
            .iter()
            .find(|e| e.rev == rev)
            .map(|e| &e.snap)
            .or_else(|| {
                self.provisional
                    .as_ref()
                    .filter(|p| p.rev == rev)
                    .map(|p| &p.snap)
            })
            .or_else(|| self.recent.iter().find(|(r, _)| *r == rev).map(|(_, s)| s))
    }

    fn fresh_rev(&mut self) -> Rev {
        let rev = Rev(self.next_rev);
        self.next_rev = self.next_rev.saturating_add(1);
        rev
    }

    /// 仮の値を捨てる（直前に捨てたものとして 4 つまで引ける）。
    fn discard_provisional(&mut self) {
        if let Some(p) = self.provisional.take() {
            self.recent.push_back((p.rev, p.snap));
            while self.recent.len() > RECENT {
                self.recent.pop_front();
            }
        }
    }

    /// 確定したヘッドに `edit` を適用した仮の値を出す（履歴に入れない。前の仮の値は捨てる）。何も変えなければ仮の値を消して
    /// ヘッドの番号を返す。拒否したら状態は変えない。
    pub fn preview(&mut self, engine: &Engine, edit: Edit) -> Result<Rev, EngineError> {
        self.preview_if(engine, edit, |_| Ok::<(), EngineError>(()))
            .map(|(rev, ())| rev)
    }

    /// [`Self::preview`] と同じだが、ヘッドに `edit` を適用した文書を先に `check` に渡し（呼び出し側が計画を作れるかを確認する）、`check`
    /// が通ったときだけ仮の値を出す（前の仮の値は捨てる）。`edit` か `check` が拒否すれば、状態は変えない（前の仮の値も残す）。
    /// 返すのは今の番号（何も変えなければヘッドの番号）と `check` の結果。
    pub fn preview_if<T, E: From<EngineError>>(
        &mut self,
        engine: &Engine,
        edit: Edit,
        check: impl FnOnce(&Snapshot) -> Result<T, E>,
    ) -> Result<(Rev, T), E> {
        let out = edit::apply(engine, self.head(), &edit)?;
        let checked = check(&out.snap)?;
        self.discard_provisional();
        if out.snap.same_content(self.head()) {
            return Ok((self.head_rev(), checked));
        }
        let rev = self.fresh_rev();
        self.provisional = Some(Provisional {
            rev,
            snap: out.snap,
            merge: MergeKey::of(&edit),
            created: out.created,
            created_input: out.created_input,
        });
        Ok((rev, checked))
    }

    /// 今の仮の値（なければ確定したヘッド）を土台に `edit` を重ねて仮の値を更新する（M23 段 3。docs/editing.md §23.5）。
    ///
    /// ドラッグ中の連続 `AppendItems` ストリーミング用：
    /// - 前の仮の値で作成された `created`・`created_input` を引き継ぐ（同一仮列内で削除・剪定された ID は除外）。
    /// - `provisional.merge` は常に `None` 固定（`commit_preview(CommitMode::Step)` 専用とし、別操作の `Merge` と誤合体しない）。
    /// - 結果が確定したヘッドと同一内容（`same_content(self.head())`）に戻れば仮の値を消して `head_rev` を返す。
    /// - `edit` または `check` が拒否すれば状態は一切変えない（前の仮の値も無傷で残す）。
    pub fn preview_continue_if<T, E: From<EngineError>>(
        &mut self,
        engine: &Engine,
        edit: Edit,
        check: impl FnOnce(&Snapshot) -> Result<T, E>,
    ) -> Result<(Rev, T), E> {
        let out = edit::apply(engine, self.current(), &edit)?;
        let checked = check(&out.snap)?;
        let prev_created = self.provisional.as_ref().and_then(|p| p.created);
        let prev_created_input = self.provisional.as_ref().and_then(|p| p.created_input);
        self.discard_provisional();
        if out.snap.same_content(self.head()) {
            return Ok((self.head_rev(), checked));
        }
        let created = prev_created
            .filter(|&id| out.snap.node(id).is_some())
            .or_else(|| out.created.filter(|&id| out.snap.node(id).is_some()));
        let created_input = prev_created_input
            .filter(|&id| out.snap.inputs().iter().any(|s| s.id == id))
            .or_else(|| {
                out.created_input
                    .filter(|&id| out.snap.inputs().iter().any(|s| s.id == id))
            });
        let rev = self.fresh_rev();
        self.provisional = Some(Provisional {
            rev,
            snap: out.snap,
            merge: None,
            created,
            created_input,
        });
        Ok((rev, checked))
    }

    /// [`Self::preview_continue_if`] の検査なしバージョン。
    pub fn preview_continue(&mut self, engine: &Engine, edit: Edit) -> Result<Rev, EngineError> {
        self.preview_continue_if(engine, edit, |_| Ok::<(), EngineError>(()))
            .map(|(rev, ())| rev)
    }

    /// 今の仮の値を、ノード `node` の引数をまとめて変える編集操作として扱う（まとめのキーを `SetParams` と同じ `Params(node)` に
    /// する）。`Merge` で確定すると、続く同じノードの `SetParams` の `Merge` がこの編集操作にまとまる。引数と有効を 1 操作で替える
    /// `Replace`（外したノードをハンドルで直す。M13 段 4）に使う。仮の値がなければ何もしない。
    pub fn merge_preview_as_params(&mut self, node: NodeId) {
        if let Some(p) = self.provisional.as_mut() {
            p.merge = Some(MergeKey::Params(node));
        }
    }

    /// 仮の値を捨てる。捨てたらヘッドの番号、なければ None。
    pub fn cancel_preview(&mut self) -> Option<Rev> {
        self.provisional.as_ref()?;
        self.discard_provisional();
        Some(self.head_rev())
    }

    /// 仮の値を確定する（番号は仮の値のもの。まとめて前の編集操作と同じ内容に戻ったときは、その編集操作の番号）。
    /// 仮の値がなければ何もしない（`noop`）。
    pub fn commit_preview(&mut self, mode: CommitMode) -> Result<Committed, EngineError> {
        let Some(p) = self.provisional.take() else {
            return Ok(self.noop());
        };
        let merge = match mode {
            CommitMode::Merge => p.merge,
            CommitMode::Step => None,
        };
        Ok(self.push(p.snap, Some(p.rev), merge, p.created, p.created_input))
    }

    /// 確定したヘッドに `edit` を適用して確定する（仮の値は捨てる）。拒否したら状態は変えない（仮の値も残す）。
    pub fn commit(
        &mut self,
        engine: &Engine,
        edit: Edit,
        mode: CommitMode,
    ) -> Result<Committed, EngineError> {
        let out = edit::apply(engine, self.head(), &edit)?;
        self.discard_provisional();
        let merge = match mode {
            CommitMode::Merge => MergeKey::of(&edit),
            CommitMode::Step => None,
        };
        Ok(self.push(out.snap, None, merge, out.created, out.created_input))
    }

    fn noop(&self) -> Committed {
        Committed {
            rev: self.head_rev(),
            created: None,
            created_input: None,
            merged: false,
            noop: true,
        }
    }

    /// 確定したヘッドの上に `snap` を追加する（まとめる・値を戻した編集操作を消す・redo のブランチを切る・上限で古い編集操作を捨てる）。
    fn push(
        &mut self,
        snap: Snapshot,
        rev: Option<Rev>,
        merge: Option<MergeKey>,
        created: Option<NodeId>,
        created_input: Option<InputId>,
    ) -> Committed {
        if snap.same_content(self.head()) {
            return self.noop();
        }
        // 新しい編集操作を追加すると、redo のブランチを切る
        while self.entries.len() > self.cursor + 1 {
            if let Some(cut) = self.entries.pop_back() {
                self.bytes = self.bytes.saturating_sub(cut.bytes);
            }
        }
        if let Some(key) = &merge
            && self.open_merge.as_ref() == Some(key)
            && self.cursor >= 1
        {
            // いちばん上の編集操作を置き換える。1 つ前の編集操作と同じ内容に戻ったら、その編集操作を消す
            let below = &self.entries[self.cursor - 1];
            if snap.same_content(&below.snap) {
                let below_rev = below.rev;
                if let Some(top) = self.entries.pop_back() {
                    self.bytes = self.bytes.saturating_sub(top.bytes);
                }
                self.cursor -= 1;
                self.open_merge = None;
                return Committed {
                    rev: below_rev,
                    created: None,
                    created_input: None,
                    merged: true,
                    noop: false,
                };
            }
            let added = snap.unshared_bytes(&below.snap);
            let rev = rev.unwrap_or_else(|| self.fresh_rev());
            let top = &mut self.entries[self.cursor];
            self.bytes = self.bytes.saturating_sub(top.bytes).saturating_add(added);
            *top = Entry {
                rev,
                snap,
                bytes: added,
            };
            self.trim();
            return Committed {
                rev,
                created,
                created_input,
                merged: true,
                noop: false,
            };
        }
        let added = snap.unshared_bytes(self.head());
        let rev = rev.unwrap_or_else(|| self.fresh_rev());
        self.entries.push_back(Entry {
            rev,
            snap,
            bytes: added,
        });
        self.cursor += 1;
        self.bytes = self.bytes.saturating_add(added);
        self.open_merge = merge;
        self.trim();
        Committed {
            rev,
            created,
            created_input,
            merged: false,
            noop: false,
        }
    }

    /// 上限を超えていれば、古い編集操作から捨てる（次の編集操作を新しい土台にする。カーソルは土台より前にならない）。
    fn trim(&mut self) {
        while self.entries.len() > 1
            && self.cursor > 0
            && (self.entries.len() - 1 > self.limits.max_steps
                || self.bytes > self.limits.max_bytes)
        {
            if let Some(old) = self.entries.pop_front() {
                self.bytes = self.bytes.saturating_sub(old.bytes);
            }
            if let Some(base) = self.entries.front_mut() {
                self.bytes = self.bytes.saturating_sub(base.bytes);
                base.bytes = base.snap.encoded_len() as u64;
                self.bytes = self.bytes.saturating_add(base.bytes);
            }
            self.cursor -= 1;
        }
        // 土台になった編集操作はまとめない
        if self.cursor == 0 {
            self.open_merge = None;
        }
    }

    /// まとめている途中の編集操作を閉じる（次の `Merge` は新しい編集操作になる）。
    pub fn seal(&mut self) {
        self.open_merge = None;
    }

    /// 1 操作戻す（仮の値を捨て、区切ってから）。戻った先の番号、戻れなければ None。
    pub fn undo(&mut self) -> Option<Rev> {
        self.discard_provisional();
        self.open_merge = None;
        if self.cursor == 0 {
            return None;
        }
        self.cursor -= 1;
        Some(self.head_rev())
    }

    /// 1 操作進める（仮の値を捨て、区切ってから）。進んだ先の番号、進めなければ None。
    pub fn redo(&mut self) -> Option<Rev> {
        self.discard_provisional();
        self.open_merge = None;
        if self.cursor + 1 >= self.entries.len() {
            return None;
        }
        self.cursor += 1;
        Some(self.head_rev())
    }

    /// 戻せるか。
    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    /// 進められるか。
    pub fn can_redo(&self) -> bool {
        self.cursor + 1 < self.entries.len()
    }

    /// 履歴の編集操作の数（土台を含む）。
    pub fn history_len(&self) -> usize {
        self.entries.len()
    }

    /// 履歴が持つ文書のバイト数の見積もり（共有を除いた正規の JSON の長さ。決定的にするため、アロケータの値ではなく
    /// 見積もりで数える）。仮の値と、捨てた仮の値は数えない。
    pub fn history_bytes(&self) -> u64 {
        self.bytes
    }

    /// 今の確定したヘッドを保存したことにする。
    pub fn mark_saved(&mut self) {
        self.saved = Some(self.head_rev());
    }

    /// 番号 `rev` の編集操作を保存したことにする（M12：保存のジョブは投入時のヘッドを描き、その間も編集を続けるので、ジョブが
    /// 終わったときに投入時の番号にフラグを付ける）。番号は内容ごとに振るので、履歴から捨てた編集操作・今のヘッドでない編集操作の番号でも
    /// よい（その編集操作に戻ったときだけ `is_dirty` が偽になる）。
    pub fn mark_saved_at(&mut self, rev: Rev) {
        self.saved = Some(rev);
    }

    /// 保存した編集操作をなくす（下書きから開いたとき：開いた文書はまだ保存していない。`is_dirty` は真になる）。
    pub fn clear_saved(&mut self) {
        self.saved = None;
    }

    /// 保存した編集操作の番号（なければ None）。
    pub fn saved_rev(&self) -> Option<Rev> {
        self.saved
    }

    /// 確定したヘッドが、保存したものと違うか。
    pub fn is_dirty(&self) -> bool {
        self.saved != Some(self.head_rev())
    }

    /// 今の文書の正規の JSON の長さ。
    pub fn encoded_len(&self) -> usize {
        self.current().encoded_len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand_chacha::rand_core::Rng;
    use serde_json::json;

    impl EditSession {
        /// 履歴のバイトの数え方を、土台から数え直したものと照合する（土台は文書の長さ、ほかは 1 つ前の編集操作と共有していない部分）。
        fn check_bytes(&self) {
            let mut total = 0u64;
            for (i, e) in self.entries.iter().enumerate() {
                let want = match i.checked_sub(1).and_then(|k| self.entries.get(k)) {
                    Some(prev) => e.snap.unshared_bytes(&prev.snap),
                    None => e.snap.encoded_len() as u64,
                };
                assert_eq!(e.bytes, want, "{i}");
                total += want;
            }
            assert_eq!(self.bytes, total);
        }
    }

    /// 追加する・まとめる・値を戻して消す・redo のブランチを切る・上限で捨てる、のどの編集操作のあとも、履歴のバイトは数え直したものと同じで、
    /// 上限（編集操作の数・バイト）を超えない（1 操作で超えるときは今の編集操作だけ）。
    #[test]
    fn history_bytes_equal_a_recount() {
        let engine = Engine::new().unwrap();
        let mut g = Graph::new_single();
        g.push_linear("image.flip", 1, json!({ "axis": "vertical" }), 0)
            .unwrap();
        g.push_linear("paint.actions", 1, json!({ "actions": [] }), 0)
            .unwrap();
        let limits = HistoryLimits {
            max_steps: 5,
            max_bytes: 6_000,
        };
        let mut s = EditSession::open(&engine, &g, Digest::default(), limits).unwrap();
        let mut r = crate::determinism::rng(0xb17e);
        let x = |v: u32| Edit::SetParam {
            node: NodeId(1),
            key: "x".into(),
            value: json!(v),
        };
        let (mut full_steps, mut near_bytes) = (0usize, 0usize);
        for step in 0..600u32 {
            match r.next_u32() % 9 {
                0 | 1 => {
                    let items = (0..r.next_u32() % 40)
                        .map(|i| json!({ "k": i, "s": step }))
                        .collect();
                    let e = Edit::AppendItems {
                        node: NodeId(2),
                        field: "actions".into(),
                        items,
                    };
                    s.commit(&engine, e, CommitMode::Step).unwrap();
                }
                2 | 3 => {
                    s.commit(&engine, x(r.next_u32() % 3), CommitMode::Merge)
                        .unwrap();
                }
                4 => {
                    s.undo();
                }
                5 => {
                    s.redo();
                }
                6 => {
                    s.preview(&engine, x(r.next_u32() % 3)).unwrap();
                    s.commit_preview(CommitMode::Merge).unwrap();
                }
                7 => {
                    let e = Edit::SetParams {
                        node: NodeId(2),
                        params: json!({ "actions": [] }),
                    };
                    s.commit(&engine, e, CommitMode::Step).unwrap();
                }
                _ => s.seal(),
            }
            s.check_bytes();
            assert!(s.history_len() <= limits.max_steps + 1);
            assert!(s.history_bytes() <= limits.max_bytes || s.history_len() == 1);
            assert!(s.cursor < s.entries.len());
            full_steps += usize::from(s.history_len() == limits.max_steps + 1);
            near_bytes += usize::from(
                s.history_bytes() * 4 > limits.max_bytes * 3 && s.history_len() <= limits.max_steps,
            );
        }
        // 編集操作の数の上限とバイトの上限の両方に届いている
        assert!(
            full_steps > 20 && near_bytes > 20,
            "{full_steps} {near_bytes}"
        );
    }

    fn flip_doc() -> Graph {
        let mut g = Graph::new_single();
        g.push_linear("image.flip", 1, json!({ "axis": "vertical" }), 0)
            .unwrap();
        g
    }

    fn axis(a: &str) -> Edit {
        Edit::SetParam {
            node: NodeId(1),
            key: "axis".into(),
            value: json!(a),
        }
    }

    /// 保存のフラグ：投入時の番号に付ける（その間に追加した編集操作があっても）。その編集操作に戻ると dirty でなく、フラグをなくすと
    /// どの編集操作でも dirty。
    #[test]
    fn mark_saved_at_marks_the_rev_saved_while_editing_goes_on() {
        let engine = Engine::new().unwrap();
        let mut s = EditSession::open(
            &engine,
            &flip_doc(),
            Digest::default(),
            HistoryLimits::default(),
        )
        .unwrap();
        assert!(!s.is_dirty());
        let saving = s
            .commit(&engine, axis("horizontal"), CommitMode::Step)
            .unwrap()
            .rev;
        // 保存を追加したあとも編集を続ける
        s.commit(&engine, axis("vertical"), CommitMode::Step)
            .unwrap();
        assert!(s.is_dirty());
        s.mark_saved_at(saving);
        assert_eq!(s.saved_rev(), Some(saving));
        assert!(s.is_dirty(), "ヘッドは保存した編集操作でない");
        assert_eq!(s.undo(), Some(saving));
        assert!(!s.is_dirty(), "保存した編集操作に戻った");
        assert_eq!(s.undo(), Some(Rev(0)));
        assert!(s.is_dirty(), "開いた編集操作は保存した編集操作でなくなった");
        s.clear_saved();
        assert_eq!(s.redo(), Some(saving));
        assert!(s.is_dirty());
        assert_eq!(s.saved_rev(), None);
    }

    /// 編集操作の JSON（エディタとの通信）：種類は `type`、項目は camelCase、シードは文字列（数でも読む）。未知の項目は拒否し、
    /// 往復で変わらない。
    #[test]
    fn edits_round_trip_as_json() {
        let edits = [
            Edit::AddNode {
                at: 1,
                op: "paint.actions".into(),
                v: 1,
                params: json!({ "actions": [] }),
                seed: Some(u64::MAX),
                extra_inputs: vec![PortRef::Input {
                    id: crate::doc::InputId(0),
                }],
            },
            Edit::AddNode {
                at: 0,
                op: "image.flip".into(),
                v: 1,
                params: json!({ "axis": "vertical" }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            Edit::RemoveNode { node: NodeId(2) },
            Edit::MoveNode {
                node: NodeId(2),
                to: 0,
            },
            Edit::SetEnabled {
                node: NodeId(1),
                enabled: false,
            },
            axis("horizontal"),
            Edit::AppendItems {
                node: NodeId(3),
                field: "actions".into(),
                items: vec![json!({ "k": 1 })],
            },
            Edit::SetOutput {
                output: OutputId(0),
                format: FormatChoice::To {
                    format: "webp".into(),
                    options: json!({}),
                },
                quantize: None,
                expand: Expand::One,
            },
            Edit::Replace { graph: flip_doc() },
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: json!({ "width": 8, "height": 8, "format": "rgba8" }),
                        inputs: Vec::new(),
                        seed: Some(11),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({ "mode": "normal", "opacity": 0.5 }),
                        inputs: vec![
                            SubgraphPort::Input { id: InputId(0) },
                            SubgraphPort::New { index: 0 },
                        ],
                        seed: None,
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 1,
                }),
            },
            Edit::InsertSubgraph {
                nodes: vec![SubgraphNode {
                    op: "image.flip".into(),
                    v: 1,
                    params: json!({ "axis": "horizontal" }),
                    inputs: vec![SubgraphPort::Node { id: NodeId(1) }],
                    seed: None,
                    enabled: false,
                }],
                splice: Some(SubgraphSplice::NodeInput {
                    node: NodeId(2),
                    input_index: 1,
                    new_index: 0,
                }),
            },
            Edit::InsertSubgraph {
                nodes: vec![SubgraphNode {
                    op: "image.flip".into(),
                    v: 1,
                    params: json!({}),
                    inputs: vec![SubgraphPort::Node { id: NodeId(1) }],
                    seed: None,
                    enabled: true,
                }],
                splice: Some(SubgraphSplice::ReplaceConsumers {
                    port: PortRef::Node { id: NodeId(1) },
                    new_index: 0,
                }),
            },
            Edit::RemoveSubgraph {
                node: NodeId(4),
                replacement: Some(PortRef::Node { id: NodeId(1) }),
            },
            Edit::RemoveSubgraph {
                node: NodeId(5),
                replacement: None,
            },
            Edit::RewireNode {
                node: NodeId(4),
                inputs: vec![
                    PortRef::Node { id: NodeId(1) },
                    PortRef::Input { id: InputId(1) },
                ],
            },
            Edit::AddInput {
                role: InputRole::Fixed {
                    hash: Digest([5; 32]),
                },
                decode: DecodeOptions::default(),
                reuse_existing: true,
                promote_working_color_space: Some(WorkingColorSpace::DisplayP3),
            },
            Edit::RemoveUnusedInputs {},
        ];
        for e in edits {
            let text = serde_json::to_string(&e).unwrap();
            let back: Edit = serde_json::from_str(&text).unwrap();
            assert_eq!(back, e, "{text}");
        }
        let add = serde_json::to_value(Edit::AddNode {
            at: 0,
            op: "image.flip".into(),
            v: 1,
            params: json!({}),
            seed: Some(7),
            extra_inputs: Vec::new(),
        })
        .unwrap();
        assert_eq!(
            add,
            json!({ "type": "addNode", "at": 0, "op": "image.flip", "v": 1, "params": {}, "seed": "7",
                    "extraInputs": [] })
        );
        let read: Edit = serde_json::from_value(
            json!({ "type": "addNode", "at": 0, "op": "image.flip", "v": 1, "params": {}, "seed": 9 }),
        )
        .unwrap();
        assert!(matches!(read, Edit::AddNode { seed: Some(9), .. }));
        assert!(
            serde_json::from_value::<Edit>(json!({ "type": "removeNode", "node": 1, "extra": 0 }))
                .is_err()
        );
        // M20 段 5 DAG 構造の編集操作の camelCase 表現と未知項目拒否
        assert_eq!(
            serde_json::to_value(Edit::RemoveUnusedInputs {}).unwrap(),
            json!({ "type": "removeUnusedInputs" })
        );
        let ins_val = serde_json::to_value(Edit::InsertSubgraph {
            nodes: vec![SubgraphNode {
                op: "image.blank".into(),
                v: 1,
                params: json!({}),
                inputs: vec![SubgraphPort::New { index: 0 }],
                seed: Some(42),
                enabled: true,
            }],
            splice: Some(SubgraphSplice::NodeInput {
                node: NodeId(3),
                input_index: 2,
                new_index: 0,
            }),
        })
        .unwrap();
        assert_eq!(
            ins_val,
            json!({
                "type": "insertSubgraph",
                "nodes": [{
                    "op": "image.blank",
                    "v": 1,
                    "params": {},
                    "inputs": [{ "from": "new", "index": 0 }],
                    "seed": "42",
                    "enabled": true
                }],
                "splice": {
                    "target": "nodeInput",
                    "node": 3,
                    "inputIndex": 2,
                    "newIndex": 0
                }
            })
        );
        assert!(
            serde_json::from_value::<Edit>(json!({
                "type": "addInput",
                "role": { "type": "primary" },
                "unknownField": true
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<Edit>(json!({
                "type": "removeUnusedInputs",
                "extra": 1
            }))
            .is_err()
        );
        assert_eq!(
            serde_json::to_value(CommitMode::Merge).unwrap(),
            json!("merge")
        );
    }

    /// 確認してから出す仮の値：`check` か編集操作が拒否すれば、前の仮の値・番号を残す（M12 のエディタが計画を作れない編集操作を拒否するとき）。
    /// 通れば前の仮の値を捨てて新しい仮の値になる。ヘッドと同じ内容なら仮の値を消してヘッドの番号。
    #[test]
    fn preview_if_keeps_the_previous_provisional_when_refused() {
        let engine = Engine::new().unwrap();
        let mut g = Graph::new_single();
        g.push_linear("image.flip", 1, json!({ "axis": "vertical" }), 0)
            .unwrap();
        let mut s =
            EditSession::open(&engine, &g, Digest::default(), HistoryLimits::default()).unwrap();
        let axis = |a: &str| Edit::SetParam {
            node: NodeId(1),
            key: "axis".into(),
            value: json!(a),
        };
        let p = s.preview(&engine, axis("horizontal")).unwrap();
        assert!(s.is_provisional());
        let kept = s.current().clone();
        // check が拒否する
        let r = s.preview_if(&engine, axis("vertical"), |_| {
            Err::<(), _>(EngineError::Internal("拒否する".into()))
        });
        assert!(r.is_err());
        assert_eq!(s.rev(), p);
        assert!(s.current().same_content(&kept));
        // 編集操作そのものが拒否される（未知のノード）
        let bad = Edit::SetParam {
            node: NodeId(9),
            key: "axis".into(),
            value: json!("vertical"),
        };
        let mut called = false;
        assert!(
            s.preview_if(&engine, bad, |_| {
                called = true;
                Ok::<(), EngineError>(())
            })
            .is_err()
        );
        assert!(!called, "適用できない編集操作は check に渡さない");
        assert_eq!(s.rev(), p);
        // 通れば、check に渡した文書が新しい仮の値になる
        let (rev, nodes) = s
            .preview_if(&engine, axis("horizontal"), |snap| {
                Ok::<_, EngineError>(snap.node_count())
            })
            .unwrap();
        assert_ne!(rev, p, "出し直した仮の値には新しい番号");
        assert_eq!((s.rev(), nodes), (rev, 1));
        // ヘッドと同じ内容なら仮の値を消してヘッドの番号
        let (rev, ()) = s
            .preview_if(&engine, axis("vertical"), |_| Ok::<(), EngineError>(()))
            .unwrap();
        assert_eq!(rev, s.head_rev());
        assert!(!s.is_provisional());
    }
}
