//! 圧縮量のレベル（A40〜。M18 段 5。docs/editing.md §18.8）：表示の要求の `dynamics` で、ノードの表示だけの系列と入力・出力の
//! 水準をビンのレベルのタイルにして公開し、配信がまとめて返す。値は全体を流した系列・描いた値をビンごとに素朴に縮めたものと同じ。

use std::collections::BTreeMap;

use kura_engine::audio::stream::{AudioSink, StreamInfo};
use kura_engine::codec::CodecSet;
use kura_engine::doc::{InputId, NodeId};
use kura_engine::op::{SeriesSignal, SeriesSlot};
use kura_engine::render::cache::{FingerprintedInput, NodeCache};
use kura_engine::render::port::PortSide;
use kura_engine::render::presolve::PresolveJob;
use kura_engine::render::series::SeriesExtras;
use kura_engine::{Digest, Engine, EngineError, Graph, Monitor, NoMonitor};
use serde_json::json;

use super::dynamics::{
    DYN_TILE_BINS, DynamicsInfo, DynamicsRequest, centi_db, level_db, serve_dynamics, tile_header,
};
use super::session_tests::*;
use crate::edit::editor::{AudioViewport, Viewport};

fn req(node: u32, width: u32, anchor: Option<u64>) -> DynamicsRequest {
    DynamicsRequest {
        node: NodeId(node),
        width,
        anchor,
    }
}

/// 見えている区間 `visible` の圧縮量のレベルを要求する要求（PCM は先頭の 1 チャンクだけ）。
fn vp(visible: (u64, u64), r: DynamicsRequest, work: bool, interacting: bool) -> Viewport {
    Viewport::Audio(AudioViewport {
        visible: Some(visible),
        spans: vec![(0, C)],
        work,
        interacting,
        dynamics: Some(r),
        ..AudioViewport::idle()
    })
}

fn script(env: &Env, s: &str, n: u64) {
    env.editor(s)
        .lock_state()
        .as_mut()
        .unwrap()
        .audio
        .as_mut()
        .unwrap()
        .script = Some(n);
}

/// 圧縮量のレベルのためにノードを流した回数（テストの数）。
fn streams(env: &Env, s: &str) -> u64 {
    env.editor(s)
        .lock_state()
        .as_ref()
        .unwrap()
        .audio
        .as_ref()
        .unwrap()
        .dynamics
        .streams
}

/// 圧縮量のレベルのために流したチャンクの数（テストの数）。
fn chunks(env: &Env, s: &str) -> u64 {
    env.editor(s)
        .lock_state()
        .as_ref()
        .unwrap()
        .audio
        .as_ref()
        .unwrap()
        .dynamics
        .chunks
}

fn dynamics(out: &crate::edit::editor::StepOutcome) -> DynamicsInfo {
    shown_audio(&out.view)
        .dynamics
        .clone()
        .expect("圧縮量のレベルの状態")
}

/// バックグラウンド処理の区切り（1 回 `n` チャンク）で作り終えるまで要求する。
fn build_all(env: &Env, s: &str, view: &Viewport, n: u64) -> DynamicsInfo {
    for _ in 0..60 {
        script(env, s, n);
        let info = dynamics(&env.step(s, Vec::new(), view));
        if !info.pending {
            return info;
        }
    }
    panic!("作り終えません");
}

/// ストリームを絶対の位置で集める。
struct Collect {
    planes: Vec<Vec<f32>>,
}

impl AudioSink for Collect {
    fn begin(&mut self, info: &StreamInfo) -> Result<(), EngineError> {
        self.planes = vec![vec![0f32; info.frames as usize]; info.channels];
        Ok(())
    }

    fn feed(&mut self, start: u64, planes: &[&[f32]], _: &dyn Monitor) -> Result<(), EngineError> {
        for (o, p) in self.planes.iter_mut().zip(planes) {
            o[start as usize..start as usize + p.len()].copy_from_slice(p);
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), EngineError> {
        Ok(())
    }
}

/// 元（WAV）に文書 `graph` を適用し、ノード `node` の系列・入力・出力を全体で流したもの（素朴な正）。
struct Want {
    count: usize,
    in_channels: usize,
    planes: Vec<Vec<f32>>,
    frames: u64,
}

fn want(bytes: &[u8], graph: &Graph, node: NodeId) -> Want {
    let (value, _) = CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(bytes),
            "wav",
            &Default::default(),
            &Default::default(),
            &NoMonitor,
        )
        .unwrap();
    let in_channels = match value.shape() {
        kura_engine::Shape::Audio { channels, .. } => usize::from(channels),
        _ => 0,
    };
    let engine = Engine::new().unwrap();
    let plan = engine
        .compile(graph, &BTreeMap::from([(InputId(0), value.shape())]))
        .unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(value, Digest([3; 32])).unwrap(),
    )]);
    let mut cache = NodeCache::new(512 << 20);
    let m = engine
        .missing_port_solves(&plan, &inputs, &cache, node, PortSide::Output)
        .unwrap();
    let mut job = PresolveJob::new(m);
    while !job.is_done() {
        job.step(&engine, &plan, &inputs, &mut cache, 4, &NoMonitor)
            .unwrap();
    }
    let count = engine.series_layout(&plan, node).unwrap().len();
    let mut sink = Collect { planes: Vec::new() };
    engine
        .stream_node_series_with(
            &plan,
            &inputs,
            &mut cache,
            node,
            None,
            SeriesExtras {
                input: true,
                output: true,
            },
            &mut sink,
            &NoMonitor,
        )
        .unwrap();
    let frames = sink.planes.first().map_or(0, |p| p.len() as u64);
    Want {
        count,
        in_channels,
        planes: sink.planes,
        frames,
    }
}

impl Want {
    /// フレームの区間 [a, b) の素朴な列。
    fn column(&self, a: usize, b: usize) -> Vec<i16> {
        let mut out = Vec::new();
        for s in &self.planes[..self.count] {
            let xs = &s[a..b];
            let lo = xs.iter().copied().fold(f32::INFINITY, f32::min);
            let hi = xs.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            out.push(centi_db(f64::from(lo)));
            out.push(centi_db(f64::from(hi)));
        }
        let peak = |planes: &[Vec<f32>]| {
            planes
                .iter()
                .flat_map(|p| p[a..b].iter())
                .fold(0f32, |m, x| m.max(x.abs()))
        };
        let (input, output) = self.planes[self.count..].split_at(self.in_channels);
        out.push(level_db(peak(input)));
        out.push(level_db(peak(output)));
        out
    }

    /// ビン `bin` のタイル `tile` のバイト列。
    fn tile(&self, bin: u32, tile: u64) -> Vec<u8> {
        let n = self.frames.div_ceil(u64::from(bin));
        let first = tile * u64::from(DYN_TILE_BINS);
        let last = (first + u64::from(DYN_TILE_BINS)).min(n);
        let width = 2 * self.count + 2;
        let mut out = tile_header(
            width as u16,
            bin,
            tile as u32,
            (last - first) as u32,
            self.frames,
        );
        for i in first..last {
            let a = (i * u64::from(bin)) as usize;
            let b = ((i + 1) * u64::from(bin)).min(self.frames) as usize;
            for v in self.column(a, b) {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out
    }

    /// 系列の全体の最も低い値・最も高い値。
    fn extent(&self) -> (i16, i16) {
        let all = self.planes[..self.count].iter().flatten().copied();
        let lo = all.clone().fold(f32::INFINITY, f32::min);
        let hi = all.fold(f32::NEG_INFINITY, f32::max);
        (centi_db(f64::from(lo)), centi_db(f64::from(hi)))
    }
}

fn served(env: &Env, s: &str, key: &str, bin: u32, tile: u64) -> Option<Vec<u8>> {
    serve_dynamics(&env.engine, s, key, bin, tile).ok()
}

/// gain → コンプの文書（コンプのノードは 2）と、その元。
fn compressed(env: &Env, frames: u64, seed: u64) -> (String, Vec<u8>, Graph) {
    let bytes = noise_wav(8_000, 2, frames, seed);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open_with(id, spans(&[(0, C)])).session.clone();
    let gain = json!({ "db": 6.0 });
    let comp = json!({ "thresholdDb": -24.0, "ratio": 4.0, "attackMs": 1.0, "releaseMs": 50.0 });
    env.step(
        &s,
        vec![
            add(0, "audio.gain", gain.clone()),
            add(1, "audio.compress", comp.clone()),
        ],
        &spans(&[(0, C)]),
    );
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, gain, 1).unwrap();
    g.push_linear("audio.compress", 1, comp, 2).unwrap();
    (s, bytes, g)
}

/// ストリーミング求解（コンプの状態の表）を終えるまで、圧縮量のレベルを要求せずにバックグラウンド処理を進める。ストリーミング求解の間の表示は、前の rev の
/// 保持用の計画で描くので、足したノードのレベルは出ない（None）。
fn finish_solving(env: &Env, s: &str, visible: (u64, u64)) {
    let r = req(2, 4, None);
    let probe = dynamics_or_none(env, s, &vp(visible, r, false, false));
    let plain = Viewport::Audio(AudioViewport {
        visible: Some(visible),
        spans: vec![(0, C)],
        work: true,
        ..AudioViewport::idle()
    });
    if probe.is_some() {
        return;
    }
    for _ in 0..60 {
        script(env, s, 8);
        if shown_audio(&env.step(s, Vec::new(), &plain).view)
            .solving
            .is_none()
        {
            return;
        }
    }
    panic!("ストリーミング求解が終わりません");
}

fn dynamics_or_none(env: &Env, s: &str, view: &Viewport) -> Option<DynamicsInfo> {
    let out = env.step(s, Vec::new(), view);
    let a = shown_audio(&out.view);
    if a.dynamics.is_none() {
        assert!(
            a.solving.is_some(),
            "ストリーミング求解の間でないのにレベルの状態がない"
        );
    }
    a.dynamics.clone()
}

/// A40：コンプのノードの圧縮量のレベルを、メーターのビン 256 のタイル（作り始め位置とその次）→ 見えている区間のレベル → 曲の全体の
/// いちばん粗いレベルの順に作る（編集操作・表示の要求では 1 チャンクまで、残りはバックグラウンド処理の区切りで）。配るタイルは、全体を流した系列・
/// 入力・出力をビンごとに素朴に縮めたものと同じで、全体の最も低い値・最も高い値（尺を決める）も同じ。作っていないレベル・欠けた
/// タイル・未知のキーは 404。
#[test]
fn dynamics_tiles_match_the_whole_stream() {
    let env = Env::new();
    let frames = 12 * C + 77;
    let (s, bytes, g) = compressed(&env, frames, 81);
    let want = want(&bytes, &g, NodeId(2));
    assert_eq!(want.count, 2);
    assert!(want.extent().0 < -300, "圧縮が掛かっていない");
    // 全体を 4 画素で：レベル 4（65,536）のタイル 0。メーターはタイル 1・2（チャンク 4〜11）
    let visible = (0, frames);
    finish_solving(&env, &s, visible);
    let base = streams(&env, &s);
    let base_chunks = chunks(&env, &s);
    let r = req(2, 4, Some(5 * C + 3));
    let out = env.step(&s, Vec::new(), &vp(visible, r.clone(), false, false));
    let info = dynamics(&out);
    assert_eq!(info.bin, 65_536);
    assert_eq!(
        info.layout,
        vec![
            SeriesSlot {
                band: None,
                signal: SeriesSignal::Channel(0),
                active: true
            },
            SeriesSlot {
                band: None,
                signal: SeriesSignal::Channel(1),
                active: true
            },
        ]
    );
    assert_eq!((info.in_channels, info.out_channels), (2, 2));
    assert_eq!(info.frames, frames);
    assert!(info.pending);
    assert!(!info.complete);
    assert!(shown_audio(&out.view).work, "残りはバックグラウンド処理で");
    assert!(
        streams(&env, &s) <= base + 1,
        "編集操作の要求は 1 回のストリーミングまで"
    );
    assert!(
        chunks(&env, &s) <= base_chunks + 1,
        "編集操作の要求は 1 チャンクまで"
    );
    let info = build_all(&env, &s, &vp(visible, r, true, false), 3);
    assert_eq!(info.ready, vec![(0, 1)]);
    assert_eq!(info.fine, vec![(1, 3)]);
    assert!(info.complete);
    assert_eq!(info.extent, Some(want.extent()));
    assert_eq!(
        served(&env, &s, &info.key, 65_536, 0).expect("配る"),
        want.tile(65_536, 0)
    );
    for t in [1, 2] {
        assert_eq!(
            served(&env, &s, &info.key, 256, t).expect("メーターのタイル"),
            want.tile(256, t),
            "ビン 256 のタイル {t}"
        );
    }
    // 曲の全体はいちばん粗いレベルだけで作る：ビン 16,384 のタイル 0（チャンク 0〜12）は、メーターのチャンク（4〜11）の分しか
    // ないので欠ける
    assert!(
        served(&env, &s, &info.key, 16_384, 0).is_none(),
        "途中のレベル"
    );
    assert!(
        served(&env, &s, &info.key, 256, 0).is_none(),
        "作っていない"
    );
    assert!(
        served(&env, &s, &info.key, 1_024, 0).is_none(),
        "欠けたチャンク"
    );
    assert!(served(&env, &s, &info.key, 300, 0).is_none(), "ないレベル");
    assert!(
        served(&env, &s, "0123456789abcdef0123456789abcdef", 65_536, 0).is_none(),
        "未知のキー"
    );
    // 作り終えたら流さない
    let before = streams(&env, &s);
    let again = dynamics(&env.step(
        &s,
        Vec::new(),
        &vp(visible, req(2, 4, Some(5 * C + 3)), true, false),
    ));
    assert!(!again.pending);
    assert_eq!(streams(&env, &s), before);
}

/// A41：拡大した区間は細かいレベルで作る（見えている区間 2 チャンクを 1,000 画素で：ビン 256）。系列を出さないノード（gain）・
/// ないノードは状態を出さない。
#[test]
fn zoomed_views_use_fine_bins() {
    let env = Env::new();
    let frames = 9 * C + 5;
    let (s, bytes, g) = compressed(&env, frames, 82);
    let want = want(&bytes, &g, NodeId(2));
    let visible = (4 * C, 6 * C);
    // 9 チャンクのコンプは編集操作の中で解く境（推定 25 ms）の外なので、ストリーミング求解を終えてから要求する（M18 段 6 で推定を編集操作の時間に
    // 合わせた）
    solve_all(&env, &s, visible);
    let view = vp(visible, req(2, 1_000, Some(4 * C)), true, false);
    let info = build_all(&env, &s, &view, 4);
    assert_eq!(info.bin, 256);
    assert_eq!(info.ready, vec![(1, 2)]);
    assert_eq!(
        served(&env, &s, &info.key, 256, 1).unwrap(),
        want.tile(256, 1)
    );
    // gain は系列を出さない・ないノード
    for node in [1, 9] {
        let out = env.step(
            &s,
            Vec::new(),
            &vp(visible, req(node, 1_000, None), false, false),
        );
        assert!(shown_audio(&out.view).dynamics.is_none(), "ノード {node}");
    }
}

/// A42：操作中は、前の要求からキーが変わったノードを作らない（画面は前のキーの画像のまま）。指を離して確定すれば新しいキーで作る。
#[test]
fn interacting_keeps_the_old_key() {
    let env = Env::new();
    let frames = 4 * C;
    let (s, _, _) = compressed(&env, frames, 83);
    let visible = (0, frames);
    let r = req(2, 4, None);
    let first = build_all(&env, &s, &vp(visible, r.clone(), true, false), 4);
    let before = streams(&env, &s);
    // 引数を変える編集操作（操作中）：キーが変わる
    let out = env.step(
        &s,
        vec![set(2, json!({ "thresholdDb": -30.0, "ratio": 4.0 }))],
        &vp(visible, r.clone(), false, true),
    );
    let info = dynamics(&out);
    assert_ne!(info.key, first.key);
    assert_eq!(streams(&env, &s), before, "操作中は作らない");
    assert!(info.pending);
    let done = build_all(&env, &s, &vp(visible, r, true, false), 4);
    assert_eq!(done.key, info.key);
    assert!(done.complete);
}

/// ストリーミング求解（足したノードの状態の表）を終えるまでバックグラウンド処理を進める。
fn solve_all(env: &Env, s: &str, visible: (u64, u64)) {
    let plain = Viewport::Audio(AudioViewport {
        visible: Some(visible),
        spans: vec![(0, C)],
        work: true,
        ..AudioViewport::idle()
    });
    for _ in 0..60 {
        script(env, s, 8);
        if shown_audio(&env.step(s, Vec::new(), &plain).view)
            .solving
            .is_none()
        {
            return;
        }
    }
    panic!("ストリーミング求解が終わりません");
}

/// A43：選ぶノードを替えて戻っても、曲の全体を流し直さない（チャンクの要約をキーごとに持つ）。曲の全体の値は要約があれば
/// 足り、いちばん粗いレベルがストアから追い出されても作り直さない。見えている区間・メーターのタイルが追い出されたら作り直して
/// 同じものを配り、操作中でもキーが前の要求と同じなら作る。
#[test]
fn switching_nodes_keeps_the_whole_extent() {
    let env = Env::new();
    let frames = 6 * C + 9;
    let (s, bytes, g) = compressed(&env, frames, 84);
    env.step(
        &s,
        vec![add(2, "audio.limit", json!({ "ceilingDb": -3.0 }))],
        &spans(&[(0, C)]),
    );
    solve_all(&env, &s, (0, frames));
    // 2 チャンクを 1,000 画素で：ビン 256。メーターはタイル 0・1（チャンク 0〜6）
    let visible = (C, 3 * C);
    let view = |node: u32, work: bool, interacting: bool| {
        vp(visible, req(node, 1_000, Some(C)), work, interacting)
    };
    let a = build_all(&env, &s, &view(2, true, false), 4);
    assert!(a.complete);
    assert_eq!(a.bin, 256);
    let b = build_all(&env, &s, &view(3, true, false), 4);
    assert!(b.complete);
    assert_ne!(a.key, b.key);
    // 戻る：流さず、尺も同じ
    let before = streams(&env, &s);
    let back = dynamics(&env.step(&s, Vec::new(), &view(2, true, false)));
    assert!(!back.pending && back.complete);
    assert_eq!(back.extent, a.extent);
    assert_eq!(streams(&env, &s), before, "戻っても流し直さない");
    // いちばん粗いレベルを追い出しても、全体の値は要約で足りる
    let key = super::spec::parse_key_hex(&a.key).unwrap();
    env.editor(&s)
        .lock_published()
        .dynamics
        .evict_where(|k| k.0 == key && k.1 == 4);
    let again = dynamics(&env.step(&s, Vec::new(), &view(2, true, false)));
    assert!(!again.pending && again.complete);
    assert_eq!(again.extent, a.extent);
    assert_eq!(streams(&env, &s), before, "全体の値は作り直さない");
    // 見えている区間（ビン 256 のタイル 0 のチャンク 1）を追い出すと、操作中でもキーが同じなら作り直す
    env.editor(&s)
        .lock_published()
        .dynamics
        .evict_where(|k| k.0 == key && k.1 == 0 && k.2 == 1);
    assert!(served(&env, &s, &a.key, 256, 0).is_none());
    let out = dynamics(&env.step(&s, Vec::new(), &view(2, false, true)));
    assert_eq!(streams(&env, &s), before + 1, "操作中でも同じキーなら作る");
    assert!(!out.pending);
    assert_eq!(out.ready, vec![(0, 1)]);
    assert_eq!(
        served(&env, &s, &a.key, 256, 0).unwrap(),
        want(&bytes, &g, NodeId(2)).tile(256, 0)
    );
}
