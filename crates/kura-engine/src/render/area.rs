//! 範囲の描画（docs/editing.md §12。段 10）：[`Engine::render_area`]・[`Engine::spoit`]。
//!
//! 1. 後ろから、各ノードの要る範囲を集める：範囲の描画を持つノード（`Op::REGION` で `reach` が `Global` でない）は、要る範囲を
//!    値のタイルに広げ、`Reach::backward` で入力 0 へコピーする。持たないノードは入力を全体で要る。外したノードは入力 0 へそのまま。
//!    キャッシュに等倍で全体を描いた値（由来 Exact）があるノードは、そこで止める。
//! 2. 前から描く：ヒットは値と警告を再生し、範囲の描画を持つノードは要るタイルだけを `apply_region` で描く（ほかのタイルは
//!    無効）。持たないノードは全体を描く：入力がどれも等倍で全体を描いた値なら `render_cached` の外れの経路と同じ（継ぎ目の
//!    縮小の差分・前の出力への差分の適用（`Op::apply_appended`）・申告した解析のキャッシュ・由来 Exact で入れる）で、ヒットと
//!    合わせて描画を前回として保持する（次の差分の適用に使う）。そうでなければ `apply` で素で描く（入れない）。
//! 3. 前のバージョンの値（[`Base`]）があれば、出力のノードは「変わりうる範囲」と「前の値の無効なタイル」だけを描き、ほかは前の値の
//!    タイルを共有する（継ぎはぎ。由来 Patched）。
//!
//! - 呼び出し側の範囲（`AreaRequest`・`ViewRequest` の範囲・スポイトの位置）は、出力のキャンバス（フレームの数・音声の長さ）に
//!   切ってから使う（遠い座標の足し算があふれない）。
//! - 範囲の描画が無効なタイル（申告した依存の外）を読んだら、その描画を捨てて全体で描き直す（遅いだけで正しい。数は
//!   `AreaStats::fallbacks`）。継ぎはぎの描画が前の値の大きさ・形式・パレットの違いで拒否したら（変わりうる範囲が小さすぎた）、
//!   前の値なしで描き直す（数は `AreaStats::rebased`）。
//! - 量子化した出力は、`render`・`render_cached` と同じく量子化を適用する（量子化の指紋でキャッシュを引く）。
//! - 継ぎはぎ・範囲の値はキャッシュに入れず、ダイジェストを取れない（[`PartialValue`]）。保存・一括・解析・スポイトには
//!   等倍で全体を描いた値か、前の値を使わない範囲の描画を使う（docs/editing.md §12.3・§12.5）。
//! - 警告は、描いたノードとヒットしたノードの範囲だけ（範囲によらず同じ）。要る範囲が空で描かなかったノードの警告は出ない
//!   （全体の警告は `render`・`render_cached` が正）。
//! - 音声（M13 段 1）：音声の範囲を持つノード（`Op::audio_reach` が `Global` でない）は、要る区間をチャンクに揃えて上流へ伝え、
//!   要るチャンクだけをカーネルで描く（render/audio.rs）。継ぎはぎは出力のノードで前の表示のチャンクを共有し、要求した区間の外は
//!   持ち越さない。量子化は描いたチャンクだけに適用する（前の表示の量子化済みのチャンクに 2 度適用しない）。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::audio::{chunk_spans, chunks_covering, pad_chunks, patch_target_audio, round_to_chunks};
use super::cache::{
    Fingerprint, FingerprintedInput, Fingerprints, NodeCache, Origin, RenderOptions,
    analysis_fingerprint, is_shape_only_empty_port, node_input_fingerprints,
    node_need_fingerprints, quantized_output,
};
use super::region::{
    Area, Base, FrameTiles, PartialValue, Reach, Rects, Spans, Tiles, frames_of, invalidate,
    tiles_in,
};
use super::{
    Engine, Plan, PlannedNode, apply_node, bad_input, check_node_shape, lookup, node_inputs,
    node_need_values, node_seed, op_shapes, pass_through_port, prepare_inputs_cached,
    push_warnings,
};
use crate::analysis::AnyOutput;
use crate::digest::Digest;
use crate::doc::{InputId, NodeId, OutputId, PortRef, Quantize};
use crate::error::{EngineError, Issue};
use crate::geom::{IPoint, IRect};

use crate::monitor::Monitor;
use crate::op::ApplyCx;
use crate::paint::Sample;
use crate::shape::{Dim, Fullness, Shape};
use crate::value::{AUDIO_CHUNK, Audio, ChunkSet, Image, TILE, Value};

/// 範囲の描画で描く出力と範囲（キャンバスの座標）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AreaRequest {
    pub output: OutputId,
    pub area: Area,
}

/// 範囲の描画の数（1 回の描画の値）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AreaStats {
    /// `apply_region` で範囲だけを描いたノード。
    pub region_nodes: u64,
    /// `apply` で全体を描いたノード。
    pub full_nodes: u64,
    /// キャッシュの値（等倍で全体を描いたもの）を使ったノード。
    pub hits: u64,
    /// 要る範囲が空で描かなかったノード。
    pub skipped: u64,
    /// `apply_region` で描いたタイルの数（フレームの和）。
    pub drawn_tiles: u64,
    /// 前の値から共有した出力のタイルの数（継ぎはぎ）。
    pub reused_tiles: u64,
    /// 範囲の描画が無効なタイルを読み、全体で描き直した回数。
    pub fallbacks: u64,
    /// 継ぎはぎの描画が前の値（[`Base`]）の大きさ・形式・パレットの違いで拒否し、前の値なしで描き直した回数（変わりうる範囲が
    /// 小さすぎたフラグ。遅いだけで値は正しい）。
    pub rebased: u64,
    /// 音声の範囲を持つノードがカーネルで描いたチャンクの数（番号の数の和。チャンネルで数えない。M13 段 1）。
    pub drawn_chunks: u64,
    /// 前の値から共有した出力のチャンクの数（音声の継ぎはぎ）。
    pub reused_chunks: u64,
    /// カーネルのずらしたコピー（`passthrough`）で、入力の実体を共有したチャンクの数（`drawn_chunks` に含む）。
    pub shared_chunks: u64,
    /// 申告した解析を、入力を窓ごとにストリーミングで解いた数（ストリーミング求解）。
    pub presolved: u64,
}

/// この描画の中で解いた解析の結果（ストリーミング求解・入力が完全な値で解いたもの・キャッシュから引いたもの。キーは
/// `analysis_fingerprint`。キャッシュの上限が 0 か追い出されても、この描画の中は足りる）。
pub(super) type Presolved = BTreeMap<Fingerprint, AnyOutput>;

/// 1 回の描画の中で変わらないもの（指紋・入力の値・元・形・ノードの番号）。
pub(super) struct PassCx<'a> {
    pub plan: &'a Plan,
    pub fps: Fingerprints,
    pub input_fps: BTreeMap<InputId, Fingerprint>,
    pub input_values: BTreeMap<InputId, Value>,
    pub source: Digest,
    pub shapes: Shapes,
    pub index: BTreeMap<NodeId, usize>,
}

impl<'a> PassCx<'a> {
    pub(super) fn new(
        engine: &Engine,
        plan: &'a Plan,
        inputs: &BTreeMap<InputId, FingerprintedInput>,
    ) -> Result<Self, EngineError> {
        let fps = engine.fingerprints(plan, inputs)?;
        let input_fps = fps.inputs.clone();
        Ok(Self {
            plan,
            fps,
            input_fps,
            input_values: inputs.iter().map(|(k, v)| (*k, v.value.clone())).collect(),
            source: plan
                .primary
                .and_then(|id| inputs.get(&id))
                .map(|v| v.source)
                .unwrap_or_default(),
            shapes: Shapes::of(plan),
            index: plan
                .nodes
                .iter()
                .enumerate()
                .map(|(i, n)| (n.id, i))
                .collect(),
        })
    }

    /// 外したノードを通り抜けた先のノード（なければそのまま）。
    fn through_disabled(&self, mut at: NodeId) -> NodeId {
        while let Some(n) = self.index.get(&at).map(|i| &self.plan.nodes[*i]) {
            match (n.enabled, n.inputs.first()) {
                (false, Some(PortRef::Node { id })) => at = *id,
                _ => break,
            }
        }
        at
    }
}

/// 音声の範囲を持つノードかの判定（`region_needs` に渡す。ノードと入力の形）。
pub(super) type AudioOk<'a> = dyn Fn(&PlannedNode, &[Shape]) -> Result<bool, EngineError> + 'a;

/// 後ろからの走査の結果（[`Engine::region_needs`]）。
pub(super) struct Needs {
    /// ノードごとの要る範囲（要らないノードは入っていない）。
    pub need: BTreeMap<NodeId, Area>,
    /// 範囲を持つノードと、要る範囲を値のタイル・チャンクに広げたもの。
    pub regional: BTreeMap<NodeId, Area>,
    /// キャッシュにヒットするノード（そこで止めた）。
    pub hits: BTreeSet<NodeId>,
}

/// 1 つのポート（ノードの出力）を範囲で描いた結果。
pub(super) struct PortPass {
    pub value: Value,
    pub warnings: Vec<Issue>,
    /// 等倍で全体を描いた値（入力がどれも Exact で、範囲の描画・継ぎはぎをしていない）。
    pub exact: bool,
    /// 前の値のタイル・チャンクを実際に使った。
    pub patched: bool,
    /// 音声の継ぎはぎで、出力の値が前の値と実際に実体を共有したチャンク（全チャンネルで `same_chunk`。量子化を再適用しない）。
    pub kept: Option<ChunkSet>,
}

/// 範囲の描画の結果。
#[derive(Debug, Clone)]
pub struct AreaRender {
    pub output: OutputId,
    /// 描いた値（要る範囲のタイルが有効。ほかは無効か前の値）。
    pub value: PartialValue,
    /// 描いたノード・ヒットしたノードの警告（`render` の警告の部分列で、順も同じ）。
    pub warnings: Vec<Issue>,
    pub stats: AreaStats,
}

/// スポイトで取得する位置（等倍の計画の出力の、フレーム `frame` のキャンバスの座標）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpoitAt {
    pub output: OutputId,
    pub frame: u32,
    pub x: i64,
    pub y: i64,
}

/// 描き方の内側のエラー：無効なタイルを読んだ（全体で描き直す）か、継ぎはぎの前の値が今の値と合わなかった（前の値なしで
/// 描き直す）か、ふつうのエラー。
pub(super) enum PassError {
    Hole,
    Rebase,
    Engine(EngineError),
}

impl From<EngineError> for PassError {
    fn from(e: EngineError) -> Self {
        Self::Engine(e)
    }
}

/// 範囲を持つノードで描くもの：画像はフレームごとのタイル、音声は出力のチャンクに揃えた区間。
enum Region {
    Tiles(FrameTiles),
    Chunks(Area),
}

/// 出力のノードの継ぎはぎ：前の値から変わりうる範囲を無効にしたもの（音声は共有するチャンクだけを残したもの）。
struct Patch {
    node: NodeId,
    base: Value,
    /// 音声：出力のノードがカーネルで描くチャンク（`要る − 共有する`）。区間（`Spans`）に変換すると 64 個を超えたときに外接の区間へ
    /// 畳まれ、共有するチャンクまで描き直す（量子化がそれにヒットしない）ので、集合のままカーネルへ渡す（検証後の修正）。
    draw: Option<ChunkSet>,
}

impl Engine {
    /// 範囲の描画（エディタの表示用）：`req` の出力の範囲だけを描く。`base` があれば、その値に変わりうる範囲だけを描き直して
    /// 継ぎはぎする。キャッシュの等倍の値（由来 Exact）を使い、全体を描いたノードの値は入れる（範囲・継ぎはぎの値は入れない）。
    /// 範囲の描画は、全体の描画が失敗する入力でも通ることがある（範囲の外の内容で決まるエラー）。値は表示にだけ使う。
    pub fn render_area(
        &self,
        plan: &Plan,
        inputs: &BTreeMap<InputId, FingerprintedInput>,
        cache: &mut NodeCache,
        req: &AreaRequest,
        base: Option<&Base<'_>>,
        mon: &dyn Monitor,
    ) -> Result<AreaRender, EngineError> {
        if plan.engine != self.token {
            return Err(EngineError::Internal(
                "別のエンジンで作った計画です（キャッシュの指紋が登録表に縛られないため）".into(),
            ));
        }
        cache.bind_engine(self.token)?;
        if inputs.len() != plan.inputs.len() {
            return Err(bad_input("入力の数が計画と違います"));
        }
        self.check_inputs(plan, |id| inputs.get(&id).map(|v| &v.value))?;
        let (mut rebased, mut fallbacks) = (0, 0);
        // ストリーミング求解の結果は描き直し（前の値なし・全体で）をまたいで使う（同じ入力の同じ解析。キャッシュの上限が 0 でも
        // 解き直さない。M17 段 1）
        let mut presolved = Presolved::new();
        let mut first = self.area_pass(plan, inputs, cache, req, base, mon, false, &mut presolved);
        // 継ぎはぎの前の値の大きさ・形式・パレットが今と違い、範囲の描画が拒否した（変わりうる範囲が小さすぎた）：前の値なしで
        // 描き直す（PassError::Hole と同じく、遅いだけで正しい）
        if matches!(first, Err(PassError::Rebase)) {
            rebased += 1;
            first = self.area_pass(plan, inputs, cache, req, None, mon, false, &mut presolved);
        }
        let result = match first {
            Ok(r) => Ok(r),
            Err(PassError::Engine(e)) => Err(e),
            // 範囲の描画が申告した依存の外を読んだ：全体で描き直す（継ぎはぎもしない）
            Err(PassError::Hole) => {
                fallbacks += 1;
                match self.area_pass(plan, inputs, cache, req, None, mon, true, &mut presolved) {
                    Ok(r) => Ok(r),
                    Err(PassError::Engine(e)) => Err(e),
                    Err(PassError::Hole) => Err(EngineError::Internal(
                        "全体の描画で無効なタイルを読みました".into(),
                    )),
                    Err(PassError::Rebase) => Err(EngineError::Internal(
                        "前の値なしの描画で前の値の違いを拒否しました".into(),
                    )),
                }
            }
            Err(PassError::Rebase) => Err(EngineError::Internal(
                "前の値なしの描画で前の値の違いを拒否しました".into(),
            )),
        };
        result.map(|mut r| {
            r.stats.rebased += rebased;
            r.stats.fallbacks += fallbacks;
            r
        })
    }

    /// スポイト（E23）：等倍の計画の出力の 1 画素を、1×1 の範囲を描いて取得する（前の値は使わない）。画像の外・音声は None。
    /// 縮小したレベルの計画からは取得しない（`Unsupported`）。
    pub fn spoit(
        &self,
        plan: &Plan,
        inputs: &BTreeMap<InputId, FingerprintedInput>,
        cache: &mut NodeCache,
        at: &SpoitAt,
        mon: &dyn Monitor,
    ) -> Result<Option<Sample>, EngineError> {
        if plan.level != 0 {
            return Err(EngineError::Unsupported(
                "スポイトは等倍の計画でだけ取得します（縮小のレベルからは取得しません）".into(),
            ));
        }
        let req = AreaRequest {
            output: at.output,
            area: Area::rect(at.frame, IRect::new(at.x, at.y, 1, 1)),
        };
        let r = self.render_area(plan, inputs, cache, &req, None, mon)?;
        r.value.sample(at.frame, at.x, at.y)
    }

    /// 後ろからの走査（範囲の描画と見積もりが同じ部品を通る）：出力のノード `out_node` の範囲 `target` から、各ノードの要る
    /// 範囲を集める。範囲を持つノード（画像は `image_regional`、音声は `audio_ok`）は、要る範囲を値のタイル・チャンクに広げて
    /// 画像は各入力ポートへ `reach_for` で、音声は入力 0 へ `audio_reach` でコピーする。持たないノードは入力を全体で要る。外したノードは入力 0 へそのまま。ヒットする
    /// ノード（`is_hit`）で止める。要る範囲が空でも、利用側があるノードは要る（範囲の描画を持つノードは無効なタイル・チャンク
    /// だけの値を作る。利用側は形・メタデータだけを見る）。`full` なら範囲を持つノードはない。`pad` なら（見積もりだけ）、
    /// `out_node` のほかの音声の範囲を持つノードの要る区間を、チャンクに揃えたうえで両側へ 1 チャンク広げる（ストリームの間の窓の
    /// どれを描いても、要るチャンクの数がこれを超えない。`EstimateSpec::stream` とストリーミング求解の見積もり）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn region_needs(
        &self,
        plan: &Plan,
        shapes: &Shapes,
        out_node: NodeId,
        target: Area,
        full: bool,
        pad: bool,
        audio_ok: &AudioOk<'_>,
        is_hit: &dyn Fn(&PlannedNode) -> bool,
        analysis_hit: &dyn Fn(&PlannedNode, usize) -> Result<bool, EngineError>,
    ) -> Result<Needs, EngineError> {
        let mut need: BTreeMap<NodeId, Area> = BTreeMap::from([(out_node, target)]);
        let mut hits = BTreeSet::new();
        let mut regional: BTreeMap<NodeId, Area> = BTreeMap::new();
        for node in plan.nodes.iter().rev() {
            let Some(n_need) = need.get(&node.id).cloned() else {
                continue;
            };
            if node.enabled && is_hit(node) {
                hits.insert(node.id);
                continue;
            }
            let in_shapes = shapes.inputs_of(node)?;
            let mut add = |r: &PortRef, a: &Area| {
                if let PortRef::Node { id } = r {
                    need.entry(*id).or_default().union_with(a);
                }
            };
            if !node.enabled {
                if let Some(r) = node.inputs.first() {
                    add(r, &n_need);
                }
                continue;
            }
            enum Found {
                Image(Area, Vec<Reach>),
                Audio(Area, Reach),
            }
            let found = if full {
                None
            } else if let Some(reaches) = self.image_reaches(node, &in_shapes)? {
                Some(Found::Image(
                    round_to_tiles(&n_need, &node.inferred.shape),
                    reaches,
                ))
            } else if audio_ok(node, &in_shapes)? {
                let reach = node
                    .op
                    .audio_reach(node.params.as_ref(), &op_shapes(node, &in_shapes))?;
                let rounded = round_to_chunks(&n_need, &node.inferred.shape);
                let rounded = if pad && node.id != out_node {
                    pad_chunks(&rounded, &node.inferred.shape)
                } else {
                    rounded
                };
                Some(Found::Audio(rounded, reach))
            } else {
                None
            };
            match found {
                Some(Found::Image(rounded, reaches)) => {
                    for (r, reach) in node.inputs.iter().zip(&reaches) {
                        let in_need = reach.backward_in(&rounded, &node.inferred.shape);
                        add(r, &in_need);
                    }
                    regional.insert(node.id, rounded);
                }
                Some(Found::Audio(rounded, reach)) => {
                    let in_need = reach.backward_in(&rounded, &node.inferred.shape);
                    if let Some(r) = node.inputs.first() {
                        add(r, &in_need);
                    }
                    for r in node.inputs.iter().skip(1) {
                        add(r, &Area::All);
                    }
                    regional.insert(node.id, rounded);
                }
                None => {
                    for r in &node.inputs {
                        add(r, &Area::All);
                    }
                    // プレビューレベルの ScaledFullAnalysis など、`need_ports` が `inputs` と別ポート（等倍）を
                    // 指すときは、解析キャッシュにないときだけ等倍ポートを全体で要求する
                    for (k, r) in node.need_ports.iter().enumerate() {
                        if !analysis_hit(node, k)? {
                            add(r, &Area::All);
                        }
                    }
                }
            }
        }
        Ok(Needs {
            need,
            regional,
            hits,
        })
    }

    /// 画像の範囲を持つノードなら各入力ポートの `Reach`（`Op::REGION` で、申告した解析がなく、音声でなく、
    /// 全入力ポートの `reach_for` が `Global` でない。0 入力の `image.blank` は空の `Vec` で真。M20 段 2）。
    fn image_reaches(
        &self,
        node: &PlannedNode,
        in_shapes: &[Shape],
    ) -> Result<Option<Vec<Reach>>, EngineError> {
        if !node.enabled
            || !node.op.region()
            || !node.needs.is_empty()
            || matches!(node.inferred.shape, Shape::Audio { .. })
        {
            return Ok(None);
        }
        let shapes = op_shapes(node, in_shapes);
        let mut reaches = Vec::with_capacity(node.inputs.len());
        for port in 0..node.inputs.len() {
            let reach = node.op.reach_for(node.params.as_ref(), &shapes, port)?;
            if reach == Reach::Global {
                return Ok(None);
            }
            reaches.push(reach);
        }
        Ok(Some(reaches))
    }

    /// 画像の範囲を持つノードか（`Op::REGION` で、申告した解析がなく、音声でなく、全入力ポートの `reach_for` が `Global` でない）。
    fn image_regional(&self, node: &PlannedNode, in_shapes: &[Shape]) -> Result<bool, EngineError> {
        Ok(self.image_reaches(node, in_shapes)?.is_some())
    }

    #[allow(clippy::too_many_arguments)]
    fn area_pass(
        &self,
        plan: &Plan,
        inputs: &BTreeMap<InputId, FingerprintedInput>,
        cache: &mut NodeCache,
        req: &AreaRequest,
        base: Option<&Base<'_>>,
        mon: &dyn Monitor,
        full: bool,
        presolved: &mut Presolved,
    ) -> Result<AreaRender, PassError> {
        let mut stats = AreaStats::default();
        let cx = PassCx::new(self, plan, inputs)?;
        let Some((_, from, out_shape, quantize)) = plan.outputs.iter().find(|o| o.0 == req.output)
        else {
            return Err(bad_input(format!("出力 {} はありません", req.output.0)).into());
        };
        // 量子化した出力は、render・render_cached と同じく量子化の指紋で引く（`audio_output`）
        let out_fp = cx
            .fps
            .outputs
            .iter()
            .find(|o| o.0 == req.output)
            .map(|o| o.1)
            .ok_or_else(|| EngineError::Internal("出力の指紋がありません".into()))?;
        let finish = AudioFinish {
            quantize: quantize.as_ref(),
            out_fp,
            source: cx.source,
            area: clip_to_canvas(&req.area, out_shape),
        };
        // 入力をそのまま出す出力は、入力の値（全体。共有した実体なので、音声でも切らない）。量子化があれば共有した実体では
        // ないので、ほかの出力と同じく要求した区間のチャンクだけを量子化して切る
        let PortRef::Node { id: out_node } = from else {
            let (working_inputs, input_warnings) = if plan.working_color_space.is_some() {
                let mut set = BTreeSet::new();
                if let PortRef::Input { id } = *from {
                    set.insert(id);
                }
                let (vals, ws) = prepare_inputs_cached(
                    plan,
                    &cx.input_values,
                    &cx.input_fps,
                    Some(&set),
                    cache,
                    mon,
                )?;
                (Some(vals), ws)
            } else {
                (None, Vec::new())
            };
            let in_vals = working_inputs.as_ref().unwrap_or(&cx.input_values);
            let v = lookup(&BTreeMap::new(), in_vals, from)
                .ok_or_else(|| EngineError::Internal("出力の値がありません".into()))?;
            let (value, exact) = match (&v, quantize) {
                (Value::Audio(a), Some(_)) => finish.apply(cache, a, true, None, mon)?,
                _ => (v, true),
            };
            let origin = if exact {
                Origin::Exact
            } else {
                Origin::Partial
            };
            return Ok(AreaRender {
                output: req.output,
                value: PartialValue::new(value, origin),
                warnings: input_warnings,
                stats,
            });
        };
        // 描く範囲（呼び出し側の範囲は出力のキャンバスに切ってから使う。遠い座標の足し算のあふれと、畳みでオーバーレイが欠けるのを防ぐ）
        let target = if full {
            Area::All
        } else {
            clip_to_canvas(&req.area, out_shape)
        };
        let pass = self.port_pass(
            &cx, cache, *out_node, out_shape, target, base, full, &mut stats, presolved, mon,
        )?;
        let mut out_exact = pass.exact && pass.value.is_complete();
        let kept = pass.kept.as_ref().filter(|_| pass.patched);
        // 音声の値は要求した区間のチャンクだけを持つ（キャッシュにヒットした・全体で描いた出力も切る。表示の値を予算で数えないので、
        // 窓を動かしても溜まらないように。M13 段 1）。量子化も要求した区間のチャンクだけに適用する
        let value = match pass.value {
            Value::Audio(a) => {
                let (v, exact) = finish.apply(cache, &a, out_exact, kept, mon)?;
                out_exact = exact;
                v
            }
            v => v,
        };
        let origin = if plan.level != 0 {
            // 縮小のレベルの値は近似（保存・解析・照合に使わない）
            Origin::Scaled
        } else if out_exact {
            Origin::Exact
        } else if pass.patched {
            Origin::Patched
        } else {
            Origin::Partial
        };
        if !pass.patched {
            stats.reused_tiles = 0;
            stats.reused_chunks = 0;
        }
        Ok(AreaRender {
            output: req.output,
            value: PartialValue::new(value, origin),
            warnings: pass.warnings,
            stats,
        })
    }

    /// ノード `out_node` の出力を、範囲 `target`（キャンバスに切ったもの）だけ描く（範囲の描画の本体。`render_area` と、音声の
    /// ストリームの窓が使う）。`base` があれば、出力のノード（外したノードを通り抜けた先の範囲を持つノード）で前の値を継ぎはぎする。
    /// `full` なら全体で描く（範囲の描画が依存の外を読んだあとの描き直し）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn port_pass(
        &self,
        cx: &PassCx<'_>,
        cache: &mut NodeCache,
        out_node: NodeId,
        out_shape: &Shape,
        target: Area,
        base: Option<&Base<'_>>,
        full: bool,
        stats: &mut AreaStats,
        presolved: &mut Presolved,
        mon: &dyn Monitor,
    ) -> Result<PortPass, PassError> {
        let plan = cx.plan;
        let mut target = target;
        // 継ぎはぎする出力のノード（外したノードを通り抜けた先の、範囲を持つノード）と、描く範囲
        let mut patch: Option<Patch> = None;
        if let (Some(b), false) = (base, full) {
            let at = cx.through_disabled(out_node);
            // 音声は長さだけが違う前の値も受ける（長さだけが変わる編集操作。チャンクは両方にあって長さが同じときだけ共有する）
            let base_shape = b.value.shape();
            if let Some(n) = cx.index.get(&at).map(|i| &plan.nodes[*i])
                && (base_shape == n.inferred.shape
                    || super::delta::audio_length_only(&base_shape, &n.inferred.shape))
                && n.inferred.shape == *out_shape
            {
                let in_shapes = cx.shapes.inputs_of(n)?;
                let new_frames = match out_shape {
                    Shape::Audio {
                        frames: Dim::Exact(f),
                        ..
                    } => usize::try_from(*f).ok(),
                    _ => None,
                };
                match (b.value.value(), new_frames) {
                    (Value::Audio(prev), Some(frames)) => {
                        if self.audio_regional(n, &in_shapes)? && self.needs_ready(cx, cache, n)? {
                            let need =
                                chunks_covering(&round_to_chunks(&target, out_shape), frames);
                            let changed = chunks_covering(b.changed, frames);
                            let (draw, keep) = patch_target_audio(prev, &need, &changed, frames);
                            // 共有できるチャンクがなければ継ぎはぎしない。上流へ伝える範囲は描くチャンクの区間（畳まれても
                            // 大きくなるだけで保守的）、出力のノードのカーネルは描くチャンクの集合だけを描く
                            if !keep.is_empty() {
                                target = Area::samples(chunk_spans(&draw, frames));
                                patch = Some(Patch {
                                    node: at,
                                    base: Value::Audio(Arc::new(prev.keep_only(&keep))),
                                    draw: Some(draw),
                                });
                            }
                        }
                    }
                    (Value::Audio(_), None) => {}
                    (image, _) => {
                        if base_shape == n.inferred.shape && self.image_regional(n, &in_shapes)? {
                            let (draw, reused) = patch_target(image, &target, b.changed)?;
                            // 共有できるタイルがなければ継ぎはぎしない（前の値の形式・パレットが今と違いうる）
                            if reused > 0 {
                                stats.reused_tiles = reused;
                                target = draw;
                                patch = Some(Patch {
                                    node: at,
                                    base: invalidate(image, b.changed)?,
                                    draw: None,
                                });
                            }
                        }
                    }
                }
            }
        }
        // 1. 後ろから要る範囲を集める（`region_needs`。見積もりと同じ走査）。ヒットは走査のあとで引く
        let walk = {
            let cache_ref = &*cache;
            let presolved_ref = &*presolved;
            self.region_needs(
                plan,
                &cx.shapes,
                out_node,
                target,
                full,
                false,
                &|n, s| Ok(self.audio_regional(n, s)? && self.needs_ready(cx, cache_ref, n)?),
                &|n| {
                    n.enabled
                        && cx
                            .fps
                            .nodes
                            .get(&n.id)
                            .is_some_and(|fp| cache_ref.contains(fp))
                },
                &|n, k| {
                    let (Some(need), Some(port)) = (n.needs.get(k), n.need_ports.get(k)) else {
                        return Ok(false);
                    };
                    let Some(port_fp) = lookup(&cx.fps.nodes, &cx.input_fps, port) else {
                        return Ok(false);
                    };
                    let key = analysis_fingerprint(port_fp, need.id, need.v, &need.params)?;
                    Ok(presolved_ref.contains_key(&key) || cache_ref.contains_analysis(&key))
                },
            )?
        };
        let need = walk.need;
        let regional = walk.regional;
        let mut hits: BTreeMap<NodeId, (Value, Vec<Issue>, Vec<Issue>)> = BTreeMap::new();
        for id in &walk.hits {
            if let Some(fp) = cx.fps.nodes.get(id)
                && let Some(hit) = cache.hit(fp)
            {
                hits.insert(*id, hit);
            }
        }
        // 2. 作業色空間が指定されていれば、未キャッシュの必要ノードが読む入力だけを境界変換（キャッシュ引き＋警告収集）
        let (working_inputs, mut warnings) = if plan.working_color_space.is_some() {
            let mut needed_inputs = BTreeSet::new();
            for node in &plan.nodes {
                if !need.contains_key(&node.id) || hits.contains_key(&node.id) {
                    continue;
                }
                if !node.enabled {
                    if let Some(PortRef::Input { id }) = node.inputs.first() {
                        needed_inputs.insert(*id);
                    }
                    continue;
                }
                for r in node.inputs.iter().chain(&node.need_ports) {
                    if let PortRef::Input { id } = *r {
                        needed_inputs.insert(id);
                    }
                }
            }
            let (vals, ws) = prepare_inputs_cached(
                plan,
                &cx.input_values,
                &cx.input_fps,
                Some(&needed_inputs),
                cache,
                mon,
            )?;
            (Some(vals), ws)
        } else {
            (None, Vec::new())
        };
        let in_vals = working_inputs.as_ref().unwrap_or(&cx.input_values);
        // 3. 前から描く
        let mut values: BTreeMap<NodeId, Value> = BTreeMap::new();
        let mut exact: BTreeMap<NodeId, bool> = BTreeMap::new();
        // 前の値のタイルを実際に使ったか（出力のノードがキャッシュにヒットすれば使わない）
        let mut patched = false;
        for (i, node) in plan.nodes.iter().enumerate() {
            if mon.canceled() {
                return Err(EngineError::Canceled.into());
            }
            if !need.contains_key(&node.id) {
                stats.skipped += 1;
                continue;
            }
            let (out, is_exact) = if let Some((v, aw, mw)) = hits.remove(&node.id) {
                stats.hits += 1;
                // ヒットしたノードの描画を前回として保持する（render_cached と同じ。次の差分の適用の前の出力になる）
                if let Some(fp) = cx.fps.nodes.get(&node.id) {
                    let in_fps = node_input_fingerprints(plan, node, &cx.fps.nodes, &cx.input_fps)?;
                    cache.record_last(plan, node, in_fps, &cx.source, *fp, &aw, &mw);
                }
                let mut all = aw;
                all.extend(mw);
                push_warnings(&mut warnings, node.id, all);
                (v, true)
            } else if !node.enabled {
                let first = node.inputs.first().ok_or_else(|| {
                    EngineError::Internal("外したノードに入力がありません".into())
                })?;
                let first_exact = match first {
                    PortRef::Input { .. } => true,
                    PortRef::Node { id } => exact.get(id).copied().unwrap_or(false),
                };
                (pass_through_port(node, &values, in_vals)?, first_exact)
            } else {
                let ins = node_inputs(node, &values, in_vals)?;
                let in_shapes = cx.shapes.inputs_of(node)?;
                let mut empty_ports = Vec::with_capacity(node.inputs.len());
                for port in 0..node.inputs.len() {
                    empty_ports.push(is_shape_only_empty_port(node, &in_shapes, port)?);
                }
                let ins_exact = node.inputs.iter().enumerate().all(|(k, r)| {
                    empty_ports[k]
                        || match r {
                            PortRef::Input { .. } => true,
                            PortRef::Node { id } => exact.get(id).copied().unwrap_or(false),
                        }
                });
                let ins_complete = ins
                    .iter()
                    .enumerate()
                    .all(|(k, v)| empty_ports[k] || v.is_complete());
                let base_v = patch
                    .as_ref()
                    .filter(|p| p.node == node.id)
                    .map(|p| &p.base);
                let audio_node = matches!(node.inferred.shape, Shape::Audio { .. });
                let region: Option<Region> = match regional.get(&node.id) {
                    Some(rounded) if audio_node => {
                        // すべてのチャンクが要り、入力がどれも全体の値なら、全体の描画と同じなので全体で描く（等倍の値として
                        // キャッシュに入れられる）
                        let all_chunks = match node.inferred.shape {
                            Shape::Audio {
                                frames: Dim::Exact(n),
                                ..
                            } => usize::try_from(n).is_ok_and(|n| {
                                chunks_covering(rounded, n).count() == n.div_ceil(AUDIO_CHUNK)
                            }),
                            _ => false,
                        };
                        let whole = base_v.is_none() && all_chunks && ins_complete;
                        (!whole).then(|| Region::Chunks(rounded.clone()))
                    }
                    Some(rounded) => {
                        let geometry = out_geometry(node, &ins)?;
                        let tiles: FrameTiles = geometry
                            .iter()
                            .map(|(f, o, w, h)| {
                                let t = match rounded.frame_rects(*f) {
                                    Some(r) => Tiles::covering(*w, *h, TILE, &r, *o),
                                    None => Tiles::none(*w, *h, TILE),
                                };
                                (*f, t)
                            })
                            .collect();
                        // すべてのタイルが要り、入力がどれも全体の値なら、全体の描画と同じなので全体で描く（等倍の値として
                        // キャッシュに入れられる）
                        let whole =
                            base_v.is_none() && tiles.values().all(Tiles::is_full) && ins_complete;
                        (!whole).then_some(Region::Tiles(tiles))
                    }
                    _ => None,
                };
                if let Some(Region::Tiles(tiles)) = region {
                    stats.drawn_tiles += tiles.values().map(|t| t.count() as u64).sum::<u64>();
                    patched |= base_v.is_some();
                    let run = self.run_region(plan, node, &ins, &tiles, base_v, &cx.source, mon);
                    // 申告した依存の外（無効なタイル）を読んだら、範囲の描画を捨てる
                    if ins.iter().any(Value::holes_read) {
                        return Err(PassError::Hole);
                    }
                    let (v, aw, mw) = match run {
                        Ok(r) => r,
                        // 継ぎはぎの前の値の大きさ・形式・パレットが違う（範囲の描画の部品が内部エラーで拒否する）：前の値なしで
                        // 描き直す（render_area）。前の値なしでも同じエラーなら、そのとき返す
                        Err(EngineError::Internal(_)) if base_v.is_some() => {
                            return Err(PassError::Rebase);
                        }
                        Err(e) => return Err(e.at(node.id).into()),
                    };
                    stats.region_nodes += 1;
                    let mut all = aw;
                    all.extend(mw);
                    push_warnings(&mut warnings, node.id, all);
                    (v, false)
                } else if let Some(Region::Chunks(rounded)) = region {
                    patched |= base_v.is_some();
                    let draw = patch
                        .as_ref()
                        .filter(|p| p.node == node.id)
                        .and_then(|p| p.draw.as_ref());
                    let run = self.run_audio_region(
                        cx, cache, node, &ins, &rounded, draw, base_v, presolved, stats, mon,
                    );
                    // 申告した依存の外（無効なチャンク）を読んだら、範囲の描画を捨てる
                    if ins.iter().any(Value::holes_read) {
                        return Err(PassError::Hole);
                    }
                    let r = match run {
                        Ok(r) => r,
                        Err(EngineError::Internal(_)) if base_v.is_some() => {
                            return Err(PassError::Rebase);
                        }
                        Err(e) => return Err(e.at(node.id).into()),
                    };
                    stats.region_nodes += 1;
                    stats.drawn_chunks += r.drawn;
                    stats.shared_chunks += r.shared;
                    let mut all = r.apply_warnings;
                    all.extend(r.map_warnings);
                    push_warnings(&mut warnings, node.id, all);
                    (r.value, false)
                } else {
                    // 全体で描くノードの入力（と解析入力で手元にある値）は、`Reach::Empty` 確定形ポートを除き全体の値であること
                    let need_vals = node_need_values(node, &values, in_vals);
                    if !ins_complete || !need_vals.iter().flatten().all(Value::is_complete) {
                        return Err(PassError::Hole);
                    }
                    let need_exact = node.need_ports.iter().zip(&need_vals).all(|(r, v)| {
                        v.is_none()
                            || match r {
                                PortRef::Input { .. } => true,
                                PortRef::Node { id } => exact.get(id).copied().unwrap_or(false),
                            }
                    });
                    let all_exact = ins_exact && need_exact;
                    let need_fps = node_need_fingerprints(node, &cx.fps.nodes, &cx.input_fps)?;
                    let run = match cx.fps.nodes.get(&node.id).copied().filter(|_| all_exact) {
                        // 入力がどれも等倍で全体を描いた値なら、render_cached の外れの経路と同じ（継ぎ目の縮小の差分・差分の
                        // 適用・解析のキャッシュ・由来 Exact で入れる）。描画を前回として保持する
                        Some(fp) => {
                            let in_fps =
                                node_input_fingerprints(plan, node, &cx.fps.nodes, &cx.input_fps)?;
                            let run = self.draw_miss(
                                plan,
                                node,
                                &ins,
                                &in_fps,
                                &need_vals,
                                &need_fps,
                                &cx.source,
                                fp,
                                cache,
                                &RenderOptions::default(),
                                Some(&mut *presolved),
                                mon,
                            )?;
                            if ins.iter().any(Value::holes_read) {
                                return Err(PassError::Hole);
                            }
                            cache.record_last(
                                plan,
                                node,
                                in_fps,
                                &cx.source,
                                fp,
                                &run.apply_warnings,
                                &run.map_warnings,
                            );
                            run
                        }
                        // 入力が範囲の描画で作った値（全体を覆う）：申告した解析は、この描画の中の表・キャッシュにあれば
                        // 使い、なければ値に適用して解いて表に入れる（入力は全体の値なので、同じ入力の指紋の結果と同じ。
                        // M17 段 1：状態の表を同じ描画の中で解き直さない）
                        None => {
                            let run = self.run_node(
                                plan,
                                node,
                                &ins,
                                &need_vals,
                                &cx.source,
                                mon,
                                &mut |k, need, v, a, acx| {
                                    let Some(fp) = need_fps.get(k) else {
                                        let v = v.ok_or_else(|| {
                                            EngineError::Internal(
                                                "解析する入力の値がありません".into(),
                                            )
                                        })?;
                                        return a.run_any(&need.params, v, acx);
                                    };
                                    let key =
                                        analysis_fingerprint(*fp, need.id, need.v, &need.params)?;
                                    if let Some(out) = presolved.get(&key).cloned() {
                                        return Ok(out);
                                    }
                                    if let Some(out) = cache.get_analysis(&key) {
                                        presolved.insert(key, out.clone());
                                        return Ok(out);
                                    }
                                    let v = v.ok_or_else(|| {
                                        EngineError::Internal("解析する入力の値がありません".into())
                                    })?;
                                    let out = a.run_any(&need.params, v, acx)?;
                                    presolved.insert(key, out.clone());
                                    Ok(out)
                                },
                            )?;
                            if ins.iter().any(Value::holes_read) {
                                return Err(PassError::Hole);
                            }
                            run
                        }
                    };
                    stats.full_nodes += 1;
                    let mut all = run.apply_warnings;
                    all.extend(run.map_warnings);
                    push_warnings(&mut warnings, node.id, all);
                    (run.value, all_exact)
                }
            };
            check_node_shape(node, &out)?;
            values.insert(node.id, out);
            exact.insert(node.id, is_exact);
            for id in plan.released_after(i) {
                if *id != out_node {
                    values.remove(id);
                }
            }
        }
        let value = values
            .remove(&out_node)
            .ok_or_else(|| EngineError::Internal("出力の値がありません".into()))?;
        // 音声の継ぎはぎで前の値から共有したチャンクは、描いたあとの値で実際に実体を共有したもので数える（共有すると決めた
        // チャンクを描き直していれば、量子化はそれに再適用する。数え方のエラーで量子化をスキップしない）
        let kept = match (&patch, &value) {
            (
                Some(Patch {
                    base: Value::Audio(b),
                    draw: Some(_),
                    ..
                }),
                Value::Audio(a),
            ) if patched => {
                let set = shared_chunks(a, b);
                stats.reused_chunks = set.count() as u64;
                Some(set)
            }
            _ => None,
        };
        Ok(PortPass {
            value,
            warnings,
            exact: exact.get(&out_node).copied().unwrap_or(false),
            patched,
            kept,
        })
    }

    /// 範囲を持つノード 1 つを、`tiles` のタイルだけ描く（全体の描画と同じ `apply_node` を通る：持ち上げ・写像方法の確認・
    /// メタデータの写像は同じで、操作の呼び方だけが `apply_region`。持ち上げたときはフレームごとのタイルと前の値のフレーム）。
    /// 返すのは値と、操作の警告と、コピーしたときの警告。
    #[allow(clippy::too_many_arguments)]
    fn run_region(
        &self,
        plan: &Plan,
        node: &PlannedNode,
        ins: &[Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        source: &Digest,
        mon: &dyn Monitor,
    ) -> Result<(Value, Vec<Issue>, Vec<Issue>), EngineError> {
        let mut cx = ApplyCx::new(mon, &self.limits, node_seed(node, source), plan.rules)
            .with_working_color_space(plan.working_color_space);
        let none = || {
            EngineError::Internal(format!(
                "{} は範囲の描画を持つと申告しましたが、apply_region が None を返しました",
                node.op.id()
            ))
        };
        let params = node.params.as_ref();
        let (value, _state, map_warnings) =
            apply_node(plan.rules, node, ins, &mut cx, &mut |refs, frame, cx| {
                let Some(i) = frame else {
                    return node
                        .op
                        .apply_region(params, refs, tiles, base, cx)
                        .ok_or_else(none)?;
                };
                // 持ち上げた操作：フレーム i のタイルと、前の値のフレーム i（入力のフレームの列のメタデータを持った 1 枚の画像）
                let Some(Value::Frames(frames)) = ins.first() else {
                    return Err(EngineError::Internal(
                        "持ち上げの入力がフレームの列ではありません".into(),
                    ));
                };
                let frame_base = match base {
                    Some(Value::Frames(b)) if b.frames().len() == frames.frames().len() => {
                        b.frames().get(i).map(|bf| {
                            Value::Image(Arc::new(Image {
                                px: bf.px.clone(),
                                meta: frames.meta.clone(),
                            }))
                        })
                    }
                    Some(_) => {
                        return Err(EngineError::Internal(
                            "範囲の描画の前の値の形が違います".into(),
                        ));
                    }
                    None => None,
                };
                let n = u32::try_from(i).unwrap_or(u32::MAX);
                let frame_tiles: FrameTiles = tiles
                    .get(&n)
                    .map(|t| BTreeMap::from([(0, t.clone())]))
                    .unwrap_or_default();
                node.op
                    .apply_region(params, refs, &frame_tiles, frame_base.as_ref(), cx)
                    .ok_or_else(none)?
            })?;
        Ok((value, cx.warnings, map_warnings))
    }
}

/// 範囲の描画の音声の出力の仕上げ（量子化と、要求した区間のチャンクへの切り出し。M13 段 1。docs/editing.md §12.5）。
struct AudioFinish<'a> {
    quantize: Option<&'a Quantize>,
    /// 出力の指紋（量子化した全体をキャッシュで引くキー）。
    out_fp: Fingerprint,
    source: Digest,
    /// 呼び出し側の範囲（出力のキャンバスに切ったもの）。
    area: Area,
}

impl AudioFinish<'_> {
    /// 出力の音声 `a`（`exact` は等倍で全体を描いた値か、`kept` は継ぎはぎで前の値から共有した量子化済みのチャンク）に量子化を
    /// 適用、要求した区間のチャンク（want）だけを持つ値にする。返すのは（値, 等倍で全体を描いた値のままか）。
    ///
    /// - 量子化した全体がキャッシュにあるか、等倍の全体の値で want がすべてのチャンクを覆うときは、`render_cached` と同じ部品
    ///   `quantized_output`（なければ量子化して `Exact` で入れる）。
    /// - そうでなければ、want の有効なチャンクのうち `kept` でないものだけを量子化する（全体を量子化してから切らない。表示の
    ///   値と見積もり（§12.10）が要求した区間に収まり、遅延のソースも want の分しか読まない）。
    /// - 最後に want の外を無効にする（切ったら等倍の全体の値ではない）。
    fn apply(
        &self,
        cache: &mut NodeCache,
        a: &Arc<Audio>,
        exact: bool,
        kept: Option<&ChunkSet>,
        mon: &dyn Monitor,
    ) -> Result<(Value, bool), EngineError> {
        let want = chunks_covering(&self.area, a.frames());
        let covers_all = want.count() == a.chunk_count();
        let (out, mut exact) = match self.quantize {
            None => (a.clone(), exact),
            Some(q) if cache.contains(&self.out_fp) || (exact && covers_all) => {
                match quantized_output(cache, a, q, self.out_fp, &self.source, false, mon)? {
                    Value::Audio(v) => (v, true),
                    _ => {
                        return Err(EngineError::Internal(
                            "量子化した値が音声ではありません".into(),
                        ));
                    }
                }
            }
            Some(q) => {
                let mut fresh = a.valid_chunks();
                fresh.intersect_with(&want);
                if let Some(kept) = kept {
                    fresh.subtract(kept);
                }
                match crate::audio::quantize(a, q, &self.source, Some(&fresh), mon)? {
                    Value::Audio(v) => (v, false),
                    _ => {
                        return Err(EngineError::Internal(
                            "量子化した値が音声ではありません".into(),
                        ));
                    }
                }
            }
        };
        let mut keep = out.valid_chunks();
        if keep.iter().any(|k| !want.contains(k)) {
            keep.intersect_with(&want);
            exact = false;
            return Ok((Value::Audio(Arc::new(out.keep_only(&keep))), exact));
        }
        Ok((Value::Audio(out), exact))
    }
}

/// `a` のチャンクのうち、`b` の同じ番号のチャンクと全チャンネルで実体を共有しているもの（どちらでも有効で、長さが同じ）。
fn shared_chunks(a: &Audio, b: &Audio) -> ChunkSet {
    let mut set = ChunkSet::empty(a.chunk_count());
    if a.rate() != b.rate() || a.channels() != b.channels() {
        return set;
    }
    for k in a.valid_chunks().iter() {
        if k < b.chunk_count()
            && a.chunk_range(k).len() == b.chunk_range(k).len()
            && (0..a.channels()).all(|ch| a.same_chunk(b, ch, k))
        {
            set.insert(k);
        }
    }
    set
}

/// 計画の値の形（入力とノード）。
pub(super) struct Shapes {
    inputs: BTreeMap<InputId, Shape>,
    nodes: BTreeMap<NodeId, Shape>,
}

impl Shapes {
    pub(super) fn of(plan: &Plan) -> Self {
        Self {
            inputs: plan.inputs.clone(),
            nodes: plan
                .nodes
                .iter()
                .map(|n| (n.id, n.inferred.shape))
                .collect(),
        }
    }

    /// ポートの値の形。
    pub(super) fn port(&self, r: &PortRef) -> Option<Shape> {
        lookup(&self.nodes, &self.inputs, r)
    }

    /// ノードの入力の形（計画の順）。
    pub(super) fn inputs_of(&self, node: &PlannedNode) -> Result<Vec<Shape>, EngineError> {
        node.inputs
            .iter()
            .map(|r| lookup(&self.nodes, &self.inputs, r))
            .collect::<Option<_>>()
            .ok_or_else(|| EngineError::Internal("ノードの入力の形がありません".into()))
    }
}

/// 要る範囲を、出力の値のタイル（[`TILE`]）の格子に広げる（範囲の描画はタイルごとに描くので、入力に要る範囲はタイルの
/// 矩形から逆写像する）。1 枚の画像とキャンバスいっぱいのフレームの列は格子が 0 から始まるので大きさを知らなくてよい。
/// トリムしたフレームの列（位置が値にしかない）は、そのフレームの全体にする（段 10 はフレーム単位の全体まで）。
fn round_to_tiles(area: &Area, shape: &Shape) -> Area {
    let Area::Pixels(map) = area else {
        return area.clone();
    };
    let aligned = matches!(
        shape,
        Shape::Image { .. }
            | Shape::Frames {
                full: Fullness::Full,
                ..
            }
    );
    let t = i64::from(TILE);
    let out = map
        .iter()
        .map(|(f, rects)| {
            if rects.is_whole() || !aligned {
                return (*f, Rects::whole());
            }
            let mut r = Rects::new();
            for q in rects.rects() {
                let x0 = q.x.max(0).div_euclid(t) * t;
                let y0 = q.y.max(0).div_euclid(t) * t;
                let x1 = q.right().max(0).saturating_add(t - 1).div_euclid(t) * t;
                let y1 = q.bottom().max(0).saturating_add(t - 1).div_euclid(t) * t;
                if x0 < x1 && y0 < y1 {
                    r.push(IRect::new(
                        x0,
                        y0,
                        u32::try_from(x1 - x0).unwrap_or(u32::MAX),
                        u32::try_from(y1 - y0).unwrap_or(u32::MAX),
                    ));
                }
            }
            (*f, r)
        })
        .collect();
    Area::pixels(out)
}

/// 呼び出し側の範囲を、出力の形のキャンバスに切る：画像・フレームの列は [0, 幅) × [0, 高さ) とフレームの数（大きさの決まって
/// いない軸は上限で切る。フレームはキャンバスからはみ出さない）、音声は長さまで。フレーム全体・`All` はそのまま。
pub(super) fn clip_to_canvas(area: &Area, shape: &Shape) -> Area {
    let side = |d: crate::shape::Dim| u32::try_from(d.max()).unwrap_or(u32::MAX);
    match (area, shape) {
        (Area::Pixels(map), Shape::Image { w, h, .. } | Shape::Frames { w, h, .. }) => {
            let count = match shape {
                Shape::Frames { count, .. } => count.max(),
                _ => 1,
            };
            let canvas = IRect::new(0, 0, side(*w), side(*h));
            Area::pixels(
                map.iter()
                    .filter(|(f, _)| u64::from(**f) < count)
                    .map(|(f, rects)| {
                        if rects.is_whole() {
                            return (*f, Rects::whole());
                        }
                        let mut out = Rects::new();
                        for r in rects.clipped(&canvas) {
                            out.push(r);
                        }
                        (*f, out)
                    })
                    .collect(),
            )
        }
        (Area::Samples(spans), Shape::Audio { frames, .. }) => {
            let n = frames.max();
            let mut out = Spans::new();
            for (a, b) in spans.spans() {
                out.push((*a).min(n), (*b).min(n));
            }
            Area::samples(out)
        }
        _ => area.clone(),
    }
}

/// 範囲を持つノードの出力の、フレームごとの（番号, キャンバスの中の位置, 幅, 高さ）。画素ごとに依る操作（`Reach::Same`）は
/// 入力の値と同じ形、ほかは推論した形（大きさが決まっている。決まっていなければ `reach` が `Global`）。
fn out_geometry(
    node: &PlannedNode,
    ins: &[Value],
) -> Result<Vec<(u32, IPoint, u32, u32)>, EngineError> {
    let origin = IPoint { x: 0, y: 0 };
    let exact = |d: crate::shape::Dim| d.exact().and_then(|v| u32::try_from(v).ok());
    match node.inferred.shape {
        Shape::Image { w, h, .. } => match (exact(w), exact(h)) {
            (Some(w), Some(h)) => Ok(vec![(0, origin, w, h)]),
            _ => Ok(frames_of(ins.first().ok_or_else(missing)?)
                .into_iter()
                .map(|(i, px, o)| (i, o, px.width(), px.height()))
                .collect()),
        },
        Shape::Frames { .. } if node.lifted => {
            let (Shape::Frames { count, w, h, .. }, Some(first)) =
                (node.inferred.shape, ins.first())
            else {
                return Err(missing());
            };
            let n = match first {
                Value::Frames(fr) => fr.frames().len(),
                _ => 0,
            };
            let (Some(w), Some(h)) = (exact(w), exact(h)) else {
                return Err(EngineError::Internal(
                    "持ち上げた範囲の描画の大きさが決まっていません".into(),
                ));
            };
            let _ = count;
            Ok((0..n)
                .map(|i| (u32::try_from(i).unwrap_or(u32::MAX), origin, w, h))
                .collect())
        }
        // 持ち上げないフレームの列の操作は、画素ごとに依るもの（形・位置は入力のまま）
        Shape::Frames { .. } => Ok(frames_of(ins.first().ok_or_else(missing)?)
            .into_iter()
            .map(|(i, px, o)| (i, o, px.width(), px.height()))
            .collect()),
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => Err(EngineError::Internal(
            "画像・フレーム以外には範囲の描画を適用できません".into(),
        )),
    }
}

fn missing() -> EngineError {
    EngineError::Internal("範囲の描画の入力がありません".into())
}

/// 継ぎはぎで描く範囲：要る範囲のタイルのうち、前の値で無効か、変わりうる範囲に掛かるもの。返すのは (描く範囲, 前の値から
/// 共有するタイルの数)。
fn patch_target(base: &Value, need: &Area, changed: &Area) -> Result<(Area, u64), EngineError> {
    let need_tiles = tiles_in(base, need, TILE);
    let changed_tiles = tiles_in(base, changed, TILE);
    let mut out = BTreeMap::new();
    let mut reused = 0u64;
    for (f, px, origin) in frames_of(base) {
        let (Some(n), Some(c)) = (need_tiles.get(&f), changed_tiles.get(&f)) else {
            continue;
        };
        let mut keep = px.valid_tiles();
        keep.subtract(c)?;
        keep.intersect_with(n)?;
        reused += keep.count() as u64;
        let mut draw = n.clone();
        draw.subtract(&keep)?;
        out.insert(f, draw.to_rects(origin));
    }
    Ok((Area::pixels(out), reused))
}
