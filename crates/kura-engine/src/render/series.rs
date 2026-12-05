//! 表示だけの系列を流す口（M18 段 1。docs/editing.md §18.8）：ノードの核が出す系列（ダイナミクスの圧縮量など。出力の値では
//! なく操作の内部の値）を、出力の流れと同じ窓（`stream_windows`）ごとに描いて渡す。
//!
//! - 窓ごとに、ノードの入力 0 を、そのノードの `audio_reach` で窓から逆に写した区間だけ範囲の描画で描き
//!   （`window_value`。上流のノードは今どおりキャッシュを使う）、ノードの核を作って `AudioKernel::render_series` で描く。
//!   値は核の約束で「表と入力」だけの関数なので、窓の切り方・`spans` によらない。核が依存の外を読んだ窓は、入力の全体で
//!   描き直す（遅いだけで正しい）。
//! - ノードの出力の値は作らず、キャッシュにも入れない（系列は表示だけのもの。§12.5 の「範囲の描画の値を保存・解析に
//!   使わない」と同じく、系列も保存・一括・ダイジェストに使わない）。
//! - ノードに届く申告した解析（ノード自身の表を含む）がキャッシュにないときは、流さずに `Unsupported`（`stream_node_port` と
//!   同じ。先に `missing_port_solves(node, Output)` の仕事を `PresolveJob` で解く）。
//! - 系列の流れのチャンネルは系列（組 k の i 本目が k·s + i。s は `AudioKernel::series_width`）、レート・長さはノードの出力と
//!   同じで、メタデータは既定のもの。系列の数は出力のチャンネルの数まで（見積もりの約束。超えれば内部の誤り）。系列を出さない
//!   操作（核のない操作・何も変えない引数の `Identity`）・外したノード・持ち上げたノード・入力が 1 つでないノード・長さの
//!   分からない音声は `Unsupported`。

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
use crate::audio::render_series_span;
use crate::audio::stream::{AudioSink, StreamInfo, stream_windows};
use crate::doc::{InputId, NodeId, PortRef};
use crate::error::EngineError;
use crate::monitor::Monitor;
use crate::op::ApplyCx;
use crate::shape::{Dim, Shape};
use crate::value::{AudioMeta, Value};

/// 系列を描く窓の文脈（窓をまたいで同じもの）。
struct SeriesNode<'n> {
    node: &'n PlannedNode,
    in_port: PortRef,
    in_shape: Shape,
    in_fps: Vec<Fingerprint>,
    reach: Reach,
    /// 出力のチャンネルの数（系列の数の上限）。
    channels: usize,
}

impl Engine {
    /// ノード `node` の表示だけの系列を、`spans` に掛かるチャンク（None は全体）の窓ごとに描いて `sink` に渡す（M18 段 1）。
    /// 確かめ・窓は [`Engine::stream_node_port`] と同じ。ノードに届く申告した解析がキャッシュにないときは流さずに
    /// `Unsupported`（先に [`Engine::missing_port_solves`] の `PortSide::Output` の仕事を解く）。ノードの出力はキャッシュに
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
        let in_shapes = cx.shapes.inputs_of(&n)?;
        let reach =
            n.op.audio_reach(n.params.as_ref(), &op_shapes(&n, &in_shapes))?;
        let missing = self.missing_from(&cx, cache, PortRef::Node { id: node })?;
        if missing.unstreamable || !missing.tasks.is_empty() {
            return Err(EngineError::Unsupported(format!(
                "ノード {} の系列を描くのに要る解析がまだ解けていません（先に流し解きの仕事で解きます）",
                node.0
            )));
        }
        // 要る結果をこの流れの表に入れる（窓を描く間にキャッシュから追い出されても、窓の中で解き直さない）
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
            in_fps: node_input_fingerprints(&n, &cx.fps.nodes, &cx.input_fps)?,
            reach,
            channels: usize::from(channels),
        };
        let mut stats = StreamStats::default();
        let list = stream_windows(frames, spans);
        // 窓がなくても、系列の数を決めるために空の窓で核を作って始める
        let mut begun = false;
        let mut each = |s: u64, e: u64, stats: &mut StreamStats| -> Result<(), EngineError> {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let (count, planes) =
                self.series_window(&cx, cache, &sn, s, e, &mut presolved, &mut stats.area, mon)?;
            if !begun {
                sink.begin(&StreamInfo {
                    rate,
                    channels: count,
                    frames,
                    meta: AudioMeta::default(),
                })?;
                begun = true;
            }
            if e > s {
                let views: Vec<&[f32]> = planes.iter().map(Vec::as_slice).collect();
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

    /// 系列の窓 [s, e) を描く（系列の数と、系列の順の平面）。核が依存の外を読めば、入力の全体で描き直す。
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
    ) -> Result<(usize, Vec<Vec<f32>>), EngineError> {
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
                        "{} は核を持たないので系列を出しません",
                        n.op.id()
                    ))
                    .at(n.id));
                }
                // 核を作るときに依存の外を読んだ窓も全体で描き直す（`run_audio_region` と同じ）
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
            if count > sn.channels {
                return Err(EngineError::Internal(format!(
                    "{} の系列の数 {count} が出力のチャンネルの数を超えました",
                    n.op.id()
                ))
                .at(n.id));
            }
            let drawn = render_series_span(k.as_ref(), s, e, mon);
            if acx.analyses_solved_in_place() != 0 {
                return Err(EngineError::Internal(format!(
                    "{} が先に解いていない解析を使いました（needs と核の食い違い）",
                    n.op.id()
                )));
            }
            match drawn {
                Ok(planes) => return Ok((count, planes)),
                // 依存の外を読んだ窓は全体で描き直す（遅いだけで正しい）
                Err(_) if !full && input.holes_read() => {
                    stats.fallbacks += 1;
                    full = true;
                }
                Err(err) => return Err(err.at(n.id)),
            }
        }
    }
}
