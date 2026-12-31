//! 変わった範囲（docs/editing.md §12。段 10。E31）。
//!
//! 2 段で求める：
//! 1. 描く前の推論（[`Engine::delta`]）：前後の計画を NodeId で対応させ、ノードごとに変わりうる範囲を保守的に求める。
//!    新しい・消えたノード、操作の ID・バージョン、入力のつなぎ、シード、規則・レベル、元、推論した形が違えば全体。外す・入れるは
//!    `effect`、引数の違いは `param_change`、上流の違いは `Reach::forward` で写像する（引数と上流の両方が変われば和。三角不等式）。
//!    上流の全体は、画素だけの変化と分かる形（Indexed8 以外）のときだけ入力の矩形に開いて写像する（Indexed8 はパレットだけが
//!    変わりうるので全体のまま）。
//! 2. 描いたあとの絞り込み（[`refine`]）：手元に持っている前の出力の値と今の値のタイルを `Arc::ptr_eq` で比べ、
//!    共有したままのタイル（前の値で有効なもの）を外す（番地を保持して比べない。前の値がなければ推論のまま。docs/editing.md §12.6）。報告の単位は
//!    [`VIEW_TILE`]。
//!
//! `render_cached` は前回の計画・入力の指紋・出力の値を [`NodeCache`] に持ち、結果に [`Changed`] を付ける。

use std::collections::BTreeMap;
use std::sync::Arc;

use super::cache::{CachedOutput, Fingerprint, FingerprintedInput, NodeCache};
use super::region::{Area, Reach, Spans, Tiles, VIEW_TILE, frames_of};
use super::{Engine, Plan, PlannedNode, lookup, op_shapes};
use crate::digest::Digest;
use crate::doc::{InputId, NodeId, OutputId, PortRef};
use crate::error::EngineError;
use crate::geom::IRect;
use crate::shape::Shape;
use crate::value::{AUDIO_CHUNK, Audio, ChunkSet, PixelFormat, TILE, Value};

/// ノードと出力ごとの、前の計画から変わりうる範囲（保守的。キャンバスの座標・音声の区間）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delta {
    /// 今の計画のノードごとの範囲。
    pub nodes: BTreeMap<NodeId, Area>,
    /// 今の計画の出力ごとの範囲。
    pub outputs: Vec<(OutputId, Area)>,
}

/// 出力 1 つの変わった範囲（描いたあとに報告するもの）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputChange {
    /// 全体（前の値がない・形が変わった・全体に依る操作が作り直した）。
    All,
    /// 画像：フレームの番号ごとの、変わったタイル（1 辺 [`VIEW_TILE`]、フレームの画像の座標）。変わったタイルのない
    /// フレームは持たない（空の表は何も変わっていない）。
    Tiles(BTreeMap<u32, Tiles>),
    /// 音声：変わった区間（空は何も変わっていない）。
    Samples(Spans),
}

impl OutputChange {
    /// 何も変わっていなければ true。
    pub fn is_empty(&self) -> bool {
        match self {
            Self::All => false,
            Self::Tiles(map) => map.values().all(Tiles::is_empty),
            Self::Samples(s) => s.is_empty(),
        }
    }
}

/// `render_cached` の、前回の描画から変わった範囲。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    /// 解像度のレベル（0 は等倍）。
    pub level: u8,
    /// 出力ごとの変わった範囲（計画の出力の順）。
    pub per_output: Vec<(OutputId, OutputChange)>,
    /// メタデータ（格子・ピボット・スライス・ループ点など）か、フレームの表示時間・繰り返しが変わったら true（前の値が
    /// なければ true）。
    pub meta_changed: bool,
}

/// 前回の `render_cached`（ノードのキャッシュが持つ。出力の値は、変わったタイルを `Arc::ptr_eq` で比べるために持つ）。
pub(crate) struct PrevRender {
    plan: Plan,
    inputs: BTreeMap<InputId, (Fingerprint, Digest)>,
    outputs: Vec<(OutputId, Value)>,
}

/// 入力の（指紋, 元）。推論はこれだけを見る（前回の描画・表示は入力の値を持たない）。
pub(super) fn stamps(
    inputs: &BTreeMap<InputId, FingerprintedInput>,
) -> BTreeMap<InputId, (Fingerprint, Digest)> {
    inputs
        .iter()
        .map(|(k, v)| (*k, (v.fingerprint, v.source)))
        .collect()
}

impl Engine {
    /// 前の計画 `prev`（入力 `prev_inputs`）から今の計画 `next`（入力 `next_inputs`）へ、ノードと出力ごとに変わりうる範囲
    /// （描かない。保守的：前後を全体で描いた差は、必ずこの範囲に入る。E31）。入力の値は指紋と元で比べる。
    pub fn delta(
        &self,
        prev: &Plan,
        prev_inputs: &BTreeMap<InputId, FingerprintedInput>,
        next: &Plan,
        next_inputs: &BTreeMap<InputId, FingerprintedInput>,
    ) -> Result<Delta, EngineError> {
        infer(prev, &stamps(prev_inputs), next, &stamps(next_inputs))
    }
}

/// 入力とノードごとの値（`PortRef` で引く）。
struct Ports<T> {
    inputs: BTreeMap<InputId, T>,
    nodes: BTreeMap<NodeId, T>,
}

impl<T: Clone> Ports<T> {
    fn get(&self, r: &PortRef) -> Option<T> {
        lookup(&self.nodes, &self.inputs, r)
    }
}

/// 計画の値の形（ノードと入力）。
fn shapes_of(plan: &Plan) -> Ports<Shape> {
    Ports {
        inputs: plan.inputs.clone(),
        nodes: plan
            .nodes
            .iter()
            .map(|n| (n.id, n.inferred.shape))
            .collect(),
    }
}

/// すべてが変わったとみなす推論。
fn everything(next: &Plan) -> Delta {
    Delta {
        nodes: next.nodes.iter().map(|n| (n.id, Area::All)).collect(),
        outputs: next.outputs.iter().map(|o| (o.0, Area::All)).collect(),
    }
}

/// 推論の本体（入力は（指紋, 元）で比べる。[`stamps`]）。
pub(super) fn infer(
    prev: &Plan,
    prev_in: &BTreeMap<InputId, (Fingerprint, Digest)>,
    next: &Plan,
    next_in: &BTreeMap<InputId, (Fingerprint, Digest)>,
) -> Result<Delta, EngineError> {
    // 規則・レベル・エンジン・作業色空間が違えば、メタデータの写像方法・値の大きさ・登録表・入力境界の色が違いうる
    if prev.rules != next.rules
        || prev.level != next.level
        || prev.engine != next.engine
        || prev.working_color_space != next.working_color_space
    {
        return Ok(everything(next));
    }
    // 元（主の入力の内容のハッシュ）は、すべてのノードのシードに入る
    let source = |plan: &Plan, ins: &BTreeMap<InputId, (Fingerprint, Digest)>| {
        plan.primary.and_then(|id| ins.get(&id)).map(|v| v.1)
    };
    if source(prev, prev_in) != source(next, next_in) {
        return Ok(everything(next));
    }
    let mut areas: Ports<Area> = Ports {
        inputs: BTreeMap::new(),
        nodes: BTreeMap::new(),
    };
    for (id, shape) in &next.inputs {
        let same = prev.inputs.get(id) == Some(shape)
            && prev_in.get(id).map(|v| v.0) == next_in.get(id).map(|v| v.0);
        let area = if same { Area::Empty } else { Area::All };
        areas.inputs.insert(*id, area);
    }
    let prev_nodes: BTreeMap<NodeId, &Arc<PlannedNode>> =
        prev.nodes.iter().map(|n| (n.id, n)).collect();
    let (prev_shapes, next_shapes) = (shapes_of(prev), shapes_of(next));
    for n in &next.nodes {
        let ins: Vec<Area> = n
            .inputs
            .iter()
            .map(|r| areas.get(r).unwrap_or(Area::All))
            .collect();
        let in_shapes: Vec<Shape> = n
            .inputs
            .iter()
            .map(|r| next_shapes.get(r))
            .collect::<Option<_>>()
            .ok_or_else(|| EngineError::Internal("ノードの入力の形がありません".into()))?;
        let mut area = match prev_nodes.get(&n.id) {
            Some(p) => {
                let prev_in_shapes: Option<Vec<Shape>> =
                    p.inputs.iter().map(|r| prev_shapes.get(r)).collect();
                node_delta(p, n, &ins, &in_shapes, prev_in_shapes.as_deref())?
            }
            None => Area::All,
        };
        if n.enabled
            && n.needs.iter().zip(&n.need_ports).any(|(need, r)| {
                n.inputs.get(need.input) != Some(r) && !areas.get(r).unwrap_or(Area::All).is_empty()
            })
        {
            area = Area::All;
        }
        areas.nodes.insert(n.id, area);
    }
    let nodes = areas.nodes.clone();
    let prev_outputs: BTreeMap<OutputId, _> = prev.outputs.iter().map(|o| (o.0, o)).collect();
    let outputs = next
        .outputs
        .iter()
        .map(|(id, from, shape, q)| {
            let same = prev_outputs.get(id).is_some_and(|p| {
                p.1 == *from && (p.2 == *shape || audio_length_only(&p.2, shape)) && p.3 == *q
            });
            let area = if same {
                areas.get(from).unwrap_or(Area::All)
            } else {
                Area::All
            };
            (*id, area)
        })
        .collect();
    Ok(Delta { nodes, outputs })
}

/// 持ち上げる操作の 1 フレームの範囲を、フレームの列に広げる。
fn lifted(node: &PlannedNode, in_shapes: &[Shape], area: Area) -> Area {
    match (node.lifted, in_shapes.first()) {
        (true, Some(Shape::Frames { count, .. })) => area.lift(*count),
        _ => area,
    }
}

/// 各入力ポートの上流の範囲 `ins` を、ポートごとの申告（`Op::reach_for`）で順方向に写像した和集合（M20 段 2）。
///
/// 上流の `All` は「画素の外（パレット）まで変わったかもしれない」を含む。入力の矩形に開いて写像する（位置を写像する申告で、広げた
/// キャンバスの縁などを外す）のは、画素だけの変化と分かるとき（[`pixels_only`]）に限り、ほかは `All` のまま（段 10 の検証の
/// D2。docs/editing.md §12.6：上流でパレットだけが変わると、canvas の縁の番号・出力のパレットも変わるのに、入力を写像した矩形
/// だけになっていた）。ただし `Reach::Empty` はその入力ポートに一切依らない申告なので、入力が変わっても `Empty`。
fn forward(node: &PlannedNode, ins: &[Area], in_shapes: &[Shape]) -> Result<Area, EngineError> {
    if ins.iter().all(Area::is_empty) {
        return Ok(Area::Empty);
    }
    let shapes = op_shapes(node, in_shapes);
    let mut out = Area::Empty;
    for (k, a) in ins.iter().enumerate() {
        if a.is_empty() {
            continue;
        }
        let reach = node.op.reach_for(node.params.as_ref(), &shapes, k)?;
        let part = if reach == Reach::Empty {
            Area::Empty
        } else {
            match in_shapes.get(k) {
                Some(s) if !a.is_all() || pixels_only(s) => reach.forward_in(a, s),
                Some(_) => Area::All,
                None => reach.forward(a),
            }
        };
        out.union_with(&part);
        if out.is_all() {
            return Ok(Area::All);
        }
    }
    Ok(out)
}

/// 形が同じ値どうしの違いが、画素（サンプル）だけに限られる形なら true。形（大きさ・形式・フレームの数・キャンバスいっぱいか）は
/// `node_delta` が前後で同じことを確認している。パレットは形に現れないので、Indexed8 は形が同じでもパレットだけが違いうる
/// （false）。メタデータの違いは画素の範囲に入れない（`meta_changed` で別に報告する）。
fn pixels_only(s: &Shape) -> bool {
    match s {
        Shape::Image { fmt, .. } | Shape::Frames { fmt, .. } => *fmt != PixelFormat::Indexed8,
        Shape::Audio { .. } => true,
        Shape::Font { .. } | Shape::Lut { .. } => false,
    }
}

/// ノード 1 つの変わりうる範囲。
fn node_delta(
    p: &PlannedNode,
    n: &PlannedNode,
    ins: &[Area],
    in_shapes: &[Shape],
    prev_in_shapes: Option<&[Shape]>,
) -> Result<Area, EngineError> {
    let same_frame = p.op.id() == n.op.id()
        && p.op.version() == n.op.version()
        && p.inputs == n.inputs
        && p.need_ports == n.need_ports
        && p.seed == n.seed
        && p.lifted == n.lifted
        && p.inferred.shape == n.inferred.shape
        && prev_in_shapes == Some(in_shapes);
    if !same_frame {
        // 音声の長さだけが変わる編集操作（同じ操作・同じつなぎで、形の違いが音声の長さだけ）は、末尾の区間と操作の申告に絞る
        let length_only = p.op.id() == n.op.id()
            && p.op.version() == n.op.version()
            && p.inputs == n.inputs
            && p.seed == n.seed
            && !p.lifted
            && !n.lifted
            && audio_length_only(&p.inferred.shape, &n.inferred.shape)
            && prev_in_shapes.is_some_and(|pi| {
                pi.len() == in_shapes.len()
                    && pi
                        .iter()
                        .zip(in_shapes)
                        .all(|(a, b)| a == b || audio_length_only(a, b))
            });
        return match (length_only, prev_in_shapes) {
            (true, Some(pi)) => length_delta(p, n, ins, in_shapes, pi),
            _ => Ok(Area::All),
        };
    }
    let first = ins.first().cloned().unwrap_or_default();
    let shapes = op_shapes(n, in_shapes);
    Ok(match (p.enabled, n.enabled) {
        (false, false) => first,
        // 外した：前の出力は op(前の入力)、今は今の入力。差は「op が入力 0 から変えた範囲」と「入力 0 の差」の和
        (true, false) => {
            let effect = lifted(p, in_shapes, p.op.effect(p.params.as_ref(), &shapes)?);
            effect.union(&first)
        }
        (false, true) => {
            let effect = lifted(n, in_shapes, n.op.effect(n.params.as_ref(), &shapes)?);
            effect.union(&first)
        }
        (true, true) if p.key == n.key => forward(n, ins, in_shapes)?,
        (true, true) => {
            let change = lifted(
                n,
                in_shapes,
                n.op.param_change(p.params.as_ref(), n.params.as_ref(), &shapes)?,
            );
            change.union(&forward(n, ins, in_shapes)?)
        }
    })
}

/// 2 つの形が、レート・チャンネルの同じ（長さの決まった）音声で、長さだけが違うなら true（M13 段 1）。
pub(super) fn audio_length_only(a: &Shape, b: &Shape) -> bool {
    match (a, b) {
        (
            Shape::Audio {
                rate: r1,
                channels: c1,
                frames: crate::shape::Dim::Exact(f1),
            },
            Shape::Audio {
                rate: r2,
                channels: c2,
                frames: crate::shape::Dim::Exact(f2),
            },
        ) => r1 == r2 && c1 == c2 && f1 != f2,
        _ => false,
    }
}

/// 音声の長さだけが変わる編集操作の範囲（M13 段 1。docs/editing.md §12.6）：(a) 自分の尻 [min(旧長さ, 新長さ), max(…))（新しい長さの
/// 外にはみ出してよい。縮めたとき、下流の resample が読む位置を含めるため）∪ (b) 操作の申告（`Op::audio_length_change`。None
/// は全体）∪ (c) 上流の範囲を順方向に写像したもの。外したままのノードは入力をそのまま通す（(a) ∪ 上流）。外す・入れるは全体。
fn length_delta(
    p: &PlannedNode,
    n: &PlannedNode,
    ins: &[Area],
    in_shapes: &[Shape],
    prev_in_shapes: &[Shape],
) -> Result<Area, EngineError> {
    let frames = |s: &Shape| match s {
        Shape::Audio { frames, .. } => frames.max(),
        _ => 0,
    };
    let (a, b) = (frames(&p.inferred.shape), frames(&n.inferred.shape));
    let tail = Area::span(a.min(b), a.max(b));
    let first = ins.first().cloned().unwrap_or_default();
    match (p.enabled, n.enabled) {
        (false, false) => Ok(tail.union(&first)),
        (true, true) => {
            let own = n.op.audio_length_change(
                p.params.as_ref(),
                n.params.as_ref(),
                &op_shapes(p, prev_in_shapes),
                &op_shapes(n, in_shapes),
            )?;
            let Some(own) = own else {
                return Ok(Area::All);
            };
            Ok(tail.union(&own).union(&forward(n, ins, in_shapes)?))
        }
        _ => Ok(Area::All),
    }
}

/// 音声の絞り込み（チャンク単位）：推論の区間（`All` は全区間に開く。今の長さで切る）に掛かるチャンクのうち、前でも今でも
/// 有効で長さが同じ・全チャンネル同じ実体（`Audio::same_chunk`）のものを外し、残りのチャンクと推論の区間の重なりを報告する
/// （無効なチャンクは推論のまま報告する）。レート・チャンネルが違えば `All`。長さだけが違う値は今の長さで切って報告する
/// （長さそのものは値の形で分かる。M13 段 1）。
fn refine_audio(a: &Audio, b: &Audio, inferred: &Area) -> OutputChange {
    if a.rate() != b.rate() || a.channels() != b.channels() {
        return OutputChange::All;
    }
    let n = b.frames() as u64;
    let spans = match inferred {
        Area::All => Spans::one(0, n),
        Area::Samples(s) => s.clone(),
        Area::Empty => return OutputChange::Samples(Spans::new()),
        Area::Pixels(_) => return OutputChange::All,
    };
    let chunk = AUDIO_CHUNK as u64;
    let mut touched = ChunkSet::empty(b.chunk_count());
    for &(s, e) in spans.spans() {
        let e = e.min(n);
        if s >= e {
            continue;
        }
        for k in s / chunk..e.div_ceil(chunk) {
            touched.insert(k as usize);
        }
    }
    let mut out = Spans::new();
    for k in touched.iter() {
        if k < a.chunk_count()
            && a.chunk_range(k).len() == b.chunk_range(k).len()
            && (0..b.channels()).all(|ch| a.same_chunk(b, ch, k))
        {
            continue;
        }
        let r = b.chunk_range(k);
        let (cs, ce) = (r.start as u64, r.end as u64);
        for &(s, e) in spans.spans() {
            let (lo, hi) = (s.max(cs), e.min(ce));
            if lo < hi {
                out.push(lo, hi);
            }
        }
    }
    OutputChange::Samples(out)
}

/// 描いたあとの絞り込み：前の出力 `prev` と今の出力 `next` のタイルを `Arc::ptr_eq` で比べ、共有したままのタイル（前の値で
/// 有効で、同じ実体）を推論 `inferred` から外したもの（報告するタイルは、内容が変わったタイルと前の値で無効だったタイルを含み、
/// 推論の範囲の中にある）。形・形式・パレット・フレームの位置が違えば `All`。
pub fn refine(prev: &Value, next: &Value, inferred: &Area) -> OutputChange {
    if inferred.is_empty() {
        return match next {
            Value::Audio(_) => OutputChange::Samples(Spans::new()),
            _ => OutputChange::Tiles(BTreeMap::new()),
        };
    }
    match (prev, next) {
        (Value::Audio(a), Value::Audio(b)) => refine_audio(a, b, inferred),
        (Value::Audio(_), _) | (_, Value::Audio(_)) => OutputChange::All,
        _ => {
            let (pf, nf) = (frames_of(prev), frames_of(next));
            if pf.len() != nf.len() {
                return OutputChange::All;
            }
            let mut out = BTreeMap::new();
            for ((_, a, ao), (i, b, bo)) in pf.into_iter().zip(nf) {
                if ao != bo
                    || a.width() != b.width()
                    || a.height() != b.height()
                    || a.format() != b.format()
                    || a.palette() != b.palette()
                {
                    return OutputChange::All;
                }
                let guess = match inferred.frame_rects(i) {
                    Some(r) => Tiles::covering(b.width(), b.height(), VIEW_TILE, &r, bo),
                    None => continue,
                };
                let mut changed = Tiles::none(b.width(), b.height(), VIEW_TILE);
                for (tx, ty) in guess.iter() {
                    if !shared_view_tile(a, b, &guess.tile_rect(tx, ty)) {
                        changed.insert(tx, ty);
                    }
                }
                if !changed.is_empty() {
                    out.insert(i, changed);
                }
            }
            OutputChange::Tiles(out)
        }
    }
}

/// 配信のタイル（画像の座標の矩形）に重なる値のタイルが、どれも同じ実体で、前の値 `a` で有効なら true。無効にしたタイルは
/// 実体を残す（`Raster::invalidate`）ので、前の値で無効だったタイルは、同じ実体でも共有とみなさない（前回は配信していない。
/// 段 10 の検証の D3。docs/editing.md §12.6 の絞り込み）。
fn shared_view_tile(a: &crate::value::Raster, b: &crate::value::Raster, r: &IRect) -> bool {
    let t = i64::from(TILE);
    let (tx0, ty0) = ((r.x / t) as u32, (r.y / t) as u32);
    let (tx1, ty1) = (((r.right() - 1) / t) as u32, ((r.bottom() - 1) / t) as u32);
    (ty0..=ty1).all(|ty| {
        (tx0..=tx1).all(|tx| b.shares_tile(a, tx, ty) && !a.is_hole(tx, ty) && !b.is_hole(tx, ty))
    })
}

/// 推論だけの報告（前の値がないとき）。
fn from_inferred(next: &Value, inferred: &Area) -> OutputChange {
    match (next, inferred) {
        (_, Area::All) => OutputChange::All,
        (Value::Audio(_), Area::Samples(s)) => OutputChange::Samples(s.clone()),
        (Value::Audio(_), Area::Empty) => OutputChange::Samples(Spans::new()),
        (Value::Audio(_), _) => OutputChange::All,
        (_, area) => OutputChange::Tiles(
            frames_of(next)
                .into_iter()
                .filter_map(|(i, px, o)| {
                    let r = area.frame_rects(i)?;
                    let t = Tiles::covering(px.width(), px.height(), VIEW_TILE, &r, o);
                    (!t.is_empty()).then_some((i, t))
                })
                .collect(),
        ),
    }
}

/// メタデータ（と、フレームの表示時間・繰り返し）が同じなら true。
pub(super) fn same_meta(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Image(x), Value::Image(y)) => x.meta == y.meta,
        (Value::Frames(x), Value::Frames(y)) => {
            x.meta == y.meta
                && x.loop_count == y.loop_count
                && x.frames().len() == y.frames().len()
                && x.frames()
                    .iter()
                    .zip(y.frames())
                    .all(|(f, g)| f.duration_ms == g.duration_ms)
        }
        (Value::Audio(x), Value::Audio(y)) => x.meta == y.meta,
        _ => false,
    }
}

/// `render_cached` のあと：前回の描画から変わった範囲を求め、今回の描画を前回として保持する。
pub(crate) fn track(
    plan: &Plan,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
    cache: &mut NodeCache,
    outputs: &[CachedOutput],
) -> Changed {
    let now = stamps(inputs);
    let prev = cache.take_prev();
    let delta = prev
        .as_ref()
        .and_then(|p| infer(&p.plan, &p.inputs, plan, &now).ok());
    let mut meta_changed = prev.is_none();
    let per_output = outputs
        .iter()
        .map(|o| {
            let inferred = delta
                .as_ref()
                .and_then(|d| d.outputs.iter().find(|(id, _)| *id == o.id))
                .map_or(Area::All, |(_, a)| a.clone());
            let before = prev
                .as_ref()
                .and_then(|p| p.outputs.iter().find(|(id, _)| *id == o.id))
                .map(|(_, v)| v);
            let change = match before {
                Some(v) => {
                    meta_changed |= !same_meta(v, &o.value);
                    refine(v, &o.value, &inferred)
                }
                None => {
                    meta_changed = true;
                    from_inferred(&o.value, &inferred)
                }
            };
            (o.id, change)
        })
        .collect();
    cache.set_prev(PrevRender {
        plan: plan.clone(),
        inputs: now,
        outputs: outputs.iter().map(|o| (o.id, o.value.clone())).collect(),
    });
    Changed {
        level: plan.level,
        per_output,
        meta_changed,
    }
}
