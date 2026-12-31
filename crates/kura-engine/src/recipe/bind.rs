//! 結び付け（docs/editing.md §4.3。M14 段 1）：レシピの見本の値を、アイテムの値（素材の設定・秒）で上書きして、
//! 具体的な値だけの文書にする。
//!
//! - `Engine::instantiate(base, recipe, 入力の形, Facts)`：レシピを確認し（`check_recipe`）、ヘッドの文書の末尾に連結し
//!   （`doc::compose`）、結び付けのあるノードを文書の順に 1 つずつ、そのノードの入力の形（前の部分の文書を compile した
//!   推論）から値を作って引数を上書きし、そのノードまでを compile して確認する。返すのは継いだ文書と、読んだ値の記録。
//! - 素材の設定（格子・ピボット・ループ）はヘッド（今のファイル）の座標・フレームで書かれているので、ヘッドの出力からそのノードの
//!   入力 0 までのレシピのノードの写像方法（格子・ピボットは `SpaceMap`、ループは `TimeMap`）がすべて恒等でなければ拒否する
//!   （`Moved`）。外したノードは恒等。コマの時間と秒は座標を持たないので見ない（秒はノードの入力のレートと長さで直す）。
//! - 純粋：同じ（base・レシピ・入力の形・`Facts`）から同じ文書と同じ記録。乱数・時刻・環境を読まず、並びは文書の順と
//!   結び付けの並び。浮動小数はピボットの `f64::floor` だけ（IEEE で一意）、秒の修正は整数（i128）。シードは変えない。
//! - バージョンの文書には具体的な値だけが残る。作り直しは文書だけから描き、結び付けを解き直さない。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{
    Binding, MAX_BINDINGS_BYTES, PreAnalysisStep, RangePart, Recipe, RecipeKind, SettingKey,
    Source, TimeAnchor, ml_slot_digest,
};
use crate::digest::{Digest, canonical_within, hash_canonical};
use crate::doc::{
    self, ComposeOutput, DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, Node,
    NodeId, OutputId, OutputSpec, PortRef,
};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::mapping::{SpaceMap, TimeMap};
use crate::op::{BindKind, ParamKind, ParamSpec, Registry, Unit};
use crate::ops::audio::set_loop::FrameRange;
use crate::ops::util::GridParam;
use crate::render::Engine;
use crate::shape::Shape;

/// アイテムの素材の設定（kura-core が `asset_settings` から読んで渡す。ない欄・壊れた欄は None）。ヘッド（今のファイル）の
/// 座標・フレーム。大きさ・レート・長さは入れない（結び付けたノードの入力の形から取る）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Facts {
    /// 格子（設定の `count` は除く）。
    #[serde(default)]
    pub grid: Option<GridParam>,
    /// ピボット（有限。小数・負も来る）。
    #[serde(default)]
    pub pivot: Option<PivotFact>,
    /// 試聴のループ（start < end）。
    #[serde(default)]
    pub loop_range: Option<FrameRange>,
    /// コマの時間（ms。1 以上）。
    #[serde(default)]
    pub frame_ms: Option<u32>,
}

/// 素材の設定のピボット（画素の角を 0 とする座標。小数・負も来る）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PivotFact {
    pub x: f64,
    pub y: f64,
}

impl Facts {
    /// `kura-facts-v1` のダイジェスト（読んでから書くまでに設定が変わったかを照合する。段 4）。ピボットが有限でなければ `Invalid`。
    pub fn digest(&self) -> Result<Digest, EngineError> {
        if let Some(p) = self.pivot
            && !(p.x.is_finite() && p.y.is_finite())
        {
            return Err(EngineError::Invalid(Issues::one(Issue::error(
                IssueCode::OutOfRange,
                "ピボットの値が有限ではありません",
            ))));
        }
        hash_canonical("kura-facts-v1", self)
    }
}

/// 出どころの記録 1 つ（kura-core がバージョンの記録に残す。作り直しには使わない）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoundValue {
    /// 継いだ文書のノード（バージョンの文書の ID）。
    pub node: NodeId,
    pub op: String,
    pub v: u16,
    pub param: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<RangePart>,
    /// レシピの結び付けのとおり。
    pub from: Source,
    /// 読んだ値：設定は渡された値（`{"x":7.5,"y":3.0}` など）、秒は `{"rate":44100,"frames":N}`（長さが決まらなければ null）。
    #[cfg_attr(feature = "specta", specta(type = crate::specta_types::JsonValue))]
    pub read: serde_json::Value,
    /// 書いた値（`{"x":7,"y":3}`・66150 など）。
    #[cfg_attr(feature = "specta", specta(type = crate::specta_types::JsonValue))]
    pub value: serde_json::Value,
}

/// 出どころの記録の正規の JSON（`MAX_BINDINGS_BYTES` まで）。
pub fn bound_json(list: &[BoundValue]) -> Result<Vec<u8>, EngineError> {
    canonical_within(&list, MAX_BINDINGS_BYTES)
}

/// レシピを適用した文書と、読んだ値の記録。
#[derive(Debug, Clone, PartialEq)]
pub struct Instance {
    /// 継いで結び付けた文書（具体的な値だけ）。
    pub graph: Graph,
    pub bound: Vec<BoundValue>,
}

/// 結び付けのエラー。`node` はレシピの文書の ID（画面はレシピのノードとして出す）。指摘（`Issues`）のノードは継いだ文書の ID。
#[derive(Debug, thiserror::Error)]
pub enum BindError {
    /// N → 1 のレシピは 1 件ずつ適用できない。
    #[error("N → 1 のレシピは 1 件ずつ適用できません")]
    Kind,
    /// `check_recipe`・`compose` が拒否した（規則のバージョン・大きすぎる・形）。
    #[error("レシピを適用できません: {0}")]
    Recipe(EngineError),
    /// 素材の設定に値がない。
    #[error("ノード {} の {param} に使う素材の設定（{key:?}）がありません", node.0)]
    Missing {
        node: NodeId,
        param: String,
        key: SettingKey,
    },
    /// 前の操作（`by`）で座標・時刻が変わるので、ヘッドの座標の素材の設定を使えない。
    #[error("ノード {} の {param} の前で、ノード {} が座標・時刻を変えます", node.0, by.0)]
    Moved {
        node: NodeId,
        param: String,
        by: NodeId,
    },
    /// 入力の長さが決まらないので、終わりからの秒を修正できない。
    #[error("ノード {} の {param}：入力の長さが決まらないので、終わりからの秒を修正できません", node.0)]
    NoLength { node: NodeId, param: String },
    /// 秒を音声でない入力に適用した。
    #[error("ノード {} の {param}：入力が音声でないので、秒を使えません", node.0)]
    NotAudio { node: NodeId, param: String },
    /// 修正した値が引数の範囲・操作の検証を通らない。
    #[error("ノード {} の {param}：{issues}", node.0)]
    OutOfRange {
        node: NodeId,
        param: String,
        issues: Issues,
    },
    /// 結び付けたノードより前が、このアイテムで推論できない。
    #[error("結び付けたノードより前を、このアイテムに適用できません: {0}")]
    Invalid(Issues),
}

/// 出どころの種類と引数の種類の組（docs/editing.md §4.3。`tests/param_origin.rs` の E53 と同じ表）。
fn fits(kind: BindKind, spec: &ParamSpec) -> bool {
    match kind {
        BindKind::Grid => matches!(spec.kind, ParamKind::Grid),
        BindKind::Pivot => matches!(spec.kind, ParamKind::Point),
        BindKind::Loop => matches!(spec.kind, ParamKind::FrameRange),
        BindKind::FrameMs => matches!(spec.kind, ParamKind::Int { .. }) && spec.unit == Unit::Ms,
        BindKind::Time => {
            (matches!(spec.kind, ParamKind::Int { .. }) && spec.unit == Unit::Samples)
                || matches!(spec.kind, ParamKind::FrameRange)
        }
    }
}

/// 結び付け 1 つを登録表で確認する（ノードのバージョンの実装の記述にあり、出どころの種類が `binds` にあり、表の組に合う）。
/// ないノード・外したノード・重なりは `Recipe::shape_issues` が見る。
pub(super) fn check_binding(reg: &Registry, graph: &Graph, b: &Binding, issues: &mut Issues) {
    let Some(node) = graph.nodes.iter().find(|n| n.id == b.node) else {
        return;
    };
    let at =
        |code: IssueCode, msg: String| Issue::error(code, msg).at(b.node).param(b.param.clone());
    // 直に実装のあるバージョンだけ（実装のない古いバージョンは、引数の形が今の記述と違いうる）
    let Some(imp) = reg.get(&node.op, node.v) else {
        if reg.status(&node.op, node.v).is_ok() {
            issues.push(at(
                IssueCode::BadParams,
                "古いバージョンの操作には結び付けを置けません。見本で開いて更新してください".into(),
            ));
        }
        return;
    };
    let schema = imp.schema();
    let Some(spec) = schema.param(&b.param) else {
        issues.push(at(
            IssueCode::BadParams,
            format!("{} に結び付ける引数 {} がありません", node.op, b.param),
        ));
        return;
    };
    let kind = b.from.bind_kind();
    if !spec.binds.contains(&kind) || !fits(kind, spec) {
        issues.push(at(
            IssueCode::BadParams,
            format!(
                "{} の {} は {kind:?} に結び付けられません",
                node.op, b.param
            ),
        ));
        return;
    }
    let range = matches!(spec.kind, ParamKind::FrameRange);
    match (&b.from, b.part) {
        (Source::Time { .. }, Some(_)) if !range => issues.push(at(
            IssueCode::BadParams,
            "区間でない引数の片方には結び付けられません".into(),
        )),
        (Source::Time { .. }, None) if range => issues.push(at(
            IssueCode::BadParams,
            "区間の引数に秒を結び付けるときは start か end を選びます".into(),
        )),
        (_, Some(_)) => {
            let sample = node.params.get(&b.param);
            if !sample.is_some_and(serde_json::Value::is_object) {
                issues.push(at(
                    IssueCode::BadParams,
                    "区間の片方を結び付けるには、見本の区間が要ります".into(),
                ));
            }
        }
        _ => {}
    }
}

/// ポート `from` へ到達する上流ノードだけを取り出した一時文書（DAG の兄弟枝や後置ノードの未解決引数に影響されず compile できる）。
pub(super) fn prefix_for(g: &Graph, from: PortRef) -> Graph {
    let mut keep: BTreeSet<NodeId> = BTreeSet::new();
    let mut stack: Vec<NodeId> = Vec::new();
    if let PortRef::Node { id } = from {
        keep.insert(id);
        stack.push(id);
    }
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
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
    let nodes: Vec<Node> = g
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
    if let PortRef::Input { id } = from {
        used_inputs.insert(id);
    }
    let inputs = crate::doc::retain_used_inputs(&g.inputs, &used_inputs);
    Graph {
        schema: g.schema,
        rules: g.rules,
        inputs,
        nodes,
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from,
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: g.next_id,
        working_color_space: g.working_color_space,
    }
}

/// 引数の JSON の `param`（`part` があればその中の `start`／`end`）を `value` で上書きする。引数が null ならオブジェクトにする。
fn write_param(
    params: &mut serde_json::Value,
    param: &str,
    part: Option<RangePart>,
    value: serde_json::Value,
) -> bool {
    if params.is_null() {
        *params = serde_json::Value::Object(serde_json::Map::new());
    }
    let Some(obj) = params.as_object_mut() else {
        return false;
    };
    match part {
        None => {
            obj.insert(param.to_string(), value);
            true
        }
        Some(part) => match obj
            .get_mut(param)
            .and_then(serde_json::Value::as_object_mut)
        {
            Some(range) => {
                range.insert(part.key().to_string(), value);
                true
            }
            None => false,
        },
    }
}

/// ピボットの小数を整数の点にする（切り捨て。有限で ±2^31 の中だけ）。
fn floor_point(p: PivotFact) -> Option<(i64, i64)> {
    let limit = crate::geom::COORD_LIMIT as f64;
    let one = |v: f64| {
        let f = v.floor();
        (f.is_finite() && (-limit..=limit).contains(&f)).then_some(f as i64)
    };
    Some((one(p.x)?, one(p.y)?))
}

/// 実体化された記号 ML 入力（`kura-core` が推論またはキャッシュ解決して渡す）。
#[derive(Debug, Clone, PartialEq)]
pub struct MaterializedMl {
    pub slot: String,
    pub hash: Digest,
    pub shape: Shape,
}

/// 事前解析ステップの実体化結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaterializedPreStep {
    /// 具体的な `Dim::Exact` な `audio.trim { start, end }` をレシピ本体の前に前置する。
    AudioTrim { start: u64, end: u64 },
    /// 削る前後無音がなかったためノードを追加しない。
    AudioTrimNoChange,
}

impl Engine {
    /// レシピをアイテムに適用する（末尾への連結と結び付け。モジュールの冒頭）。`inputs` は `base` の入力の形（kura-core がヘッドの
    /// 入力のヘッダから渡すもの）。結び付けのないレシピでは `compose` と同じ文書を返す（compile しない）。
    /// `ml_inputs` や `pre_steps` を持つレシピは [`Engine::instantiate_with_inputs`] を使う。
    pub fn instantiate(
        &self,
        base: &Graph,
        recipe: &Recipe,
        inputs: &BTreeMap<InputId, Shape>,
        facts: &Facts,
    ) -> Result<Instance, BindError> {
        if recipe.is_v2() {
            return Err(BindError::Recipe(EngineError::Invalid(Issues::one(
                Issue::error(
                    IssueCode::BadInput,
                    "ML 入力や事前解析ステップを含むレシピは、先に実体化してから適用してください",
                ),
            ))));
        }
        self.instantiate_with_inputs(base, recipe, inputs, facts, &[], &[])
    }

    /// 実体化済みの記号 ML 入力・事前解析結果とともにレシピを `base` の末尾へ連結し、結び付けを解決する（M32a）。
    pub fn instantiate_with_inputs(
        &self,
        base: &Graph,
        recipe: &Recipe,
        inputs: &BTreeMap<InputId, Shape>,
        facts: &Facts,
        materialized_ml: &[MaterializedMl],
        pre_results: &[MaterializedPreStep],
    ) -> Result<Instance, BindError> {
        if recipe.kind != RecipeKind::Each {
            return Err(BindError::Kind);
        }
        self.check_recipe(recipe).map_err(BindError::Recipe)?;
        let (effective_recipe, aux_map, all_shapes, trim_offset) =
            prepare_materialized_inputs(base, recipe, inputs, materialized_ml, pre_results)?;
        let g = doc::compose_with_inputs(base, &effective_recipe.graph, &aux_map)
            .map_err(BindError::Recipe)?;
        self.check_composed_ml_space(base, recipe, &g, &all_shapes, materialized_ml)?;
        self.resolve_bindings(g, base.next_id, &effective_recipe, &all_shapes, facts)
            .map_err(|e| unshift_bind_error(e, trim_offset))
    }

    /// レシピを `base` のメインチェーン単位添字 `at`（`0..=backbone.len()`）へ差し込み、結び付けを解決する（M21 段 3）。
    ///
    /// - `doc::compose_at` で途中挿入・DFS 再整列したあとの文書からシフト後 `NodeId` で結び付け先を引く。
    /// - `Moved` 検査は挿入レシピ内（`base.next_id` 以降）のみを対象とし、`base` の `0..at` 側の空間・時刻変化は
    ///   呼び出し側（[`doc::backbone_prefix`]＋`Plan::space_chain`／`Plan::time_chain`）が検証する契約とする。
    /// - 戻り値は `(解決済み文書と結び付け記録, 挿入されたレシピノードの新しい ID 列［元のレシピ順］)`。
    pub fn instantiate_at(
        &self,
        base: &Graph,
        recipe: &Recipe,
        at: usize,
        output: ComposeOutput,
        inputs: &BTreeMap<InputId, Shape>,
        facts: &Facts,
    ) -> Result<(Instance, Vec<NodeId>), BindError> {
        if recipe.is_v2() {
            return Err(BindError::Recipe(EngineError::Invalid(Issues::one(
                Issue::error(
                    IssueCode::BadInput,
                    "ML 入力や事前解析ステップを含むレシピは、先に実体化してから適用してください",
                ),
            ))));
        }
        self.instantiate_at_with_inputs(base, recipe, at, output, inputs, facts, &[], &[])
    }

    /// 実体化済みの記号 ML 入力・事前解析結果とともにレシピを `base` のメインチェーン添字 `at` へ差し込む（M32a）。
    #[allow(clippy::too_many_arguments)]
    pub fn instantiate_at_with_inputs(
        &self,
        base: &Graph,
        recipe: &Recipe,
        at: usize,
        output: ComposeOutput,
        inputs: &BTreeMap<InputId, Shape>,
        facts: &Facts,
        materialized_ml: &[MaterializedMl],
        pre_results: &[MaterializedPreStep],
    ) -> Result<(Instance, Vec<NodeId>), BindError> {
        if recipe.kind != RecipeKind::Each {
            return Err(BindError::Kind);
        }
        self.check_recipe(recipe).map_err(BindError::Recipe)?;
        let (effective_recipe, aux_map, all_shapes, trim_offset) =
            prepare_materialized_inputs(base, recipe, inputs, materialized_ml, pre_results)?;
        let (g, inserted) =
            doc::compose_at_with_inputs(base, &effective_recipe.graph, at, output, &aux_map)
                .map_err(BindError::Recipe)?;
        self.check_composed_ml_space(base, recipe, &g, &all_shapes, materialized_ml)?;
        let inst = self
            .resolve_bindings(g, base.next_id, &effective_recipe, &all_shapes, facts)
            .map_err(|e| unshift_bind_error(e, trim_offset))?;
        Ok((inst, inserted))
    }

    /// 合成後の文書で、各 ML スロットを個別に検査し、主入力からコンシューマの非 ML 入力ポートまでの
    /// `SpaceMap` が恒等であることを強制する（コンパイル失敗時も fail-open しない。M32a）。
    fn check_composed_ml_space(
        &self,
        base: &Graph,
        recipe: &Recipe,
        g: &Graph,
        all_shapes: &BTreeMap<InputId, Shape>,
        materialized_ml: &[MaterializedMl],
    ) -> Result<(), BindError> {
        if recipe.ml_inputs.is_empty() {
            return Ok(());
        }
        let mut ml_ids = BTreeSet::new();
        for m in materialized_ml {
            for slot in &g.inputs {
                if matches!(slot.role, InputRole::Fixed { hash } if hash == m.hash) {
                    ml_ids.insert(slot.id);
                }
            }
        }
        let mut space_issues = Issues::none();
        if let Ok(plan) = self.compile(g, all_shapes) {
            super::check_ml_space_identity_with_plan(
                g,
                &ml_ids,
                &plan,
                Some(base.next_id),
                &mut space_issues,
            );
        } else {
            super::check_ml_space_identity_by_prefix(
                self,
                g,
                &ml_ids,
                all_shapes,
                Some(base.next_id),
                &mut space_issues,
            );
        }
        if space_issues.has_errors() {
            return Err(BindError::Recipe(EngineError::Invalid(space_issues)));
        }
        Ok(())
    }

    /// 末尾に連結し済みの文書 `g` に含まれるレシピノード（`offset` だけ ID をずらしたもの）の結び付けを解決する。
    fn resolve_bindings(
        &self,
        mut g: Graph,
        offset: u32,
        recipe: &Recipe,
        inputs: &BTreeMap<InputId, Shape>,
        facts: &Facts,
    ) -> Result<Instance, BindError> {
        let mut bound = Vec::new();
        if recipe.bindings.is_empty() {
            return Ok(Instance { graph: g, bound });
        }
        let shift = |id: NodeId| {
            id.0.checked_add(offset).map(NodeId).ok_or_else(|| {
                BindError::Recipe(EngineError::Limit("ノードの ID を使い切りました".into()))
            })
        };
        // 結び付けのあるノードをレシピの位相順に 1 つずつ（DFS 再整列後もシフト後 NodeId で位置を引く）
        for rnode in &recipe.graph.nodes {
            let mine: Vec<&Binding> = recipe
                .bindings
                .iter()
                .filter(|b| b.node == rnode.id)
                .collect();
            let Some(first) = mine.first() else {
                continue;
            };
            let id = shift(rnode.id)?;
            let Some(pos) = g.nodes.iter().position(|n| n.id == id) else {
                return Err(BindError::Invalid(Issues::one(
                    Issue::error(IssueCode::BadGraph, "結び付けのノードが文書にありません").at(id),
                )));
            };
            let Some(input0) = g.nodes[pos].inputs.first().copied() else {
                return Err(BindError::Invalid(Issues::one(
                    Issue::error(
                        IssueCode::BadInput,
                        "入力のないノードには結び付けられません",
                    )
                    .at(id),
                )));
            };
            // 1：入力の形（上流サブグラフの推論。上流の結び付けは済んでいる）
            let before = self
                .compile(&prefix_for(&g, input0), inputs)
                .map_err(BindError::Invalid)?;
            let Some((_, shape)) = before.output_shapes().first().copied() else {
                return Err(BindError::Invalid(Issues::one(Issue::error(
                    IssueCode::BadGraph,
                    "入力の形が分かりません",
                ))));
            };
            for b in &mine {
                // 2：値を作る
                let (read, value) =
                    self.bound_value(b, rnode.id, &shape, facts, &g, &before, input0, offset)?;
                // 3：引数を上書きし、記録を足す
                let Some(node) = g.nodes.get_mut(pos) else {
                    return Err(BindError::Invalid(Issues::none()));
                };
                if !write_param(&mut node.params, &b.param, b.part, value.clone()) {
                    return Err(BindError::OutOfRange {
                        node: rnode.id,
                        param: b.param.clone(),
                        issues: Issues::one(
                            Issue::error(IssueCode::BadParams, "結び付ける引数の形が違います")
                                .at(id)
                                .param(b.param.clone()),
                        ),
                    });
                }
                bound.push(BoundValue {
                    node: id,
                    op: rnode.op.clone(),
                    v: rnode.v,
                    param: b.param.clone(),
                    part: b.part,
                    from: b.from,
                    read,
                    value,
                });
            }
            // 4：そのノードまでを確認する（引数の範囲・操作の検証）
            if let Err(issues) = self.compile(&prefix_for(&g, PortRef::Node { id }), inputs) {
                let param = issues
                    .0
                    .iter()
                    .find_map(|i| {
                        i.param
                            .as_deref()
                            .filter(|p| mine.iter().any(|b| b.param == *p))
                    })
                    .unwrap_or(first.param.as_str())
                    .to_string();
                return Err(BindError::OutOfRange {
                    node: rnode.id,
                    param,
                    issues,
                });
            }
        }
        crate::digest::canonical_len_within(&g, doc::MAX_DOC_BYTES).map_err(|e| {
            BindError::Recipe(match e {
                EngineError::Limit(m) => EngineError::Limit(format!(
                    "結び付けた文書を保存の形（正規の JSON）にできません：{m}"
                )),
                other => other,
            })
        })?;
        Ok(Instance { graph: g, bound })
    }

    /// 結び付け 1 つの値（読んだ値, 書く値）。`shape` はノードの入力 0 の形、`before` は前の部分の計画。
    #[allow(clippy::too_many_arguments)]
    fn bound_value(
        &self,
        b: &Binding,
        node: NodeId,
        shape: &Shape,
        facts: &Facts,
        g: &Graph,
        before: &crate::render::Plan,
        input0: PortRef,
        offset: u32,
    ) -> Result<(serde_json::Value, serde_json::Value), BindError> {
        let missing = |key: SettingKey| BindError::Missing {
            node,
            param: b.param.clone(),
            key,
        };
        let out_of_range = |msg: &str| BindError::OutOfRange {
            node,
            param: b.param.clone(),
            issues: Issues::one(
                Issue::error(IssueCode::OutOfRange, msg)
                    .at(NodeId(node.0.saturating_add(offset)))
                    .param(b.param.clone()),
            ),
        };
        match b.from {
            Source::Setting { key } => {
                if key != SettingKey::FrameMs {
                    moved(b, node, g, before, input0, offset, key == SettingKey::Loop)?;
                }
                match key {
                    SettingKey::Grid => {
                        let grid = facts.grid.ok_or_else(|| missing(key))?;
                        let v = to_json(&grid)?;
                        Ok((v.clone(), v))
                    }
                    SettingKey::Pivot => {
                        let p = facts.pivot.ok_or_else(|| missing(key))?;
                        let (x, y) = floor_point(p)
                            .ok_or_else(|| out_of_range("ピボットの値が範囲の外です"))?;
                        Ok((
                            serde_json::json!({ "x": p.x, "y": p.y }),
                            serde_json::json!({ "x": x, "y": y }),
                        ))
                    }
                    SettingKey::Loop => {
                        let r = facts.loop_range.ok_or_else(|| missing(key))?;
                        let v = to_json(&r)?;
                        Ok((v.clone(), v))
                    }
                    SettingKey::FrameMs => {
                        let ms = facts.frame_ms.ok_or_else(|| missing(key))?;
                        Ok((serde_json::json!(ms), serde_json::json!(ms)))
                    }
                }
            }
            Source::Time { ms, anchor } => {
                let Shape::Audio { rate, frames, .. } = *shape else {
                    return Err(BindError::NotAudio {
                        node,
                        param: b.param.clone(),
                    });
                };
                let read = serde_json::json!({ "rate": rate, "frames": frames.exact() });
                let at = crate::geom::div_round_half_even(i128::from(ms) * i128::from(rate), 1000)
                    .ok_or_else(|| out_of_range("秒をフレームに変換できません"))?;
                let f = match anchor {
                    TimeAnchor::Start => at,
                    TimeAnchor::End => {
                        let Some(len) = frames.exact() else {
                            return Err(BindError::NoLength {
                                node,
                                param: b.param.clone(),
                            });
                        };
                        let len = i64::try_from(len)
                            .map_err(|_| out_of_range("音声の長さが大きすぎます"))?;
                        len.checked_sub(at)
                            .filter(|f| *f >= 0)
                            .ok_or_else(|| out_of_range("終わりからの秒が音声より長いです"))?
                    }
                };
                Ok((read, serde_json::json!(f)))
            }
        }
    }
}

/// ヘッドの出力からノードの入力 0 までのレシピのノード（ID が `offset` 以上）の写像方法が恒等か（格子・ピボットは `SpaceMap`、
/// ループは `TimeMap`）。違えば、最初に動かしたノード（文書の順で最も前のもの）の `Moved`。
fn moved(
    b: &Binding,
    node: NodeId,
    g: &Graph,
    before: &crate::render::Plan,
    input0: PortRef,
    offset: u32,
    time: bool,
) -> Result<(), BindError> {
    // 1：入力 0 のチェーン（ID で引く表を 1 度作る。1 歩ごとに文書を線形に探すと、大きなレシピで結び付けごとに 2 乗になる）
    let index: BTreeMap<NodeId, &crate::doc::Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let mut chain = Vec::new();
    let mut at = input0;
    // ノードの数より長くはたどらない（前のノードしか指せないので必ず終わる）
    for _ in 0..=g.nodes.len() {
        let PortRef::Node { id } = at else { break };
        if id.0 < offset {
            break;
        }
        chain.push(id);
        match index.get(&id).and_then(|n| n.inputs.first()) {
            Some(next) => at = *next,
            None => break,
        }
    }
    // 2：チェーンのノードの写像方法（計画を 1 度だけ走査する）。計画にないノードで止める。
    //    0 入力ノード（image.blank 等）は元の入力座標・時刻との対応を断つため非恒等として扱う。
    let ids: BTreeSet<NodeId> = chain.iter().copied().collect();
    let maps = before.nodes_maps(&ids);
    let mut by = None;
    for id in chain {
        let Some((space, time_map)) = maps.get(&id) else {
            break;
        };
        let has_input0 = index.get(&id).is_some_and(|n| !n.inputs.is_empty());
        let identity = has_input0
            && if time {
                *time_map == TimeMap::Identity
            } else {
                *space == SpaceMap::Identity
            };
        if !identity {
            by = Some(id);
        }
    }
    match by {
        Some(by) => Err(BindError::Moved {
            node,
            param: b.param.clone(),
            by: NodeId(by.0 - offset),
        }),
        None => Ok(()),
    }
}

/// 実体化済みの記号 ML スロットと事前解析結果（`AudioTrim`）を検証し、
/// `audio.trim` を先頭へ合成した一時レシピ・補助入力表・割り当て後 `InputId` の形マップを作る（M32a）。
///
/// `audio.trim` を `base` 側ではなく一時 `effective_recipe` 先頭へ合成することで：
/// - `audio.trim` の `NodeId` が `base.next_id` 以上になり、`moved()` が `TimeMap::Segments` を検知して
///   `SettingKey::Loop` に対する `BindError::Moved` 保護が確実に働く。
/// - `instantiate_at_with_inputs` でも `[audio.trim, ...recipe.graph]` が指定位置 `at` へ正しい順で挿入され、
///   `inserted` に `audio.trim` の ID も含まれる。
#[allow(clippy::type_complexity)]
fn prepare_materialized_inputs(
    base: &Graph,
    recipe: &Recipe,
    inputs: &BTreeMap<InputId, Shape>,
    materialized_ml: &[MaterializedMl],
    pre_results: &[MaterializedPreStep],
) -> Result<
    (
        Recipe,
        BTreeMap<InputId, (InputRole, DecodeOptions)>,
        BTreeMap<InputId, Shape>,
        u32,
    ),
    BindError,
> {
    let bad = |msg: String| {
        BindError::Recipe(EngineError::Invalid(Issues::one(Issue::error(
            IssueCode::BadInput,
            msg,
        ))))
    };
    let mut by_slot: BTreeMap<&str, &MaterializedMl> = BTreeMap::new();
    for m in materialized_ml {
        if by_slot.insert(m.slot.as_str(), m).is_some() {
            return Err(bad(format!(
                "実体化 ML スロット {:?} が重複しています",
                m.slot
            )));
        }
    }
    let mut aux_map: BTreeMap<InputId, (InputRole, DecodeOptions)> = BTreeMap::new();
    let mut used_slots: BTreeSet<&str> = BTreeSet::new();
    for ml in &recipe.ml_inputs {
        let Some(&m) = by_slot.get(ml.slot.as_str()) else {
            return Err(bad(format!(
                "ML スロット {:?} が実体化されていません",
                ml.slot
            )));
        };
        used_slots.insert(ml.slot.as_str());
        let want_digest = ml_slot_digest(&ml.slot);
        let Some(slot) = recipe
            .graph
            .inputs
            .iter()
            .find(|s| matches!(s.role, InputRole::Fixed { hash } if hash == want_digest))
        else {
            return Err(bad(format!(
                "ML スロット {:?} がレシピ文書に存在しません",
                ml.slot
            )));
        };
        aux_map.insert(
            slot.id,
            (InputRole::Fixed { hash: m.hash }, ml.decode.clone()),
        );
    }
    if used_slots.len() != by_slot.len() {
        return Err(bad(
            "レシピに存在しない実体化 ML スロットが渡されました".into()
        ));
    }

    let mut all_shapes = inputs.clone();
    if !aux_map.is_empty() {
        let mut next_id = base
            .inputs
            .iter()
            .map(|s| s.id.0)
            .max()
            .map_or(Some(0u16), |m| m.checked_add(1))
            .ok_or_else(|| bad("入力の ID を使い切りました".into()))?;
        for recipe_slot_id in aux_map.keys() {
            let new_id = InputId(next_id);
            next_id = next_id
                .checked_add(1)
                .ok_or_else(|| bad("入力の ID を使い切りました".into()))?;
            if let Some(ml) = recipe.ml_slot_map().get(recipe_slot_id)
                && let Some(&m) = by_slot.get(ml.slot.as_str())
            {
                all_shapes.insert(new_id, m.shape);
            }
        }
    }

    let mut effective_recipe = recipe.clone();
    let mut added_trim_offset = 0u32;
    if !pre_results.is_empty() {
        let has_silence = recipe
            .pre_steps
            .iter()
            .any(|s| matches!(s, PreAnalysisStep::AudioTrimSilence { .. }));
        if !has_silence {
            return Err(bad(
                "事前解析ステップのないレシピに実体化結果が渡されました".into(),
            ));
        }
        let mut trim_applied = false;
        for step in pre_results {
            match *step {
                MaterializedPreStep::AudioTrimNoChange => {}
                MaterializedPreStep::AudioTrim { start, end } => {
                    if trim_applied {
                        return Err(bad("無音自動トリム結果が重複しています".into()));
                    }
                    if start >= end {
                        return Err(bad(format!(
                            "無音自動トリムの区間が不正です（start={start}, end={end}）"
                        )));
                    }
                    let mut trim_graph = Graph::new_single();
                    trim_graph
                        .push_linear(
                            "audio.trim",
                            1,
                            serde_json::json!({ "start": start, "end": end }),
                            0,
                        )
                        .map_err(BindError::Recipe)?;
                    let trim_offset = trim_graph.next_id;
                    effective_recipe.graph = doc::compose(&trim_graph, &effective_recipe.graph)
                        .map_err(BindError::Recipe)?;
                    for b in &mut effective_recipe.bindings {
                        b.node = NodeId(
                            b.node
                                .0
                                .checked_add(trim_offset)
                                .ok_or_else(|| bad("ノードの ID を使い切りました".into()))?,
                        );
                    }
                    added_trim_offset = added_trim_offset
                        .checked_add(trim_offset)
                        .ok_or_else(|| bad("ノードの ID を使い切りました".into()))?;
                    trim_applied = true;
                }
            }
        }
    }

    Ok((effective_recipe, aux_map, all_shapes, added_trim_offset))
}

/// `AudioTrim` 前置により一時的にシフトした [`BindError`] 内のレシピ `NodeId` を元 ID へ戻す（M32a）。
fn unshift_bind_error(err: BindError, trim_offset: u32) -> BindError {
    if trim_offset == 0 {
        return err;
    }
    let unshift = |id: NodeId| NodeId(id.0.saturating_sub(trim_offset));
    match err {
        BindError::Missing { node, param, key } => BindError::Missing {
            node: unshift(node),
            param,
            key,
        },
        BindError::Moved { node, param, by } => BindError::Moved {
            node: unshift(node),
            param,
            by: if by.0 >= trim_offset {
                NodeId(by.0 - trim_offset)
            } else {
                // 前置された合成 audio.trim ノードが原因
                NodeId(0)
            },
        },
        BindError::NoLength { node, param } => BindError::NoLength {
            node: unshift(node),
            param,
        },
        BindError::NotAudio { node, param } => BindError::NotAudio {
            node: unshift(node),
            param,
        },
        BindError::OutOfRange {
            node,
            param,
            issues,
        } => BindError::OutOfRange {
            node: unshift(node),
            param,
            issues,
        },
        other => other,
    }
}

/// 値を JSON にする。
fn to_json<T: Serialize>(v: &T) -> Result<serde_json::Value, BindError> {
    serde_json::to_value(v).map_err(|e| BindError::Recipe(EngineError::Internal(e.to_string())))
}
