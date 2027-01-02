//! `bench edit` のダイナミクス（M18 段 6。requirements.md の NFR-11 の注・NFR-23〜25、docs/editing.md §18.9。ADR-248）：
//!
//! - NFR-11：編集操作ごとに正で描く短い音声（48 kHz ステレオ。長さは編集操作の中で解く境の近く：コンプ 10 秒・リミッター 7 秒・
//!   ダイナミック EQ 独立 9 秒・M/S 3 秒。[`short_secs`]）に、コンプ（クリーン）・リミッター・ダイナミック EQ（独立・M/S）を
//!   1 つずつ足し、しきい値（リミッターは上限）を 1 操作変えた往復（編集操作 → 表示の値）の p95。
//! - NFR-23：計算コストの大きい音声（5 分・60 分）で、コンプ（クリーン・オプト・パンチ）・リミッター・ダイナミック EQ（独立・M/S。
//!   8 バンドのうち 4 つ動く）・チェーン（8 段の最小位相のイコライザ → コンプ → リミッター）の編集操作から、ストリーミング求解を終えて新しい rev の
//!   表示になるまで（編集操作の往復と、`work: true` を続けて要求した区切りの和）。チェーンの編集操作は先頭のイコライザの利得（3 つの表をすべて
//!   解き直す）。その間の編集操作の応答と区切りは NFR-20 と同じ形（[`super::eq::solve_with_pans`]。解き終えて新しい rev の表示を
//!   描く最後の区切りは判定の外で `-publish` の行に記録する）。
//! - NFR-24：60 分・48 kHz ステレオの合成のソースを FLAC にストリーミングで書く時間を、ダイナミクスなし（trim → fade → normalize → gain →
//!   set_loop）と、8 段の最小位相のイコライザ → コンプ → 正規化 → リミッター の文書で計測し、同じ回の差の中央値で判定する
//!   （40 秒。実測のあとの利用者の決定。イコライザだけ（NFR-22 の文書）との差は記録）。
//! - NFR-25：コンプ（クリーン）のしきい値の編集操作のあと、ストリーミング求解を終えてから圧縮量のレベル（幅 1,200 px で曲の全体を見る表示）を
//!   要求し、メーターのタイル（作り始め位置のビン 256）が届くまで・曲の全体のレベルができるまで・区切りの最大（波形のレベル・
//!   ラウドネスの作り直しと区切りを半分ずつ分け合う。編集操作のあとにすぐ要求する形）。波形の作り直しを先に終えてから要求する形（あとで
//!   コンプを選んだとき）は記録だけ。

use std::time::Instant;

use kura_core::edit::editor::AudioViewInfo;
use kura_core::edit::editor::audio::dynamics::{DYN_TILE_BINS, DynamicsRequest};
use kura_engine::Graph;
use kura_engine::doc::NodeId;
use kura_test_support::testing::bench::Stats;
use kura_test_support::testing::single_node_graph;
use serde_json::{Value as J, json};

use super::audio::{AudioEditor, RATE, length_label};
use super::eq::{eq_params, open_session, save_once, solve_with_pans};
use super::report::{Record, emit};
use super::{Ctx, load1};

fn nanos(t: Instant) -> u64 {
    u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// コンプ（`style`・しきい値 `db`。4:1・attack 5 ms・release 80 ms。kura-core の手動での計測と同じ形）。
pub(crate) fn compress_params(style: &str, db: f64) -> J {
    json!({ "style": style, "thresholdDb": db, "ratio": 4.0, "attackMs": 5.0, "releaseMs": 80.0 })
}

/// リミッター（上限 `db` dBTP・入力の利得 6 dB・先読み 5 ms・release 100 ms・リンク 100%）。
pub(crate) fn limit_params(db: f64) -> J {
    json!({ "ceilingDb": db, "inputGainDb": 6.0, "lookaheadMs": 5.0, "releaseMs": 100.0, "link": 100.0 })
}

/// 動く EQ の 8 バンド（kura-engine の `tests/dynamics.rs` の `eq8_dynamic` と同じ形。M18 段 4 の計測）：ローシェルフ・
/// ベル 6・ハイシェルフのうち 4 つが動く（下げる 3・上げる 1）。`ms` なら動くベル 2 つを M・S に。先頭の動くバンドの
/// しきい値を `t` dB に。レートが低ければ周波数をレートに比例して下げる。
pub(crate) fn eq_dynamic_params(rate: u32, ms: bool, t: f64) -> J {
    let scale = f64::from(rate) / f64::from(RATE);
    let band = |kind: &str, f: f64, g: f64, q: f64| json!({ "type": kind, "freq": (f * scale).max(10.0), "gainDb": g, "q": q });
    let moving = |mut b: J, th: f64, range: f64, attack: f64, release: f64, ratio: f64| {
        b["dynamic"] = json!({ "thresholdDb": th, "rangeDb": range, "attackMs": attack,
            "releaseMs": release, "ratio": ratio });
        b
    };
    let mut bands = vec![
        moving(
            band("lowShelf", 80.0, 3.0, 0.707),
            t,
            -6.0,
            10.0,
            150.0,
            4.0,
        ),
        band("bell", 160.0, -2.0, 1.0),
        moving(band("bell", 320.0, 3.0, 1.0), -24.0, 4.0, 5.0, 100.0, 2.0),
        band("bell", 640.0, -2.0, 1.0),
        moving(band("bell", 1_280.0, 3.0, 1.0), -30.0, -8.0, 1.0, 80.0, 4.0),
        band("bell", 2_560.0, -2.0, 1.0),
        band("bell", 5_120.0, 3.0, 1.0),
        moving(
            band("highShelf", 10_240.0, -2.0, 0.707),
            -36.0,
            -6.0,
            0.5,
            50.0,
            8.0,
        ),
    ];
    if ms {
        bands[2]["channel"] = json!("mid");
        bands[4]["channel"] = json!("side");
    }
    json!({ "bands": bands, "phase": "minimum", "gainDb": 0.0 })
}

/// `i` 回目の編集操作のしきい値（同じ値を続けて適用しない）。
fn threshold_of(i: usize) -> f64 {
    -24.0 + 0.01 * (i as f64 + 1.0)
}

/// `i` 回目の編集操作のリミッターの上限。
fn ceiling_of(i: usize) -> f64 {
    -1.0 - 0.01 * (i as f64 + 1.0)
}

/// 測る文書と編集操作（NFR-23）。
struct Case {
    /// 目標のケースの先頭（`<key>-settle-<長さ>`）と記録の名前。
    key: &'static str,
    name: &'static str,
    what: &'static str,
    /// set_loop のあとに足すノード（操作・バージョン・引数）。
    nodes: fn(u32) -> Vec<(&'static str, u16, J)>,
    /// 編集操作を適用するノード（足した順）と、`i` 回目の引数。
    hand: usize,
    params: fn(u32, usize) -> J,
}

fn cases() -> [Case; 7] {
    [
        Case {
            key: "compress",
            name: "compress-clean",
            what: "コンプ（クリーン）のしきい値",
            nodes: |_| vec![("audio.compress", 1, compress_params("clean", -24.0))],
            hand: 0,
            params: |_, i| compress_params("clean", threshold_of(i)),
        },
        Case {
            key: "compress",
            name: "compress-opto",
            what: "コンプ（オプト）のしきい値",
            nodes: |_| vec![("audio.compress", 1, compress_params("opto", -24.0))],
            hand: 0,
            params: |_, i| compress_params("opto", threshold_of(i)),
        },
        Case {
            key: "punch",
            name: "compress-punch",
            what: "コンプ（パンチ）のしきい値",
            nodes: |_| vec![("audio.compress", 1, compress_params("punch", -24.0))],
            hand: 0,
            params: |_, i| compress_params("punch", threshold_of(i)),
        },
        Case {
            key: "limit",
            name: "limiter",
            what: "リミッター（先読み 5 ms・リンク）の上限",
            nodes: |_| vec![("audio.limit", 1, limit_params(-1.0))],
            hand: 0,
            params: |_, i| limit_params(ceiling_of(i)),
        },
        Case {
            key: "eq-dynamic",
            name: "eq-dynamic",
            what: "ダイナミック EQ（独立。8 バンドのうち 4 つ動く）の先頭の動くバンドのしきい値",
            nodes: |r| vec![("audio.eq", 2, eq_dynamic_params(r, false, -30.0))],
            hand: 0,
            params: |r, i| eq_dynamic_params(r, false, -30.0 + 0.01 * (i as f64 + 1.0)),
        },
        Case {
            key: "eq-dynamic-ms",
            name: "eq-dynamic-ms",
            what: "ダイナミック EQ（M/S。8 バンドのうち 4 つ動く）の先頭の動くバンドのしきい値",
            nodes: |r| vec![("audio.eq", 2, eq_dynamic_params(r, true, -30.0))],
            hand: 0,
            params: |r, i| eq_dynamic_params(r, true, -30.0 + 0.01 * (i as f64 + 1.0)),
        },
        Case {
            key: "chain",
            name: "chain",
            what: "チェーン（8 段の最小位相のイコライザ → コンプ（クリーン）→ リミッター）の先頭のイコライザの利得",
            nodes: |r| {
                vec![
                    ("audio.eq", 1, eq_params(r, 3.0, "minimum")),
                    ("audio.compress", 1, compress_params("clean", -24.0)),
                    ("audio.limit", 1, limit_params(-1.0)),
                ]
            },
            hand: 0,
            params: |r, i| eq_params(r, 3.0 + 0.01 * (i as f64 + 1.0), "minimum"),
        },
    ]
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
    if ctx.wants(23) || ctx.wants(25) {
        long(ctx, rate)?;
    }
    if ctx.wants(24) {
        save(ctx, rate)?;
    }
    Ok(())
}

/// 文書にノードを足す（足した最後の表示を返す）。
fn add_all(
    ed: &mut AudioEditor<'_>,
    nodes: Vec<(&'static str, u16, J)>,
) -> Result<AudioViewInfo, String> {
    let mut last = None;
    for (op, v, params) in nodes {
        last = Some(ed.add_node(op, v, params)?);
    }
    last.ok_or_else(|| "足すノードがありません".to_string())
}

/// NFR-11 の短い音声の長さ（秒。48 kHz ステレオ）：編集操作の中で解く境（推定 25 ms。`SYNC_SOLVE_NS`）の近くで、推定が
/// 22〜25 ms になる長さ（エディタの setup が末尾の 1 秒を trim するので、操作に入るのは 1 秒短い）。M/S は 4 秒（操作に入るのは
/// 3 秒）でちょうど境の外になるので 3 秒（推定 約 17 ms）。推定は編集操作の時間に合わせた
/// 係数（M18 段 6）で、1 フレームあたりコンプ（クリーン・リンク）約 52 ns・リミッター（リンク・先読み 5 ms）約 76 ns・
/// ダイナミック EQ（8 バンドのうち 4 つ動く）独立 約 58 ns・M/S 約 172 ns。短い音声で測らないケースは None。
fn short_secs(name: &str) -> Option<u64> {
    match name {
        "compress-clean" => Some(10),
        "limiter" => Some(7),
        "eq-dynamic" => Some(9),
        "eq-dynamic-ms" => Some(3),
        _ => None,
    }
}

/// NFR-11：短い音声のダイナミクスの編集操作（コンプ・リミッター・ダイナミック EQ（独立・M/S）。長さはケースごとに [`short_secs`]。`--quick`
/// は `dyn_short_secs`）。
fn short(ctx: &mut Ctx, rate: u32) -> Result<(), String> {
    let z = ctx.sizes.clone();
    // 短い音声で測る編集操作（記録の名前・文書・引数）
    let all = cases();
    let picked: Vec<&Case> = all
        .iter()
        .filter(|c| short_secs(c.name).is_some())
        .collect();
    for case in picked {
        let secs = if ctx.opts.quick {
            z.dyn_short_secs
        } else {
            short_secs(case.name).ok_or("短い音声の長さがありません")?
        };
        let frames = secs * u64::from(rate);
        let (lib, item) = ctx.audio_library(rate, frames)?;
        let label = length_label(secs);
        for threads in ctx.preview_set() {
            let judged = threads == ctx.opts.preview_threads;
            let session = open_session(ctx, &lib, threads)?;
            let mut ed = AudioEditor::open(&session, item, frames)?;
            ed.setup()?;
            ed.settle(false)?;
            let info = add_all(&mut ed, (case.nodes)(rate))?;
            if info.solving.is_some() {
                return Err(format!(
                    "{label} の音声の {} が編集操作の中で解けません（境の外）",
                    case.what
                ));
            }
            ed.settle(false)?;
            let load = load1();
            ed.take_admitted_peak()?;
            let mut samples = Vec::new();
            for i in 0..z.edit_warmup + z.edit_n {
                let before = ed.samples_id().to_string();
                let (ns, info) = ed.set_step(case.hand, (case.params)(rate, i))?;
                if info.solving.is_some() || info.samples_id == before {
                    return Err(format!(
                        "{} の {i} 回目の編集操作が、その処理の中で反映されていません（solving {:?}）",
                        case.what, info.solving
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
                &format!("audio-editor-{label}-{}", case.name),
                &format!(
                    "音声のエディタ（{label}・{} kHz ステレオ）の 1 操作の往復：{}（編集操作の中で状態の表を流し直して全体を描く）",
                    rate / 1000,
                    case.what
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
    }
    Ok(())
}

/// NFR-23（と NFR-25）：計算コストの大きい音声のダイナミクスの編集操作。
fn long(ctx: &mut Ctx, rate: u32) -> Result<(), String> {
    let z = ctx.sizes.clone();
    let (rounds, stage) = (ctx.wants(23), ctx.wants(25));
    for (secs, len) in z.dyn_long.clone() {
        let frames = secs * u64::from(rate);
        let (lib, item) = ctx.audio_library(rate, frames)?;
        let label = length_label(secs);
        let what = format!("音声のエディタ（{label}・{} kHz ステレオ）", rate / 1000);
        for case in cases() {
            // 圧縮量のレベル（NFR-25）はクリーンのコンプで測る
            let stage_here = stage && case.name == "compress-clean";
            if !rounds && !stage_here {
                continue;
            }
            for threads in ctx.preview_set() {
                let judged = threads == ctx.opts.preview_threads;
                let session = open_session(ctx, &lib, threads)?;
                let mut ed = AudioEditor::open(&session, item, frames)?;
                ed.setup()?;
                ed.settle(false)?;
                let info = add_all(&mut ed, (case.nodes)(rate))?;
                if info.solving.is_none() {
                    return Err(format!(
                        "{label} の音声の {} がバックグラウンド処理になりません（境の内）",
                        case.what
                    ));
                }
                ed.settle(false)?;
                if rounds {
                    settle_rounds(
                        ctx, &mut ed, &case, rate, frames, &what, &label, len, threads, judged,
                    )?;
                }
                if stage_here {
                    stage_rounds(
                        ctx, &mut ed, &case, rate, frames, &what, &label, len, threads, judged,
                    )?;
                }
                ed.close()?;
                session.close();
            }
        }
    }
    Ok(())
}

/// NFR-23 の回：編集操作から解き終えるまで（[`super::eq`] の NFR-20 と同じ形）。
#[allow(clippy::too_many_arguments)]
fn settle_rounds(
    ctx: &mut Ctx,
    ed: &mut AudioEditor<'_>,
    case: &Case,
    rate: u32,
    frames: u64,
    what: &str,
    label: &str,
    len: &str,
    threads: usize,
    judged: bool,
) -> Result<(), String> {
    let n = ctx.sizes.dyn_rounds;
    let load = load1();
    let (mut steps, mut totals) = (Vec::new(), Vec::new());
    let (mut slices, mut publishes) = (Vec::new(), Vec::new());
    let (mut calls, mut pans_n) = (Vec::new(), 0usize);
    for i in 0..n {
        let t = Instant::now();
        let (ns, info) = ed.set_step(case.hand, (case.params)(rate, i))?;
        if info.solving.is_none() {
            return Err(format!(
                "{} の {i} 回目の編集操作がバックグラウンド処理になりません",
                case.what
            ));
        }
        let (each, pans, done) = solve_with_pans(ed, frames)?;
        totals.push(nanos(t));
        steps.push(ns);
        calls.push(each.len());
        pans_n += pans.len();
        steps.extend(pans);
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
        "editor::step の編集操作のあと、work: true を続けて要求して solving が消えるまで（{n} 回・区切り {calls:?} 回）。\
         解いている間の編集操作は、引数の編集操作と、区切り 4 回ごとに挟んだパン {pans_n} 回。画面では操作が止まって 150 ms で最初を要求する"
    );
    let settle_case = format!("{}-settle-{len}", case.key);
    let rows: [(&str, String, String, Vec<u64>); 4] = [
        (
            settle_case.as_str(),
            format!("audio-{}-{label}-settle", case.name),
            format!("{what}：{}の編集操作から、新しい rev の表示まで", case.what),
            totals,
        ),
        (
            "dyn-step",
            format!("audio-{}-{label}-step", case.name),
            format!(
                "{what}：{}の編集操作を解き終えるまでの間の編集操作の応答（最後に公開した rev の表示）",
                case.what
            ),
            steps,
        ),
        (
            "dyn-slice",
            format!("audio-{}-{label}-slice", case.name),
            format!(
                "{what}：{}の編集操作を解き終えるまでのバックグラウンド処理の 1 回の区切り（最後の区切りを除く）",
                case.what
            ),
            slices,
        ),
        (
            "dyn-publish",
            format!("audio-{}-{label}-publish", case.name),
            format!(
                "{what}：{}の編集操作を解き終えて新しい rev の表示を描く最後の区切り（記録だけ）",
                case.what
            ),
            publishes,
        ),
    ];
    for (target, name, item, values) in rows {
        let Some(stats) = Stats::from_samples(values) else {
            continue;
        };
        let mut r = Record::timed(
            ctx.run, 23, target, &name, &item, threads, stats, judged, load,
        )
        .with_note(&note);
        r.extra = json!({ "max_extra_bytes": ed.held.max_extra });
        ctx.push(r);
    }
    Ok(())
}

/// 圧縮量のレベルをすべて要求し終えた数。
pub(crate) struct StageRun {
    /// メーターのタイルが届くまで（ナノ秒）。
    pub(crate) meter: u64,
    /// 曲の全体のレベルができるまで（ナノ秒）。
    pub(crate) whole: u64,
    /// 区切り 1 回ずつ（ナノ秒）。
    pub(crate) slices: Vec<u64>,
}

/// コンプのノード `node` の圧縮量のレベルを、曲の全体を見る表示（幅 1,200 px）ですべて要求し終える。作り始め位置は表示の区間の先頭。
pub(crate) fn drive_stage(
    ed: &mut AudioEditor<'_>,
    node: NodeId,
    frames: u64,
) -> Result<StageRun, String> {
    let anchor = ed.viewport().spans.first().map_or(0, |s| s.0);
    let anchor_tile = anchor / (256 * u64::from(DYN_TILE_BINS));
    let r = DynamicsRequest {
        node,
        width: 1_200,
        anchor: Some(anchor),
    };
    let t = Instant::now();
    let (mut slices, mut meter) = (Vec::new(), None);
    loop {
        let (ns, info) = ed.view_with(|vp| {
            vp.work = true;
            vp.visible = Some((0, frames));
            vp.dynamics = Some(r.clone());
        })?;
        slices.push(ns);
        let d = info.dynamics.ok_or("圧縮量のレベルの状態がありません")?;
        if meter.is_none()
            && d.fine
                .iter()
                .any(|&(a, b)| a <= anchor_tile && anchor_tile < b)
        {
            meter = Some(nanos(t));
        }
        if !d.pending {
            if !d.complete {
                return Err("圧縮量のレベルを作り終えていません".into());
            }
            return Ok(StageRun {
                meter: meter.ok_or("メーターのタイルができません")?,
                whole: nanos(t),
                slices,
            });
        }
        if slices.len() > 100_000 {
            return Err("圧縮量のレベルが終わりません".into());
        }
    }
}

/// NFR-25 の回：しきい値の編集操作 → ストリーミング求解を終える → すぐ圧縮量のレベルを要求する（判定）。最後に、波形の作り直しを終えてから
/// もう 1 度編集操作を適用せずに別の幅で要求する形は作らない（同じキーのレベルはストアに残る）ので、単独の形は次の編集操作のあとに作り直しを
/// 待ってから要求する（記録）。
#[allow(clippy::too_many_arguments)]
fn stage_rounds(
    ctx: &mut Ctx,
    ed: &mut AudioEditor<'_>,
    case: &Case,
    rate: u32,
    frames: u64,
    what: &str,
    label: &str,
    len: &str,
    threads: usize,
    judged: bool,
) -> Result<(), String> {
    let n = ctx.sizes.dyn_rounds;
    let node = ed.added(case.hand)?;
    let load = load1();
    let (mut meter, mut whole, mut slices) = (Vec::new(), Vec::new(), Vec::new());
    let (mut alone_meter, mut alone_whole, mut alone_slices) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..n {
        // 編集操作のあと（判定）：解き終えたらすぐ要求する
        let p = (case.params)(rate, 100 + 2 * i);
        ed.set_step(case.hand, p)?;
        let (_, _, done) = solve_with_pans(ed, frames)?;
        if done.solving.is_some() {
            return Err("解き終えていません".into());
        }
        let run = drive_stage(ed, node, frames)?;
        emit(&format!(
            "圧縮量のレベル {label}・{threads} スレッド・{i} 回目（編集操作のあと）：メーター {:.1} ms・全体 {:.2} 秒・区切り {} 回",
            run.meter as f64 / 1e6,
            run.whole as f64 / 1e9,
            run.slices.len()
        ));
        meter.push(run.meter);
        whole.push(run.whole);
        slices.extend(run.slices);
        ed.settle(false)?;
        // 単独（記録）：編集操作のあと、波形のレベル・ラウドネスの作り直しを終えてから要求する
        ed.set_step(case.hand, (case.params)(rate, 101 + 2 * i))?;
        solve_with_pans(ed, frames)?;
        ed.settle(false)?;
        let run = drive_stage(ed, node, frames)?;
        alone_meter.push(run.meter);
        alone_whole.push(run.whole);
        alone_slices.extend(run.slices);
        ed.settle(false)?;
    }
    let note = "コンプ（クリーン）のしきい値の編集操作のあと、ストリーミング求解を終えてから、work: true・幅 1,200 px・曲の全体を見る表示で圧縮量のレベルをすべて要求し終えるまで";
    let whole_case = format!("dyn-whole-{len}");
    let rows: [(&str, bool, String, String, Vec<u64>); 6] = [
        (
            "dyn-meter",
            judged,
            format!("audio-dyn-{label}-meter"),
            format!(
                "{what}：編集操作のあと、メーターのタイル（作り始め位置のビン 256）が届くまで（波形の作り直しと区切りを分け合う）"
            ),
            meter,
        ),
        (
            whole_case.as_str(),
            judged,
            format!("audio-dyn-{label}-whole"),
            format!(
                "{what}：編集操作のあと、曲の全体のレベルができるまで（波形の作り直しと区切りを分け合う）"
            ),
            whole,
        ),
        (
            "dyn-slice",
            judged,
            format!("audio-dyn-{label}-slice"),
            format!(
                "{what}：編集操作のあと、圧縮量のレベルを作るバックグラウンド処理の 1 回の区切り"
            ),
            slices,
        ),
        (
            "dyn-meter",
            false,
            format!("audio-dyn-{label}-alone-meter"),
            format!("{what}：波形の作り直しのあと、メーターのタイルが届くまで（記録）"),
            alone_meter,
        ),
        (
            whole_case.as_str(),
            false,
            format!("audio-dyn-{label}-alone-whole"),
            format!("{what}：波形の作り直しのあと、曲の全体のレベルができるまで（記録）"),
            alone_whole,
        ),
        (
            "dyn-slice",
            false,
            format!("audio-dyn-{label}-alone-slice"),
            format!(
                "{what}：波形の作り直しのあと、圧縮量のレベルを作るバックグラウンド処理の 1 回の区切り（記録）"
            ),
            alone_slices,
        ),
    ];
    for (target, judge, name, item, values) in rows {
        let Some(stats) = Stats::from_samples(values) else {
            continue;
        };
        let mut r = Record::timed(
            ctx.run, 25, target, &name, &item, threads, stats, judge, load,
        )
        .with_note(note);
        r.extra = json!({ "max_extra_bytes": ed.held.max_extra });
        ctx.push(r);
    }
    Ok(())
}

/// 保存の文書（NFR-24）：trim → fade → （8 段の最小位相のイコライザ → コンプ）→ normalize → （リミッター）→ gain →
/// set_loop。`dynamics` が偽ならダイナミクスなし（`eq` が真ならイコライザだけ。NFR-22 の文書と同じ）。
pub(crate) fn save_document(
    rate: u32,
    frames: u64,
    eq: bool,
    dynamics: bool,
) -> Result<Graph, String> {
    let r = u64::from(rate);
    let err = |e: kura_engine::EngineError| e.to_string();
    let mut g = single_node_graph(
        "audio.trim",
        1,
        json!({ "start": r + 123, "end": frames - r }),
    )
    .map_err(err)?;
    let mut next = 2;
    let mut push = |g: &mut Graph, op: &str, v: u16, p: J| -> Result<(), String> {
        g.push_linear(op, v, p, next).map_err(err)?;
        next += 1;
        Ok(())
    };
    push(
        &mut g,
        "audio.fade",
        1,
        json!({ "fadeIn": 2 * r, "fadeOut": 3 * r, "curve": "equalPower" }),
    )?;
    if eq || dynamics {
        push(&mut g, "audio.eq", 1, eq_params(rate, 3.0, "minimum"))?;
    }
    if dynamics {
        push(&mut g, "audio.compress", 1, compress_params("clean", -24.0))?;
    }
    push(
        &mut g,
        "audio.normalize",
        1,
        json!({ "target": -16.0, "peakLimit": -1.0 }),
    )?;
    if dynamics {
        push(&mut g, "audio.limit", 1, limit_params(-1.0))?;
    }
    push(&mut g, "audio.gain", 1, json!({ "db": -2.0 }))?;
    push(
        &mut g,
        "audio.set_loop",
        1,
        json!({ "loop": { "start": 10 * r, "end": 20 * r } }),
    )?;
    Ok(g)
}

/// NFR-24：ダイナミクスを含む保存で増える時間（記録。目標は実測のあとに決める）。
fn save(ctx: &mut Ctx, rate: u32) -> Result<(), String> {
    let secs = ctx.sizes.dyn_save_secs;
    let frames = secs * u64::from(rate);
    let label = length_label(secs);
    let n = ctx.sizes.dyn_save_n;
    let out = ctx.tmp.join("dyn-save.flac");
    let names = [
        "ダイナミクスなし",
        "イコライザだけ",
        "イコライザ → コンプ → 正規化 → リミッター",
    ];
    let docs = [
        save_document(rate, frames, false, false)?,
        save_document(rate, frames, true, false)?,
        save_document(rate, frames, true, true)?,
    ];
    let warm_frames = frames.min(30 * u64::from(rate));
    let warmups = [
        save_document(rate, warm_frames, false, false)?,
        save_document(rate, warm_frames, true, false)?,
        save_document(rate, warm_frames, true, true)?,
    ];
    for threads in ctx.bulk_set() {
        let judged = threads == ctx.opts.bulk_threads;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .map_err(|e| e.to_string())?;
        for warm in &warmups {
            pool.install(|| save_once(rate, warm_frames, warm, &out))?;
        }
        let load = load1();
        let mut times: [Vec<u64>; 3] = Default::default();
        for i in 0..n {
            for k in (0..3).map(|j| (i + j) % 3) {
                let g = &docs[k];
                let ns = pool.install(|| save_once(rate, frames, g, &out))?;
                emit(&format!(
                    "保存 {label}・{threads} スレッド・{i} 回目・{}：{:.2} 秒",
                    names[k],
                    ns as f64 / 1e9
                ));
                times[k].push(ns);
            }
        }
        let _ = std::fs::remove_file(&out);
        let diff = |k: usize, base: usize| -> Vec<u64> {
            times[k]
                .iter()
                .zip(&times[base])
                .map(|(a, b)| a.saturating_sub(*b))
                .collect()
        };
        let what = format!(
            "{label}・{} kHz ステレオの合成のソースを trim → fade → normalize → gain → set_loop で FLAC にストリーミングで書く",
            rate / 1000
        );
        let rows: [(&str, bool, String, String, Vec<u64>); 4] = [
            (
                "dyn-save",
                judged,
                format!("audio-save-{label}-dynamics"),
                format!(
                    "{what}：8 段の最小位相のイコライザ → コンプ を正規化の前に、リミッターを後ろに挟んで増える時間"
                ),
                diff(2, 0),
            ),
            (
                "dyn-save",
                false,
                format!("audio-save-{label}-dynamics-over-eq"),
                format!("{what}：イコライザだけの文書から、コンプ・リミッターで増える時間（記録）"),
                diff(2, 1),
            ),
            (
                "save-audio",
                false,
                format!("audio-save-{label}-dyn-plain"),
                format!("{what}（ダイナミクスなし）"),
                times[0].clone(),
            ),
            (
                "save-audio",
                false,
                format!("audio-save-{label}-dynamics-total"),
                format!("{what}（イコライザ → コンプ → 正規化 → リミッター）"),
                times[2].clone(),
            ),
        ];
        for (target, judge, name, item, values) in rows {
            let stats = Stats::from_samples(values).ok_or("時間がありません")?;
            let note = if judge {
                "同じ回のダイナミクスなしとの差の中央値（保存のジョブの DB・fsync はどちらも同じなので含めない）"
            } else {
                "記録だけ"
            };
            ctx.push(
                Record::timed(
                    ctx.run, 24, target, &name, &item, threads, stats, judge, load,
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
    use kura_engine::doc::InputId;
    use kura_engine::render::Engine;
    use std::collections::BTreeMap;

    #[test]
    fn dynamic_bands_stay_below_nyquist() {
        for rate in [8_000u32, 44_100, 48_000] {
            for ms in [false, true] {
                let p = eq_dynamic_params(rate, ms, -30.0);
                let bands = p["bands"].as_array().unwrap();
                assert_eq!(bands.len(), 8);
                assert_eq!(
                    bands.iter().filter(|b| b.get("dynamic").is_some()).count(),
                    4
                );
                for b in bands {
                    let f = b["freq"].as_f64().unwrap();
                    assert!((10.0..f64::from(rate) / 2.0).contains(&f), "{rate} {f}");
                }
            }
        }
    }

    /// 測る文書（NFR-23 のチェーン・NFR-24 の保存）がコンパイルでき、ノードの数が合う。
    #[test]
    fn documents_compile() {
        let engine = Engine::new().unwrap();
        let frames = 8_000 * 30;
        let shape = kura_engine::Shape::Audio {
            rate: 8_000,
            channels: 2,
            frames: kura_engine::Dim::Exact(frames),
        };
        for (eq, dynamics, nodes) in [(false, false, 5), (true, false, 6), (true, true, 8)] {
            let g = save_document(8_000, frames, eq, dynamics).unwrap();
            assert_eq!(g.nodes.len(), nodes);
            engine
                .compile(&g, &BTreeMap::from([(InputId(0), shape)]))
                .unwrap();
        }
        for case in cases() {
            let mut g = single_node_graph("audio.gain", 1, json!({ "db": 0.0 })).unwrap();
            for (k, (op, v, p)) in (case.nodes)(8_000).into_iter().enumerate() {
                g.push_linear(op, v, p, 2 + k as u64).unwrap();
            }
            let hand = (case.params)(8_000, 3);
            let (op, v, _) = (case.nodes)(8_000).remove(case.hand);
            g.push_linear(op, v, hand, 10).unwrap();
            engine
                .compile(&g, &BTreeMap::from([(InputId(0), shape)]))
                .unwrap_or_else(|e| panic!("{}：{e}", case.name));
        }
    }
}
