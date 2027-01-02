//! `bench edit` の画像調整・効果・回転・自動補正（M19 段 8。docs/editing.md §19.9・requirements.md NFR-11・NFR-16・NFR-27）：
//!
//! - NFR-11（24MP 写真のレベル 2 プレビュー、1500×1000。p95 ≤ 25 ms）：
//!   1. 典型 6 操作チェーン（`exposure → tone → curves → hsl → vibrance → vignette`）の先頭 `exposure` 変更：8bit は判定、16bit は記録。
//!   2. 16bit `levels`（`red`・`blue` 非恒等により 65,536 × 3 LUT を毎回再構築）：判定。
//!   3. 効果：`gaussian_blur σ=50`（8bit）・`gaussian_blur σ=250`（8bit・16bit）：判定。
//!   4. 回転：`image.rotate 12.5° crop lanczos3`・`expand lanczos3`：判定。
//!   5. 自動補正：`exposure → auto_levels → tone` で `auto_levels.clip` 変更（解析キャッシュヒット）：判定。
//!      同チェーンで上流 `exposure.ev` 変更（`ScaledFullAnalysis` 等倍ヒストグラム再計算）：NFR-11 対象外（範囲外の記録）。
//!
//!   ※すべてのスイープは初期パラメータと一致せず、キャッシュヒットを 1 回も混ぜない。
//! - NFR-27（24MP 等倍保存で増える時間。同じ回の空グラフ保存との差の中央値。ADR-259）：
//!   - 判定：`gaussian_blur σ=50`（200 ms）・`gaussian_blur σ=250`（250 ms）・`image.rotate 12.5° crop lanczos3`（350 ms）（JPEG q90 出力）。
//!   - 参考記録：典型 6 操作チェーン（JPEG q90 出力）・`image.rotate 12.5° expand lanczos3`（透明角を保つため PNG fast 出力・PNG fast 基準との差）。
//!   - 各レコードの `extra` にクランプ前の符号付き差 `delta_signed_p50_ms` と純描画時間 `render_p50_ms`・符号化時間 `encode_p50_ms` を併記し、
//!     ぼかし・crop による JPEG 符号化短縮との相殺内訳も可視化する。
//! - NFR-16：判定スレッド数で主要プレビュー・保存ケースを別エンジン（1・一括・16 スレッド）と照合。

use kura_engine::Digest;
use kura_engine::doc::{Graph, NodeId};
use kura_engine::session::Edit;
use kura_engine::{EngineError, Value};
use kura_test_support::testing::bench::cases::{EditFn, PHOTO_LEVEL, save_jpeg};
use kura_test_support::testing::bench::path::Step;
use kura_test_support::testing::bench::{
    OUT_OF_SCOPE_AUTO_UPSTREAM, PHOTO_FALLBACK, Stats, measure,
};
use kura_test_support::testing::render_value;
use serde_json::{Value as J, json};

use super::batch::{match_record, save_fresh_format, save_once_format_timed};
use super::editor::{Editor, check_paths};
use super::report::{Record, emit};
use super::{Ctx, Photo, clock, load1};

fn at(case: &str) -> impl Fn(EngineError) -> String + '_ {
    move |e| format!("{case}: {e}")
}

fn hash(bytes: &[u8]) -> Digest {
    Digest(*blake3::hash(bytes).as_bytes())
}

fn set(node: NodeId, key: &'static str, f: impl Fn(usize) -> J + Send + Sync + 'static) -> EditFn {
    std::sync::Arc::new(move |i| Edit::SetParam {
        node,
        key: key.into(),
        value: f(i),
    })
}

/// 符号付き `f64` サンプル列の最近順位法の中央値（50%）。空なら `0.0`。
fn median_signed(mut xs: Vec<f64>) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    xs.sort_by(f64::total_cmp);
    let rank = (50 * xs.len()).div_ceil(100).clamp(1, xs.len());
    xs[rank - 1]
}

/// 典型 6 操作チェーン：`exposure → tone → curves → hsl → vibrance → vignette`（先頭の `exposure` ノード ID を返す）。
pub(crate) fn typical_chain_doc() -> Result<(Graph, NodeId), EngineError> {
    let mut g = Graph::new_single();
    let exp = g.push_linear("adjust.exposure", 1, json!({ "ev": 0.25 }), 0)?;
    g.push_linear(
        "adjust.tone",
        1,
        json!({ "brightness": 4.0, "contrast": 12.0, "highlights": -15.0, "shadows": 18.0, "whites": 5.0, "blacks": -4.0 }),
        0,
    )?;
    g.push_linear(
        "adjust.curves",
        1,
        json!({ "master": [[0.0, 0.0], [0.25, 0.21], [0.75, 0.80], [1.0, 1.0]] }),
        0,
    )?;
    g.push_linear(
        "adjust.hsl",
        1,
        json!({ "mode": "adjust", "hue": 4.0, "saturation": 8.0, "lightness": 2.0 }),
        0,
    )?;
    g.push_linear(
        "adjust.vibrance",
        1,
        json!({ "vibrance": 15.0, "saturation": 3.0 }),
        0,
    )?;
    g.push_linear(
        "filter.vignette",
        1,
        json!({ "amount": -20.0, "midpoint": 50.0, "roundness": 0.0, "feather": 50.0 }),
        0,
    )?;
    Ok((g, exp))
}

/// `exposure → auto_levels → tone` のチェーン（`exposure` と `auto_levels` のノード ID を返す）。
fn auto_levels_chain_doc() -> Result<(Graph, NodeId, NodeId), EngineError> {
    let mut g = Graph::new_single();
    let exp = g.push_linear("adjust.exposure", 1, json!({ "ev": 0.2 }), 0)?;
    let auto = g.push_linear(
        "adjust.auto_levels",
        1,
        json!({ "clip": 0.1, "perChannel": false }),
        0,
    )?;
    g.push_linear(
        "adjust.tone",
        1,
        json!({ "contrast": 10.0, "highlights": -10.0, "shadows": 12.0 }),
        0,
    )?;
    Ok((g, exp, auto))
}

/// 8bit の写真を 16bit（Rgb16）へ 1 回変換する（16bit プレビューケースの入力）。
fn to_rgb16(photo: &Value) -> Result<Value, String> {
    render_value(
        "image.convert",
        1,
        json!({ "format": "rgb16", "colors": 256, "dither": "none", "matte": [255, 255, 255] }),
        photo.clone(),
    )
    .map_err(|e| format!("16bit 入力を作れません: {e}"))
}

enum Mode {
    /// NFR-11 判定対象（判定スレッド数で合否を付ける）。
    Judged,
    /// 参考記録（16bit 典型 6 操作チェーンなど）。
    Reference,
    /// 範囲外の記録（自動補正の上流変更）。
    OutOfScope,
}

struct PreviewCase {
    case: &'static str,
    item: &'static str,
    graph: Graph,
    use_16bit: bool,
    node: NodeId,
    edit: EditFn,
    mode: Mode,
    note: &'static str,
    check_nfr16: bool,
    expect_zero_analysis: bool,
}

fn preview_cases() -> Result<Vec<PreviewCase>, EngineError> {
    let (chain8, exp8) = typical_chain_doc()?;
    let (chain16, exp16) = typical_chain_doc()?;

    // red・blue を非恒等にして `LevelsParams::widen() == true`（65,536 × 3 LUT を毎回再構築する経路）を確実に通す。
    let mut levels16 = Graph::new_single();
    let lvl_node = levels16.push_linear(
        "adjust.levels",
        1,
        json!({
            "master": { "inBlack": 0.02, "inWhite": 0.98, "gamma": 1.0, "outBlack": 0.0, "outWhite": 1.0 },
            "red": { "inBlack": 0.01, "inWhite": 0.99, "gamma": 1.05, "outBlack": 0.0, "outWhite": 1.0 },
            "blue": { "inBlack": 0.0, "inWhite": 0.97, "gamma": 0.95, "outBlack": 0.0, "outWhite": 1.0 }
        }),
        0,
    )?;

    let mut blur50 = Graph::new_single();
    let blur50_node =
        blur50.push_linear("filter.gaussian_blur", 1, json!({ "radius": 50.0 }), 0)?;

    let mut blur250 = Graph::new_single();
    let blur250_node =
        blur250.push_linear("filter.gaussian_blur", 1, json!({ "radius": 250.0 }), 0)?;

    let mut blur250_16 = Graph::new_single();
    let blur250_16_node =
        blur250_16.push_linear("filter.gaussian_blur", 1, json!({ "radius": 250.0 }), 0)?;

    let mut rot_crop = Graph::new_single();
    let rot_crop_node = rot_crop.push_linear(
        "image.rotate",
        1,
        json!({ "angle": 12.5, "canvas": "crop", "filter": "lanczos3" }),
        0,
    )?;

    let mut rot_exp = Graph::new_single();
    let rot_exp_node = rot_exp.push_linear(
        "image.rotate",
        1,
        json!({ "angle": 12.5, "canvas": "expand", "filter": "lanczos3" }),
        0,
    )?;

    let (auto_p, _, auto_node) = auto_levels_chain_doc()?;
    let (auto_u, auto_exp_node, _) = auto_levels_chain_doc()?;

    // どのスイープも初期パラメータを横切らず、かつ大きな n でも有効範囲内に収まる値列にする。
    Ok(vec![
        PreviewCase {
            case: "photo-adjust-chain-8bit",
            item: "典型 6 操作チェーン（exposure→tone→curves→hsl→vibrance→vignette、8bit）の先頭露光",
            graph: chain8,
            use_16bit: false,
            node: exp8,
            edit: set(exp8, "ev", |i| json!(0.26 + 0.01 * ((i % 200) as f64))),
            mode: Mode::Judged,
            note: "",
            check_nfr16: true,
            expect_zero_analysis: false,
        },
        PreviewCase {
            case: "photo-adjust-chain-16bit",
            item: "典型 6 操作チェーン（exposure→tone→curves→hsl→vibrance→vignette、16bit）の先頭露光",
            graph: chain16,
            use_16bit: true,
            node: exp16,
            edit: set(exp16, "ev", |i| json!(0.26 + 0.01 * ((i % 200) as f64))),
            mode: Mode::Reference,
            note: "16bit 典型 6 操作チェーン（記録）",
            check_nfr16: false,
            expect_zero_analysis: false,
        },
        PreviewCase {
            case: "photo-adjust-lut-16bit",
            item: "16bit レベル補正（65536×3 LUT 再構築・ガンマ）",
            graph: levels16,
            use_16bit: true,
            node: lvl_node,
            edit: set(lvl_node, "master", |i| {
                json!({
                    "inBlack": 0.02,
                    "inWhite": 0.98,
                    "gamma": 1.05 + 0.02 * ((i % 200) as f64),
                    "outBlack": 0.0,
                    "outWhite": 1.0
                })
            }),
            mode: Mode::Judged,
            note: "red/blue 非恒等により 65,536 × 3 LUT を毎回再構築",
            check_nfr16: false,
            expect_zero_analysis: false,
        },
        PreviewCase {
            case: "photo-blur-50",
            item: "ガウスぼかし（σ = 50、8bit）",
            graph: blur50,
            use_16bit: false,
            node: blur50_node,
            edit: set(blur50_node, "radius", |i| {
                json!(50.05 + 0.02 * ((i % 200) as f64))
            }),
            mode: Mode::Judged,
            note: "",
            check_nfr16: true,
            expect_zero_analysis: false,
        },
        PreviewCase {
            case: "photo-blur-250",
            item: "ガウスぼかし（σ = 250、8bit）",
            graph: blur250,
            use_16bit: false,
            node: blur250_node,
            edit: set(blur250_node, "radius", |i| {
                json!(249.95 - 0.02 * ((i % 200) as f64))
            }),
            mode: Mode::Judged,
            note: "",
            check_nfr16: false,
            expect_zero_analysis: false,
        },
        PreviewCase {
            case: "photo-blur-250-16bit",
            item: "ガウスぼかし（σ = 250、16bit）",
            graph: blur250_16,
            use_16bit: true,
            node: blur250_16_node,
            edit: set(blur250_16_node, "radius", |i| {
                json!(249.95 - 0.02 * ((i % 200) as f64))
            }),
            mode: Mode::Judged,
            note: "",
            check_nfr16: false,
            expect_zero_analysis: false,
        },
        PreviewCase {
            case: "photo-rotate-crop",
            item: "任意角度回転（12.5°・crop・Lanczos3、8bit）",
            graph: rot_crop,
            use_16bit: false,
            node: rot_crop_node,
            edit: set(rot_crop_node, "angle", |i| {
                json!(12.55 + 0.02 * ((i % 200) as f64))
            }),
            mode: Mode::Judged,
            note: "",
            check_nfr16: true,
            expect_zero_analysis: false,
        },
        PreviewCase {
            case: "photo-rotate-expand",
            item: "任意角度回転（12.5°・expand・Lanczos3、8bit）",
            graph: rot_exp,
            use_16bit: false,
            node: rot_exp_node,
            edit: set(rot_exp_node, "angle", |i| {
                json!(12.55 + 0.02 * ((i % 200) as f64))
            }),
            mode: Mode::Judged,
            note: "",
            check_nfr16: false,
            expect_zero_analysis: false,
        },
        PreviewCase {
            case: "photo-auto-levels-param",
            item: "自動レベル（exposure→auto_levels→tone）の clip 変更（解析はキャッシュにヒットする）",
            graph: auto_p,
            use_16bit: false,
            node: auto_node,
            edit: set(auto_node, "clip", |i| {
                json!(0.15 + 0.02 * ((i % 200) as f64))
            }),
            mode: Mode::Judged,
            note: "等倍ヒストグラム解析はキャッシュにヒットする",
            check_nfr16: true,
            expect_zero_analysis: true,
        },
        PreviewCase {
            case: "photo-auto-levels-upstream",
            item: "自動レベル（exposure→auto_levels→tone）の上流露光変更（等倍ヒストグラム再計算）",
            graph: auto_u,
            use_16bit: false,
            node: auto_exp_node,
            edit: set(auto_exp_node, "ev", |i| {
                json!(0.25 + 0.02 * ((i % 200) as f64))
            }),
            mode: Mode::OutOfScope,
            note: OUT_OF_SCOPE_AUTO_UPSTREAM,
            check_nfr16: false,
            expect_zero_analysis: false,
        },
    ])
}

/// 入口：選んだ NFR（11・16・27）に応じて M19 のプレビューと保存増分を測る。
pub(super) fn bench(ctx: &mut Ctx, check: bool) -> Result<(), String> {
    if ctx.wants(11) || check {
        preview(ctx, ctx.wants(11), check)?;
    }
    if ctx.wants(27) || check {
        save(ctx, ctx.wants(27), check)?;
    }
    Ok(())
}

/// NFR-11：24MP レベル 2 の調整・効果・回転・自動補正プレビュー。
fn preview(ctx: &mut Ctx, timed: bool, check: bool) -> Result<(), String> {
    let photo = ctx.photo()?.clone();
    let photo_note = if photo.suffix.is_empty() {
        String::new()
    } else {
        photo.label.clone()
    };
    let photo16 = to_rgb16(&photo.value)?;
    let source8 = Digest([0x91; 32]);
    let source16 = Digest([0x92; 32]);
    let cases = preview_cases().map_err(|e| e.to_string())?;
    let threads_list = if timed {
        ctx.preview_set()
    } else {
        vec![ctx.opts.preview_threads]
    };
    for threads in threads_list {
        let rt = ctx.runtime(threads)?;
        let judged = threads == ctx.opts.preview_threads;
        for pc in &cases {
            if !timed && !(check && judged && pc.check_nfr16) {
                continue;
            }
            let (input, src) = if pc.use_16bit {
                (photo16.clone(), source16)
            } else {
                (photo.value.clone(), source8)
            };
            let level = PHOTO_LEVEL;
            let item = format!("{}（レベル {level}）", pc.item);
            let load = load1();
            let mut editor =
                Editor::open(&rt, &pc.graph, input, src, pc.node, level).map_err(at(pc.case))?;
            let (warmup, n) = if timed {
                (ctx.sizes.edit_warmup, ctx.sizes.edit_n)
            } else {
                (0, 1)
            };
            let c = clock();
            let mut levels = Vec::new();
            let mut analysis_solved = 0u64;
            let stats = measure(&c, warmup, n, |i| {
                let out = editor.step(Step::Preview((pc.edit)(i)), level)?;
                levels.push(out.level);
                if i >= warmup {
                    analysis_solved += out.rendered.stats.analysis_solved;
                }
                Ok(out)
            })
            .map_err(at(pc.case))?;
            if timed {
                let fallback = levels.iter().any(|l| *l != level);
                let mut r = Record::timed(
                    ctx.run, 11, "preview", pc.case, &item, threads, stats, judged, load,
                )
                .with_note(pc.note)
                .with_note(&photo_note);
                r.stage = levels.last().copied();
                if fallback {
                    r = r.with_note(PHOTO_FALLBACK).into_reference();
                }
                match pc.mode {
                    Mode::Judged => {}
                    Mode::Reference => r = r.into_reference(),
                    Mode::OutOfScope => r = r.out_of_scope(),
                }
                if pc.expect_zero_analysis || matches!(pc.mode, Mode::OutOfScope) {
                    r.extra = json!({ "analysis_solved": analysis_solved });
                    if pc.expect_zero_analysis && analysis_solved > 0 {
                        r = r.with_note(&format!("測った回で解析を {analysis_solved} 回解いた"));
                    }
                }
                ctx.push(r);
            }
            if check && judged && pc.check_nfr16 {
                check_paths(ctx, &mut editor, pc.case, &item, threads)?;
            }
        }
    }
    Ok(())
}

/// NFR-27：24MP 等倍保存で増える時間（同じ回の基準保存との差の中央値）。
fn save(ctx: &mut Ctx, timed: bool, check: bool) -> Result<(), String> {
    let photo: Photo = ctx.photo()?.clone();
    let z = ctx.sizes.clone();
    let (warmup, n) = if timed {
        (z.save_warmup, z.save_n)
    } else {
        (0, 1)
    };
    let jpeg_opts = save_jpeg();
    let png_opts = json!({ "compression": "fast" });

    let g_base = Graph::new_single();
    let mut g_blur50 = Graph::new_single();
    g_blur50
        .push_linear("filter.gaussian_blur", 1, json!({ "radius": 50.0 }), 0)
        .map_err(|e| e.to_string())?;
    let mut g_blur250 = Graph::new_single();
    g_blur250
        .push_linear("filter.gaussian_blur", 1, json!({ "radius": 250.0 }), 0)
        .map_err(|e| e.to_string())?;
    let mut g_rot_crop = Graph::new_single();
    g_rot_crop
        .push_linear(
            "image.rotate",
            1,
            json!({ "angle": 12.5, "canvas": "crop", "filter": "lanczos3" }),
            0,
        )
        .map_err(|e| e.to_string())?;
    let (g_chain, _) = typical_chain_doc().map_err(|e| e.to_string())?;
    let mut g_rot_expand = Graph::new_single();
    g_rot_expand
        .push_linear(
            "image.rotate",
            1,
            json!({ "angle": 12.5, "canvas": "expand", "filter": "lanczos3" }),
            0,
        )
        .map_err(|e| e.to_string())?;

    let jpeg_docs: [(&str, &str, &str, bool, &Graph); 5] = [
        (
            "base",
            "photo-save-baseline-jpeg",
            "基準保存：空グラフ → JPEG q90",
            false,
            &g_base,
        ),
        (
            "photo-save-blur50",
            "photo-save-blur50",
            "24MP 等倍保存（JPEG q90）の増分：ガウスぼかし（σ = 50）",
            true,
            &g_blur50,
        ),
        (
            "photo-save-blur250",
            "photo-save-blur250",
            "24MP 等倍保存（JPEG q90）の増分：ガウスぼかし（σ = 250）",
            true,
            &g_blur250,
        ),
        (
            "photo-save-rotate-crop",
            "photo-save-rotate-crop",
            "24MP 等倍保存（JPEG q90）の増分：任意角度回転（12.5°・crop・Lanczos3）",
            true,
            &g_rot_crop,
        ),
        (
            "photo-save-typical-chain",
            "photo-save-typical-chain",
            "24MP 等倍保存（JPEG q90）の増分：典型 6 操作チェーン（参考）",
            false,
            &g_chain,
        ),
    ];

    let threads_list = if timed {
        ctx.bulk_set()
    } else {
        vec![ctx.opts.bulk_threads]
    };

    for threads in threads_list {
        let rt = ctx.runtime(threads)?;
        let judged = threads == ctx.opts.bulk_threads;
        let out_jpg = ctx.tmp.join(format!("m19-save-{threads}.jpg"));
        let out_png = ctx.tmp.join(format!("m19-save-{threads}.png"));
        let c = clock();

        // 1. JPEG 出力組（基準 + 4 操作を同じ回の中で巡回実行して温度・負荷の偏りを消す）
        // 他のベンチと同じく計測ループ開始前にロードアベレージを読む（自身の負荷を混ぜない）。
        let load_jpg = load1();
        let mut jpeg_times: [Vec<u64>; 5] = Default::default();
        let mut jpeg_render: [Vec<u64>; 5] = Default::default();
        let mut jpeg_encode: [Vec<u64>; 5] = Default::default();
        let mut jpeg_last: [Vec<u8>; 5] = Default::default();
        for i in 0..warmup + n {
            for step in 0..5 {
                let k = (i + step) % 5;
                let t0 = c();
                let (bytes, _, render_ns, encode_ns) = save_once_format_timed(
                    &rt,
                    &ctx.codecs,
                    jpeg_docs[k].4,
                    &photo.path,
                    photo.format,
                    "jpeg",
                    &jpeg_opts,
                    &out_jpg,
                )
                .map_err(at(jpeg_docs[k].1))?;
                let dt = c().saturating_sub(t0);
                if i >= warmup {
                    jpeg_times[k].push(dt);
                    jpeg_render[k].push(render_ns);
                    jpeg_encode[k].push(encode_ns);
                }
                if i + 1 == warmup + n {
                    jpeg_last[k] = bytes;
                }
            }
        }
        let _ = std::fs::remove_file(&out_jpg);

        // 2. PNG fast 出力組（rotate expand は透明角で Rgba8 になるため PNG fast 基準と比較）
        let load_png = load1();
        let mut png_times: [Vec<u64>; 2] = Default::default();
        let mut png_render: [Vec<u64>; 2] = Default::default();
        let mut png_encode: [Vec<u64>; 2] = Default::default();
        let mut expand_last = Vec::new();
        let png_docs = [&g_base, &g_rot_expand];
        for i in 0..warmup + n {
            for step in 0..2 {
                let k = (i + step) % 2;
                let t0 = c();
                let (bytes, _, render_ns, encode_ns) = save_once_format_timed(
                    &rt,
                    &ctx.codecs,
                    png_docs[k],
                    &photo.path,
                    photo.format,
                    "png",
                    &png_opts,
                    &out_png,
                )
                .map_err(at("photo-save-rotate-expand"))?;
                let dt = c().saturating_sub(t0);
                if i >= warmup {
                    png_times[k].push(dt);
                    png_render[k].push(render_ns);
                    png_encode[k].push(encode_ns);
                }
                if k == 1 && i + 1 == warmup + n {
                    expand_last = bytes;
                }
            }
        }
        let _ = std::fs::remove_file(&out_png);

        if timed {
            let base_jpg_stats =
                Stats::from_samples(jpeg_times[0].clone()).ok_or("基準時間がありません")?;
            let base_jpg_render =
                Stats::from_samples(jpeg_render[0].clone()).ok_or("基準描画時間がありません")?;
            let base_jpg_encode =
                Stats::from_samples(jpeg_encode[0].clone()).ok_or("基準符号化時間がありません")?;
            let base_jpg_ms = base_jpg_stats.p50 as f64 / 1e6;
            let mut base_rec = Record::timed(
                ctx.run,
                27,
                "base",
                jpeg_docs[0].1,
                &format!("{}（{}）", jpeg_docs[0].2, photo.label),
                threads,
                base_jpg_stats,
                false,
                load_jpg,
            )
            .with_note("NFR-27 の差を取る基準（記録）");
            base_rec.extra = json!({
                "render_p50_ms": base_jpg_render.p50 as f64 / 1e6,
                "encode_p50_ms": base_jpg_encode.p50 as f64 / 1e6,
            });
            ctx.push(base_rec);

            for k in 1..5 {
                let (target_case, case, item, is_judged, _) = jpeg_docs[k];
                let total_stats =
                    Stats::from_samples(jpeg_times[k].clone()).ok_or("時間がありません")?;
                let render_stats =
                    Stats::from_samples(jpeg_render[k].clone()).ok_or("描画時間がありません")?;
                let encode_stats =
                    Stats::from_samples(jpeg_encode[k].clone()).ok_or("符号化時間がありません")?;
                let deltas: Vec<u64> = jpeg_times[k]
                    .iter()
                    .zip(&jpeg_times[0])
                    .map(|(a, b)| a.saturating_sub(*b))
                    .collect();
                let signed_deltas_ms: Vec<f64> = jpeg_times[k]
                    .iter()
                    .zip(&jpeg_times[0])
                    .map(|(a, b)| (*a as f64 - *b as f64) / 1e6)
                    .collect();
                let delta_stats = Stats::from_samples(deltas).ok_or("差の時間がありません")?;
                let mut r = Record::timed(
                    ctx.run,
                    27,
                    target_case,
                    case,
                    &format!("{item}（{}）", photo.label),
                    threads,
                    delta_stats,
                    judged && is_judged,
                    load_jpg,
                )
                .with_note("同じ回の空グラフ JPEG q90 保存との差の中央値");
                r.extra = json!({
                    "base_p50_ms": base_jpg_ms,
                    "total_p50_ms": total_stats.p50 as f64 / 1e6,
                    "total_max_ms": total_stats.max as f64 / 1e6,
                    "delta_signed_p50_ms": median_signed(signed_deltas_ms),
                    "render_p50_ms": render_stats.p50 as f64 / 1e6,
                    "encode_p50_ms": encode_stats.p50 as f64 / 1e6,
                    "base_encode_p50_ms": base_jpg_encode.p50 as f64 / 1e6,
                });
                if !is_judged {
                    r = r.into_reference();
                }
                ctx.push(r);
            }

            let base_png_stats =
                Stats::from_samples(png_times[0].clone()).ok_or("PNG 基準時間がありません")?;
            let base_png_encode = Stats::from_samples(png_encode[0].clone())
                .ok_or("PNG 基準符号化時間がありません")?;
            let expand_total =
                Stats::from_samples(png_times[1].clone()).ok_or("expand 時間がありません")?;
            let expand_render =
                Stats::from_samples(png_render[1].clone()).ok_or("expand 描画時間がありません")?;
            let expand_encode = Stats::from_samples(png_encode[1].clone())
                .ok_or("expand 符号化時間がありません")?;
            let expand_deltas: Vec<u64> = png_times[1]
                .iter()
                .zip(&png_times[0])
                .map(|(a, b)| a.saturating_sub(*b))
                .collect();
            let expand_signed_ms: Vec<f64> = png_times[1]
                .iter()
                .zip(&png_times[0])
                .map(|(a, b)| (*a as f64 - *b as f64) / 1e6)
                .collect();
            let expand_stats =
                Stats::from_samples(expand_deltas).ok_or("expand 差の時間がありません")?;
            let mut r = Record::timed(
                ctx.run,
                27,
                "photo-save-rotate-expand",
                "photo-save-rotate-expand",
                &format!(
                    "24MP 等倍保存（PNG fast）の増分：任意角度回転（12.5°・expand・Lanczos3、{}・参考）",
                    photo.label
                ),
                threads,
                expand_stats,
                false,
                load_png,
            )
            .with_note("同じ回の空グラフ PNG fast 保存との差（透明角を保つため PNG 比較・記録）");
            r.extra = json!({
                "base_p50_ms": base_png_stats.p50 as f64 / 1e6,
                "total_p50_ms": expand_total.p50 as f64 / 1e6,
                "total_max_ms": expand_total.max as f64 / 1e6,
                "delta_signed_p50_ms": median_signed(expand_signed_ms),
                "render_p50_ms": expand_render.p50 as f64 / 1e6,
                "encode_p50_ms": expand_encode.p50 as f64 / 1e6,
                "base_encode_p50_ms": base_png_encode.p50 as f64 / 1e6,
            });
            ctx.push(r);
            emit(&format!(
                "  NFR-27 保存基準（{threads} スレッド）：JPEG 空 {:.1} ms（符号化 {:.1} ms）/ PNG fast 空 {:.1} ms（符号化 {:.1} ms）",
                base_jpg_ms,
                base_jpg_encode.p50 as f64 / 1e6,
                base_png_stats.p50 as f64 / 1e6,
                base_png_encode.p50 as f64 / 1e6,
            ));
        }

        // NFR-16：判定スレッド数の保存出力を別エンジン（1・一括・16 スレッド）とバイト一致照合
        if check && judged {
            for k in 1..5 {
                let (_, case, _, _, g) = jpeg_docs[k];
                let mut fresh = Vec::new();
                for t in ctx.check_threads() {
                    let b = save_fresh_format(&ctx.codecs, g, &photo, "jpeg", &jpeg_opts, t)?;
                    fresh.push((t, hash(&b)));
                }
                match_record(
                    ctx,
                    case,
                    "M19 保存の JPEG バイト列",
                    threads,
                    &hash(&jpeg_last[k]),
                    &fresh,
                );
            }
            let mut fresh = Vec::new();
            for t in ctx.check_threads() {
                let b = save_fresh_format(&ctx.codecs, &g_rot_expand, &photo, "png", &png_opts, t)?;
                fresh.push((t, hash(&b)));
            }
            match_record(
                ctx,
                "photo-save-rotate-expand",
                "M19 回転 expand 保存の PNG バイト列",
                threads,
                &hash(&expand_last),
                &fresh,
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::super::run;
    use super::*;
    use kura_engine::ops::adjust::Adjust as _;
    use kura_engine::ops::adjust::levels::LevelsParams;
    use serde_json::Value as J;

    /// すべての M19 プレビュースイープが初期値と一致せず（NodeCache ヒットゼロ）、
    /// 40 回すべて互いに異なり、`photo-adjust-lut-16bit` が 65,536×3 LUT 経路（widen == true）を通る。
    #[test]
    fn preview_sweeps_never_hit_initial_params_and_levels16_widens() {
        for pc in preview_cases().unwrap() {
            let init_node = pc.graph.nodes.iter().find(|n| n.id == pc.node).unwrap();
            if pc.case == "photo-adjust-lut-16bit" {
                let p: LevelsParams = serde_json::from_value(init_node.params.clone()).unwrap();
                assert!(
                    p.widen(),
                    "photo-adjust-lut-16bit は 65,536×3 LUT 再構築経路（widen() == true）を通る必要があります"
                );
            }
            let mut seen = BTreeSet::new();
            for i in 0..40 {
                let Edit::SetParam { key, value, .. } = (pc.edit)(i) else {
                    panic!("{}: SetParam ではありません", pc.case);
                };
                let init_val = init_node.params.get(&key);
                assert_ne!(
                    Some(&value),
                    init_val,
                    "{}: i={i} で初期値と一致しキャッシュヒットします（{value}）",
                    pc.case
                );
                let canon = serde_json::to_string(&value).unwrap();
                assert!(
                    seen.insert(canon),
                    "{}: i={i} で既出の値と重複しました（{value}）",
                    pc.case
                );
            }
        }
    }

    /// `--quick --only 16,27` が debug でも通り、NFR-27 ケース（符号付き差・描画/符号化内訳含む）と NFR-16 が記録される。
    #[test]
    fn quick_m19_save_bench_runs() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("m19.json");
        let args: Vec<String> = [
            "--quick",
            "--only",
            "16,27",
            "--json",
            &out.display().to_string(),
        ]
        .into_iter()
        .map(String::from)
        .collect();
        run(&args).unwrap();
        let j: J = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let records = j["records"].as_array().unwrap();
        for case in [
            "photo-save-blur50",
            "photo-save-blur250",
            "photo-save-rotate-crop",
            "photo-save-typical-chain",
            "photo-save-rotate-expand",
        ] {
            let rec = records
                .iter()
                .find(|r| r["nfr"] == 27 && r["case"] == case)
                .unwrap_or_else(|| panic!("NFR-27 の記録 {case} がありません"));
            assert!(
                rec["extra"]["delta_signed_p50_ms"].is_number()
                    && rec["extra"]["render_p50_ms"].is_number()
                    && rec["extra"]["encode_p50_ms"].is_number(),
                "{case} の extra に内訳がありません: {}",
                rec["extra"]
            );
            assert!(
                records
                    .iter()
                    .any(|r| r["nfr"] == 16 && r["case"] == case && r["verdict"] == "pass"),
                "NFR-16 の照合 {case} が pass していません"
            );
        }
    }
}
