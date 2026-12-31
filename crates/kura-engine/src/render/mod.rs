//! 実行器（docs/editing.md §12）。文書を検証・推論して計画にし（compile）、元の値に適用する（render）。
//!
//! - load：文書を読み、スキーマ・未対応の操作・新しすぎるバージョンを確認する（E8）。
//! - compile：形の正しさ → 操作のバージョンの解決（旧バージョン・移行）→ 引数の読み込みと範囲 → 形の推論 → 上限。描かない。
//! - render：入力の値を計画の形と上限に照合してから、ノードを順に実行する。フレームの列への持ち上げと、
//!   メタデータの写像はここで行う。実際の形・写像方法が推論と合わなければ内部エラー（操作の不具合）として止める。
//!   使い終えた中間の値は、最後の利用側のあとで落とす。進捗は推論の計算コスト（`Inferred::cost`）の累積で出す。
//! - render_cached（cache.rs）：ノードのキャッシュを引きながら描く（段 10。値は render と同じ）。
//! - compile_snapshot と差分の適用（incremental.rs）：セッションのスナップショットから前の計画との差分で計画を作り、
//!   追記だけの引数は前の出力に追加分だけ適用する（段 10。計画と値は compile・render と同じ）。
//! - estimate（estimate.rs）：描く前のメモリの見積もりと、予算の確保（段 10。値には効かない）。
//! - 範囲（region.rs）・変わった範囲（delta.rs）・範囲の描画（area.rs の render_area）：段 10。
//! - エディタの表示の経路（view.rs の render_view）：変わった範囲を推論し、前の表示の値に変わったタイルだけを描き直して
//!   継ぎはぎする（段 10。値は表示にだけ使う）。
//! - プレビューのレベル（preview.rs の plan_level）：等倍の計画から、継ぎ目までを等倍のまま共有し、後ろをレベルの形で推論し直した
//!   計画を作る（段 10。レベルの値は近似で、`render`・`render_with_solver` はレベルの計画を拒否する）。

pub mod area;
pub mod audio;
pub mod cache;
pub mod delta;
pub mod estimate;
mod incremental;
pub mod port;
pub mod presolve;
pub mod preview;
pub mod region;
pub mod series;
pub mod view;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::analysis::{
    Analysis, AnalysisDescriptor, AnalysisRegistry, AnalysisRequest, AnalyzeCx, Analyzed,
    AnyOutput, DynAnalysis, Need, Solve, Solver,
};
use crate::determinism;
use crate::digest::Digest;
use crate::doc::{
    self, Graph, InputId, InputRole, InputSlot, NodeId, OutputId, OutputSpec, PortRef,
    QUANTIZE_VERSION, Quantize, WorkingColorSpace,
};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::geom::Size;
use crate::imaging::color::{self, ColorSpace, ConversionPlan};
use crate::limits::Limits;
use crate::mapping::{SpaceMap, TimeMap, map_audio_meta_for, map_image_meta_for};
use crate::monitor::Monitor;
use crate::op::{
    AnyParams, ApplyCx, DynOp, InferCx, Inferred, Lift, MetaAccess, OpState, Registry, Resolved,
};
use crate::shape::{Dim, Fullness, Shape, ValueKind};
use crate::value::{Frames, Image, Raster, Value};

/// 操作エンジン。操作と解析の登録表と、上限を持つ。
pub struct Engine {
    registry: Registry,
    analyses: AnalysisRegistry,
    limits: Limits,
    /// エンジンの通し番号（プロセスの中で一意）。キャッシュと計画を作ったエンジンに縛る（登録表・上限の違う値を混ぜない）。
    token: u64,
}

/// エンジンの通し番号の次の値。
static NEXT_ENGINE: AtomicU64 = AtomicU64::new(1);

fn next_engine_token() -> u64 {
    NEXT_ENGINE.fetch_add(1, Ordering::Relaxed)
}

/// 文書の入力に結び付ける値。`source` は元のファイルの内容のハッシュ（乱数のシードに使う）。
#[derive(Debug, Clone)]
pub struct InputValue {
    pub value: Value,
    pub source: Digest,
}

/// 計画の中のノード 1 つ。計画どうし（バージョンの違う計画・プレビューのレベル）で `Arc` のまま共有する。
#[derive(Clone)]
struct PlannedNode {
    id: NodeId,
    op: Arc<dyn DynOp>,
    params: Arc<AnyParams>,
    /// ノードのキー（`op::node_key`。操作 ID・文書のバージョン・引数の指紋・シード・有効か）。キャッシュの指紋の静的な部分。
    key: Digest,
    inputs: Vec<PortRef>,
    seed: u64,
    enabled: bool,
    lifted: bool,
    inferred: Inferred,
    /// 描く前に解く解析（操作の申告。§11.2）。外したノードと持ち上げたノードは空。
    needs: Vec<Need>,
    /// 各解析を解く元のポート（`needs` と同じ長さ）。等倍のノードは `inputs[need.input]`、
    /// プレビューレベルの `ScaledFullAnalysis` ノードは継ぎ目の等倍ポート（`seam_port`）を指す。
    need_ports: Vec<PortRef>,
    /// 出力の値の解像度のレベル（0 は等倍。プレビューのレベルの計画の、継ぎ目の縮小とその後ろのノードが 1〜を持つ）。キャッシュの
    /// 指紋に入る（継ぎ目までのノードは等倍の計画と同じ指紋になる）。
    level: u8,
}

/// 同一ファイルを指す複数入力スロットを識別するキー（`EstimateSpec` の `file_len` 重複排除用。M22 段 3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum InputFileKey {
    /// アイテムの元ファイル（複数 `InputRole::Primary` スロットで共有）。
    Primary,
    /// 同一ハッシュの固定素材ファイル。
    Fixed(Digest),
}

/// 検証と推論を済ませた計画。
#[derive(Clone)]
pub struct Plan {
    /// 文書の全体の規則のバージョン（メタデータの写像方法を選ぶ。§8.4）。
    rules: u32,
    inputs: BTreeMap<InputId, Shape>,
    /// 各入力スロットが共有するファイル実体（`Primary`・`Fixed(hash)`）。
    input_files: BTreeMap<InputId, InputFileKey>,
    nodes: Vec<Arc<PlannedNode>>,
    outputs: Vec<(OutputId, PortRef, Shape, Option<Quantize>)>,
    primary: Option<InputId>,
    /// ノード i を描いたあとに落としてよい値（最後の利用側が i のもの。出力が使う値は落とさない）。`nodes` と同じ長さ。
    release: Vec<Vec<NodeId>>,
    /// 解像度のレベル（0 は等倍。プレビューのレベルの計画が 1〜を持つ）。キャッシュの指紋に入る。
    level: u8,
    /// 計画を作ったエンジンの通し番号（`render_cached` は別のエンジンの計画を拒否する）。
    engine: u64,
    /// 計画の元のスナップショット（`compile_snapshot` で作った計画だけ。次の差分の計画が追記を見分けるのに使う）。
    source: Option<crate::session::Snapshot>,
    /// 文書の作業の色空間（M20 段 6。`None` は入力境界で色変換しない）。
    working_color_space: Option<WorkingColorSpace>,
}

impl Plan {
    /// 文書の作業の色空間（`None` は無変換。M20 段 6）。
    pub fn working_color_space(&self) -> Option<WorkingColorSpace> {
        self.working_color_space
    }

    /// 出力の形（描かずに分かる）。
    pub fn output_shapes(&self) -> Vec<(OutputId, Shape)> {
        self.outputs.iter().map(|(id, _, s, _)| (*id, *s)).collect()
    }

    /// 主入力の ID（`InputRole::Primary` のスロット。ない計画は None）。
    pub fn primary(&self) -> Option<InputId> {
        self.primary
    }

    /// 入力スロットが指す共有ファイル実体（見積もりでの `file_len` 重複排除用。M22 段 3）。
    pub(crate) fn input_file(&self, id: InputId) -> Option<InputFileKey> {
        self.input_files.get(&id).copied()
    }

    /// ノードの推論の結果（エディタの表示用）。
    pub fn node_shape(&self, id: NodeId) -> Option<Shape> {
        self.nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.inferred.shape)
    }

    /// ノードの推論の写像方法（入力 0 → 出力の `SpaceMap`・`TimeMap`。外したノードは `Identity`。M14 段 1 のレシピの結び付けが、
    /// 素材の設定の座標・時刻が動かないかを見るのに使う）。ないノードは None。
    pub fn node_maps(&self, id: NodeId) -> Option<(SpaceMap, TimeMap)> {
        self.nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| (n.inferred.space.clone(), n.inferred.time.clone()))
    }

    /// `ids` のノードの写像方法を 1 度の走査で（[`Plan::node_maps`] の多くのノードのバージョン。ないノードは入らない）。
    pub fn nodes_maps(
        &self,
        ids: &std::collections::BTreeSet<NodeId>,
    ) -> BTreeMap<NodeId, (SpaceMap, TimeMap)> {
        self.nodes
            .iter()
            .filter(|n| ids.contains(&n.id))
            .map(|n| (n.id, (n.inferred.space.clone(), n.inferred.time.clone())))
            .collect()
    }

    /// ノードが描く前に解く解析（操作の申告）。
    pub fn node_needs(&self, id: NodeId) -> Option<&[Need]> {
        self.nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.needs.as_slice())
    }

    /// 見積もりの計算コストの合計。
    pub fn cost(&self) -> u64 {
        self.nodes
            .iter()
            .map(|n| n.inferred.cost)
            .fold(0, u64::saturating_add)
    }

    /// ノードのキー（`op::node_key`。キャッシュの指紋の静的な部分）。
    pub fn node_key(&self, id: NodeId) -> Option<Digest> {
        self.nodes.iter().find(|n| n.id == id).map(|n| n.key)
    }

    /// 計画に含まれるすべての入力スロット ID（昇順。部分計画の入力射影に使う）。
    pub fn input_ids(&self) -> Vec<InputId> {
        self.inputs.keys().copied().collect()
    }

    /// 計画に含まれるすべての合成 `Downscale` 継ぎ目ノードの ID（計画の順。レベル 0 は空）。
    pub fn seam_node_ids(&self) -> Vec<NodeId> {
        self.nodes
            .iter()
            .filter(|n| n.op.id() == preview::DOWNSCALE_ID)
            .map(|n| n.id)
            .collect()
    }

    /// 解像度のレベル（0 は等倍）。
    pub fn level(&self) -> u8 {
        self.level
    }

    /// ポートのレベル（入力は 0、ノードはそのノードのレベル）。
    pub(super) fn port_level(&self, r: &PortRef) -> Option<u8> {
        match r {
            PortRef::Input { .. } => Some(0),
            PortRef::Node { id } => self.nodes.iter().find(|n| n.id == *id).map(|n| n.level),
        }
    }

    /// 指定したノードの入力ポート（エディタの［自動］が入力 0 の指紋・前段をたどるのに使う）。
    pub fn node_inputs(&self, id: NodeId) -> Option<&[PortRef]> {
        self.nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.inputs.as_slice())
    }

    /// 指定したノードのプレビューレベル（0 は等倍、1〜MAX_LEVEL は縮小レベル）。
    pub fn node_level(&self, id: NodeId) -> Option<u8> {
        self.nodes.iter().find(|n| n.id == id).map(|n| n.level)
    }

    /// 指定したノードの操作 ID。
    pub fn node_op_id(&self, id: NodeId) -> Option<&'static str> {
        self.nodes.iter().find(|n| n.id == id).map(|n| n.op.id())
    }

    /// ノード i を描いたあとに落とす値の ID（最後の利用側の表。テストと、計画を作り直す実行器が照合する）。
    pub fn released_after(&self, index: usize) -> &[NodeId] {
        self.release.get(index).map_or(&[], Vec::as_slice)
    }

    /// 出力 `output` の時間の写像の連鎖（M13 段 4。エディタのハンドル・元への写像）：出力のポートから各ノードの入力 0 を
    /// 逆にたどり、文書の入力に着いたら、入力 → 出力の順に並べて返す（出力が入力そのものなら空）。外したノードの写像は
    /// `Identity`（計画の推論のまま）。出力がない・入力のないノードに着いた・ノードが見つからなければ None。
    pub fn time_chain(&self, output: OutputId) -> Option<Vec<TimeLink>> {
        let (_, mut at, _, _) = *self.outputs.iter().find(|o| o.0 == output)?;
        let mut links = Vec::new();
        // ノードの数より長くはたどらない（計画は閉路を持たないが、念のため）
        for _ in 0..=self.nodes.len() {
            let id = match at {
                PortRef::Input { .. } => {
                    links.reverse();
                    return Some(links);
                }
                PortRef::Node { id } => id,
            };
            let node = self.nodes.iter().find(|n| n.id == id)?;
            let from = *node.inputs.first()?;
            let input = match from {
                PortRef::Input { id } => *self.inputs.get(&id)?,
                PortRef::Node { id } => self.nodes.iter().find(|n| n.id == id)?.inferred.shape,
            };
            links.push(TimeLink {
                node: node.id,
                op: node.op.id().to_string(),
                enabled: node.enabled,
                time: node.inferred.time.clone(),
                input,
                output: node.inferred.shape,
            });
            at = from;
        }
        None
    }

    /// 出力 `output` の空間の写像の連鎖（M19 段 7。比較ビューポート写像・WB スポイトの逆写像）：出力のポートから各ノードの
    /// 入力 0 を逆にたどり、文書の入力に着いたら入力 → 出力の順に並べて返す（出力が入力そのものなら空）。外したノードの写像は
    /// `Identity`。出力がない・入力のないノードに着いた・ノードが見つからなければ None。
    pub fn space_chain(&self, output: OutputId) -> Option<Vec<SpaceLink>> {
        self.space_chain_inner(output, false)
    }

    /// 出力 `output` のメインチェーンの空間の写像の連鎖（M22 段 3。レイヤー展開文書の座標逆写像・比較写像・選択範囲適用）：
    /// [`Plan::space_chain`] と同じく出力のポートから各ノードの入力 0 を逆にたどるが、0 入力の `image.blank`
    /// （レイヤー文書のキャンバス下地）に到達したときも、そのノードをキャンバス起点（`links` 外）として終端し
    /// 起点側 → 出力側の連鎖を返す。出力がない・`image.blank` 以外の 0 入力ノードに着いた・ノードが見つからなければ None。
    pub fn spine_space_chain(&self, output: OutputId) -> Option<Vec<SpaceLink>> {
        self.space_chain_inner(output, true)
    }

    /// 出力 `output` のメインチェーン（入力 0 連鎖、`image.blank` 下地起点を含む）上に、
    /// 座標系・素材設定を非可逆にリセットする有効な操作（`SpaceMap::Reset`）が 1 つでも含まれるか（M24 段 4）。
    /// レイヤーブランチ内（`inputs[1]` 側）の `SpaceMap::Reset` はメインチェーン合流 `layer.blend`（`SpaceMap::Identity`）で
    /// 遮断されるため偽のまま保たれる。
    pub fn has_space_reset(&self, output: OutputId) -> bool {
        self.spine_space_chain(output).is_some_and(|links| {
            links
                .iter()
                .any(|l| l.enabled && matches!(l.space, SpaceMap::Reset))
        })
    }

    fn space_chain_inner(
        &self,
        output: OutputId,
        allow_blank_root: bool,
    ) -> Option<Vec<SpaceLink>> {
        let (_, mut at, _, _) = *self.outputs.iter().find(|o| o.0 == output)?;
        let mut links = Vec::new();
        for _ in 0..=self.nodes.len() {
            let id = match at {
                PortRef::Input { .. } => {
                    links.reverse();
                    return Some(links);
                }
                PortRef::Node { id } => id,
            };
            let node = self.nodes.iter().find(|n| n.id == id)?;
            let Some(&from) = node.inputs.first() else {
                if allow_blank_root && node.op.id() == "image.blank" {
                    links.reverse();
                    return Some(links);
                }
                return None;
            };
            let input = match from {
                PortRef::Input { id } => *self.inputs.get(&id)?,
                PortRef::Node { id } => self.nodes.iter().find(|n| n.id == id)?.inferred.shape,
            };
            links.push(SpaceLink {
                node: node.id,
                op: node.op.id().to_string(),
                enabled: node.enabled,
                space: node.inferred.space.clone(),
                input,
                output: node.inferred.shape,
            });
            at = from;
        }
        None
    }
}

/// 空間の写像の連鎖の 1 つ（[`Plan::space_chain`]）：ノードと、その入力 0 から出力への空間の写像。
#[derive(Debug, Clone, PartialEq)]
pub struct SpaceLink {
    pub node: NodeId,
    /// 操作の ID。
    pub op: String,
    pub enabled: bool,
    /// 入力 0 → 出力の空間の写像（外したノードは `Identity`）。
    pub space: SpaceMap,
    /// 入力 0 の形。
    pub input: Shape,
    /// 出力の形。
    pub output: Shape,
}

/// 時間の写像の連鎖の 1 つ（[`Plan::time_chain`]）：ノードと、その入力 0 から出力への時間の写像。
#[derive(Debug, Clone, PartialEq)]
pub struct TimeLink {
    pub node: NodeId,
    /// 操作の ID。
    pub op: String,
    pub enabled: bool,
    /// 入力 0 → 出力の時間の写像（外したノードは `Identity`）。
    pub time: TimeMap,
    /// 入力 0 の形。
    pub input: Shape,
    /// 出力の形。
    pub output: Shape,
}

/// 計画のノード列を決定的な深さ優先トポロジ順（後行順）へ正規化する（M20 段 4。docs/editing.md §20.4）。
///
/// - 各出力の参照ポートから始め、各ノードの依存ポート順（`inputs`・`need_ports`）に深さ優先で遡って後行順に並べる。
/// - 外部 JSON が幅優先順（全枝を先に並べて最後に `layer.blend` を並べる）であっても、各ブランチのノード列が合流ノードの
///   直前に連続配置されるため、`release_schedule` がブランチごとに中間ラスタを即座に解放し `estimate.peak` を $O(1)$ に抑える。
/// - 線形のチェーン・既に DFS 順の文書では元の並びと完全に一致する。出力から到達できないノードは末尾へ元の順で残す。
/// - 深いチェーン（上限 10,000 ノード）でもスタックあふれしないよう明示的な反復スタックで実装する。
fn dfs_order(
    nodes: Vec<Arc<PlannedNode>>,
    outputs: &[(OutputId, PortRef, Shape, Option<Quantize>)],
) -> Vec<Arc<PlannedNode>> {
    if nodes.len() <= 1 {
        return nodes;
    }
    let index_of: BTreeMap<NodeId, usize> =
        nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    // 0: 未訪問, 1: スタック上（展開中）, 2: 排出済み
    let mut state = vec![0u8; nodes.len()];
    let mut order: Vec<usize> = Vec::with_capacity(nodes.len());
    // (ノード配列添字, 次に辿る依存ポートの位置)
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for (_, from, _, _) in outputs {
        let PortRef::Node { id } = *from else {
            continue;
        };
        let Some(&root) = index_of.get(&id) else {
            continue;
        };
        if state[root] != 0 {
            continue;
        }
        state[root] = 1;
        stack.push((root, 0));
        while let Some((idx, dep_pos)) = stack.last_mut() {
            let cur = *idx;
            let n = &nodes[cur];
            let total_deps = n.inputs.len() + n.need_ports.len();
            if *dep_pos < total_deps {
                let port = if *dep_pos < n.inputs.len() {
                    n.inputs[*dep_pos]
                } else {
                    n.need_ports[*dep_pos - n.inputs.len()]
                };
                *dep_pos += 1;
                if let PortRef::Node { id: dep_id } = port
                    && let Some(&dep_idx) = index_of.get(&dep_id)
                    && state[dep_idx] == 0
                {
                    state[dep_idx] = 1;
                    stack.push((dep_idx, 0));
                }
            } else {
                state[cur] = 2;
                order.push(cur);
                stack.pop();
            }
        }
    }
    for (i, &s) in state.iter().enumerate() {
        if s == 0 {
            order.push(i);
        }
    }
    let mut slots: Vec<Option<Arc<PlannedNode>>> = nodes.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| slots[i].take()).collect()
}

/// 最後の利用側の表：ノード i を描いたあとに落としてよい値。出力が使う値は落とさない。どこからも使われない値は、
/// 描いた直後に落とす。入力（`PortRef::Input`）は呼び出し側が持つので数えない。
fn release_schedule(
    nodes: &[Arc<PlannedNode>],
    outputs: &[(OutputId, PortRef, Shape, Option<Quantize>)],
) -> Vec<Vec<NodeId>> {
    let mut last: BTreeMap<NodeId, usize> = BTreeMap::new();
    for (i, node) in nodes.iter().enumerate() {
        last.insert(node.id, i);
        if node.enabled {
            for r in node.inputs.iter().chain(&node.need_ports) {
                if let PortRef::Node { id } = r {
                    last.insert(*id, i);
                }
            }
        } else if let Some(PortRef::Node { id }) = node.inputs.first() {
            last.insert(*id, i);
        }
    }
    for (_, from, _, _) in outputs {
        if let PortRef::Node { id } = from {
            last.remove(id);
        }
    }
    let mut release = vec![Vec::new(); nodes.len()];
    for (id, i) in last {
        if let Some(slot) = release.get_mut(i) {
            slot.push(id);
        }
    }
    release
}

/// 描いた出力 1 つ。
#[derive(Debug, Clone)]
pub struct RenderedOutput {
    pub id: OutputId,
    pub value: Value,
    pub digest: Digest,
}

/// 描いた結果。
#[derive(Debug, Clone)]
pub struct Rendered {
    pub outputs: Vec<RenderedOutput>,
    pub warnings: Vec<Issue>,
}

fn lookup<T: Clone>(
    refs: &BTreeMap<NodeId, T>,
    inputs: &BTreeMap<InputId, T>,
    r: &PortRef,
) -> Option<T> {
    match r {
        PortRef::Input { id } => inputs.get(id).cloned(),
        PortRef::Node { id } => refs.get(id).cloned(),
    }
}

fn bad_input(message: impl Into<String>) -> EngineError {
    EngineError::Invalid(Issues::one(Issue::error(IssueCode::BadInput, message)))
}

impl Engine {
    /// すべての操作を登録したエンジン。
    pub fn new() -> Result<Self, EngineError> {
        Self::with_limits(Limits::default())
    }

    /// 上限を指定したエンジン。`with_registries` の確認に加えて、今のバージョンの操作が申告する解析が、どれもその解析の
    /// 今のバージョンであることを確認する（`check_current_needs`）。
    pub fn with_limits(limits: Limits) -> Result<Self, EngineError> {
        let registry = crate::ops::registry().map_err(EngineError::Internal)?;
        let analyses = crate::analysis::registry().map_err(EngineError::Internal)?;
        check_current_needs(&registry, &analyses).map_err(EngineError::Internal)?;
        Self::with_registries(registry, analyses, limits)
    }

    /// 登録表を指定したエンジン（バージョンの契約のテストで、試験用の操作を入れるときに使う）。解析はすべてのもの。
    /// 操作の申告は確認しない（計画を作るときに、申告した解析が登録されているかを確認する）。
    pub fn with_registry(registry: Registry, limits: Limits) -> Self {
        Self {
            registry,
            analyses: crate::analysis::registry().unwrap_or_default(),
            limits,
            token: next_engine_token(),
        }
    }

    /// 操作と解析の登録表を指定したエンジン。操作が申告しうる解析（`Op::NEEDS`）がすべて登録されていること
    /// （旧バージョンの操作が使う旧バージョンの解析を含む）を確認する。今のバージョンの操作が解析の今のバージョンを申告しているか
    /// （`check_current_needs`）は確認しない（試験用の登録表は、申告の誤りを試すために旧バージョンを申告する操作を入れる）。
    pub fn with_registries(
        registry: Registry,
        analyses: AnalysisRegistry,
        limits: Limits,
    ) -> Result<Self, EngineError> {
        check_needs(&registry, &analyses).map_err(EngineError::Internal)?;
        Ok(Self {
            registry,
            analyses,
            limits,
            token: next_engine_token(),
        })
    }

    /// 登録表。
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// 解析の登録表。
    pub fn analyses(&self) -> &AnalysisRegistry {
        &self.analyses
    }

    /// 解析のカタログ（今のバージョンで、内部用でないもの）。
    pub fn analysis_catalog(&self) -> Vec<AnalysisDescriptor> {
        self.analyses.catalog()
    }

    /// 解析する（型付き）。`analyze_dyn` と同じ経路で確認する：引数を正規の形にして記述の範囲を確認し（範囲の外・
    /// 読めない引数は `Invalid`）、受け付けない種類は `Invalid`、上限を超える値・結果は解く前に `Limit`。解くのは
    /// 正規の形から読み直した引数（`analyze_dyn`・操作の申告と同じ値）。
    pub fn analyze<A: Analysis>(
        &self,
        v: &Value,
        p: &A::Params,
        mon: &dyn Monitor,
    ) -> Result<A::Output, EngineError> {
        let raw = crate::analysis::params_json(p).map_err(EngineError::Invalid)?;
        let params = self.prepare(&crate::analysis::erased::<A>(), &raw, v)?;
        let p = crate::analysis::typed_params::<A>(&params).map_err(EngineError::Invalid)?;
        A::run(
            &p,
            v,
            &AnalyzeCx {
                mon,
                limits: &self.limits,
            },
        )
    }

    /// 解析する（ID・バージョン・引数の JSON から。kura-core のジョブ・ゴールデン・devtools）。結果は正規の形。
    pub fn analyze_dyn(
        &self,
        req: &AnalysisRequest,
        v: &Value,
        mon: &dyn Monitor,
    ) -> Result<Analyzed, EngineError> {
        let a = self
            .analyses
            .resolve(&req.id, req.v)
            .map_err(|i| EngineError::Invalid(Issues::one(i)))?;
        let params = self.prepare(a.as_ref(), &req.params, v)?;
        let cx = AnalyzeCx {
            mon,
            limits: &self.limits,
        };
        let out = a.run_any(&params, v, &cx)?;
        let output = a.encode_any(&out)?;
        if output.len() as u64 > self.limits.max_value_bytes {
            return Err(EngineError::Limit(format!(
                "{} の結果が大きすぎます",
                a.id()
            )));
        }
        Ok(Analyzed {
            id: a.id(),
            version: a.version(),
            params,
            encoding: a.encoding(),
            output,
        })
    }

    /// 1 つの値に複数の解析（取り込みのあとのジョブ）。要求ごとの結果を要求の順に返す（1 つの失敗はほかに効かない）。
    /// 進捗は済んだ要求の数。中止したら、残りの要求は `Canceled`。
    pub fn analyze_many(
        &self,
        v: &Value,
        reqs: &[AnalysisRequest],
        mon: &dyn Monitor,
    ) -> Vec<Result<Analyzed, EngineError>> {
        let total = reqs.len() as u64;
        let mut out = Vec::with_capacity(reqs.len());
        for (i, req) in reqs.iter().enumerate() {
            let r = if mon.canceled() {
                Err(EngineError::Canceled)
            } else {
                self.analyze_dyn(req, v, mon)
            };
            out.push(r);
            mon.progress(i as u64 + 1, total);
        }
        out
    }

    /// 解く前の確認（`analyze`・`analyze_dyn` が同じ順に通る）：引数を読んで正規の形にし（既定値・範囲・知らない
    /// 項目）、受け付ける種類か、値が上限に収まるか、結果が上限に収まる見込みかを見る。返すのは正規の引数。
    fn prepare(
        &self,
        a: &dyn DynAnalysis,
        raw: &serde_json::Value,
        v: &Value,
    ) -> Result<serde_json::Value, EngineError> {
        let params = a.check_params(raw).map_err(EngineError::Invalid)?;
        if !a.accepts().contains(&v.kind()) {
            return Err(bad_input(format!(
                "{} は {:?} を解析できません",
                a.id(),
                v.kind()
            )));
        }
        let shape = v.shape();
        self.limits.check(&shape).map_err(EngineError::Limit)?;
        let bytes = a
            .estimate(&params, &shape)
            .map_err(EngineError::Invalid)?
            .bytes;
        if bytes > self.limits.max_value_bytes {
            return Err(EngineError::Limit(format!(
                "{} の結果が上限を超える見込みです（{bytes} バイト）",
                a.id()
            )));
        }
        Ok(params)
    }

    /// 操作の申告（`Op::needs`）を確認する：`NEEDS` にあり、登録されていて、その入力の種類を受け付け、引数が正規の形で、
    /// 結果が上限に収まる見込みであること。
    fn plan_needs(
        &self,
        op: &dyn DynOp,
        params: &AnyParams,
        in_shapes: &[Shape],
    ) -> Result<Vec<Need>, Issues> {
        let needs = op.needs(params, in_shapes)?;
        for n in &needs {
            let bad = |code: IssueCode, why: &str| {
                Issues::one(Issue::error(
                    code,
                    format!(
                        "{} が申告した解析 {} v{} を解けません（{why}）",
                        op.id(),
                        n.id,
                        n.v
                    ),
                ))
            };
            if !op.static_needs().contains(&(n.id, n.v)) {
                return Err(bad(IssueCode::BadInput, "Op::NEEDS にありません"));
            }
            let Some(a) = self.analyses.get(n.id, n.v) else {
                return Err(bad(IssueCode::UnknownVersion, "登録されていません"));
            };
            let Some(shape) = in_shapes.get(n.input) else {
                return Err(bad(IssueCode::BadInput, "その番号の入力がありません"));
            };
            if !a.accepts().contains(&shape.kind()) {
                return Err(bad(IssueCode::BadInput, "その種類の値を受け付けません"));
            }
            if a.check_params(&n.params).ok().as_ref() != Some(&n.params) {
                return Err(bad(IssueCode::BadParams, "引数が正規の形ではありません"));
            }
            let estimate = a.estimate(&n.params, shape)?;
            if estimate.bytes > self.limits.max_value_bytes {
                return Err(bad(IssueCode::TooLarge, "結果が上限を超える見込みです"));
            }
        }
        Ok(needs)
    }

    /// 上限。
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// 文書を読む（スキーマの移行を含む）。未対応の操作・新しすぎるバージョン・移せないバージョンはここでエラーにする（E8）。
    pub fn load(&self, raw: &[u8]) -> Result<Graph, EngineError> {
        let g = doc::load(raw)?;
        let mut issues = Issues::none();
        for node in &g.nodes {
            if let Err(issue) = self.registry.resolve(&node.op, node.v, &node.params) {
                issues.push(issue.at(node.id));
            }
        }
        if issues.has_errors() {
            Err(EngineError::Invalid(issues))
        } else {
            Ok(g)
        }
    }

    /// 検証と推論をして計画にする。描かない。
    pub fn compile(
        &self,
        g: &Graph,
        input_shapes: &BTreeMap<InputId, Shape>,
    ) -> Result<Plan, Issues> {
        let structure = g.check_structure(self.limits.max_nodes);
        if structure.has_errors() {
            return Err(structure);
        }
        let inputs = self.plan_inputs(&g.inputs, input_shapes)?;
        let cx = InferCx {
            limits: &self.limits,
        };
        let mut shapes: BTreeMap<NodeId, Shape> = BTreeMap::new();
        let mut nodes = Vec::with_capacity(g.nodes.len());
        for node in &g.nodes {
            let (op, params, key) = self.resolve_node(node, None)?;
            let in_shapes = node_in_shapes(node.id, &node.inputs, &shapes, &inputs)?;
            let (lifted, inferred) =
                self.infer_node(node.id, op.as_ref(), params.as_ref(), &in_shapes, &cx)?;
            let planned = self.finish_node(
                NodeParts::of(node, op, params, key),
                lifted,
                inferred,
                &in_shapes,
            )?;
            shapes.insert(node.id, planned.inferred.shape);
            nodes.push(Arc::new(planned));
        }
        let outputs = plan_outputs(&g.outputs, &shapes, &inputs)?;
        let nodes = dfs_order(nodes, &outputs);
        let release = release_schedule(&nodes, &outputs);
        Ok(Plan {
            rules: g.rules,
            inputs,
            input_files: input_files_of(&g.inputs),
            nodes,
            outputs,
            primary: primary_input(&g.inputs),
            release,
            level: 0,
            engine: self.token,
            source: None,
            working_color_space: g.working_color_space,
        })
    }

    /// 文書の入力の形を確認する（ある・上限に収まる。compile の最初の段）。
    fn plan_inputs(
        &self,
        slots: &[InputSlot],
        input_shapes: &BTreeMap<InputId, Shape>,
    ) -> Result<BTreeMap<InputId, Shape>, Issues> {
        let mut inputs = BTreeMap::new();
        for slot in slots {
            let Some(shape) = input_shapes.get(&slot.id) else {
                return Err(Issues::one(Issue::error(
                    IssueCode::BadInput,
                    format!("入力 {} がありません", slot.id.0),
                )));
            };
            if let Err(why) = self.limits.check(shape) {
                return Err(Issues::one(Issue::error(IssueCode::TooLarge, why)));
            }
            inputs.insert(slot.id, *shape);
        }
        Ok(inputs)
    }

    /// ノードの（操作, バージョン, 引数）を実装に結び付けて引数を読み、ノードのキーを求める（compile のノードの 1 段目）。`key` が
    /// あればそれをキーにする（セッションが同じ式で求めたもの。引数の指紋を求め直さない）。
    fn resolve_node(&self, node: &doc::Node, key: Option<Digest>) -> Result<ResolvedNode, Issues> {
        let at = |i: Issues| i.at(node.id);
        // 引数は resolve の中で正規の JSON に往復させてある（migrate にも往復させたものが渡る）
        let (op, raw, migrated) = match self.registry.resolve(&node.op, node.v, &node.params) {
            Ok(Resolved::Direct(op, params)) => (op, params, false),
            Ok(Resolved::Migrated(op, params)) => (op, params, true),
            Err(issue) => return Err(Issues::one(issue.at(node.id))),
        };
        let key = match key {
            Some(key) => key,
            None => {
                // ノードのキーは、文書に書いた（操作, バージョン, 引数の正規の形）から作る（セッションが同じ式で求める）。移したバージョンは
                // 移す前の引数で数える。追記だけの配列の名前は、解決した実装の引数の記述で決める
                let doc_params = if migrated {
                    crate::op::canonical_params(&node.params)
                        .map_err(|i| Issues::one(i.at(node.id)))?
                } else {
                    raw.clone()
                };
                let params_fp =
                    crate::op::params_digest(&op.schema(), &doc_params).map_err(|e| {
                        Issues::one(Issue::error(IssueCode::BadParams, e.to_string()).at(node.id))
                    })?;
                crate::op::node_key(&node.op, node.v, &params_fp, node.seed, node.enabled)
            }
        };
        let params: Arc<AnyParams> = Arc::from(op.parse(&raw).map_err(at)?);
        Ok((op, params, key))
    }

    /// 形を推論する（compile のノードの 2 段目。フレームの列への持ち上げを含む）。返すのは持ち上げたかと、操作の推論
    /// （外したノードの扱いの前）。
    fn infer_node(
        &self,
        id: NodeId,
        op: &dyn DynOp,
        params: &AnyParams,
        in_shapes: &[Shape],
        cx: &InferCx<'_>,
    ) -> Result<(bool, Inferred), Issues> {
        let at = |i: Issues| i.at(id);
        let one = |code: IssueCode, msg: &str| Issues::one(Issue::error(code, msg).at(id));
        let sig = op.signature();
        let lifted = sig.lift == Lift::PerFrame
            && in_shapes
                .first()
                .is_some_and(|s| s.kind() == ValueKind::Frames);
        if !lifted {
            return Ok((false, op.infer(params, in_shapes, cx).map_err(at)?));
        }
        // キャンバスいっぱいのフレームの列だけ、各フレームに適用する（トリムしたフレームはキャンバスの座標の扱いが決まっていない）
        let Some(frame) = in_shapes[0].frame_image() else {
            return Err(one(
                IssueCode::BadInput,
                "トリムしたフレームの列には、この操作を適用できません",
            ));
        };
        let mut frame_inputs = in_shapes.to_vec();
        frame_inputs[0] = frame;
        let inner = op.infer(params, &frame_inputs, cx).map_err(at)?;
        let (
            Shape::Image { w, h, fmt },
            Shape::Frames { count, .. },
            Shape::Image { w: fw, h: fh, .. },
        ) = (inner.shape, in_shapes[0], frame)
        else {
            return Err(one(
                IssueCode::BadInput,
                "フレームの列に適用できない操作です",
            ));
        };
        // 出力の大きさが内容で決まる操作は、フレームごとに大きさが変わりうるので持ち上げない。
        // 判定は「入力の大きさを決めた形（上限の値）で推論し直しても、出力に AtMost が残るか」で行う
        // （軸ごとに比べると、軸を入れ替える回転や、もう一方の軸で決まる自動の軸を誤って拒否するため）
        let content_dependent = if fw.exact().is_some() && fh.exact().is_some() {
            w.exact().is_none() || h.exact().is_none()
        } else {
            let mut fixed = frame_inputs.clone();
            if let Shape::Image { fmt: ffmt, .. } = frame {
                fixed[0] = Shape::Image {
                    w: Dim::Exact(fw.max()),
                    h: Dim::Exact(fh.max()),
                    fmt: ffmt,
                };
            }
            match op.infer(params, &fixed, cx) {
                Ok(again) => match again.shape {
                    Shape::Image { w, h, .. } => w.exact().is_none() || h.exact().is_none(),
                    _ => true,
                },
                // 上限の大きさでは拒否される操作は、実行で各フレームの大きさがそろうかを確認する
                Err(_) => false,
            }
        };
        if content_dependent {
            return Err(one(
                IssueCode::BadInput,
                "出力の大きさが内容で決まる操作は、フレームの列に適用できません",
            ));
        }
        Ok((
            true,
            Inferred {
                shape: Shape::Frames {
                    count,
                    w,
                    h,
                    fmt,
                    full: Fullness::Full,
                },
                cost: inner.cost.saturating_mul(count.max()),
                ..inner
            },
        ))
    }

    /// 外したノードの形・上限・申告した解析を済ませて、計画のノードにする（compile のノードの 3 段目）。
    fn finish_node(
        &self,
        parts: NodeParts,
        lifted: bool,
        inferred: Inferred,
        in_shapes: &[Shape],
    ) -> Result<PlannedNode, Issues> {
        self.finish_node_with_need_shapes(parts, lifted, inferred, in_shapes, in_shapes)
    }

    /// `finish_node` の本体（`need_shapes` は解析を申告する先の形：等倍では `in_shapes`、プレビューレベルの
    /// `ScaledFullAnalysis` では等倍の入力の形）。
    fn finish_node_with_need_shapes(
        &self,
        parts: NodeParts,
        lifted: bool,
        inferred: Inferred,
        in_shapes: &[Shape],
        need_shapes: &[Shape],
    ) -> Result<PlannedNode, Issues> {
        let id = parts.id;
        let one = |code: IssueCode, msg: &str| Issues::one(Issue::error(code, msg).at(id));
        let inferred = if parts.enabled {
            inferred
        } else {
            // 外したノードは入力 0 をそのまま通す。種類が変わる操作は外せない
            let Some(first) = in_shapes.first() else {
                return Err(one(IssueCode::BadInput, "入力のない操作は外せません"));
            };
            if first.kind() != inferred.shape.kind() {
                return Err(one(IssueCode::BadInput, "値の種類が変わる操作は外せません"));
            }
            Inferred {
                shape: *first,
                space: SpaceMap::Identity,
                time: TimeMap::Identity,
                cost: 0,
            }
        };
        if let Err(why) = self.limits.check(&inferred.shape) {
            return Err(Issues::one(Issue::error(IssueCode::TooLarge, why).at(id)));
        }
        // 申告した解析（外したノードは描かないので解かない。持ち上げる操作は申告できない）
        let needs = if parts.enabled && !lifted {
            self.plan_needs(parts.op.as_ref(), parts.params.as_ref(), need_shapes)
                .map_err(|i| i.at(id))?
        } else {
            Vec::new()
        };
        let mut need_ports = Vec::with_capacity(needs.len());
        for need in &needs {
            let Some(&port) = parts.inputs.get(need.input) else {
                return Err(one(IssueCode::BadInput, "解析する入力のポートがありません"));
            };
            need_ports.push(port);
        }
        Ok(PlannedNode {
            needs,
            need_ports,
            level: 0,
            id,
            op: parts.op,
            params: parts.params,
            key: parts.key,
            inputs: parts.inputs,
            seed: parts.seed,
            enabled: parts.enabled,
            lifted,
            inferred,
        })
    }

    /// 計画を入力に適用して描く。入力の値は計画の形と上限に照合してから使う。操作が申告した解析は、各ノードを描く前に解く。
    /// 保存・一括の経路で、縮小のレベルの計画は拒否する。
    pub fn render(
        &self,
        plan: &Plan,
        inputs: &BTreeMap<InputId, InputValue>,
        mon: &dyn Monitor,
    ) -> Result<Rendered, EngineError> {
        self.render_with_solver(plan, inputs, mon, &Solve)
    }

    /// 描く（申告された解析を `solver` で解く。テストの記録と差し替えに使う。キャッシュは `render_cached` の経路で引く）。
    /// 縮小のレベルの計画（`plan_level`）は拒否する（`Unsupported`。レベルの値は保存・一括に使わない）。
    pub fn render_with_solver(
        &self,
        plan: &Plan,
        inputs: &BTreeMap<InputId, InputValue>,
        mon: &dyn Monitor,
        solver: &dyn Solver,
    ) -> Result<Rendered, EngineError> {
        // 縮小のレベルの値は近似なので、保存・一括（この経路）には使わない（render_cached・render_area で描く）
        if plan.level != 0 {
            return Err(EngineError::Unsupported(
                "縮小のレベルの計画は保存・一括に使えません（等倍の計画で描きます）".into(),
            ));
        }
        if inputs.len() != plan.inputs.len() {
            return Err(bad_input("入力の数が計画と違います"));
        }
        self.check_inputs(plan, |id| inputs.get(&id).map(|v| &v.value))?;
        let source = plan
            .primary
            .and_then(|id| inputs.get(&id))
            .map(|v| v.source)
            .unwrap_or_default();
        let (input_values, mut warnings) = prepare_inputs_direct(plan, inputs, mon)?;
        let mut values: BTreeMap<NodeId, Value> = BTreeMap::new();
        let mut progress = Progress::start(plan, mon);
        for (i, node) in plan.nodes.iter().enumerate() {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let (out, node_warnings) = if node.enabled {
                let ins = node_inputs(node, &values, &input_values)?;
                let need_vals = node_need_values(node, &values, &input_values);
                let run = self.run_node(
                    plan,
                    node,
                    &ins,
                    &need_vals,
                    &source,
                    mon,
                    &mut |_k, need, v, a, acx| {
                        let v = v.ok_or_else(|| {
                            EngineError::Internal("解析する入力の値がありません".into())
                        })?;
                        solver.solve(node.id, need, v, a, acx)
                    },
                )?;
                // 非キャッシュの保存・一括経路では OpState を一切保持せず即座に解放する（M24 段 3）
                drop(run.state);
                let mut all = run.apply_warnings;
                all.extend(run.map_warnings);
                (run.value, all)
            } else {
                (pass_through_port(node, &values, &input_values)?, Vec::new())
            };
            check_node_shape(node, &out)?;
            push_warnings(&mut warnings, node.id, node_warnings);
            values.insert(node.id, out);
            for id in plan.released_after(i) {
                values.remove(id);
            }
            progress.node_done(node);
        }
        let outputs = plan
            .outputs
            .iter()
            .map(|(id, from, _, quantize)| {
                let mut value = lookup(&values, &input_values, from)
                    .ok_or_else(|| EngineError::Internal("出力の値がありません".into()))?;
                if let (Some(q), Value::Audio(a)) = (quantize, &value) {
                    value = crate::audio::quantize(a, q, &source, None, mon)?;
                }
                let digest = value.digest()?;
                Ok(RenderedOutput {
                    id: *id,
                    value,
                    digest,
                })
            })
            .collect::<Result<Vec<_>, EngineError>>()?;
        Ok(Rendered { outputs, warnings })
    }

    /// 入力の値を計画に照合する：ある・形が計画の推論と合う・上限に収まる（数は呼び出し側が照合する）。
    fn check_inputs<'v>(
        &self,
        plan: &Plan,
        get: impl Fn(InputId) -> Option<&'v Value>,
    ) -> Result<(), EngineError> {
        for (id, shape) in &plan.inputs {
            let Some(v) = get(*id) else {
                return Err(bad_input(format!("入力 {} がありません", id.0)));
            };
            let actual = v.shape();
            if !shape.admits(&actual) {
                return Err(bad_input(format!("入力 {} の形が計画と違います", id.0)));
            }
            self.limits.check(&actual).map_err(EngineError::Limit)?;
        }
        Ok(())
    }

    /// 有効なノード 1 つを描く：申告した解析を `solve` で解いてコンテキストに入れ、操作を適用してメタデータを写像する。
    /// 操作が申告していない解析をその場で解いたら内部エラー。`render` と `render_cached` が同じ経路を通る。
    #[allow(clippy::too_many_arguments)]
    fn run_node(
        &self,
        plan: &Plan,
        node: &PlannedNode,
        ins: &[Value],
        need_vals: &[Option<Value>],
        source: &Digest,
        mon: &dyn Monitor,
        solve: &mut SolveFn<'_>,
    ) -> Result<NodeRun, EngineError> {
        // レベルの値は解析に使わない：縮小レベルのノードが解析を申告できるのは、全 need_ports が等倍（level 0）を指すときだけ
        if node.level != 0 && !node.needs.is_empty() {
            let all_full = node.need_ports.len() == node.needs.len()
                && node
                    .need_ports
                    .iter()
                    .all(|r| plan.port_level(r) == Some(0));
            if !all_full {
                return Err(EngineError::Internal(format!(
                    "{} が縮小のレベルの値に解析を適用しようとしました",
                    node.op.id()
                )));
            }
        }
        let mut cx = ApplyCx::new(mon, &self.limits, node_seed(node, source), plan.rules)
            .with_working_color_space(plan.working_color_space);
        // 申告した解析を先に解く（render_cached では、need_ports の等倍指紋 × ID × バージョン × 引数で引いたキャッシュから。
        // preload は Op::apply が実際に受け取る ins[need.input]（レベル k なら縮小レベルの値）に紐づけて登録する）
        for (k, need) in node.needs.iter().enumerate() {
            let a = self.solvable(need)?;
            let apply_v = ins
                .get(need.input)
                .ok_or_else(|| EngineError::Internal("解析する入力の値がありません".into()))?;
            let solve_v = need_vals.get(k).and_then(Option::as_ref);
            let acx = AnalyzeCx {
                mon,
                limits: &self.limits,
            };
            let out = solve(k, need, solve_v, a.as_ref(), &acx).map_err(|e| e.at(node.id))?;
            cx.preload(need, apply_v, out)?;
        }
        let (value, state, map_warnings) =
            apply_node(plan.rules, node, ins, &mut cx, &mut |refs, _, cx| {
                node.op.apply(node.params.as_ref(), refs, cx)
            })
            .map_err(|e| e.at(node.id))?;
        // 申告（needs）と、操作が実際に使った解析が食い違えば操作の不具合（キャッシュのキーが作れない）
        if cx.analyses_solved_in_place() != 0 {
            return Err(EngineError::Internal(format!(
                "{} が先に解いていない解析を使いました（needs と apply の食い違い）",
                node.op.id()
            )));
        }
        Ok(NodeRun {
            value,
            state,
            apply_warnings: cx.warnings,
            map_warnings,
        })
    }

    /// 申告した解析の実装（計画を作ったときに確認してある）。
    fn solvable(&self, need: &Need) -> Result<Arc<dyn DynAnalysis>, EngineError> {
        self.analyses.get(need.id, need.v).ok_or_else(|| {
            EngineError::Internal(format!("解析 {} v{} がありません", need.id, need.v))
        })
    }
}

/// 操作の呼び方（[`apply_node`] に渡す）：入力（持ち上げたときは入力 0 をそのフレームの画像にしたもの）と、持ち上げたときの
/// フレームの番号（持ち上げないなら None）を受けて操作を適用する。全体の描画は `Op::apply`、範囲の描画（area.rs）はフレームごとの
/// タイルと前の値で `Op::apply_region`。
type ApplyFn<'a> = dyn FnMut(&[&Value], Option<usize>, &mut ApplyCx<'_>) -> Result<crate::op::Applied, EngineError>
    + 'a;

/// [`apply_node`] の戻り値（出力値・任意の随伴状態・メタデータの写像の警告）。
type AppliedNode = (Value, Option<Arc<dyn OpState>>, Vec<Issue>);

/// ノード 1 つを実行し、メタデータを写像する（全体の描画と範囲の描画が同じ経路を通る：持ち上げ・写像方法の確認・メタデータの
/// 写像。操作の呼び方だけを `call` で替える）。返すのは値・随伴状態（持ち上げ時は `None`）・写像したときの警告。
fn apply_node(
    rules: u32,
    node: &PlannedNode,
    ins: &[Value],
    cx: &mut ApplyCx<'_>,
    call: &mut ApplyFn<'_>,
) -> Result<AppliedNode, EngineError> {
    let sig = node.op.signature();
    let refs: Vec<&Value> = ins.iter().collect();
    let (value, state, space, time) = if node.lifted {
        let Some(Value::Frames(frames)) = ins.first() else {
            return Err(EngineError::Internal(
                "持ち上げの入力がフレームの列ではありません".into(),
            ));
        };
        // 推論で「分からない」だった列は、実行のときにキャンバスいっぱいか確認する
        if !frames.is_full() {
            return Err(bad_input(
                "トリムしたフレームの列には、この操作を適用できません",
            ));
        }
        let mut out: Vec<(Raster, u32)> = Vec::with_capacity(frames.frames().len());
        let mut space = None;
        for (i, f) in frames.frames().iter().enumerate() {
            cx.check()?;
            // 各フレームは、フレームの列のメタデータを持った 1 枚の画像として適用する（単体の画像と同じ見え方にする）
            let single = Value::Image(Arc::new(Image {
                px: f.px.clone(),
                meta: frames.meta.clone(),
            }));
            let mut frame_refs = refs.clone();
            if let Some(first) = frame_refs.first_mut() {
                *first = &single;
            }
            let applied = call(&frame_refs, Some(i), cx)?;
            // 持ち上げ経路は差分追記の対象外のため、フレームごとの随伴状態は即解放する
            drop(applied.state);
            let Value::Image(img) = applied.value else {
                return Err(EngineError::Internal(
                    "持ち上げた操作が画像を返しませんでした".into(),
                ));
            };
            let actual = settle(
                node.op.id(),
                "space",
                &node.inferred.space,
                applied.space,
                &SpaceMap::Unknown,
            )?;
            // 結果は 1 つのキャンバスにそろう必要がある。フレームごとに大きさや写像方法が変わる操作は適用できない
            // （推論で大きさが決まらない入力では、描くまで分からない）
            match &space {
                None => space = Some(actual),
                Some(s) if *s == actual => {}
                Some(_) => {
                    return Err(bad_input(format!(
                        "{} の結果がフレームごとに違う形になるので、フレームの列には適用できません",
                        node.op.id()
                    )));
                }
            }
            if let Some((first, _)) = out.first()
                && (first.width() != img.px.width() || first.height() != img.px.height())
            {
                return Err(bad_input(format!(
                    "{} の結果がフレームごとに違う大きさになるので、フレームの列には適用できません",
                    node.op.id()
                )));
            }
            out.push((img.px.clone(), f.duration_ms));
        }
        let value = Value::Frames(Arc::new(Frames::full(
            out,
            frames.meta.clone(),
            frames.loop_count,
        )?));
        (
            value,
            None,
            space.unwrap_or(SpaceMap::Identity),
            node.inferred.time.clone(),
        )
    } else {
        let applied = call(&refs, None, cx)?;
        let space = settle(
            node.op.id(),
            "space",
            &node.inferred.space,
            applied.space,
            &SpaceMap::Unknown,
        )?;
        let time = settle(
            node.op.id(),
            "time",
            &node.inferred.time,
            applied.time,
            &TimeMap::Unknown,
        )?;
        (applied.value, applied.state, space, time)
    };
    if sig.meta == MetaAccess::Write {
        return Ok((value, state, Vec::new()));
    }
    match ins.first() {
        Some(input) => {
            let (mapped, warnings) = with_mapped_meta(rules, value, input, &space, &time)?;
            Ok((mapped, state, warnings))
        }
        None => Ok((value, state, Vec::new())),
    }
}

/// 持ち上げる操作に渡す形（入力 0 をフレームの画像の形にする。範囲の申告 `reach`・`param_change`・`effect` に渡す）。
fn op_shapes(node: &PlannedNode, in_shapes: &[Shape]) -> Vec<Shape> {
    let mut s = in_shapes.to_vec();
    if node.lifted
        && let Some(first) = s.first_mut()
        && let Some(frame) = first.frame_image()
    {
        *first = frame;
    }
    s
}

/// 実装に結び付けたノード（実装・読んだ引数・ノードのキー）。
type ResolvedNode = (Arc<dyn DynOp>, Arc<AnyParams>, Digest);

/// 計画の出力 1 つ（ID・読む値・形・量子化）。
type PlanOutput = (OutputId, PortRef, Shape, Option<Quantize>);

/// 計画のノードを作る材料（`compile` と `compile_snapshot` が同じ経路で作る）。
struct NodeParts {
    id: NodeId,
    op: Arc<dyn DynOp>,
    params: Arc<AnyParams>,
    key: Digest,
    inputs: Vec<PortRef>,
    seed: u64,
    enabled: bool,
}

impl NodeParts {
    fn of(node: &doc::Node, op: Arc<dyn DynOp>, params: Arc<AnyParams>, key: Digest) -> Self {
        Self {
            id: node.id,
            op,
            params,
            key,
            inputs: node.inputs.clone(),
            seed: node.seed,
            enabled: node.enabled,
        }
    }
}

/// ノードの入力の形（計画の順）。前にないノードを読めば `BadGraph`。
fn node_in_shapes(
    id: NodeId,
    refs: &[PortRef],
    shapes: &BTreeMap<NodeId, Shape>,
    inputs: &BTreeMap<InputId, Shape>,
) -> Result<Vec<Shape>, Issues> {
    refs.iter()
        .map(|r| lookup(shapes, inputs, r))
        .collect::<Option<_>>()
        .ok_or_else(|| {
            Issues::one(Issue::error(IssueCode::BadGraph, "入力の形が分かりません").at(id))
        })
}

/// 出力の形を引き、量子化を確認する（compile の最後の段）。量子化は音声の出力だけ、知っているバージョン・ビット数だけ。
fn plan_outputs(
    specs: &[OutputSpec],
    shapes: &BTreeMap<NodeId, Shape>,
    inputs: &BTreeMap<InputId, Shape>,
) -> Result<Vec<PlanOutput>, Issues> {
    let outputs = specs
        .iter()
        .map(|o| lookup(shapes, inputs, &o.from).map(|s| (o.id, o.from, s, o.quantize)))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| Issues::one(Issue::error(IssueCode::BadGraph, "出力の形が分かりません")))?;
    for (_, _, shape, q) in &outputs {
        let Some(q) = q else { continue };
        let bad = |code, m: &str| Issues::one(Issue::error(code, m));
        if q.v != QUANTIZE_VERSION {
            return Err(bad(
                IssueCode::UnknownVersion,
                "出力の量子化のバージョンは未対応です",
            ));
        }
        if !matches!(q.bits, 8 | 16 | 24) {
            return Err(bad(
                IssueCode::OutOfRange,
                "出力の量子化のビット数は 8・16・24 です",
            ));
        }
        if !matches!(shape, Shape::Audio { .. }) {
            return Err(bad(
                IssueCode::BadInput,
                "量子化できるのは音声の出力だけです",
            ));
        }
    }
    Ok(outputs)
}

/// 主の入力（乱数のシードの元）。
fn primary_input(slots: &[InputSlot]) -> Option<InputId> {
    slots
        .iter()
        .find(|i| i.role == InputRole::Primary)
        .map(|i| i.id)
}

fn input_files_of(slots: &[InputSlot]) -> BTreeMap<InputId, InputFileKey> {
    let mut map = BTreeMap::new();
    for slot in slots {
        match slot.role {
            InputRole::Primary => {
                map.insert(slot.id, InputFileKey::Primary);
            }
            InputRole::Fixed { hash } => {
                map.insert(slot.id, InputFileKey::Fixed(hash));
            }
            InputRole::Selection => {}
        }
    }
    map
}

/// 操作が申告しうる解析（`Op::NEEDS`）が、すべて登録されていること（旧バージョン・退役した操作が使う解析の旧バージョンも含む）。
fn check_needs(ops: &Registry, analyses: &AnalysisRegistry) -> Result<(), String> {
    for op in ops.all() {
        for (id, v) in op.static_needs() {
            if analyses.get(id, *v).is_none() {
                return Err(format!(
                    "{} v{} が申告する解析 {id} v{v} が登録されていません",
                    op.id(),
                    op.version()
                ));
            }
        }
    }
    Ok(())
}

/// 今のバージョンの操作が申告しうる解析（`Op::NEEDS`）が、どれもその解析の今のバージョンであること（旧バージョン・退役した操作は除く。
/// それらは申告した旧バージョンの解析で描き続ける）。申告される解析のバージョンを上げて旧バージョンを `legacy` に残したのに、操作のバージョンを
/// 上げずに旧バージョンを申告し続けると、カタログ・`analyze_dyn` の既定（今のバージョン）で表示する値と、操作が使う値が通知なしに
/// ずれる（§11.2・E26）。操作のバージョンを上げて、新しいバージョンで今のバージョンの解析を申告する（古いバージョンの操作は `legacy` に）。
fn check_current_needs(ops: &Registry, analyses: &AnalysisRegistry) -> Result<(), String> {
    for op in ops.current() {
        for (id, v) in op.static_needs() {
            match analyses.current_version(id) {
                Some(cur) if cur == *v => {}
                cur => {
                    let cur = cur.map_or_else(|| "なし".to_string(), |c| format!("v{c}"));
                    return Err(format!(
                        "今のバージョンの操作 {} v{} が申告する解析 {id} v{v} は、その解析の今のバージョン（{cur}）ではありません\
                         （解析のバージョンを上げたら、操作のバージョンも上げて今のバージョンを申告する）",
                        op.id(),
                        op.version()
                    ));
                }
            }
        }
    }
    Ok(())
}

/// 推論の写像方法と、実行が返した写像方法を合わせる（E9）。推論が Unknown なら実行の値が必要。
/// そうでなければ、実行の値は無いか推論と同じであること。
fn settle<T: Clone + PartialEq + std::fmt::Debug>(
    op: &str,
    what: &str,
    inferred: &T,
    applied: Option<T>,
    unknown: &T,
) -> Result<T, EngineError> {
    match applied {
        None if inferred == unknown => Err(EngineError::Internal(format!(
            "{op} が実際の {what} を返しませんでした"
        ))),
        None => Ok(inferred.clone()),
        Some(actual) if inferred == unknown || actual == *inferred => Ok(actual),
        Some(actual) => Err(EngineError::Internal(format!(
            "{op} の {what} が推論と違います（推論 {inferred:?}、実際 {actual:?}）"
        ))),
    }
}

fn image_meta_and_size(v: &Value) -> Option<(&crate::value::ImageMeta, Size)> {
    match v {
        Value::Image(img) => Some((
            &img.meta,
            Size {
                w: img.px.width(),
                h: img.px.height(),
            },
        )),
        Value::Frames(fr) => Some((&fr.meta, fr.canvas())),
        Value::Audio(_) | Value::Font(_) | Value::Lut(_) => None,
    }
}

/// 入力 0 のメタデータを、文書の規則のバージョンの写像方法で写像して出力に付ける（バージョンの選び方は `mapping::map_*_for`）。
fn with_mapped_meta(
    rules: u32,
    out: Value,
    input: &Value,
    space: &SpaceMap,
    time: &TimeMap,
) -> Result<(Value, Vec<Issue>), EngineError> {
    Ok(match (out, image_meta_and_size(input), input) {
        (Value::Image(img), Some((meta, size)), _) => {
            let (meta, warnings) = map_image_meta_for(rules, meta, size, space)?;
            let mut img = Arc::unwrap_or_clone(img);
            img.meta = meta;
            (Value::Image(Arc::new(img)), warnings)
        }
        (Value::Frames(fr), Some((meta, size)), _) => {
            let (meta, warnings) = map_image_meta_for(rules, meta, size, space)?;
            let mut fr = Arc::unwrap_or_clone(fr);
            fr.meta = meta;
            (Value::Frames(Arc::new(fr)), warnings)
        }
        (Value::Audio(a), _, Value::Audio(src)) => {
            let (meta, warnings) = map_audio_meta_for(rules, &src.meta, time, a.frames() as u64)?;
            let mut a = Arc::unwrap_or_clone(a);
            a.meta = meta;
            (Value::Audio(Arc::new(a)), warnings)
        }
        (other, _, _) => (other, Vec::new()),
    })
}

/// 申告した解析を解く API（`render` は `Solver`、`render_cached` はキャッシュ。`Option<&Value>` はキャッシュヒット・
/// `!verify` の高速パスで等倍の上流値を作らないとき None になる）。
type SolveFn<'a> = dyn FnMut(
        usize,
        &Need,
        Option<&Value>,
        &dyn DynAnalysis,
        &AnalyzeCx<'_>,
    ) -> Result<AnyOutput, EngineError>
    + 'a;

/// 有効なノード 1 つを描いた結果。警告は、操作の警告とメタデータを写像したときの警告を分けて持つ（並びは操作 → 写像）。
struct NodeRun {
    value: Value,
    state: Option<Arc<dyn OpState>>,
    apply_warnings: Vec<Issue>,
    map_warnings: Vec<Issue>,
}

/// ノードの操作に渡すシード（ノードのシード・元のハッシュ・操作の ID から。§8.2）。
fn node_seed(node: &PlannedNode, source: &Digest) -> u64 {
    determinism::seed(node.seed, &source.0, node.op.id())
}

/// ノードの入力の値（計画の順）。
fn node_inputs(
    node: &PlannedNode,
    values: &BTreeMap<NodeId, Value>,
    inputs: &BTreeMap<InputId, Value>,
) -> Result<Vec<Value>, EngineError> {
    node.inputs
        .iter()
        .map(|r| lookup(values, inputs, r))
        .collect::<Option<_>>()
        .ok_or_else(|| EngineError::Internal("入力の値がありません".into()))
}

/// 申告した解析の入力ポートの値（キャッシュにヒットした高速パスで上流を省いたポートは None）。
fn node_need_values(
    node: &PlannedNode,
    values: &BTreeMap<NodeId, Value>,
    inputs: &BTreeMap<InputId, Value>,
) -> Vec<Option<Value>> {
    node.need_ports
        .iter()
        .map(|r| lookup(values, inputs, r))
        .collect()
}

/// 外したノードは入力 0 だけをそのまま通す（2 つ目以降の入力ブランチは参照しない。M20 段 1）。
fn pass_through_port(
    node: &PlannedNode,
    values: &BTreeMap<NodeId, Value>,
    inputs: &BTreeMap<InputId, Value>,
) -> Result<Value, EngineError> {
    let first = node
        .inputs
        .first()
        .ok_or_else(|| EngineError::Internal("外したノードに入力がありません".into()))?;
    lookup(values, inputs, first)
        .ok_or_else(|| EngineError::Internal("入力の値がありません".into()))
}

/// ノードの出力の形が推論と合うか（E9。合わなければ操作の不具合）。
fn check_node_shape(node: &PlannedNode, out: &Value) -> Result<(), EngineError> {
    if node.inferred.shape.admits(&out.shape()) {
        Ok(())
    } else {
        Err(EngineError::Internal(format!(
            "{} の出力の形が推論と違います（推論 {:?}、実際 {:?}）",
            node.op.id(),
            node.inferred.shape,
            out.shape()
        )))
    }
}

/// 入力境界の作業色空間変換（キャッシュなし：`render` の経路。M20 段 6）。
fn prepare_inputs_direct(
    plan: &Plan,
    inputs: &BTreeMap<InputId, InputValue>,
    mon: &dyn Monitor,
) -> Result<(BTreeMap<InputId, Value>, Vec<Issue>), EngineError> {
    let Some(ws) = plan.working_color_space else {
        return Ok((
            inputs.iter().map(|(k, v)| (*k, v.value.clone())).collect(),
            Vec::new(),
        ));
    };
    let target = ColorSpace::from(ws);
    let mut out = BTreeMap::new();
    let mut warnings = Vec::new();
    for (id, iv) in inputs {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let (v, warn) = color::convert_value(&iv.value, target, true, mon)?;
        if let Some(w) = warn
            && !warnings.contains(&w)
        {
            warnings.push(w);
        }
        out.insert(*id, v);
    }
    Ok((out, warnings))
}

/// 入力境界の作業色空間変換（`NodeCache` 利用：`render_cached`・`render_area` の経路。M20 段 6）。
/// 変換が必要な入力は派生指紋で `NodeCache` から引き、未キャッシュかつ `needed` に含まれない入力の画素変換は省く
/// （ただし変換不能 ICC の警告判定は O(1) で全入力に対して行い、`render` と警告をそろえる）。
pub(super) fn prepare_inputs_cached(
    plan: &Plan,
    inputs: &BTreeMap<InputId, Value>,
    input_fps: &BTreeMap<InputId, cache::Fingerprint>,
    needed: Option<&BTreeSet<InputId>>,
    cache: &mut cache::NodeCache,
    mon: &dyn Monitor,
) -> Result<(BTreeMap<InputId, Value>, Vec<Issue>), EngineError> {
    let Some(ws) = plan.working_color_space else {
        return Ok((inputs.clone(), Vec::new()));
    };
    let target = ColorSpace::from(ws);
    let mut out = BTreeMap::new();
    let mut warnings = Vec::new();
    for (id, raw) in inputs {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let conv = color::plan_value_conversion(raw, target, true);
        match conv {
            ConversionPlan::Identity => {
                out.insert(*id, raw.clone());
            }
            ConversionPlan::Unconvertible(w) => {
                if !warnings.contains(&w) {
                    warnings.push(w);
                }
                out.insert(*id, raw.clone());
            }
            other => {
                let eff_fp = input_fps.get(id).copied();
                if let Some(fp) = eff_fp
                    && let Some(hit) = cache.get_value_silent(&fp)
                {
                    out.insert(*id, hit);
                    continue;
                }
                if needed.is_some_and(|set| !set.contains(id)) {
                    continue;
                }
                let (v, warn) = color::apply_plan(raw, other, None, mon)?;
                if let Some(w) = warn {
                    if !warnings.contains(&w) {
                        warnings.push(w);
                    }
                    out.insert(*id, v);
                } else {
                    if let Some(fp) = eff_fp {
                        cache.insert_input_converted(fp, v.clone());
                    }
                    out.insert(*id, v);
                }
            }
        }
    }
    Ok((out, warnings))
}

/// ノードの警告を、ノードを付けて足す。持ち上げた操作はフレームごとに同じ警告を出すので、ノードごとに同じものは
/// 1 つにする（出た順は保つ）。
fn push_warnings(warnings: &mut Vec<Issue>, node: NodeId, node_warnings: Vec<Issue>) {
    for w in node_warnings {
        let w = w.at(node);
        if !warnings.contains(&w) {
            warnings.push(w);
        }
    }
}

/// 進捗：推論の計算コスト（`Inferred::cost`）の累積を、計画の計算コストの合計に対して出す（単調に増え、最後は合計）。
struct Progress<'a> {
    mon: &'a dyn Monitor,
    done: u64,
    total: u64,
}

impl<'a> Progress<'a> {
    fn start(plan: &Plan, mon: &'a dyn Monitor) -> Self {
        let total = plan.cost();
        mon.progress(0, total);
        Self {
            mon,
            done: 0,
            total,
        }
    }

    fn node_done(&mut self, node: &PlannedNode) {
        self.done = self.done.saturating_add(node.inferred.cost).min(self.total);
        self.mon.progress(self.done, self.total);
    }
}

/// 形の推論の段階で `Dim` が決まっているかを確認する補助。
pub fn exact_size(w: Dim, h: Dim) -> Option<Size> {
    Some(Size {
        w: u32::try_from(w.exact()?).ok()?,
        h: u32::try_from(h.exact()?).ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::audio::loudness_gating::LoudnessGating;
    use crate::analysis::image::opaque_bounds::{
        OpaqueBounds, OpaqueBoundsOutput, OpaqueBoundsParams,
    };
    use crate::analysis::{AnalysisExample, Estimate};
    use crate::op::Numeric;

    /// 試験用：`image.opaque_bounds` のバージョンを上げたもの（docs の手順で解析のバージョンを上げた形。値は v1 と同じでよい。
    /// バージョンの検査だけに使う）。
    struct OpaqueBoundsV2;

    impl Analysis for OpaqueBoundsV2 {
        const ID: &'static str = OpaqueBounds::ID;
        const VERSION: u16 = 2;
        const ACCEPTS: &'static [ValueKind] = OpaqueBounds::ACCEPTS;
        const NUMERIC: Numeric = OpaqueBounds::NUMERIC;
        type Params = OpaqueBoundsParams;
        type Output = OpaqueBoundsOutput;

        fn run(
            p: &OpaqueBoundsParams,
            v: &Value,
            cx: &AnalyzeCx<'_>,
        ) -> Result<OpaqueBoundsOutput, EngineError> {
            OpaqueBounds::run(p, v, cx)
        }

        fn examples() -> Vec<AnalysisExample<OpaqueBoundsParams>> {
            OpaqueBounds::examples()
        }

        fn estimate(p: &OpaqueBoundsParams, input: &Shape) -> Estimate {
            OpaqueBounds::estimate(p, input)
        }
    }

    /// 今のバージョンの操作は、申告する解析の今のバージョンを指す（検証で、opaque_bounds のバージョンを上げて v1 を legacy に残すと、
    /// 今のバージョンの image.trim_alpha v1 が旧バージョンで切り続け、表示（v2）とずれても、どのテストも落ちなかった）。
    #[test]
    fn current_ops_declare_the_current_analyses() {
        let ops = crate::ops::registry().unwrap();
        let analyses = crate::analysis::registry().unwrap();
        check_needs(&ops, &analyses).unwrap();
        check_current_needs(&ops, &analyses).unwrap();
        assert!(Engine::new().is_ok());
        // 申告している今のバージョンの操作がある（検査が空回りしていない）
        assert!(
            ops.current()
                .iter()
                .any(|o| o.static_needs().contains(&("image.opaque_bounds", 1)))
        );
        // 解析のバージョンを上げて旧バージョンを legacy に残す：登録はそろっている（check_needs は通る）が、今のバージョンの操作が
        // 旧バージョンを申告し続けるので拒否する
        let mut bumped = AnalysisRegistry::empty();
        bumped.add_current::<OpaqueBoundsV2>().unwrap();
        bumped.add_legacy::<OpaqueBounds>().unwrap();
        bumped
            .add_current::<crate::analysis::image::histogram::Histogram>()
            .unwrap();
        bumped
            .add_current::<crate::analysis::image::dehaze_atmos::DehazeAtmos>()
            .unwrap();
        bumped.add_current::<LoudnessGating>().unwrap();
        bumped
            .add_current::<crate::analysis::audio::eq_state::EqState>()
            .unwrap();
        bumped
            .add_current::<crate::analysis::audio::eq_dynamic_state::EqDynamicState>()
            .unwrap();
        bumped
            .add_current::<crate::analysis::audio::compress_state::CompressState>()
            .unwrap();
        bumped
            .add_current::<crate::analysis::audio::limit_state::LimitState>()
            .unwrap();
        check_needs(&ops, &bumped).unwrap();
        let err = check_current_needs(&ops, &bumped).unwrap_err();
        assert!(
            err.contains("image.trim_alpha v1") && err.contains("image.opaque_bounds v1"),
            "{err}"
        );
        assert!(err.contains("（v2）"), "{err}");
        // 申告される解析に今のバージョンがない（旧バージョンだけ）ときも拒否する
        let mut only_legacy = AnalysisRegistry::empty();
        only_legacy.add_legacy::<OpaqueBounds>().unwrap();
        only_legacy
            .add_current::<crate::analysis::image::histogram::Histogram>()
            .unwrap();
        only_legacy
            .add_current::<crate::analysis::image::dehaze_atmos::DehazeAtmos>()
            .unwrap();
        only_legacy.add_current::<LoudnessGating>().unwrap();
        only_legacy
            .add_current::<crate::analysis::audio::eq_state::EqState>()
            .unwrap();
        only_legacy
            .add_current::<crate::analysis::audio::eq_dynamic_state::EqDynamicState>()
            .unwrap();
        only_legacy
            .add_current::<crate::analysis::audio::compress_state::CompressState>()
            .unwrap();
        only_legacy
            .add_current::<crate::analysis::audio::limit_state::LimitState>()
            .unwrap();
        check_needs(&ops, &only_legacy).unwrap();
        let err = check_current_needs(&ops, &only_legacy).unwrap_err();
        assert!(err.contains("（なし）"), "{err}");
        // 旧バージョン・退役した操作は旧バージョンの解析を申告してよい（同じ操作を旧バージョン・退役として入れると通る）
        let mut old_ops = Registry::empty();
        old_ops
            .add_legacy::<crate::ops::image::trim_alpha::TrimAlpha>()
            .unwrap();
        old_ops
            .add_retired::<crate::ops::audio::normalize::Normalize>()
            .unwrap();
        check_needs(&old_ops, &only_legacy).unwrap();
        check_current_needs(&old_ops, &bumped).unwrap();
        check_current_needs(&old_ops, &only_legacy).unwrap();
        // 確認は Engine::new の経路（with_limits）でだけ行う。試験用の登録表を渡す with_registries は通す
        assert!(Engine::with_registries(ops, bumped, Limits::default()).is_ok());
    }

    fn node(id: u32, from: PortRef) -> crate::doc::Node {
        crate::doc::Node {
            id: NodeId(id),
            op: "image.flip".into(),
            v: 1,
            params: serde_json::json!({"axis": "horizontal"}),
            inputs: vec![from],
            seed: 0,
            enabled: true,
            meta: None,
        }
    }

    fn image_shape() -> BTreeMap<InputId, Shape> {
        BTreeMap::from([(
            InputId(0),
            Shape::Image {
                w: Dim::Exact(300),
                h: Dim::Exact(20),
                fmt: crate::value::PixelFormat::Rgba8,
            },
        )])
    }

    /// 最後の利用側の表：値はいちばん後ろの利用側のあとで落とす。出力が使う値は落とさず、どこからも使わない値は描いた直後に落とす。
    #[test]
    fn release_schedule_drops_after_the_last_use() {
        let engine = Engine::new().unwrap();
        let input = PortRef::Input { id: InputId(0) };
        let n = |id| PortRef::Node { id: NodeId(id) };
        // 線形：1 → 2 → 3（出力）
        let mut g = Graph::new_single();
        g.nodes = vec![node(1, input), node(2, n(1)), node(3, n(2))];
        g.outputs[0].from = n(3);
        g.next_id = 4;
        let plan = engine.compile(&g, &image_shape()).unwrap();
        assert_eq!(plan.released_after(0), &[] as &[NodeId]);
        assert_eq!(plan.released_after(1), &[NodeId(1)]);
        assert_eq!(plan.released_after(2), &[NodeId(2)]);
        // 分岐：1 を 2 と 3 が使い、2 は使われない。DFS 正規化で到達可能な [1, 3] が先、未到達の 2 が末尾に並ぶ
        g.nodes = vec![node(1, input), node(2, n(1)), node(3, n(1))];
        g.outputs[0].from = n(3);
        let mut out1 = g.outputs[0].clone();
        out1.id = OutputId(1);
        out1.from = n(1);
        let plan = engine.compile(&g, &image_shape()).unwrap();
        assert_eq!(plan.node_ids(), vec![NodeId(1), NodeId(3), NodeId(2)]);
        assert_eq!(plan.released_after(0), &[] as &[NodeId]);
        assert_eq!(plan.released_after(1), &[] as &[NodeId]);
        assert_eq!(plan.released_after(2), &[NodeId(1), NodeId(2)]);
        // 出力は 3 と 1（1 は落とさない）
        g.outputs.push(out1);
        let plan = engine.compile(&g, &image_shape()).unwrap();
        assert_eq!(plan.released_after(2), &[NodeId(2)]);
        assert!(plan.released_after(9).is_empty());
    }

    static PROBE_OUT: std::sync::Mutex<Vec<std::sync::Weak<crate::value::Image>>> =
        std::sync::Mutex::new(Vec::new());
    static PROBE_ALIVE: std::sync::Mutex<Vec<Vec<bool>>> = std::sync::Mutex::new(Vec::new());

    #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ProbeParams {}

    impl crate::op::OpParams for ProbeParams {
        fn schema() -> crate::op::ParamSchema {
            crate::op::ParamSchema { params: Vec::new() }
        }
    }

    /// 試験用：入力の画像をそのまま新しい値にして返し、それまでに出した値が生きているかを描くたびに記録する
    /// （メタデータを自分で書く操作にして、出力の Arc を実行器がそのまま持つようにする）。
    struct Probe;

    impl crate::op::Op for Probe {
        const ID: &'static str = "test.probe";
        const VERSION: u16 = 1;
        type Params = ProbeParams;

        fn signature() -> crate::op::Signature {
            crate::op::Signature {
                inputs: &[crate::op::PortSpec {
                    name: "image",
                    accepts: &[ValueKind::Image],
                    optional: false,
                }],
                lift: Lift::None,
                numeric: Numeric::Exact,
                meta: MetaAccess::Write,
            }
        }

        fn infer(_: &ProbeParams, inputs: &[Shape], _: &InferCx<'_>) -> Result<Inferred, Issues> {
            Ok(Inferred {
                shape: inputs[0],
                space: SpaceMap::Identity,
                time: TimeMap::Identity,
                cost: 7,
            })
        }

        fn apply(
            _: &ProbeParams,
            inputs: &[&Value],
            _: &mut ApplyCx<'_>,
        ) -> Result<crate::op::Applied, EngineError> {
            let Value::Image(img) = inputs[0] else {
                return Err(EngineError::Internal("画像ではありません".into()));
            };
            let out = Arc::new((**img).clone());
            let mut weaks = PROBE_OUT.lock().unwrap();
            PROBE_ALIVE
                .lock()
                .unwrap()
                .push(weaks.iter().map(|w| w.strong_count() > 0).collect());
            weaks.push(Arc::downgrade(&out));
            Ok(crate::op::Applied::value(Value::Image(out)))
        }

        fn examples() -> Vec<crate::op::Example<ProbeParams>> {
            Vec::new()
        }
    }

    /// 3 段のチェーンで、使い終えた中間の値は描き終える前に落ちる（3 段目を描くとき、1 段目の値はもうない）。
    /// 進捗は推論の計算コストの累積で、単調に増え、最後は合計になる。
    #[test]
    fn intermediate_values_drop_early_and_progress_adds_up() {
        let mut registry = Registry::empty();
        registry.add_current::<Probe>().unwrap();
        let engine = Engine::with_registry(registry, Limits::default());
        let mut g = Graph::new_single();
        for _ in 0..3 {
            g.push_linear("test.probe", 1, serde_json::json!({}), 0)
                .unwrap();
        }
        let plan = engine.compile(&g, &image_shape()).unwrap();
        let input = Value::Image(Arc::new(Image {
            px: Raster::filled(
                300,
                20,
                crate::value::PixelFormat::Rgba8,
                None,
                &[1, 2, 3, 4],
            )
            .unwrap(),
            meta: crate::value::ImageMeta::default(),
        }));
        struct Record(std::sync::Mutex<Vec<(u64, u64)>>);
        impl Monitor for Record {
            fn canceled(&self) -> bool {
                false
            }
            fn progress(&self, done: u64, total: u64) {
                self.0.lock().unwrap().push((done, total));
            }
        }
        let mon = Record(std::sync::Mutex::new(Vec::new()));
        let inputs = BTreeMap::from([(
            InputId(0),
            InputValue {
                value: input,
                source: Digest::default(),
            },
        )]);
        let out = engine.render(&plan, &inputs, &mon).unwrap();
        let alive = PROBE_ALIVE.lock().unwrap().clone();
        assert_eq!(alive, vec![vec![], vec![true], vec![false, true]]);
        // 出力（3 段目）は生きている
        let weaks = PROBE_OUT.lock().unwrap();
        assert!(weaks[2].strong_count() > 0 && weaks[1].strong_count() == 0);
        drop(out);
        let calls = mon.0.into_inner().unwrap();
        assert_eq!(calls, vec![(0, 21), (7, 21), (14, 21), (21, 21)]);
        assert_eq!(plan.cost(), 21);
    }
}
