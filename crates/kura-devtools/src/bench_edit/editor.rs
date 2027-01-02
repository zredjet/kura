//! エディタの NFR（11：引数の変更 → プレビュー、12：ブラシ・塗りつぶしの確定）と、その NFR-16 の照合。
//!
//! 1 操作の流れは M12 のエディタと同じ（kura-core の `EngineRuntime` の規約）：編集操作の適用と差分の計画・レベルの計画（プレビューの
//! プール）→ 予算の確保（`admit_preview`。表示する計画で。プールの外・待たない）→ 表示の経路（`Engine::render_view`：前回の
//! 表示から変わったタイルだけを描き直し、変わったタイルの一覧を作る。プレビューのプール）→ 確保を戻す（`settle`）。測るのは
//! この全体（エンジンの中）。NFR-16 の照合は等倍の全体（`render_cached`）のダイジェストで。

use std::collections::BTreeMap;

use kura_core::edit::EngineRuntime;
use kura_engine::Digest;
use kura_engine::budget::default_reserved;
use kura_engine::doc::{Graph, InputId, NodeId};
use kura_engine::geom::{FIXED_SCALE, IPoint};
use kura_engine::paint::{
    BlurSharpenKind, BrushShape, DodgeBurnKind, FixedPointList, GradientKind, GradientStop,
    HealMode, PaintAction, PaintColor, RetouchKind, SoftBlendMode, SoftBrush, SoftTool, SpongeMode,
    ToneRange,
};
use kura_engine::render::Engine;
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::render::estimate::{CacheLease, EstimateSpec, Source};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_engine::{EngineError, NoMonitor, Value};
use kura_test_support::testing::bench::cases::{
    self, PHOTO_LEVEL, Sweep, fill_item, flat_canvas, nearest4, paint_doc, prior_strokes,
    stroke_item,
};
use kura_test_support::testing::bench::path::{
    EditorPath, LevelRender, Step, bulk_render, plain_inputs, single_input,
};
use kura_test_support::testing::bench::{
    OUT_OF_SCOPE_STROKE, PHOTO_FALLBACK, measure, measure_prepared, stroke_in_scope, walk_stroke,
};
use serde_json::{Value as J, json};

use super::report::{Record, Verdict};
use super::{Ctx, clock, load1};

/// エディタ 1 つ：エディタの経路（`EditorPath`）と、実行コンテキスト・キャッシュの使用量の確保。
pub(super) struct Editor<'r> {
    pub rt: &'r EngineRuntime,
    pub ed: EditorPath,
    pub lease: CacheLease,
    /// 描く間の確保の最大（キャッシュの上限の減少量 ＋ 見積もりのピーク）。
    pub max_lease: u64,
    /// 描く間に要る量の見積もりの最大（描く前にキャッシュが持つ値と入力 ＋ 見積もりのピーク）。NFR-17 で実測と比べる。
    pub max_need: u64,
}

impl<'r> Editor<'r> {
    /// 文書を開く：予約枠（min(1 GiB, 予算/2)）を置き、キャッシュの上限をその量にして確保し、レベル `level` で最初の表示を
    /// する。
    pub fn open(
        rt: &'r EngineRuntime,
        graph: &Graph,
        input: Value,
        source: Digest,
        focus: NodeId,
        level: u8,
    ) -> Result<Self, EngineError> {
        let inputs = single_input(input, source)?;
        Self::open_multi(rt, graph, inputs, focus, level)
    }

    /// 複数の入力（主入力＋固定素材など）を持つ文書を開く（M20 段 8）。
    pub fn open_multi(
        rt: &'r EngineRuntime,
        graph: &Graph,
        inputs: BTreeMap<InputId, FingerprintedInput>,
        focus: NodeId,
        level: u8,
    ) -> Result<Self, EngineError> {
        let want = default_reserved(rt.budget().total());
        rt.budget().set_reserved(want)?;
        let mut ed = rt.preview(|e| EditorPath::open(e, graph, inputs, want, Some(focus)))?;
        let lease = rt.open_cache(ed.cache_mut(), want)?;
        let max_lease = lease.bytes();
        let mut editor = Self {
            rt,
            ed,
            lease,
            max_lease,
            max_need: 0,
        };
        editor.render(level)?;
        Ok(editor)
    }

    /// 今の文書をレベル `level` で表示する：レベルの計画（プレビューのプール）→ 確保（表示する計画で。プールの外）→ 表示の経路
    /// （プレビューのプール）→ 確保を戻す。
    pub fn render(&mut self, level: u8) -> Result<LevelRender, EngineError> {
        let ed = &mut self.ed;
        self.rt.preview(|e| ed.plan_view(e, level))?;
        let (plan, inputs, cache) = self.ed.view_parts();
        let held = cache.bytes();
        let spec = EstimateSpec::new(0).all_inputs(plan, Source::Held);
        let est = self
            .rt
            .admit_preview(plan, spec, inputs, cache, &mut self.lease)?;
        self.max_lease = self.max_lease.max(self.lease.bytes());
        self.max_need = self.max_need.max(held.saturating_add(est.peak));
        let ed = &mut self.ed;
        let out = self.rt.preview(|e| ed.render_view(e, &NoMonitor));
        self.lease.settle(self.ed.cache_mut())?;
        out
    }

    /// 編集操作を適用して（差分の計画まで。プレビューのプール）描く。
    pub fn step(&mut self, step: Step, level: u8) -> Result<LevelRender, EngineError> {
        let ed = &mut self.ed;
        self.rt.preview(|e| ed.apply(e, step))?;
        self.render(level)
    }
}

impl Drop for Editor<'_> {
    fn drop(&mut self) {
        // エディタを閉じたら予約枠を外す（外せなくても次に開くときに置き直す）
        let _ = self.rt.budget().set_reserved(0);
    }
}

fn at(case: &str) -> impl Fn(EngineError) -> String + '_ {
    move |e| format!("{case}: {e}")
}

/// NFR-16：エディタの経路の今の文書を、別のエンジン・キャッシュなしの一括の経路（1・一括の数・16 スレッド）で描き直し、
/// 値のダイジェストと書き出し（固定のコーデックの PNG・WAV）のバイト列が同じかを記録する。
pub(super) fn check_paths(
    ctx: &mut Ctx,
    editor: &mut Editor<'_>,
    case: &str,
    item: &str,
    threads: usize,
) -> Result<(), String> {
    let load = load1();
    let rt = editor.rt;
    let ed = &mut editor.ed;
    let got = rt
        .preview(|e| ed.render(e, true, &NoMonitor))
        .map_err(at(case))?;
    let doc = editor.ed.document().map_err(at(case))?;
    let inputs = plain_inputs(editor.ed.inputs());
    let mut ok = true;
    let mut notes = Vec::new();
    let encode = |v: &Value| {
        let format = match v {
            Value::Audio(_) => "wav",
            _ => "png",
        };
        ctx.pinned
            .encode_bytes(v, format, &json!({}), &NoMonitor)
            .map(|(b, _)| Digest(*blake3::hash(&b).as_bytes()))
    };
    let mine: Vec<Option<Digest>> = got.outputs.iter().map(|o| o.digest).collect();
    let mine_bytes: Vec<Result<Digest, EngineError>> =
        got.outputs.iter().map(|o| encode(&o.value)).collect();
    for t in ctx.check_threads() {
        let fresh = Engine::new().map_err(at(case))?;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(t)
            .build()
            .map_err(|e| e.to_string())?;
        let want = pool
            .install(|| bulk_render(&fresh, &doc, &inputs, &NoMonitor))
            .map_err(at(case))?;
        let digests: Vec<Option<Digest>> = want.outputs.iter().map(|o| Some(o.digest)).collect();
        if digests != mine {
            ok = false;
            notes.push(format!("一括の経路（{t} スレッド）とダイジェストが違う"));
        }
        for (o, m) in want.outputs.iter().zip(&mine_bytes) {
            match (encode(&o.value), m) {
                (Ok(a), Ok(b)) if a == *b => {}
                (Ok(_), Ok(_)) => {
                    ok = false;
                    notes.push(format!(
                        "一括の経路（{t} スレッド）と書き出しのバイト列が違う"
                    ));
                }
                (Err(e), _) => {
                    let n = format!("書き出しは照合しない（{e}）");
                    if !notes.contains(&n) {
                        notes.push(n);
                    }
                }
                (_, Err(e)) => {
                    let n = format!("書き出しは照合しない（{e}）");
                    if !notes.contains(&n) {
                        notes.push(n);
                    }
                }
            }
        }
    }
    let list: Vec<String> = ctx.check_threads().iter().map(|t| t.to_string()).collect();
    let paths = format!(
        "エディタ（{threads} スレッド・キャッシュ・差分）＝一括（{} スレッド）",
        list.join("・")
    );
    let digest = mine
        .first()
        .copied()
        .flatten()
        .map(|d| d.to_hex())
        .unwrap_or_default();
    let r = Record::check(
        ctx.run,
        16,
        "determinism",
        case,
        item,
        threads,
        if ok { Verdict::Pass } else { Verdict::Fail },
        notes.join("・"),
        load,
        json!({ "paths": paths, "digest": digest }),
    );
    ctx.push(r);
    Ok(())
}

/// スライダー 1 つ：仮の値を出してレベル `level` で表示する（i 回目は i ごとに違う値）。`level` が `s.level` でなければ記録だけ
/// （写真のレベル 1）。
#[allow(clippy::too_many_arguments)]
fn run_sweep(
    ctx: &mut Ctx,
    rt: &EngineRuntime,
    threads: usize,
    s: &Sweep,
    level: u8,
    timed: bool,
    check: bool,
    photo_note: &str,
) -> Result<(), String> {
    let load = load1();
    let judged = threads == ctx.opts.preview_threads;
    let (case, item) = if level == s.level {
        (s.case.to_string(), s.item.to_string())
    } else {
        (format!("{}-level{level}", s.case), s.item.to_string())
    };
    let item = if level > 0 {
        format!("{item}（レベル {level}）")
    } else {
        item
    };
    let mut editor =
        Editor::open(rt, &s.graph, s.input.clone(), s.source, s.node, level).map_err(at(&case))?;
    let (warmup, n) = if timed {
        (ctx.sizes.edit_warmup, ctx.sizes.edit_n)
    } else {
        (0, 1)
    };
    let c = clock();
    let mut levels = Vec::new();
    let mut analysis_solved = 0;
    let stats = measure(&c, warmup, n, |i| {
        let out = editor.step(Step::Preview((s.edit)(i)), level)?;
        levels.push(out.level);
        if i >= warmup {
            analysis_solved += out.rendered.stats.analysis_solved;
        }
        Ok(out)
    })
    .map_err(at(&case))?;
    if timed {
        let fallback = level > 0 && levels.iter().any(|l| *l != level);
        let mut r = Record::timed(
            ctx.run, 11, "preview", &case, &item, threads, stats, judged, load,
        )
        .with_note(s.note)
        .with_note(photo_note);
        r.stage = levels.last().copied();
        if fallback {
            r = r.with_note(PHOTO_FALLBACK).into_reference();
        }
        if !s.judged {
            // 決めた範囲の外（減色・レート変換のプレビュー。注は Sweep の note）
            r = r.out_of_scope();
        } else if level != s.level {
            r = r.into_reference();
        }
        if s.case == "audio-normalize" {
            r.extra = json!({ "analysis_solved": analysis_solved });
            if analysis_solved > 0 {
                r = r.with_note(&format!("測った回で解析を {analysis_solved} 回解いた"));
            }
        }
        ctx.push(r);
    }
    if check && judged && level == s.level {
        check_paths(ctx, &mut editor, &case, &item, threads)?;
    }
    Ok(())
}

/// NFR-11：ドット絵の等倍・音声・写真（縮小のレベル 2 で判定し、レベル 1 も記録）の引数の変更。
pub(super) fn preview(ctx: &mut Ctx, timed: bool, check: bool) -> Result<(), String> {
    let z = ctx.sizes.clone();
    let photo = ctx.photo()?.clone();
    let photo_note = if photo.suffix.is_empty() {
        String::new()
    } else {
        photo.label.clone()
    };
    let groups: Vec<(Vec<Sweep>, String)> = vec![
        (
            cases::pixel_sweeps(z.pixel).map_err(|e| e.to_string())?,
            String::new(),
        ),
        (
            cases::audio_sweeps(z.audio_rate, z.audio_secs).map_err(|e| e.to_string())?,
            String::new(),
        ),
        (
            cases::photo_sweeps(photo.value).map_err(|e| e.to_string())?,
            photo_note,
        ),
    ];
    for threads in ctx.preview_set() {
        let rt = ctx.runtime(threads)?;
        for (sweeps, note) in &groups {
            for s in sweeps {
                run_sweep(ctx, &rt, threads, s, s.level, timed, check, note)?;
                // 写真はレベル 1 も記録する（レベル 2 の判定の参考）
                if s.level > 1 {
                    run_sweep(ctx, &rt, threads, s, 1, timed, false, note)?;
                }
            }
        }
    }
    Ok(())
}

/// 描画のノードに 1 つ足して確定する編集操作。
fn append(paint: NodeId, item: serde_json::Value) -> Step {
    Step::Commit(
        Edit::AppendItems {
            node: paint,
            field: "actions".into(),
            items: vec![item],
        },
        CommitMode::Step,
    )
}

/// ブラシを `n` 本足して測る（1 本ごとに確定）。
#[allow(clippy::too_many_arguments)]
fn strokes(
    ctx: &mut Ctx,
    editor: &mut Editor<'_>,
    paint: NodeId,
    case: &str,
    item: &str,
    threads: usize,
    side: u32,
    size: u8,
    seed: u64,
    judged: bool,
    timed: bool,
) -> Result<(), String> {
    let load = load1();
    let (warmup, n) = if timed {
        (ctx.sizes.edit_warmup, ctx.sizes.edit_n)
    } else {
        (0, 1)
    };
    let c = clock();
    let mut appended = 0;
    let stats = measure(&c, warmup, n, |i| {
        let item = stroke_item(seed + i as u64 * 31 + u64::from(size), size, side)?;
        let out = editor.step(append(paint, item), 0)?;
        appended += out.rendered.stats.appended;
        Ok(out)
    })
    .map_err(at(case))?;
    if timed {
        let mut r = Record::timed(
            ctx.run, 12, "stroke", case, item, threads, stats, judged, load,
        );
        r.extra = json!({ "appended": appended, "steps": warmup + n });
        if !stroke_in_scope(size) {
            r = r.with_note(OUT_OF_SCOPE_STROKE).out_of_scope();
        }
        ctx.push(r);
    }
    Ok(())
}

/// NFR-12：4096² に 0・999・5 万本を描いたあとのブラシ、ブラシのあとに最近傍 ×4 が続く文書、全面の塗りつぶし。
pub(super) fn paint(ctx: &mut Ctx, timed: bool, check: bool) -> Result<(), String> {
    let z = ctx.sizes.clone();
    let canvas = flat_canvas(z.canvas).map_err(|e| e.to_string())?;
    let source = Digest([2; 32]);
    for threads in ctx.preview_set() {
        let rt = ctx.runtime(threads)?;
        let judged = threads == ctx.opts.preview_threads;
        for &prior in &z.priors {
            let (g, paint) = paint_doc(
                prior_strokes(prior, z.canvas).map_err(|e| e.to_string())?,
                None,
            )
            .map_err(|e| e.to_string())?;
            let case = format!("stroke-{prior}");
            let mut editor =
                Editor::open(&rt, &g, canvas.clone(), source, paint, 0).map_err(at(&case))?;
            for &size in &z.stroke_sizes {
                strokes(
                    ctx,
                    &mut editor,
                    paint,
                    &format!("stroke-{prior}-{size}px"),
                    &format!(
                        "ストローク 1 本（500 点）の確定（{0}²・前のストローク {prior} 本・{size}px）",
                        z.canvas
                    ),
                    threads,
                    z.canvas,
                    size,
                    7_000,
                    judged,
                    timed,
                )?;
            }
            if check && judged {
                check_paths(
                    ctx,
                    &mut editor,
                    &case,
                    &format!(
                        "ブラシの文書（{0}²・前のストローク {prior} 本 ＋ 足したブラシ）",
                        z.canvas
                    ),
                    threads,
                )?;
            }
        }
        for &side in &z.nearest_sides {
            let small = flat_canvas(side).map_err(|e| e.to_string())?;
            let (g, paint) = paint_doc(
                prior_strokes(z.priors.get(1).copied().unwrap_or(0), side)
                    .map_err(|e| e.to_string())?,
                Some(nearest4()),
            )
            .map_err(|e| e.to_string())?;
            let case = format!("stroke-nearest4-{side}");
            let mut editor = Editor::open(&rt, &g, small, source, paint, 0).map_err(at(&case))?;
            for &size in &z.nearest_strokes {
                strokes(
                    ctx,
                    &mut editor,
                    paint,
                    &format!("stroke-nearest4-{side}-{size}px"),
                    &format!(
                        "ブラシのあとに最近傍 ×4（{side}² → {}²・{size}px）",
                        side * 4
                    ),
                    threads,
                    side,
                    size,
                    9_000,
                    judged && side * 4 <= z.canvas,
                    timed,
                )?;
            }
            if check && judged {
                check_paths(
                    ctx,
                    &mut editor,
                    &case,
                    &format!("ブラシのあとに最近傍 ×4 の文書（{side}²）"),
                    threads,
                )?;
            }
        }
        let (g, paint) = paint_doc(Vec::new(), None).map_err(|e| e.to_string())?;
        let mut editor =
            Editor::open(&rt, &g, canvas.clone(), source, paint, 0).map_err(at("fill"))?;
        for contiguous in [true, false] {
            let case = if contiguous {
                "fill-contiguous"
            } else {
                "fill-global"
            };
            let load = load1();
            let (warmup, n) = if timed {
                (z.edit_warmup, z.edit_n)
            } else {
                (0, 1)
            };
            let c = clock();
            // 1 操作ごとに測らずに取り消して、同じ単色の画像に塗る
            let stats = measure_prepared(
                &c,
                warmup,
                n,
                &mut editor,
                |ed, _| {
                    if ed.ed.session().can_undo() {
                        ed.step(Step::Undo, 0)?;
                    }
                    Ok(())
                },
                |ed, i| ed.step(append(paint, fill_item(i, 0, contiguous)?), 0),
            )
            .map_err(at(case))?;
            if timed {
                ctx.push(Record::timed(
                    ctx.run,
                    12,
                    "fill",
                    case,
                    &format!(
                        "全面の塗りつぶし（{0}²・{1}）",
                        z.canvas,
                        if contiguous {
                            "4 連結のつながった全面"
                        } else {
                            "画像全体の同じ色"
                        }
                    ),
                    threads,
                    stats,
                    judged,
                    load,
                ));
            }
        }
        if check && judged {
            check_paths(ctx, &mut editor, "fill", "塗りつぶしの文書", threads)?;
        }
    }
    paint_m23(ctx, timed, check)
}

/// `paint.actions` v2 の空ノード 1 つの文書。
fn paint_doc_v2() -> Result<(Graph, NodeId), EngineError> {
    let mut g = Graph::new_single();
    let paint = g.push_linear("paint.actions", 2, json!({ "actions": [] }), 0)?;
    Ok((g, paint))
}

/// テクスチャ付き RGBA8 キャンバス（4096² 修正ブラシベンチで空振りしないよう画素に濃淡と色差を持たせる）。
fn textured_rgba8_canvas(side: u32) -> Result<Value, EngineError> {
    InputGen::Noise {
        w: side,
        h: side,
        fmt: PixelFormat::Rgba8,
        seed: 230,
    }
    .generate()
}

/// 柔らかいストローク 1 本の JSON（`SoftStroke`、硬さ 50%・間隔 15%・流量 60%・不透明度 80%）。
fn soft_stroke_item(
    seed: u64,
    points: usize,
    size: u16,
    w: u32,
    h: u32,
    step_px: u32,
    i: usize,
) -> Result<J, EngineError> {
    let raw = walk_stroke(seed, points, w, h, step_px);
    let sub = ((i % 4) as i64) * 64;
    let pts: Vec<IPoint> = raw
        .into_iter()
        .map(|p| IPoint {
            x: p.x * FIXED_SCALE + sub,
            y: p.y * FIXED_SCALE + sub,
        })
        .collect();
    let action = PaintAction::SoftStroke {
        tool: SoftTool::Brush,
        color: Some(PaintColor::Rgba([
            ((i * 37 + 40) % 256) as u8,
            ((i * 73 + 90) % 256) as u8,
            ((i * 113 + 150) % 256) as u8,
            255,
        ])),
        blend: SoftBlendMode::Normal,
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size,
            hardness: 50,
            spacing: 15,
        },
        flow: 60,
        opacity: 80,
        frame: 0,
        points: FixedPointList(pts),
    };
    serde_json::to_value(action)
        .map_err(|e| EngineError::Internal(format!("SoftStroke JSON 生成に失敗: {e}")))
}

/// グラデーション 1 回の JSON（3 ストップ＋64×64 ブルーノイズ RPDF ディザ有効）。
fn gradient_item(kind: GradientKind, side: u32, i: usize) -> Result<J, EngineError> {
    let s = i64::from(side);
    let shift = ((i as i64) * 19) % (s / 8).max(1);
    let (start, end) = match kind {
        GradientKind::Linear => (
            IPoint {
                x: (s / 10 + shift) * FIXED_SCALE,
                y: (s / 8) * FIXED_SCALE,
            },
            IPoint {
                x: (s * 9 / 10 - shift / 2) * FIXED_SCALE,
                y: (s * 7 / 8) * FIXED_SCALE,
            },
        ),
        GradientKind::Radial => (
            IPoint {
                x: (s / 2 + shift / 2) * FIXED_SCALE,
                y: (s / 2 - shift / 3) * FIXED_SCALE,
            },
            IPoint {
                x: (s * 7 / 8) * FIXED_SCALE,
                y: (s * 3 / 4) * FIXED_SCALE,
            },
        ),
        GradientKind::Angular => (
            IPoint {
                x: (s / 2 + shift / 3) * FIXED_SCALE,
                y: (s / 2 + shift / 4) * FIXED_SCALE,
            },
            IPoint {
                x: (s * 3 / 4) * FIXED_SCALE,
                y: (s / 2 + shift) * FIXED_SCALE,
            },
        ),
    };
    let mid_r = ((i * 29 + 60) % 256) as u8;
    let mid_g = ((i * 53 + 120) % 256) as u8;
    let mid_b = ((i * 89 + 180) % 256) as u8;
    let action = PaintAction::Gradient {
        kind,
        start,
        end,
        stops: vec![
            GradientStop {
                pos: 0,
                color: [16, 32, 64, 255],
            },
            GradientStop {
                pos: 32_768,
                color: [mid_r, mid_g, mid_b, 255],
            },
            GradientStop {
                pos: 65_535,
                color: [248, 240, 224, 255],
            },
        ],
        opacity: 100,
        blend: SoftBlendMode::Normal,
        dither: true,
        frame: 0,
    };
    serde_json::to_value(action)
        .map_err(|e| EngineError::Internal(format!("Gradient JSON 生成に失敗: {e}")))
}

/// ストリーミング修正ブラシ 5 種の識別子と既定設定。
fn retouch_stream_kinds(dx_px: i64, dy_px: i64) -> [(&'static str, &'static str, RetouchKind); 5] {
    [
        ("smudge", "指先", RetouchKind::Smudge { strength: 70 }),
        (
            "clone",
            "コピースタンプ",
            RetouchKind::Clone {
                delta: IPoint {
                    x: -dx_px * FIXED_SCALE,
                    y: -dy_px * FIXED_SCALE,
                },
                flow: 80,
                blend: SoftBlendMode::Normal,
            },
        ),
        (
            "dodge",
            "覆い焼き",
            RetouchKind::DodgeBurn {
                kind: DodgeBurnKind::Dodge,
                range: ToneRange::Midtones,
                exposure: 50,
            },
        ),
        (
            "sponge",
            "スポンジ",
            RetouchKind::Sponge {
                mode: SpongeMode::Desaturate,
                flow: 50,
            },
        ),
        (
            "blur",
            "ぼかし",
            RetouchKind::BlurSharpen {
                kind: BlurSharpenKind::Blur,
                strength: 60,
            },
        ),
    ]
}

/// 修正ブラシの 16 点ストリーミングチャンク JSON（毎回別領域を通り空振りしない）。
fn retouch_chunk_item(
    kind: RetouchKind,
    size: u16,
    w: u32,
    h: u32,
    i: usize,
) -> Result<J, EngineError> {
    let wi = i64::from(w);
    let hi = i64::from(h);
    let mx = (wi / 6).clamp(16, 400);
    let my = (hi / 6).clamp(12, 300);
    let step_px = if w <= 256 {
        2
    } else if w >= 5000 {
        8
    } else {
        6
    };
    let span_x = (wi - 2 * mx - 15 * step_px).max(1);
    let span_y = (hi - 2 * my - 12).max(1);
    let cx = mx + ((i as i64 * 193 + 17) % span_x);
    let cy = my + ((i as i64 * 137 + 11) % span_y);
    let pts: Vec<IPoint> = (0..16i64)
        .map(|k| IPoint {
            x: (cx + k * step_px) * FIXED_SCALE,
            y: (cy + (k % 3) * 2) * FIXED_SCALE,
        })
        .collect();
    let action = PaintAction::Retouch {
        kind,
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size,
            hardness: 50,
            spacing: 15,
        },
        points: FixedPointList(pts),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
        frame: 0,
    };
    serde_json::to_value(action)
        .map_err(|e| EngineError::Internal(format!("Retouch JSON 生成に失敗: {e}")))
}

/// 修復ブラシ 1 回の JSON（5 点スポット／ソース修復。24MP では重ならない格子上に配置し編集操作ごとに新しい領域を修復する）。
fn heal_item(mode: HealMode, size: u16, w: u32, h: u32, i: usize) -> Result<J, EngineError> {
    let wi = i64::from(w);
    let hi = i64::from(h);
    let (mx, my, step_px, cols, rows) = if w <= 256 {
        (24i64, 18i64, 2i64, 3i64, 2i64)
    } else {
        (500i64, 400i64, 6i64, 6i64, 5i64)
    };
    let usable_x = (wi - 2 * mx - 4 * step_px).max(1);
    let usable_y = (hi - 2 * my - 8).max(1);
    let slot = i as i64;
    let col = slot % cols;
    let row = (slot / cols) % rows;
    let cycle = slot / (cols * rows);
    let jitter_x = (cycle * 37) % (usable_x / cols).max(1);
    let jitter_y = (cycle * 29) % (usable_y / rows).max(1);
    let cx = mx + (col * usable_x / cols + jitter_x).min(usable_x - 1);
    let cy = my + (row * usable_y / rows + jitter_y).min(usable_y - 1);
    let pts: Vec<IPoint> = (0..5i64)
        .map(|k| IPoint {
            x: (cx + k * step_px) * FIXED_SCALE,
            y: (cy + (k % 2) * 2) * FIXED_SCALE,
        })
        .collect();
    let action = PaintAction::Retouch {
        kind: RetouchKind::Heal { mode },
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size,
            hardness: 50,
            spacing: 15,
        },
        points: FixedPointList(pts),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
        frame: 0,
    };
    serde_json::to_value(action)
        .map_err(|e| EngineError::Internal(format!("Heal JSON 生成に失敗: {e}")))
}

/// M23 段 7（NFR-12 拡張 6 目標＋修復 128px 参考＋NFR-16 照合）：
/// - `soft-stroke-4096-32px`（≤ 15 ms）
/// - `soft-stroke-24mp-64px`（≤ 25 ms・レベル 2）
/// - `gradient-4096-{linear,radial,angular}`（`gradient-4096` ≤ 25 ms）
/// - `retouch-chunk-4096-32px-{smudge,clone,dodge,sponge,blur}`（`retouch-chunk-4096-32px` ≤ 25 ms）
/// - `retouch-chunk-24mp-64px-{smudge,clone,dodge,sponge,blur}`（`retouch-chunk-24mp-64px` ≤ 25 ms・レベル 2）
/// - `heal-spot-24mp-64px`・`heal-source-24mp-64px`（`heal-spot-24mp-64px` ≤ 40 ms・レベル 2）＋ `heal-spot-24mp-128px`（参考）
pub(super) fn paint_m23(ctx: &mut Ctx, timed: bool, check: bool) -> Result<(), String> {
    let z = ctx.sizes.clone();
    let flat_4k = flat_canvas(z.canvas).map_err(|e| e.to_string())?;
    let tex_4k = textured_rgba8_canvas(z.canvas).map_err(|e| e.to_string())?;
    let photo = ctx.photo()?.clone();
    let (pw, ph) = match &photo.value {
        Value::Image(im) => (im.px.width(), im.px.height()),
        _ => return Err("写真のベンチ入力が画像ではありません".into()),
    };
    let photo_note = if photo.suffix.is_empty() {
        String::new()
    } else {
        photo.label.clone()
    };
    let quick = z.canvas <= 256;
    let soft_4k_pts = if quick { 48 } else { 500 };
    let soft_24m_pts = if quick { 24 } else { 200 };
    let soft_24m_size: u16 = if quick { 24 } else { 64 };
    let retouch_24m_size: u16 = if quick { 24 } else { 64 };
    let heal_64_size: u16 = if quick { 24 } else { 64 };
    let heal_128_size: u16 = if quick { 40 } else { 128 };
    let (warmup, n) = if timed {
        (z.edit_warmup, z.edit_n)
    } else {
        (0, 1)
    };
    let source_4k = Digest([0x23; 32]);
    let source_tex = Digest([0x24; 32]);
    let source_photo = Digest([0x25; 32]);

    for threads in ctx.preview_set() {
        let rt = ctx.runtime(threads)?;
        let judged = threads == ctx.opts.preview_threads;

        // 1. soft-stroke-4096-32px（4096² RGBA8・500 点・32px・apply_appended・目標 ≤ 15 ms）
        {
            let case = "soft-stroke-4096-32px";
            let (g, paint) = paint_doc_v2().map_err(at(case))?;
            let mut editor =
                Editor::open(&rt, &g, flat_4k.clone(), source_4k, paint, 0).map_err(at(case))?;
            let load = load1();
            let c = clock();
            let mut appended = 0u64;
            let stats = measure(&c, warmup, n, |i| {
                let item = soft_stroke_item(
                    23_000 + i as u64 * 31,
                    soft_4k_pts,
                    32,
                    z.canvas,
                    z.canvas,
                    if quick { 3 } else { 8 },
                    i,
                )?;
                let out = editor.step(append(paint, item), 0)?;
                appended += out.rendered.stats.appended;
                Ok(out)
            })
            .map_err(at(case))?;
            if timed {
                let mut r = Record::timed(
                    ctx.run,
                    12,
                    case,
                    case,
                    &format!(
                        "柔らかいストローク 1 本（{soft_4k_pts} 点・32px・硬さ 50%・間隔 15%・流量 60%・不透明度 80%・{}²）",
                        z.canvas
                    ),
                    threads,
                    stats,
                    judged,
                    load,
                );
                r.extra = json!({ "appended": appended, "steps": warmup + n });
                ctx.push(r);
            }
            if check && judged {
                check_paths(
                    ctx,
                    &mut editor,
                    case,
                    &format!("柔らかいブラシの文書（{}²・32px）", z.canvas),
                    threads,
                )?;
            }
        }

        // 2. soft-stroke-24mp-64px（24MP レベル 2・200 点・64px・apply_appended＋downscale_changed・目標 ≤ 25 ms）
        {
            let case = "soft-stroke-24mp-64px";
            let (g, paint) = paint_doc_v2().map_err(at(case))?;
            let mut editor = Editor::open(
                &rt,
                &g,
                photo.value.clone(),
                source_photo,
                paint,
                PHOTO_LEVEL,
            )
            .map_err(at(case))?;
            let load = load1();
            let c = clock();
            let mut appended = 0u64;
            let mut levels = Vec::new();
            let stats = measure(&c, warmup, n, |i| {
                let item = soft_stroke_item(
                    23_500 + i as u64 * 37,
                    soft_24m_pts,
                    soft_24m_size,
                    pw,
                    ph,
                    if quick { 3 } else { 8 },
                    i,
                )?;
                let out = editor.step(append(paint, item), PHOTO_LEVEL)?;
                appended += out.rendered.stats.appended;
                levels.push(out.level);
                Ok(out)
            })
            .map_err(at(case))?;
            if timed {
                let fallback = levels.iter().any(|l| *l != PHOTO_LEVEL);
                let mut r = Record::timed(
                    ctx.run,
                    12,
                    case,
                    case,
                    &format!(
                        "柔らかいストローク 1 本（{soft_24m_pts} 点・{soft_24m_size}px・硬さ 50%・間隔 15%・{pw}×{ph} レベル {PHOTO_LEVEL}）"
                    ),
                    threads,
                    stats,
                    judged,
                    load,
                )
                .with_note(&photo_note);
                r.stage = levels.last().copied();
                r.extra = json!({ "appended": appended, "steps": warmup + n });
                if fallback {
                    r = r.with_note(PHOTO_FALLBACK).into_reference();
                }
                ctx.push(r);
            }
            if check && judged {
                check_paths(
                    ctx,
                    &mut editor,
                    case,
                    &format!("柔らかいブラシの文書（{pw}×{ph}・{soft_24m_size}px）"),
                    threads,
                )?;
            }
        }

        // 3. gradient-4096-{linear,radial,angular}（4096² RGBA8・ブルーノイズディザ・目標 ≤ 25 ms）
        for (kind, slug, ja) in [
            (GradientKind::Linear, "linear", "線形"),
            (GradientKind::Radial, "radial", "円形"),
            (GradientKind::Angular, "angular", "角度"),
        ] {
            let case = format!("gradient-4096-{slug}");
            let (g, paint) = paint_doc_v2().map_err(at(&case))?;
            let mut editor =
                Editor::open(&rt, &g, flat_4k.clone(), source_4k, paint, 0).map_err(at(&case))?;
            let load = load1();
            let c = clock();
            let mut appended = 0u64;
            let stats = measure_prepared(
                &c,
                warmup,
                n,
                &mut editor,
                |ed, _| {
                    if ed.ed.session().can_undo() {
                        ed.step(Step::Undo, 0)?;
                    }
                    Ok(())
                },
                |ed, i| {
                    let item = gradient_item(kind, z.canvas, i)?;
                    let out = ed.step(append(paint, item), 0)?;
                    appended += out.rendered.stats.appended;
                    Ok(out)
                },
            )
            .map_err(at(&case))?;
            if timed {
                let mut r = Record::timed(
                    ctx.run,
                    12,
                    "gradient-4096",
                    &case,
                    &format!("グラデーション（{}²・{ja}・3 点・ディザ有り）", z.canvas),
                    threads,
                    stats,
                    judged,
                    load,
                );
                r.extra = json!({ "appended": appended, "steps": warmup + n });
                ctx.push(r);
            }
            if check && judged {
                check_paths(
                    ctx,
                    &mut editor,
                    &case,
                    &format!("グラデーションの文書（{}²・{ja}）", z.canvas),
                    threads,
                )?;
            }
        }

        // 4. retouch-chunk-4096-32px-{smudge,clone,dodge,sponge,blur}（4096² テクスチャ RGBA8・16 点・32px・目標 ≤ 25 ms）
        let dx_4k = (i64::from(z.canvas) / 12).clamp(8, 128);
        let dy_4k = (i64::from(z.canvas) / 16).clamp(6, 96);
        for (slug, ja, kind) in retouch_stream_kinds(dx_4k, dy_4k) {
            let case = format!("retouch-chunk-4096-32px-{slug}");
            let (g, paint) = paint_doc_v2().map_err(at(&case))?;
            let mut editor =
                Editor::open(&rt, &g, tex_4k.clone(), source_tex, paint, 0).map_err(at(&case))?;
            let load = load1();
            let c = clock();
            let mut appended = 0u64;
            let stats = measure(&c, warmup, n, |i| {
                let item = retouch_chunk_item(kind, 32, z.canvas, z.canvas, i)?;
                let out = editor.step(append(paint, item), 0)?;
                appended += out.rendered.stats.appended;
                Ok(out)
            })
            .map_err(at(&case))?;
            if timed {
                let mut r = Record::timed(
                    ctx.run,
                    12,
                    "retouch-chunk-4096-32px",
                    &case,
                    &format!("修正 1 チャンク（{ja}・16 点・32px・{}²）", z.canvas),
                    threads,
                    stats,
                    judged,
                    load,
                );
                r.extra = json!({ "appended": appended, "steps": warmup + n });
                ctx.push(r);
            }
            if check && judged {
                check_paths(
                    ctx,
                    &mut editor,
                    &case,
                    &format!("修正ブラシの文書（{ja}・{}²・32px）", z.canvas),
                    threads,
                )?;
            }
        }

        // 5. retouch-chunk-24mp-64px-{smudge,clone,dodge,sponge,blur}（24MP レベル 2・16 点・64px・目標 ≤ 25 ms）
        let dx_24m = (i64::from(pw) / 12).clamp(8, 200);
        let dy_24m = (i64::from(ph) / 12).clamp(6, 150);
        for (slug, ja, kind) in retouch_stream_kinds(dx_24m, dy_24m) {
            let case = format!("retouch-chunk-24mp-64px-{slug}");
            let (g, paint) = paint_doc_v2().map_err(at(&case))?;
            let mut editor = Editor::open(
                &rt,
                &g,
                photo.value.clone(),
                source_photo,
                paint,
                PHOTO_LEVEL,
            )
            .map_err(at(&case))?;
            let load = load1();
            let c = clock();
            let mut appended = 0u64;
            let mut levels = Vec::new();
            let stats = measure(&c, warmup, n, |i| {
                let item = retouch_chunk_item(kind, retouch_24m_size, pw, ph, i)?;
                let out = editor.step(append(paint, item), PHOTO_LEVEL)?;
                appended += out.rendered.stats.appended;
                levels.push(out.level);
                Ok(out)
            })
            .map_err(at(&case))?;
            if timed {
                let fallback = levels.iter().any(|l| *l != PHOTO_LEVEL);
                let mut r = Record::timed(
                    ctx.run,
                    12,
                    "retouch-chunk-24mp-64px",
                    &case,
                    &format!(
                        "修正 1 チャンク（{ja}・16 点・{retouch_24m_size}px・{pw}×{ph} レベル {PHOTO_LEVEL}）"
                    ),
                    threads,
                    stats,
                    judged,
                    load,
                )
                .with_note(&photo_note);
                r.stage = levels.last().copied();
                r.extra = json!({ "appended": appended, "steps": warmup + n });
                if fallback {
                    r = r.with_note(PHOTO_FALLBACK).into_reference();
                }
                ctx.push(r);
            }
            if check && judged {
                check_paths(
                    ctx,
                    &mut editor,
                    &case,
                    &format!("修正ブラシの文書（{ja}・{pw}×{ph}・{retouch_24m_size}px）"),
                    threads,
                )?;
            }
        }

        // 6. heal-spot-24mp-64px・heal-source-24mp-64px（目標 ≤ 40 ms）＋ heal-spot-24mp-128px（参考）
        let heal_dx = if quick { 12 } else { 240 };
        let heal_dy = if quick { 8 } else { 160 };
        for (case, item_label, mode, size, reference) in [
            (
                "heal-spot-24mp-64px",
                format!("スポット修復（直径 {heal_64_size}px・{pw}×{ph} レベル {PHOTO_LEVEL}）"),
                HealMode::Spot,
                heal_64_size,
                false,
            ),
            (
                "heal-source-24mp-64px",
                format!("ソース指定修復（直径 {heal_64_size}px・{pw}×{ph} レベル {PHOTO_LEVEL}）"),
                HealMode::Source {
                    delta: IPoint {
                        x: -heal_dx * FIXED_SCALE,
                        y: -heal_dy * FIXED_SCALE,
                    },
                },
                heal_64_size,
                false,
            ),
            (
                "heal-spot-24mp-128px",
                format!(
                    "スポット修復（直径 {heal_128_size}px・{pw}×{ph} レベル {PHOTO_LEVEL}・参考）"
                ),
                HealMode::Spot,
                heal_128_size,
                true,
            ),
        ] {
            let (g, paint) = paint_doc_v2().map_err(at(case))?;
            let mut editor = Editor::open(
                &rt,
                &g,
                photo.value.clone(),
                source_photo,
                paint,
                PHOTO_LEVEL,
            )
            .map_err(at(case))?;
            let load = load1();
            let c = clock();
            let mut appended = 0u64;
            let mut levels = Vec::new();
            let stats = measure(&c, warmup, n, |i| {
                let item = heal_item(mode, size, pw, ph, i)?;
                let out = editor.step(append(paint, item), PHOTO_LEVEL)?;
                appended += out.rendered.stats.appended;
                levels.push(out.level);
                Ok(out)
            })
            .map_err(at(case))?;
            if timed {
                let fallback = levels.iter().any(|l| *l != PHOTO_LEVEL);
                let mut r = Record::timed(
                    ctx.run,
                    12,
                    "heal-spot-24mp-64px",
                    case,
                    &item_label,
                    threads,
                    stats,
                    judged,
                    load,
                )
                .with_note(&photo_note);
                r.stage = levels.last().copied();
                r.extra = json!({ "appended": appended, "steps": warmup + n });
                if reference {
                    r = r.with_note("直径 128px 参考記録").into_reference();
                } else if fallback {
                    r = r.with_note(PHOTO_FALLBACK).into_reference();
                }
                ctx.push(r);
            }
            if check && judged {
                check_paths(ctx, &mut editor, case, &item_label, threads)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::super::{run, runtime};
    use super::*;

    fn view_digest(pv: &kura_engine::render::region::PartialValue) -> Digest {
        let kura_engine::shape::Shape::Image {
            w: kura_engine::shape::Dim::Exact(vw),
            h: kura_engine::shape::Dim::Exact(vh),
            ..
        } = pv.shape()
        else {
            panic!("プレビュー出力が確定寸法の画像ではありません");
        };
        let bpp = pv.format().unwrap().bytes_per_pixel();
        let mut buf = vec![0u8; (vw as usize) * (vh as usize) * bpp];
        pv.read_rect(
            0,
            kura_engine::geom::IRect::new(0, 0, vw as u32, vh as u32),
            &mut buf,
        )
        .unwrap();
        Digest(*blake3::hash(&buf).as_bytes())
    }

    /// M23 段 7（E80）：全 M23 ベンチケース（柔らかいブラシ 2・グラデーション 3・修正 10・修復 3＝計 18 ケース）が
    /// 編集操作ごとに `apply_appended`（`appended == 1`）・レベルのフォールバックなし・厳密一意な出力画素ダイジェスト
    /// （空振り 0 件）であることを常時検証する。
    #[test]
    fn m23_paint_cases_produce_unique_non_noop_digests_and_appended_path() {
        let rt = runtime(3, 3, Some(1 << 30)).unwrap();
        let flat = flat_canvas(128).unwrap();
        let tex = textured_rgba8_canvas(128).unwrap();
        let photo = InputGen::Photo {
            w: 120,
            h: 80,
            seed: 7,
        }
        .generate()
        .unwrap();
        let steps = 4usize;

        // 1. soft-stroke-4096-32px（小寸）
        {
            let (g, paint) = paint_doc_v2().unwrap();
            let mut ed = Editor::open(&rt, &g, flat.clone(), Digest([1; 32]), paint, 0).unwrap();
            let mut seen =
                BTreeSet::from([view_digest(ed.render(0).unwrap().rendered.view.value())]);
            for i in 0..steps {
                let item =
                    soft_stroke_item(23_000 + i as u64 * 31, 48, 32, 128, 128, 3, i).unwrap();
                let out = ed.step(append(paint, item), 0).unwrap();
                assert_eq!(out.rendered.stats.appended, 1, "soft-stroke-4096 step {i}");
                assert!(
                    seen.insert(view_digest(out.rendered.view.value())),
                    "soft-stroke-4096 step {i} が空振りしました"
                );
            }
        }

        // 2. soft-stroke-24mp-64px（小寸・レベル 2）
        {
            let (g, paint) = paint_doc_v2().unwrap();
            let mut ed =
                Editor::open(&rt, &g, photo.clone(), Digest([2; 32]), paint, PHOTO_LEVEL).unwrap();
            let mut seen = BTreeSet::from([view_digest(
                ed.render(PHOTO_LEVEL).unwrap().rendered.view.value(),
            )]);
            for i in 0..steps {
                let item = soft_stroke_item(23_500 + i as u64 * 37, 24, 24, 120, 80, 3, i).unwrap();
                let out = ed.step(append(paint, item), PHOTO_LEVEL).unwrap();
                assert_eq!(out.level, PHOTO_LEVEL);
                assert_eq!(out.rendered.stats.appended, 1, "soft-stroke-24mp step {i}");
                assert!(
                    seen.insert(view_digest(out.rendered.view.value())),
                    "soft-stroke-24mp step {i} が空振りしました"
                );
            }
        }

        // 3. gradient 3 種（Undo 経由でも編集操作ごとに apply_appended・一意ダイジェスト）
        for kind in [
            GradientKind::Linear,
            GradientKind::Radial,
            GradientKind::Angular,
        ] {
            let (g, paint) = paint_doc_v2().unwrap();
            let mut ed = Editor::open(&rt, &g, flat.clone(), Digest([3; 32]), paint, 0).unwrap();
            let mut seen =
                BTreeSet::from([view_digest(ed.render(0).unwrap().rendered.view.value())]);
            for i in 0..steps {
                if ed.ed.session().can_undo() {
                    ed.step(Step::Undo, 0).unwrap();
                }
                let item = gradient_item(kind, 128, i).unwrap();
                let out = ed.step(append(paint, item), 0).unwrap();
                assert_eq!(out.rendered.stats.appended, 1, "gradient {kind:?} step {i}");
                assert!(
                    seen.insert(view_digest(out.rendered.view.value())),
                    "gradient {kind:?} step {i} が空振りしました"
                );
            }
        }

        // 4. retouch-chunk 5 種（128² テクスチャ RGBA8・レベル 0）
        for (slug, _, kind) in retouch_stream_kinds(10, 8) {
            let (g, paint) = paint_doc_v2().unwrap();
            let mut ed = Editor::open(&rt, &g, tex.clone(), Digest([4; 32]), paint, 0).unwrap();
            let mut seen =
                BTreeSet::from([view_digest(ed.render(0).unwrap().rendered.view.value())]);
            for i in 0..steps {
                let item = retouch_chunk_item(kind, 32, 128, 128, i).unwrap();
                let out = ed.step(append(paint, item), 0).unwrap();
                assert_eq!(out.rendered.stats.appended, 1, "retouch-4k-{slug} step {i}");
                assert!(
                    seen.insert(view_digest(out.rendered.view.value())),
                    "retouch-4k-{slug} step {i} が空振りしました"
                );
            }
        }

        // 5. retouch-chunk 5 種（小寸写真・レベル 2）
        for (slug, _, kind) in retouch_stream_kinds(10, 6) {
            let (g, paint) = paint_doc_v2().unwrap();
            let mut ed =
                Editor::open(&rt, &g, photo.clone(), Digest([5; 32]), paint, PHOTO_LEVEL).unwrap();
            let mut seen = BTreeSet::from([view_digest(
                ed.render(PHOTO_LEVEL).unwrap().rendered.view.value(),
            )]);
            for i in 0..steps {
                let item = retouch_chunk_item(kind, 24, 120, 80, i).unwrap();
                let out = ed.step(append(paint, item), PHOTO_LEVEL).unwrap();
                assert_eq!(out.level, PHOTO_LEVEL);
                assert_eq!(
                    out.rendered.stats.appended, 1,
                    "retouch-24m-{slug} step {i}"
                );
                assert!(
                    seen.insert(view_digest(out.rendered.view.value())),
                    "retouch-24m-{slug} step {i} が空振りしました"
                );
            }
        }

        // 6. heal 3 種（Spot 64相当・Source 64相当・Spot 128相当・レベル 2）
        for (label, mode, size) in [
            ("spot-64", HealMode::Spot, 24u16),
            (
                "source-64",
                HealMode::Source {
                    delta: IPoint {
                        x: -12 * FIXED_SCALE,
                        y: -8 * FIXED_SCALE,
                    },
                },
                24u16,
            ),
            ("spot-128", HealMode::Spot, 40u16),
        ] {
            let (g, paint) = paint_doc_v2().unwrap();
            let mut ed =
                Editor::open(&rt, &g, photo.clone(), Digest([6; 32]), paint, PHOTO_LEVEL).unwrap();
            let mut seen = BTreeSet::from([view_digest(
                ed.render(PHOTO_LEVEL).unwrap().rendered.view.value(),
            )]);
            for i in 0..steps {
                let item = heal_item(mode, size, 120, 80, i).unwrap();
                let out = ed.step(append(paint, item), PHOTO_LEVEL).unwrap();
                assert_eq!(out.level, PHOTO_LEVEL);
                assert_eq!(out.rendered.stats.appended, 1, "heal-{label} step {i}");
                assert!(
                    seen.insert(view_digest(out.rendered.view.value())),
                    "heal-{label} step {i} が空振りしました"
                );
            }
        }
    }

    /// `--quick --only 12,16 --group brush` が debug でも通り、M23 NFR-12 全 18 ケース（判定 17・参考 1）と
    /// NFR-16 全一致が記録されることを常時検証する。
    #[test]
    fn quick_m23_brush_bench_runs() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("m23_brush.json");
        let args: Vec<String> = [
            "--quick",
            "--only",
            "12,16",
            "--group",
            "brush",
            "--json",
            &out.display().to_string(),
        ]
        .into_iter()
        .map(String::from)
        .collect();
        run(&args).unwrap();
        let j: J = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let records = j["records"].as_array().unwrap();

        for (case, want_limit) in [
            ("soft-stroke-4096-32px", 15.0),
            ("soft-stroke-24mp-64px", 25.0),
            ("gradient-4096-linear", 25.0),
            ("gradient-4096-radial", 25.0),
            ("gradient-4096-angular", 25.0),
            ("retouch-chunk-4096-32px-smudge", 25.0),
            ("retouch-chunk-4096-32px-clone", 25.0),
            ("retouch-chunk-4096-32px-dodge", 25.0),
            ("retouch-chunk-4096-32px-sponge", 25.0),
            ("retouch-chunk-4096-32px-blur", 25.0),
            ("retouch-chunk-24mp-64px-smudge", 25.0),
            ("retouch-chunk-24mp-64px-clone", 25.0),
            ("retouch-chunk-24mp-64px-dodge", 25.0),
            ("retouch-chunk-24mp-64px-sponge", 25.0),
            ("retouch-chunk-24mp-64px-blur", 25.0),
            ("heal-spot-24mp-64px", 40.0),
            ("heal-source-24mp-64px", 40.0),
        ] {
            let rec = records
                .iter()
                .find(|r| r["nfr"] == 12 && r["case"] == case)
                .unwrap_or_else(|| panic!("NFR-12 の記録 {case} がありません"));
            assert_eq!(
                rec["target_ms"].as_f64(),
                Some(want_limit),
                "{case} の目標上限が {want_limit} ms と一致しません: {rec}"
            );
            assert!(
                records
                    .iter()
                    .any(|r| r["nfr"] == 16 && r["case"] == case && r["verdict"] == "pass"),
                "NFR-16 の照合 {case} が pass していません"
            );
        }
        let ref_rec = records
            .iter()
            .find(|r| r["nfr"] == 12 && r["case"] == "heal-spot-24mp-128px")
            .expect("heal-spot-24mp-128px の参考記録がありません");
        assert_eq!(ref_rec["verdict"], "record");
        assert!(
            records.iter().any(|r| r["nfr"] == 16
                && r["case"] == "heal-spot-24mp-128px"
                && r["verdict"] == "pass"),
            "NFR-16 の照合 heal-spot-24mp-128px が pass していません"
        );
    }
}
