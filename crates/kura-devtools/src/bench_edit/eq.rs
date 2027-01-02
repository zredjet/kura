//! `bench edit` のイコライザ（M17 段 9。requirements.md の NFR-11 の注・NFR-20・NFR-22、docs/editing.md §18.9）：
//!
//! - NFR-11：編集操作ごとに正で描く短い音声（15 秒・48 kHz ステレオ）に 8 段の最小位相のイコライザを足し、バンドの利得を 1 操作
//!   変えた往復（編集操作 → 表示の値）の p95。
//! - NFR-20：計算コストの大きい音声（5 分・60 分）で、利得を 1 操作変えてからストリーミング求解を終えて新しい rev の表示になるまで（編集操作の
//!   往復と、`work: true` を続けて要求した区切りの和）、その間の編集操作の応答（利得の編集操作と、区切り 4 回ごとに挟んだパン。最後に
//!   公開した rev の表示）と区切り 1 回の時間（解き終えて新しい rev の表示を描く最後の区切りは判定の外で、`-publish` の
//!   行に記録する。ADR-241）。
//!   フロントは操作が止まって 150 ms で最初を要求するので、画面ではその部分が足される。
//! - NFR-22：60 分・48 kHz ステレオの合成のソースを FLAC にストリーミングで書く時間を、イコライザなし・最小位相・直線位相の文書で計測し、
//!   イコライザで増えた時間（同じ回の差）の中央値で判定する（直線位相は記録）。保存のジョブの DB・fsync はどちらも同じなので
//!   含めない。
//! - 記録：60 分の音声のアナライザのタイル（和）の編集操作の応答と 48 チャンク、スペクトログラムの全体（幅 1,200 px・分ける）。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use kura_core::edit::editor::audio::spec::{SpecRequest, SpecSide};
use kura_core::edit::editor::audio::spectro::{SpectroChannels, SpectroRequest};
use kura_core::library::LibrarySession;
use kura_engine::audio::spec::SpecChannel;
use kura_engine::codec::CodecSet;
use kura_engine::doc::{InputId, OutputId};
use kura_engine::render::Engine;
use kura_engine::render::cache::{Fingerprint, FingerprintedInput, NodeCache};
use kura_engine::value::{AUDIO_CHUNK, Audio, AudioMeta};
use kura_engine::{Digest, Graph, NoMonitor, Value};
use kura_test_support::testing::bench::Stats;
use kura_test_support::testing::single_node_graph;
use kura_test_support::testing::source::SyntheticSource;
use serde_json::json;

use super::audio::{AREA_CHUNKS, AudioEditor, RATE, length_label, quiet, services};
use super::report::{Record, emit};
use super::{Ctx, load1};

const C: u64 = AUDIO_CHUNK as u64;

/// 8 段の最小位相（か直線位相）のイコライザ：48 kHz で 60 Hz〜8 kHz のベル 8 つ（Q 1.2。利得 `g` dB。kura-core の
/// `long_tests.rs` の手動での計測と同じ形）。レートが低ければ周波数をレートに比例して下げる（ナイキストの内に収める）。
pub(crate) fn eq_params(rate: u32, g: f64, phase: &str) -> serde_json::Value {
    let scale = f64::from(rate) / f64::from(RATE);
    let bands: Vec<serde_json::Value> = [
        60.0, 120.0, 250.0, 500.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0,
    ]
    .iter()
    .map(|f| json!({ "type": "bell", "freq": (f * scale).max(10.0), "gainDb": g, "q": 1.2 }))
    .collect();
    json!({ "bands": bands, "phase": phase, "gainDb": 0.0 })
}

/// `i` 回目の編集操作の利得（同じ値を続けて適用しない）。
fn gain_of(i: usize) -> f64 {
    3.0 + 0.01 * (i as f64 + 1.0)
}

fn nanos(t: Instant) -> u64 {
    u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// 入口：選んだ NFR の範囲だけ回す。
pub(super) fn bench(ctx: &mut Ctx) -> Result<(), String> {
    let rate = if ctx.opts.quick {
        ctx.sizes.audio_rate
    } else {
        RATE
    };
    if ctx.wants(11) {
        short(ctx, rate)?;
    }
    if ctx.wants(20) || ctx.wants(21) {
        long(ctx, rate)?;
    }
    if ctx.wants(22) {
        save(ctx, rate)?;
    }
    Ok(())
}

/// ライブラリを `threads` のプレビューのプールで開く（サムネイル・解析の後のジョブが落ち着くまで待つ）。
pub(crate) fn open_session(
    ctx: &Ctx,
    lib: &std::path::Path,
    threads: usize,
) -> Result<LibrarySession, String> {
    let session = LibrarySession::open(
        lib,
        quiet(),
        services(threads, ctx.opts.bulk_threads, ctx.opts.budget),
    )
    .map_err(|e| format!("ライブラリを開けません: {e}"))?;
    session.wait_ready();
    crate::bench_app::settle(&session)?;
    Ok(session)
}

/// NFR-11：短い音声のイコライザの編集操作。
fn short(ctx: &mut Ctx, rate: u32) -> Result<(), String> {
    let secs = ctx.sizes.eq_short_secs;
    let frames = secs * u64::from(rate);
    let (lib, item) = ctx.audio_library(rate, frames)?;
    let label = length_label(secs);
    let z = ctx.sizes.clone();
    for threads in ctx.preview_set() {
        let judged = threads == ctx.opts.preview_threads;
        let session = open_session(ctx, &lib, threads)?;
        let mut ed = AudioEditor::open(&session, item, frames)?;
        ed.setup()?;
        ed.settle(false)?;
        let info = ed.add_eq(eq_params(rate, 3.0, "minimum"))?;
        if info.solving.is_some() {
            return Err(format!(
                "{label} の音声のイコライザが編集操作の中で解けません（境の外）"
            ));
        }
        ed.settle(false)?;
        let load = load1();
        ed.take_admitted_peak()?;
        let mut samples = Vec::new();
        for i in 0..z.edit_warmup + z.edit_n {
            let before = ed.samples_id().to_string();
            let (ns, info) = ed.eq_step(eq_params(rate, gain_of(i), "minimum"))?;
            if info.solving.is_some() || info.samples_id == before {
                return Err(format!(
                    "イコライザの {i} 回目の編集操作が、その処理の中で反映されていません（solving {:?}）",
                    info.solving
                ));
            }
            if i >= z.edit_warmup {
                samples.push(ns);
            }
        }
        let stats = Stats::from_samples(samples).ok_or("編集操作の時間がありません")?;
        let peak = ed.take_admitted_peak()?;
        let counts = ed.counts()?;
        let mut r = Record::timed(
            ctx.run,
            11,
            "preview",
            &format!("audio-editor-{label}-eq-gain"),
            &format!(
                "音声のエディタ（{label}・{} kHz ステレオ）の 1 操作の往復：8 段の最小位相のイコライザのバンドの利得（編集操作の中で\
                 状態の表を流し直して全体を描く）",
                rate / 1000
            ),
            threads,
            stats,
            judged,
            load,
        )
        .with_note("編集操作 → 表示の値（editor::step。IPC・WebKit・PCM の取得を含まない。NFR-11 の全体は 50 ms）");
        r.extra = json!({
            "counts": super::audio::counts_json(&counts),
            "admitted_peak_bytes": peak,
        });
        ctx.push(r);
        ed.close()?;
        session.close();
    }
    Ok(())
}

/// NFR-20：計算コストの大きい音声のイコライザの編集操作と、60 分（quick ではどの長さでも）ではスペクトルの記録。
fn long(ctx: &mut Ctx, rate: u32) -> Result<(), String> {
    let z = ctx.sizes.clone();
    let (rounds, spec) = (ctx.wants(20), ctx.wants(21));
    for (secs, case) in z.eq_long.clone() {
        // スペクトルの記録は 60 分（quick ではどの長さでも）だけ
        let spec_here = spec && (secs >= 30 * 60 || ctx.opts.quick);
        if !rounds && !spec_here {
            continue;
        }
        let frames = secs * u64::from(rate);
        let (lib, item) = ctx.audio_library(rate, frames)?;
        let label = length_label(secs);
        let what = format!("音声のエディタ（{label}・{} kHz ステレオ）", rate / 1000);
        for threads in ctx.preview_set() {
            let judged = threads == ctx.opts.preview_threads;
            let session = open_session(ctx, &lib, threads)?;
            let mut ed = AudioEditor::open(&session, item, frames)?;
            ed.setup()?;
            ed.settle(false)?;
            let info = ed.add_eq(eq_params(rate, 3.0, "minimum"))?;
            if info.solving.is_none() {
                return Err(format!(
                    "{label} の音声のイコライザがバックグラウンド処理になりません（境の内）"
                ));
            }
            ed.settle(false)?;
            let load = load1();
            let (mut steps, mut totals) = (Vec::new(), Vec::new());
            let (mut slices, mut publishes) = (Vec::new(), Vec::new());
            let (mut calls, mut pans_n) = (Vec::new(), 0usize);
            for i in 0..if rounds { z.eq_rounds } else { 0 } {
                let t = Instant::now();
                let (ns, info) = ed.eq_step(eq_params(rate, gain_of(i), "minimum"))?;
                if info.solving.is_none() {
                    return Err(format!(
                        "{i} 回目の編集操作がバックグラウンド処理になりません"
                    ));
                }
                let (each, pans, done) = solve_with_pans(&mut ed, frames)?;
                totals.push(nanos(t));
                steps.push(ns);
                calls.push(each.len());
                pans_n += pans.len();
                // 解いている間の編集操作（パン）も、最後に公開した rev の表示の応答として数える
                steps.extend(pans);
                // 解き終えて新しい rev の表示を描く最後の区切りは、判定の外で別の行に記録する（ADR-241）
                if let Some((last, mid)) = each.split_last() {
                    publishes.push(*last);
                    slices.extend_from_slice(mid);
                }
                if done.solving.is_some() {
                    return Err("解き終えていません".into());
                }
                // 波形のレベル・ラウドネスの作り直しは次の回の前に終える（測らない）
                ed.settle(false)?;
            }
            let note = format!(
                "editor::step の編集操作のあと、work: true を続けて要求して solving が消えるまで（{} 回・区切り {calls:?} 回）。\
                 解いている間の編集操作は、利得の編集操作と、区切り 4 回ごとに挟んだパン（区間を 1〜2 チャンクずらした表示）{pans_n} 回。\
                 画面では操作が止まって 150 ms で最初を要求する",
                z.eq_rounds
            );
            for (target, name, item, values) in [
                (
                    case,
                    format!("audio-eq-{label}-settle"),
                    format!(
                        "{what}：8 段の最小位相のイコライザの利得の編集操作から、新しい rev の表示まで"
                    ),
                    totals,
                ),
                (
                    "eq-step",
                    format!("audio-eq-{label}-step"),
                    format!(
                        "{what}：解き終えるまでの間の編集操作の応答（利得の編集操作と、解いている間のパン。最後に公開した rev の表示）"
                    ),
                    steps,
                ),
                (
                    "eq-slice",
                    format!("audio-eq-{label}-slice"),
                    format!(
                        "{what}：解き終えるまでのバックグラウンド処理の 1 回の区切り（解き終えて新しい rev の表示を描く回を除く）"
                    ),
                    slices,
                ),
                (
                    "eq-publish",
                    format!("audio-eq-{label}-publish"),
                    format!("{what}：解き終えて新しい rev の表示を描く最後の区切り（記録だけ）"),
                    publishes,
                ),
            ] {
                if !rounds {
                    break;
                }
                // 1 回の区切りで解き終えたときは途中の区切りがない（--quick の短い音声）
                let Some(stats) = Stats::from_samples(values) else {
                    continue;
                };
                let mut r = Record::timed(
                    ctx.run, 20, target, &name, &item, threads, stats, judged, load,
                )
                .with_note(&note);
                r.extra = json!({ "max_extra_bytes": ed.held.max_extra });
                ctx.push(r);
            }
            if spec_here && judged {
                spectrum(ctx, &mut ed, &what, &label, threads, frames)?;
            }
            ed.close()?;
            session.close();
        }
    }
    Ok(())
}

/// ストリーミング求解が終わるまで `work: true` の表示を続けて要求し、区切り 4 回ごとに、見えている区間を 1〜2 チャンクずらした表示
/// （パン。編集操作なし・`work` なし。最後に公開した rev で描く）を挟む。返すのは区切りの往復・挟んだパンの往復・解き終えた表示。
pub(crate) fn solve_with_pans(
    ed: &mut AudioEditor<'_>,
    frames: u64,
) -> Result<(Vec<u64>, Vec<u64>, kura_core::edit::editor::AudioViewInfo), String> {
    let (mut slices, mut pans) = (Vec::new(), Vec::new());
    loop {
        let (ns, info) = ed.view_with(|vp| vp.work = true)?;
        slices.push(ns);
        if info.solving.is_none() {
            return Ok((slices, pans, info));
        }
        if slices.len() % 4 == 1 {
            let k = 1 + pans.len() as u64 % 2;
            let (ns, _) = ed.view_with(|vp| {
                let shift = |(a, b): (u64, u64)| {
                    let a2 = (a + k * C).min(frames.saturating_sub(b - a));
                    (a2, a2 + (b - a))
                };
                vp.spans = vp.spans.iter().copied().map(shift).collect();
                vp.visible = vp.visible.map(shift);
            })?;
            pans.push(ns);
        }
        if slices.len() > 100_000 {
            return Err("ストリーミング求解が終わりません".into());
        }
    }
}

/// アナライザのタイルとスペクトログラムの全体をすべて要求し終えたときの数（bench edit の記録と mem_smoke の見立て）。
pub(crate) struct SpectrumRun {
    /// アナライザのタイル（出力・和）の最初の要求の往復と、そのとき添えられたチャンクの区間の数。
    pub first: u64,
    pub ready: usize,
    /// タイル [`AREA_CHUNKS`] チャンクをバックグラウンド処理で作り終えるまでの時間・区切りの回数・1 回の最大。
    pub tiles: u64,
    pub tile_calls: u32,
    pub tile_most: u64,
    /// スペクトログラムの全体（幅 1,200 px・チャンネルを分ける）の最初の要求の往復。
    pub spectro_first: u64,
    /// 全体をバックグラウンド処理で作り終えるまでの時間・区切りの回数・1 回の最大・レベル・1 列のフレーム数。
    pub spectro: u64,
    pub spectro_calls: u32,
    pub spectro_most: u64,
    pub level: u8,
    pub per_column: u64,
}

/// 見えている区間の先頭からアナライザのタイル（出力・和）を [`AREA_CHUNKS`] チャンク、続けてスペクトログラムの全体を、
/// `work: true` の表示を続けて要求して作り切る。
pub(crate) fn drive_spectrum(ed: &mut AudioEditor<'_>, frames: u64) -> Result<SpectrumRun, String> {
    let at = ed.viewport().spans[0].0;
    let tiles = |spans: Vec<(u64, u64)>| {
        move |vp: &mut kura_core::edit::editor::AudioViewport| {
            vp.spec = vec![SpecRequest {
                node: None,
                side: SpecSide::Output,
                channel: SpecChannel::Sum,
                spans: spans.clone(),
            }];
        }
    };
    let (first, info) = ed.view_with(tiles(vec![(at, at + 4 * C)]))?;
    let ready = info.spec.first().map_or(0, |s| s.ready.len());
    let want = (at, (at + AREA_CHUNKS * C).min(frames));
    let t = Instant::now();
    let (mut tile_calls, mut tile_most) = (0u32, 0u64);
    loop {
        let one = Instant::now();
        let (_, info) = ed.view_with(|vp| {
            vp.work = true;
            tiles(vec![want])(vp);
        })?;
        tile_most = tile_most.max(nanos(one));
        tile_calls += 1;
        let s = info.spec.first().ok_or("アナライザの情報がありません")?;
        if !s.pending {
            break;
        }
        if tile_calls > 100_000 {
            return Err("アナライザのタイルが揃いません".into());
        }
    }
    let tiles_ns = nanos(t);
    let whole = |work: bool| {
        move |vp: &mut kura_core::edit::editor::AudioViewport| {
            vp.visible = Some((0, frames));
            vp.work = work;
            vp.spectro = Some(SpectroRequest {
                node: None,
                side: SpecSide::Output,
                channels: SpectroChannels::Split,
                width: 1_200,
                anchor: Some(0),
            });
        }
    };
    let (spectro_first, _) = ed.view_with(whole(false))?;
    let t = Instant::now();
    let (mut spectro_calls, mut spectro_most) = (0u32, 0u64);
    let (level, per_column) = loop {
        let one = Instant::now();
        let (_, info) = ed.view_with(whole(true))?;
        spectro_most = spectro_most.max(nanos(one));
        spectro_calls += 1;
        let s = info
            .spectro
            .as_ref()
            .ok_or("スペクトログラムの情報がありません")?;
        if !s.pending {
            break (s.level, s.per_column);
        }
        if spectro_calls > 1_000_000 {
            return Err("スペクトログラムが揃いません".into());
        }
    };
    Ok(SpectrumRun {
        first,
        ready,
        tiles: tiles_ns,
        tile_calls,
        tile_most,
        spectro_first,
        spectro: nanos(t),
        spectro_calls,
        spectro_most,
        level,
        per_column,
    })
}

/// 記録だけ：アナライザのタイル（出力・和）の編集操作の応答と 48 チャンク、スペクトログラムの全体（幅 1,200 px・分ける）。
fn spectrum(
    ctx: &mut Ctx,
    ed: &mut AudioEditor<'_>,
    what: &str,
    label: &str,
    threads: usize,
    frames: u64,
) -> Result<(), String> {
    let load = load1();
    let r = drive_spectrum(ed, frames)?;
    for (name, item, ns, note) in [
        (
            format!("audio-spec-{label}-first"),
            format!(
                "{what}：アナライザのタイル（出力・和）の最初の要求の編集操作の応答（2 チャンクを添える）"
            ),
            r.first,
            format!("記録だけ。添えたチャンクの区間 {}", r.ready),
        ),
        (
            format!("audio-spec-{label}-area"),
            format!(
                "{what}：アナライザのタイル {AREA_CHUNKS} チャンクをバックグラウンド処理で作り終えるまで"
            ),
            r.tiles,
            format!(
                "記録だけ。区切り {} 回・1 回の最大 {:.1} ms",
                r.tile_calls,
                r.tile_most as f64 / 1e6
            ),
        ),
        (
            format!("audio-spectro-{label}-first"),
            format!(
                "{what}：スペクトログラムの全体（幅 1,200 px・チャンネルを分ける）の最初の要求の編集操作の応答"
            ),
            r.spectro_first,
            "記録だけ".to_string(),
        ),
        (
            format!("audio-spectro-{label}-whole"),
            format!("{what}：スペクトログラムの全体をバックグラウンド処理で作り終えるまで"),
            r.spectro,
            format!(
                "記録だけ。レベル {}・1 列 {} フレーム・区切り {} 回・1 回の最大 {:.1} ms（波形のレベル・計測が残っていれば分け合う）",
                r.level,
                r.per_column,
                r.spectro_calls,
                r.spectro_most as f64 / 1e6
            ),
        ),
    ] {
        let stats = Stats::from_samples(vec![ns]).ok_or("時間がありません")?;
        ctx.push(
            Record::timed(
                ctx.run, 21, "spectrum", &name, &item, threads, stats, false, load,
            )
            .with_note(&note),
        );
    }
    Ok(())
}

/// 保存の文書：trim → fade → （イコライザ）→ normalize → gain → set_loop（mem_smoke の 60 分の保存と同じ形に、正規化の前へ
/// イコライザを挟む。正規化のゲートの計測はイコライザの後をストリーミングで解く）。
pub(crate) fn save_document(rate: u32, frames: u64, phase: Option<&str>) -> Result<Graph, String> {
    let r = u64::from(rate);
    let err = |e: kura_engine::EngineError| e.to_string();
    let mut g = single_node_graph(
        "audio.trim",
        1,
        json!({ "start": r + 123, "end": frames - r }),
    )
    .map_err(err)?;
    g.push_linear(
        "audio.fade",
        1,
        json!({ "fadeIn": 2 * r, "fadeOut": 3 * r, "curve": "equalPower" }),
        2,
    )
    .map_err(err)?;
    let mut next = 3;
    if let Some(phase) = phase {
        g.push_linear("audio.eq", 1, eq_params(rate, 3.0, phase), next)
            .map_err(err)?;
        next += 1;
    }
    g.push_linear(
        "audio.normalize",
        1,
        json!({ "target": -16.0, "peakLimit": -1.0 }),
        next,
    )
    .map_err(err)?;
    g.push_linear("audio.gain", 1, json!({ "db": -2.0 }), next + 1)
        .map_err(err)?;
    g.push_linear(
        "audio.set_loop",
        1,
        json!({ "loop": { "start": 10 * r, "end": 20 * r } }),
        next + 2,
    )
    .map_err(err)?;
    Ok(g)
}

/// 合成のソース（LRU 64 MiB）を遅延の入力にして、`g` の出力を FLAC にストリーミングで書く（書き先は一時のファイル）。返すのは時間。
pub(crate) fn save_once(
    rate: u32,
    frames: u64,
    g: &Graph,
    out: &std::path::Path,
) -> Result<u64, String> {
    let engine = Engine::new().map_err(|e| e.to_string())?;
    let codecs = CodecSet::pinned();
    let src = Arc::new(SyntheticSource::new(rate, 2, frames, 7, 64 << 20));
    let value = Value::Audio(Arc::new(
        Audio::from_source(src, AudioMeta::default()).map_err(|e| e.to_string())?,
    ));
    let shapes = BTreeMap::from([(InputId(0), value.shape())]);
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput {
            value,
            source: Digest([1; 32]),
            fingerprint: Fingerprint(Digest([2; 32])),
        },
    )]);
    let t = Instant::now();
    let plan = engine.compile(g, &shapes).map_err(|e| e.to_string())?;
    let mut cache = NodeCache::new(0);
    let mut stream = engine
        .output_stream(&plan, &inputs, &mut cache, OutputId(0), &NoMonitor)
        .map_err(|e| e.to_string())?;
    let mut file = std::io::BufWriter::new(
        std::fs::File::create(out).map_err(|e| format!("{} を作れません: {e}", out.display()))?,
    );
    codecs
        .encode_stream(&mut stream, "flac", &json!({}), &mut file, &NoMonitor)
        .map_err(|e| e.to_string())?;
    use std::io::Write;
    file.flush().map_err(|e| e.to_string())?;
    Ok(nanos(t))
}

/// 保存の記録の行（目標のケース・判定するか・名前・項目・ナノ秒の列）。
type SaveRow = (&'static str, bool, String, String, Vec<u64>);

/// NFR-22：イコライザを含む保存で増える時間。
fn save(ctx: &mut Ctx, rate: u32) -> Result<(), String> {
    let secs = ctx.sizes.eq_save_secs;
    let frames = secs * u64::from(rate);
    let label = length_label(secs);
    let n = ctx.sizes.eq_save_n;
    let out = ctx.tmp.join("eq-save.flac");
    let docs = [
        save_document(rate, frames, None)?,
        save_document(rate, frames, Some("minimum"))?,
        save_document(rate, frames, Some("linear"))?,
    ];
    let warm_frames = frames.min(30 * u64::from(rate));
    let warmups = [
        save_document(rate, warm_frames, None)?,
        save_document(rate, warm_frames, Some("minimum"))?,
        save_document(rate, warm_frames, Some("linear"))?,
    ];
    for threads in ctx.bulk_set() {
        let judged = threads == ctx.opts.bulk_threads;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .map_err(|e| e.to_string())?;
        // 1 回目だけにかかる準備（確保器・コーデックの温まり）を計測から外す：3 つの文書を短い長さで 1 回ずつ
        for warm in &warmups {
            pool.install(|| save_once(rate, warm_frames, warm, &out))?;
        }
        let load = load1();
        let mut times: [Vec<u64>; 3] = Default::default();
        for i in 0..n {
            // 順による偏りを避けるため、回ごとに始める文書をずらす
            for k in (0..3).map(|j| (i + j) % 3) {
                let g = &docs[k];
                let ns = pool.install(|| save_once(rate, frames, g, &out))?;
                emit(&format!(
                    "保存 {label}・{threads} スレッド・{i} 回目・{}：{:.2} 秒",
                    ["イコライザなし", "最小位相", "直線位相"][k],
                    ns as f64 / 1e9
                ));
                times[k].push(ns);
            }
        }
        let _ = std::fs::remove_file(&out);
        let diff = |k: usize| -> Vec<u64> {
            times[k]
                .iter()
                .zip(&times[0])
                .map(|(a, b)| a.saturating_sub(*b))
                .collect()
        };
        let what = format!(
            "{label}・{} kHz ステレオの合成のソースを trim → fade → normalize → gain → set_loop で FLAC にストリーミングで書く",
            rate / 1000
        );
        let rows: [SaveRow; 4] = [
            (
                "eq-save",
                judged,
                format!("audio-save-{label}-eq-minimum"),
                format!("{what}：8 段の最小位相のイコライザを正規化の前に挟んで増える時間"),
                diff(1),
            ),
            (
                "eq-save",
                false,
                format!("audio-save-{label}-eq-linear"),
                format!("{what}：直線位相（同じバンド）を挟んで増える時間"),
                diff(2),
            ),
            (
                "save-audio",
                false,
                format!("audio-save-{label}-plain"),
                format!("{what}（イコライザなし）"),
                times[0].clone(),
            ),
            (
                "save-audio",
                false,
                format!("audio-save-{label}-eq-minimum-total"),
                format!("{what}（最小位相のイコライザあり）"),
                times[1].clone(),
            ),
        ];
        for (target, judge, name, item, values) in rows {
            let stats = Stats::from_samples(values).ok_or("時間がありません")?;
            let note = if judge {
                "同じ回のイコライザなしとの差の中央値で判定（保存のジョブの DB・fsync はどちらも同じなので含めない）"
            } else {
                "記録だけ"
            };
            ctx.push(
                Record::timed(
                    ctx.run, 22, target, &name, &item, threads, stats, judge, load,
                )
                .with_note(note),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eq_bands_stay_below_nyquist() {
        for rate in [8_000u32, 44_100, 48_000] {
            let p = eq_params(rate, 3.0, "minimum");
            let bands = p["bands"].as_array().unwrap();
            assert_eq!(bands.len(), 8);
            for b in bands {
                let f = b["freq"].as_f64().unwrap();
                assert!((10.0..f64::from(rate) / 2.0).contains(&f), "{rate} {f}");
            }
        }
    }

    #[test]
    fn save_documents_compile() {
        let engine = Engine::new().unwrap();
        let frames = 8_000 * 30;
        let shape = kura_engine::Shape::Audio {
            rate: 8_000,
            channels: 2,
            frames: kura_engine::Dim::Exact(frames),
        };
        for phase in [None, Some("minimum"), Some("linear")] {
            let g = save_document(8_000, frames, phase).unwrap();
            assert_eq!(g.nodes.len(), 5 + usize::from(phase.is_some()));
            engine
                .compile(&g, &BTreeMap::from([(InputId(0), shape)]))
                .unwrap();
        }
    }
}
