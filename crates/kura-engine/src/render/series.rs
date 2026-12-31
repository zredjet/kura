//! 表示だけの系列を流す API（M18 段 1。docs/editing.md §18.8）：ノードのカーネルが出す系列（ダイナミクスの圧縮量など。出力の値では
//! なく操作の内部の値）を、出力のストリームと同じ窓（`stream_windows`）ごとに描いて渡す。
//!
//! - 窓ごとに、ノードの入力 0 を、そのノードの `audio_reach` で窓から逆に写像した区間だけ範囲の描画で描き
//!   （`window_value`。上流のノードは今どおりキャッシュを使う）、ノードのカーネルを作って `AudioKernel::render_series` で描く。
//!   値はカーネルの規約で「表と入力」だけの関数なので、窓の切り方・`spans` によらない。カーネルが依存の外を読んだ窓は、入力の全体で
//!   描き直す（遅いだけで正しい）。
//! - ノードの出力の値は作らず、キャッシュにも入れない（系列は表示だけのもの。§12.5 の「範囲の描画の値を保存・解析に
//!   使わない」と同じく、系列も保存・一括・ダイジェストに使わない）。
//! - ノードに届く申告した解析（ノード自身の表を含む）がキャッシュにないときは、流さずに `Unsupported`（`stream_node_port` と
//!   同じ。先に `missing_port_solves(node, Output)` の処理を `PresolveJob` で解く）。
//! - 系列のストリームのチャンネルは系列（組 k の i 本目が k·s + i。s は `AudioKernel::series_width`）、レート・長さはノードの出力と
//!   同じで、メタデータは既定のもの。系列の数は操作が申告した数（`Op::series_layout`。見積もりの規約。カーネルの数と違えば内部の
//!   エラー。M18 段 5）。系列を出さない操作（カーネルのない操作・何も変えない引数の `Identity`）・外したノード・持ち上げたノード・入力が
//!   1 つでないノード・長さの分からない音声は `Unsupported`。
//! - 添える平面（[`SeriesExtras`]。M18 段 5）：系列の後ろに、ノードの入力（窓の値をそのままコピーしたもの）と出力（系列と同じ
//!   1 回のストリーミングで描いたもの。`AudioKernel::render_lane_with_series`）のチャンネルを順に並べる。メーター（入力・出力の水準）を
//!   圧縮量と同じストリームで作るため。入力を添えるのは、入力のレート・長さが出力と同じノードだけ（違えば `Unsupported`）。

use std::collections::BTreeMap;
use std::sync::Arc;

use super::area::{AreaStats, PassCx, Presolved};
use super::audio::StreamStats;
use super::cache::{
    Fingerprint, FingerprintedInput, NodeCache, analysis_fingerprint, node_input_fingerprints,
};
use super::port::{PortSide, node_port};
use super::region::{Area, Reach, Spans};
use super::{Engine, Plan, PlannedNode, bad_input, node_seed, op_shapes};
use crate::audio::stream::{AudioSink, StreamInfo, stream_windows};
use crate::audio::{render_series_span, render_span_with_series};
use crate::doc::{InputId, NodeId, PortRef};
use crate::error::EngineError;
use crate::monitor::Monitor;
use crate::op::ApplyCx;
use crate::shape::{Dim, Shape};
use crate::value::{AudioMeta, Value};

/// 系列のストリームに添える平面（M18 段 5）：系列の後ろに、ノードの入力（`input`）・出力（`output`）のチャンネルを順に並べる。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeriesExtras {
    /// ノードの入力の値（窓の [s, e)）を添える。
    pub input: bool,
    /// ノードの出力の値（系列と同じ流しで描いたもの）を添える。
    pub output: bool,
}

/// 系列を描く窓のコンテキスト（窓をまたいで同じもの）。
struct SeriesNode<'n> {
    node: &'n PlannedNode,
    in_port: PortRef,
    in_shape: Shape,
    in_fps: Vec<Fingerprint>,
    reach: Reach,
    /// 操作が申告した系列の数（`Op::series_layout`）。
    count: usize,
    /// 添える平面。
    extras: SeriesExtras,
    /// 入力のチャンネルの数（添えるとき）。
    in_channels: usize,
}

/// 窓 1 つの描いたもの（系列・添える入力・添える出力の平面）。
struct SeriesDrawn {
    series: Vec<Vec<f32>>,
    input: Vec<Vec<f32>>,
    output: Vec<Vec<f32>>,
}

impl Engine {
    /// 計画のノード `node` の表示だけの系列の並び（M18 段 5。`Op::series_layout`。カーネルを作らない。系列を出さない・外した・
    /// 持ち上げたノードは空）。画面が段（L/R か M/S か）・バンドを選ぶのに使う。
    pub fn series_layout(
        &self,
        plan: &Plan,
        node: NodeId,
    ) -> Result<Vec<crate::op::SeriesSlot>, EngineError> {
        let n = plan
            .nodes
            .iter()
            .find(|n| n.id == node)
            .ok_or_else(|| bad_input(format!("ノード {} はありません", node.0)))?;
        if !n.enabled || n.lifted || n.inputs.len() != 1 {
            return Ok(Vec::new());
        }
        let shapes = super::area::Shapes::of(plan);
        let in_shapes = op_shapes(n, &shapes.inputs_of(n)?);
        n.op.series_layout(n.params.as_ref(), &in_shapes)
    }

    /// ノード `node` の表示だけの系列を、`spans` に掛かるチャンク（None は全体）の窓ごとに描いて `sink` に渡す（M18 段 1）。
    /// 確認・窓は [`Engine::stream_node_port`] と同じ。ノードに届く申告した解析がキャッシュにないときは流さずに
    /// `Unsupported`（先に [`Engine::missing_port_solves`] の `PortSide::Output` の処理を解く）。ノードの出力はキャッシュに
    /// 入れない。
    #[allow(clippy::too_many_arguments)]
    pub fn stream_node_series(
        &self,
        plan: &Plan,
        inputs: &BTreeMap<InputId, FingerprintedInput>,
        cache: &mut NodeCache,
        node: NodeId,
        spans: Option<&Spans>,
        sink: &mut dyn AudioSink,
        mon: &dyn Monitor,
    ) -> Result<StreamStats, EngineError> {
        self.stream_node_series_with(
            plan,
            inputs,
            cache,
            node,
            spans,
            SeriesExtras::default(),
            sink,
            mon,
        )
    }

    /// [`Engine::stream_node_series`] に、ノードの入力・出力の平面を添えたもの（M18 段 5。[`SeriesExtras`]）。ストリームの
    /// チャンネルは、系列（申告した数）・入力のチャンネル（`extras.input`）・出力のチャンネル（`extras.output`）の順。
    #[allow(clippy::too_many_arguments)]
    pub fn stream_node_series_with(
        &self,
        plan: &Plan,
        inputs: &BTreeMap<InputId, FingerprintedInput>,
        cache: &mut NodeCache,
        node: NodeId,
        spans: Option<&Spans>,
        extras: SeriesExtras,
        sink: &mut dyn AudioSink,
        mon: &dyn Monitor,
    ) -> Result<StreamStats, EngineError> {
        self.check_stream_plan(plan, inputs, cache)?;
        let cx = PassCx::new(self, plan, inputs)?;
        let n: Arc<PlannedNode> = cx
            .index
            .get(&node)
            .and_then(|i| plan.nodes.get(*i))
            .cloned()
            .ok_or_else(|| bad_input(format!("ノード {} はありません", node.0)))?;
        let Shape::Audio {
            rate,
            channels,
            frames: Dim::Exact(frames),
        } = n.inferred.shape
        else {
            return Err(EngineError::Unsupported(
                "長さの分からない音声・音声でない値の系列は流せません".into(),
            ));
        };
        if !n.enabled || n.lifted || n.inputs.len() != 1 {
            return Err(EngineError::Unsupported(format!(
                "ノード {}（外した・持ち上げた・入力が 1 つでないノード）は系列を出しません",
                node.0
            )));
        }
        let in_port = node_port(plan, node, PortSide::Input)?;
        let in_shape = cx
            .shapes
            .port(&in_port)
            .ok_or_else(|| EngineError::Internal("系列のノードの入力の形がありません".into()))?;
        if !matches!(
            in_shape,
            Shape::Audio {
                frames: Dim::Exact(_),
                ..
            }
        ) {
            return Err(EngineError::Unsupported(
                "長さの分からない音声・音声でない入力の系列は流せません".into(),
            ));
        }
        let in_channels = match &in_shape {
            Shape::Audio {
                rate: r,
                channels: c,
                frames: Dim::Exact(f),
            } if *r == rate && *f == frames => usize::from(*c),
            _ if extras.input => {
                return Err(EngineError::Unsupported(
                    "入力のレート・長さが出力と違うノードには、入力の平面を添えられません".into(),
                ));
            }
            _ => 0,
        };
        let in_shapes = op_shapes(&n, &cx.shapes.inputs_of(&n)?);
        let reach = n.op.audio_reach(n.params.as_ref(), &in_shapes)?;
        let count = n.op.series_count(n.params.as_ref(), &in_shapes)?;
        let missing = self.missing_from(&cx, cache, PortRef::Node { id: node })?;
        if missing.unstreamable || !missing.tasks.is_empty() {
            return Err(EngineError::Unsupported(format!(
                "ノード {} の系列を描くのに要る解析がまだ解けていません（先にストリーミング求解の処理で解きます）",
                node.0
            )));
        }
        // 要る結果をこのストリームの表に入れる（窓を描く間にキャッシュから追い出されても、窓の中で解き直さない）
        let mut presolved = Presolved::new();
        for (key, _) in &missing.needed {
            if let Some(out) = cache.peek_analysis(key) {
                presolved.insert(*key, out);
            }
        }
        let sn = SeriesNode {
            node: &n,
            in_port,
            in_shape,
            in_fps: node_input_fingerprints(cx.plan, &n, &cx.fps.nodes, &cx.input_fps)?,
            reach,
            count,
            extras,
            in_channels,
        };
        let width = count
            .saturating_add(if extras.input { in_channels } else { 0 })
            .saturating_add(if extras.output {
                usize::from(channels)
            } else {
                0
            });
        let mut stats = StreamStats::default();
        let list = stream_windows(frames, spans);
        // 窓がなくても、系列の数を決めるために空の窓でカーネルを作って始める
        let mut begun = false;
        let mut each = |s: u64, e: u64, stats: &mut StreamStats| -> Result<(), EngineError> {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let drawn =
                self.series_window(&cx, cache, &sn, s, e, &mut presolved, &mut stats.area, mon)?;
            if !begun {
                sink.begin(&StreamInfo {
                    rate,
                    channels: width,
                    frames,
                    meta: AudioMeta::default(),
                })?;
                begun = true;
            }
            if e > s {
                let views: Vec<&[f32]> = drawn
                    .series
                    .iter()
                    .chain(&drawn.input)
                    .chain(&drawn.output)
                    .map(Vec::as_slice)
                    .collect();
                sink.feed(s, &views, mon)?;
                stats.windows += 1;
            }
            Ok(())
        };
        if list.is_empty() {
            each(0, 0, &mut stats)?;
        }
        for (s, e) in list {
            each(s, e, &mut stats)?;
        }
        sink.finish()?;
        Ok(stats)
    }

    /// 系列の窓 [s, e) を描く（系列の順の平面と、添える入力・出力の平面）。カーネルが依存の外を読めば、入力の全体で描き直す。
    #[allow(clippy::too_many_arguments)]
    fn series_window(
        &self,
        cx: &PassCx<'_>,
        cache: &mut NodeCache,
        sn: &SeriesNode<'_>,
        s: u64,
        e: u64,
        presolved: &mut Presolved,
        stats: &mut AreaStats,
        mon: &dyn Monitor,
    ) -> Result<SeriesDrawn, EngineError> {
        let n = sn.node;
        let want = sn.reach.backward_in(&Area::span(s, e), &n.inferred.shape);
        let mut full = false;
        loop {
            let area = if full { Area::All } else { want.clone() };
            let (input, _) = self.window_value(
                cx,
                cache,
                &sn.in_port,
                &sn.in_shape,
                None,
                area,
                presolved,
                stats,
                mon,
            )?;
            let v = Value::Audio(input.clone());
            let mut acx = ApplyCx::new(mon, &self.limits, node_seed(n, &cx.source), cx.plan.rules);
            for need in &n.needs {
                let fp = sn.in_fps.get(need.input).ok_or_else(|| {
                    EngineError::Internal("解析する入力の指紋がありません".into())
                })?;
                let key = analysis_fingerprint(*fp, need.id, need.v, &need.params)?;
                let out = presolved.get(&key).cloned().ok_or_else(|| {
                    EngineError::Internal("系列を描くのに要る解析がありません".into())
                })?;
                acx.preload(need, &v, out)?;
            }
            let k = match n.op.audio_kernel(n.params.as_ref(), &[&v], &mut acx) {
                None => {
                    return Err(EngineError::Unsupported(format!(
                        "{} はカーネルを持たないので系列を出しません",
                        n.op.id()
                    ))
                    .at(n.id));
                }
                // カーネルを作るときに依存の外を読んだ窓も全体で描き直す（`run_audio_region` と同じ）
                Some(Err(_)) if !full && input.holes_read() => {
                    stats.fallbacks += 1;
                    full = true;
                    continue;
                }
                Some(Err(err)) => return Err(err.at(n.id)),
                Some(Ok(k)) => k,
            };
            let width = k.series_width();
            let lane = k.lane_width();
            if width == 0 || lane == 0 {
                return Err(EngineError::Unsupported(format!(
                    "{} のこの引数は表示だけの系列を出しません",
                    n.op.id()
                ))
                .at(n.id));
            }
            let count = (k.channels() / lane).saturating_mul(width);
            if count != sn.count {
                return Err(EngineError::Internal(format!(
                    "{} の系列の数 {count} が申告した数 {} と違います",
                    n.op.id(),
                    sn.count
                ))
                .at(n.id));
            }
            let drawn = if sn.extras.output {
                render_span_with_series(k.as_ref(), s, e, mon)
            } else {
                render_series_span(k.as_ref(), s, e, mon).map(|p| (p, Vec::new()))
            };
            // 添える入力は窓の値の [s, e) をそのままコピーする（依存の外なら、下で全体で描き直す）
            let read = if sn.extras.input {
                read_window(&input, sn.in_channels, s, e)
            } else {
                Ok(Vec::new())
            };
            if acx.analyses_solved_in_place() != 0 {
                return Err(EngineError::Internal(format!(
                    "{} が先に解いていない解析を使いました（needs とカーネルの食い違い）",
                    n.op.id()
                )));
            }
            match (drawn, read) {
                (Ok((series, output)), Ok(input)) => {
                    return Ok(SeriesDrawn {
                        series,
                        input,
                        output,
                    });
                }
                // 依存の外を読んだ窓は全体で描き直す（遅いだけで正しい）
                (Err(_), _) | (_, Err(_)) if !full && input.holes_read() => {
                    stats.fallbacks += 1;
                    full = true;
                }
                (Err(err), _) | (_, Err(err)) => return Err(err.at(n.id)),
            }
        }
    }
}

/// 窓の値 `input` の [s, e) を、チャンネルの順の平面にコピーする（範囲の外は 0。無効なチャンクを読めばエラー）。
fn read_window(
    input: &crate::value::Audio,
    channels: usize,
    s: u64,
    e: u64,
) -> Result<Vec<Vec<f32>>, EngineError> {
    let len = usize::try_from(e.saturating_sub(s))
        .map_err(|_| EngineError::Limit("音声が長すぎます".into()))?;
    (0..channels)
        .map(|ch| {
            let mut p = crate::codec::try_vec(len, 0f32)?;
            input.read(ch, s, &mut p)?;
            Ok(p)
        })
        .collect()
}
