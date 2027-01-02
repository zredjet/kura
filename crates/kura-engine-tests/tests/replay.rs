//! 作り直しの見本集（docs/editing.md §8.6 の 1、§17 の E1・E2）。複数のノードの文書を、保存した JSON から読み直して描き、凍結した値と照合する。
//!
//! - ファイルは `goldens-replay/replay.jsonl`。1 行に `{"digest","doc","inputs","name"}`（doc は保存した文書の JSON）。
//! - **追記だけ**（scripts/check-goldens-append-only.sh が見る）。値が変わったら、どの操作・規則が結果を変えたかを調べ、
//!   操作のバージョンか全体の規則のバージョン（`RULES`）を上げる（§8.4）。
//! - 凍結した行の `doc` が正本。凍結したときのスキーマのまま読み直す（スキーマの移行を通る）。`examples()` は、
//!   凍結した文書を今のスキーマへ移したものと一致すること、まだ凍結していない見本を足すことだけに使う。
//! - 足りない行は `KURA_BLESS=1 cargo test -p kura-engine-tests --test replay` で足せる。浮動小数を含む見本は主なターゲット（aarch64-macos）の値。

#![forbid(unsafe_code)]
// テストの補助関数は #[test] の外にあるので、テストと同じく unwrap などを許す（clippy.toml の allow-*-in-tests が届かない）
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use kura_engine::NoMonitor;
use kura_engine::digest::canonical;
use kura_engine::doc::{Graph, InputId, LayerRole, Node, NodeId, NodeMeta, PortRef};
use kura_engine::ops::util::GridParam;
use kura_engine::recipe::{
    Binding, Facts, RangePart, Recipe, RecipeKind, SettingKey, Source, TimeAnchor,
};
use kura_engine::render::Engine;
use kura_engine::testgen::{InputGen, MetaGen};
use kura_engine::value::{LoopRange, PixelFormat};
use kura_test_support::testing::{render_with, source_of};
use serde::{Deserialize, Serialize};
use serde_json::json;

const PRIMARY: &str = "aarch64-macos";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    name: String,
    /// 浮動小数を含む見本は `aarch64-macos` など、整数だけなら `*`。
    target: String,
    doc: serde_json::Value,
    inputs: Vec<InputGen>,
    digest: String,
}

fn chain(steps: &[(&str, u16, serde_json::Value, u64, bool)]) -> Graph {
    let mut g = Graph::new_single();
    for (op, v, params, seed, enabled) in steps {
        let id = g.push_linear(op, *v, params.clone(), *seed).unwrap();
        if !enabled {
            g.nodes.iter_mut().find(|n| n.id == id).unwrap().enabled = false;
        }
    }
    g
}

/// 見本：（名前、整数だけか、文書、入力）。見本は消さない・変えない（新しい名前で足す）。
fn examples() -> Vec<(&'static str, bool, Graph, Vec<InputGen>)> {
    let sheet = InputGen::Sheet {
        cols: 6,
        rows: 4,
        cell: 16,
    };
    vec![
        (
            "crop-flip-crop",
            true,
            chain(&[
                (
                    "image.crop",
                    1,
                    json!({ "rect": { "x": 8, "y": 8, "w": 80, "h": 48 } }),
                    0,
                    true,
                ),
                ("image.flip", 1, json!({ "axis": "horizontal" }), 0, true),
                (
                    "image.crop",
                    1,
                    json!({ "rect": { "x": 16, "y": 0, "w": 32, "h": 32 } }),
                    0,
                    true,
                ),
            ]),
            vec![sheet.clone()],
        ),
        (
            "disabled-middle",
            true,
            chain(&[
                (
                    "image.crop",
                    1,
                    json!({ "rect": { "x": 1, "y": 2, "w": 30, "h": 20 } }),
                    0,
                    true,
                ),
                ("image.flip", 1, json!({ "axis": "vertical" }), 0, false),
                ("image.flip", 1, json!({ "axis": "horizontal" }), 0, true),
            ]),
            vec![InputGen::Noise {
                w: 40,
                h: 30,
                fmt: PixelFormat::Indexed8,
                seed: 3,
            }],
        ),
        (
            "frames-chain",
            true,
            chain(&[
                (
                    "image.crop",
                    1,
                    json!({ "rect": { "x": 2, "y": 2, "w": 12, "h": 10 } }),
                    0,
                    true,
                ),
                ("image.flip", 1, json!({ "axis": "vertical" }), 0, true),
            ]),
            vec![InputGen::NoiseFrames {
                w: 16,
                h: 16,
                fmt: PixelFormat::Rgba16,
                count: 4,
                seed: 5,
            }],
        ),
        (
            "meta-through-chain",
            true,
            chain(&[
                (
                    "image.crop",
                    1,
                    json!({ "rect": { "x": 16, "y": 16, "w": 48, "h": 32 } }),
                    0,
                    true,
                ),
                ("image.flip", 1, json!({ "axis": "horizontal" }), 0, true),
            ]),
            vec![InputGen::WithMeta {
                base: Box::new(sheet),
                meta: MetaGen {
                    dpi: Some((96, 96)),
                    text: vec![("Title".into(), "シート".into())],
                    icc: Some(vec![1, 2, 3]),
                    ..MetaGen::default()
                },
            }],
        ),
        (
            "gain-chain",
            false,
            chain(&[
                ("audio.gain", 1, json!({ "db": -6.0 }), 0, true),
                ("audio.gain", 1, json!({ "db": 3.5 }), 0, true),
                ("audio.gain", 1, json!({ "db": 0.0 }), 0, true),
                ("audio.gain", 1, json!({ "db": 12.0 }), 0, false),
            ]),
            vec![InputGen::AudioNoise {
                rate: 44_100,
                channels: 2,
                frames: 3_000,
                seed: 7,
            }],
        ),
        (
            "loop-gain",
            false,
            chain(&[("audio.gain", 1, json!({ "db": -1.25 }), 0, true)]),
            vec![InputGen::WithMeta {
                base: Box::new(InputGen::Sine {
                    rate: 22_050,
                    channels: 1,
                    frames: 2_000,
                    freq: 330,
                    loop_range: Some(LoopRange {
                        start: 10,
                        end: 1_900,
                    }),
                }),
                meta: MetaGen {
                    markers: vec![(5, "a".into())],
                    tags: vec![("title".into(), "t".into())],
                    ..MetaGen::default()
                },
            }],
        ),
        // スキーマ 2（規則のバージョン `rules` を持つ文書）で凍結する見本。上の見本はスキーマ 1 のまま凍結してあり、移行の経路を通る
        (
            "schema2-crop-flip",
            true,
            chain(&[
                (
                    "image.crop",
                    1,
                    json!({ "rect": { "x": 3, "y": 5, "w": 21, "h": 13 } }),
                    0,
                    true,
                ),
                ("image.flip", 1, json!({ "axis": "vertical" }), 0, true),
            ]),
            vec![InputGen::Noise {
                w: 32,
                h: 24,
                fmt: PixelFormat::Rgba8,
                seed: 11,
            }],
        ),
        // スキーマ 3（出力の量子化 `quantize` を持つ文書）で凍結する見本。段 6 の音声の操作を通す
        (
            "schema3-audio-chain-quantize",
            false,
            {
                let mut g = chain(&[
                    (
                        "audio.trim",
                        1,
                        json!({ "start": 300, "end": 9_000 }),
                        0,
                        true,
                    ),
                    (
                        "audio.fade",
                        1,
                        json!({ "fadeIn": 500, "fadeOut": 800, "curve": "equalPower" }),
                        0,
                        true,
                    ),
                    ("audio.resample", 1, json!({ "rate": 48_000 }), 0, true),
                    (
                        "audio.normalize",
                        1,
                        json!({ "target": -18.0, "peakLimit": -1.0 }),
                        0,
                        true,
                    ),
                ]);
                g.outputs[0].quantize = Some(kura_engine::doc::Quantize {
                    v: 1,
                    bits: 16,
                    dither: kura_engine::doc::Dither::Tpdf,
                    seed: 42,
                });
                g
            },
            vec![InputGen::WithMeta {
                base: Box::new(InputGen::AudioNoise {
                    rate: 44_100,
                    channels: 2,
                    frames: 10_000,
                    seed: 13,
                }),
                meta: MetaGen {
                    loop_range: Some(LoopRange {
                        start: 1_000,
                        end: 8_000,
                    }),
                    ..MetaGen::default()
                },
            }],
        ),
        // M14 段 1：レシピを継いで結び付けた文書（ヘッドの編集＋素材の設定・秒を具体的な値にしたレシピのノード）。バージョンの文書は
        // 具体的な値だけを持つので、読み直して同じ値になることを凍結する
        (
            "recipe-bound-sheet",
            true,
            bound_sheet(),
            vec![bound_sheet_input()],
        ),
        (
            "recipe-bound-audio-seconds",
            false,
            bound_audio(),
            vec![bound_audio_input()],
        ),
        // 相対の指定の操作（image.pad）を、格子を結び付けたノードの後ろに置いたレシピ
        (
            "recipe-bound-sheet-pad",
            true,
            bound_sheet_pad(),
            vec![bound_sheet_input()],
        ),
        // スキーマ 4（作業の色空間 `workingColorSpace`・ICC 入力境界変換・`color.convert` を持つ文書）で凍結する見本（M20 段 6）
        (
            "schema4-color-managed",
            false,
            {
                let mut g = chain(&[
                    ("adjust.exposure", 1, json!({ "ev": 0.35 }), 0, true),
                    ("color.convert", 1, json!({ "target": "srgb" }), 0, true),
                ]);
                g.working_color_space = Some(kura_engine::doc::WorkingColorSpace::DisplayP3);
                g
            },
            vec![InputGen::WithMeta {
                base: Box::new(InputGen::Noise {
                    w: 32,
                    h: 24,
                    fmt: PixelFormat::Rgba8,
                    seed: 29,
                }),
                meta: MetaGen {
                    icc: Some(
                        kura_engine::imaging::color::standard_icc(
                            kura_engine::imaging::color::ColorSpace::AdobeRgb,
                        )
                        .as_ref()
                        .clone(),
                    ),
                    ..MetaGen::default()
                },
            }],
        ),
        // スキーマ 5（非描画 `NodeMeta`・`layer.blend` v2 の新モードと `composite` を持つ文書）で凍結する見本（M22 段 1）
        (
            "schema5-layer-blend-v2-meta",
            true,
            {
                let mut g = Graph::new_single();
                g.nodes.push(Node {
                    id: NodeId(1),
                    op: "image.blank".into(),
                    v: 1,
                    params: json!({
                        "width": 24,
                        "height": 20,
                        "format": "rgba8",
                        "color": [210, 140, 80, 220]
                    }),
                    inputs: Vec::new(),
                    seed: 1,
                    enabled: true,
                    meta: None,
                });
                g.nodes.push(Node {
                    id: NodeId(2),
                    op: "layer.blend".into(),
                    v: 2,
                    params: json!({
                        "mode": "multiply",
                        "composite": "atop",
                        "opacity": 0.75,
                        "offset": { "x": 4, "y": 2 }
                    }),
                    inputs: vec![
                        PortRef::Input { id: InputId(0) },
                        PortRef::Node { id: NodeId(1) },
                    ],
                    seed: 2,
                    enabled: true,
                    meta: Some(NodeMeta {
                        name: Some("影のせ".into()),
                        locked: true,
                        role: Some(LayerRole::Pixel),
                    }),
                });
                g.outputs[0].from = PortRef::Node { id: NodeId(2) };
                g.next_id = 3;
                g
            },
            vec![InputGen::Noise {
                w: 32,
                h: 24,
                fmt: PixelFormat::Rgba8,
                seed: 31,
            }],
        ),
        // `paint.actions` v2 の柔らかいブラシ・柔らかい消しゴム（純整数・M23 段 1）
        (
            "paint-actions-v2-soft-stroke",
            true,
            chain(&[(
                "paint.actions",
                2,
                json!({
                    "actions": [
                        {
                            "type": "softStroke",
                            "tool": "brush",
                            "color": { "rgba": [240, 100, 50, 255] },
                            "blend": "multiply",
                            "brush": { "shape": "circle", "size": 9, "hardness": 50, "spacing": 25 },
                            "flow": 70,
                            "opacity": 85,
                            "frame": 0,
                            "points": kura_engine::paint::FixedPointList(vec![
                                kura_engine::geom::IPoint { x: 512, y: 512 },
                                kura_engine::geom::IPoint { x: 5120, y: 3584 },
                            ]).pack(),
                        },
                        {
                            "type": "softStroke",
                            "tool": "eraser",
                            "color": null,
                            "blend": "normal",
                            "brush": { "shape": "square", "size": 5, "hardness": 100, "spacing": 30 },
                            "flow": 100,
                            "opacity": 60,
                            "frame": 0,
                            "points": kura_engine::paint::FixedPointList(vec![
                                kura_engine::geom::IPoint { x: 2048, y: 1536 },
                                kura_engine::geom::IPoint { x: 3584, y: 2048 },
                            ]).pack(),
                        },
                    ]
                }),
                11,
                true,
            )]),
            vec![InputGen::Noise {
                w: 28,
                h: 20,
                fmt: PixelFormat::Rgba8,
                seed: 32,
            }],
        ),
    ]
}

fn bound_sheet_input() -> InputGen {
    InputGen::Sheet {
        cols: 6,
        rows: 4,
        cell: 16,
    }
}

fn bound_audio_input() -> InputGen {
    InputGen::AudioNoise {
        rate: 22_050,
        channels: 2,
        frames: 30_000,
        seed: 17,
    }
}

fn bind(node: u32, param: &str, part: Option<RangePart>, from: Source) -> Binding {
    Binding {
        node: NodeId(node),
        param: param.into(),
        part,
        from,
    }
}

/// 左右を返した先頭に、「素材の格子（32×32）で切ってコマの時間（120 ms）を付け、3 列に並べ直す」レシピを適用した文書。
fn bound_sheet() -> Graph {
    let engine = Engine::new().unwrap();
    let base = chain(&[("image.flip", 1, json!({ "axis": "horizontal" }), 0, true)]);
    let recipe = Recipe::new(
        "コマを並べ直す".into(),
        String::new(),
        RecipeKind::Each,
        chain(&[
            (
                "sprite.split_grid",
                1,
                json!({ "grid": { "cellW": 16, "cellH": 16, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 }, "durationMs": 100, "skipEmpty": false }),
                0,
                true,
            ),
            (
                "sprite.pack_grid",
                1,
                json!({ "columns": 3, "gapX": 1, "gapY": 1, "fill": [0, 0, 0, 255] }),
                0,
                true,
            ),
        ]),
        vec![
            bind(1, "grid", None, Source::Setting { key: SettingKey::Grid }),
            bind(
                1,
                "durationMs",
                None,
                Source::Setting {
                    key: SettingKey::FrameMs,
                },
            ),
        ],
    )
    .unwrap();
    let facts = Facts {
        grid: Some(GridParam {
            cell_w: 32,
            cell_h: 32,
            offset_x: 0,
            offset_y: 0,
            gap_x: 0,
            gap_y: 0,
        }),
        frame_ms: Some(120),
        ..Facts::default()
    };
    let input = bound_sheet_input().generate().unwrap();
    let shapes = BTreeMap::from([(InputId(0), input.shape())]);
    engine
        .instantiate(&base, &recipe, &shapes, &facts)
        .unwrap()
        .graph
}

/// 切り抜いて上下を返した先頭に、「素材の格子（16×16）で切ってコマの時間（80 ms）を付け、各コマに余白（上 1・右 1・下 2px、
/// 左は幅の 1/8）を足して 4 列に並べ直す」レシピを適用した文書（80×48 → 15 コマ → 19×19 のコマを 4 列 × 4 行）。
fn bound_sheet_pad() -> Graph {
    let engine = Engine::new().unwrap();
    let base = chain(&[
        (
            "image.crop",
            1,
            json!({ "rect": { "x": 8, "y": 8, "w": 80, "h": 48 } }),
            0,
            true,
        ),
        ("image.flip", 1, json!({ "axis": "vertical" }), 0, true),
    ]);
    let recipe = Recipe::new(
        "コマに余白".into(),
        String::new(),
        RecipeKind::Each,
        chain(&[
            (
                "sprite.split_grid",
                1,
                json!({ "grid": { "cellW": 8, "cellH": 8, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 }, "durationMs": 100, "skipEmpty": false }),
                0,
                true,
            ),
            (
                "image.pad",
                1,
                json!({ "top": { "px": 1 }, "right": { "px": 1 }, "bottom": { "px": 2 }, "left": { "scale": { "num": 1, "den": 8 } }, "fill": [255, 0, 255, 255] }),
                0,
                true,
            ),
            (
                "sprite.pack_grid",
                1,
                json!({ "columns": 4, "gapX": 0, "gapY": 0, "fill": null }),
                0,
                true,
            ),
        ]),
        vec![
            bind(1, "grid", None, Source::Setting { key: SettingKey::Grid }),
            bind(
                1,
                "durationMs",
                None,
                Source::Setting {
                    key: SettingKey::FrameMs,
                },
            ),
        ],
    )
    .unwrap();
    let facts = Facts {
        grid: Some(GridParam {
            cell_w: 16,
            cell_h: 16,
            offset_x: 0,
            offset_y: 0,
            gap_x: 0,
            gap_y: 0,
        }),
        frame_ms: Some(80),
        ..Facts::default()
    };
    let input = bound_sheet_input().generate().unwrap();
    let shapes = BTreeMap::from([(InputId(0), input.shape())]);
    let g = engine
        .instantiate(&base, &recipe, &shapes, &facts)
        .unwrap()
        .graph;
    // バージョンの文書は具体的な値だけ（結び付けた格子・コマの時間、相対の指定の余白はそのまま）
    assert_eq!(g.nodes[2].params["grid"]["cellW"], json!(16));
    assert_eq!(g.nodes[2].params["durationMs"], json!(80));
    assert_eq!(g.nodes[3].op, "image.pad");
    let plan = engine.compile(&g, &shapes).unwrap();
    assert_eq!(
        plan.output_shapes()[0].1,
        kura_engine::shape::Shape::Image {
            w: kura_engine::shape::Dim::Exact(76),
            h: kura_engine::shape::Dim::Exact(76),
            fmt: PixelFormat::Rgba8
        }
    );
    g
}

/// 音量を下げた先頭に、「先頭 100 ms と終わり 250 ms を切り、50 ms と 80 ms のフェード、全体をループ」のレシピを適用した文書。
fn bound_audio() -> Graph {
    let engine = Engine::new().unwrap();
    let base = chain(&[("audio.gain", 1, json!({ "db": -1.5 }), 0, true)]);
    let time = |ms, anchor| Source::Time { ms, anchor };
    let recipe = Recipe::new(
        "先頭と終わりを切ってループ".into(),
        String::new(),
        RecipeKind::Each,
        chain(&[
            ("audio.trim", 1, json!({ "start": 0, "end": null }), 0, true),
            (
                "audio.fade",
                1,
                json!({ "fadeIn": 0, "fadeOut": 0, "curve": "equalPower" }),
                0,
                true,
            ),
            (
                "audio.set_loop",
                1,
                json!({ "loop": { "start": 0, "end": 1 } }),
                0,
                true,
            ),
        ]),
        vec![
            bind(1, "start", None, time(100, TimeAnchor::Start)),
            bind(1, "end", None, time(250, TimeAnchor::End)),
            bind(2, "fadeIn", None, time(50, TimeAnchor::Start)),
            bind(2, "fadeOut", None, time(80, TimeAnchor::Start)),
            bind(
                3,
                "loop",
                Some(RangePart::Start),
                time(0, TimeAnchor::Start),
            ),
            bind(3, "loop", Some(RangePart::End), time(0, TimeAnchor::End)),
        ],
    )
    .unwrap();
    let input = bound_audio_input().generate().unwrap();
    let shapes = BTreeMap::from([(InputId(0), input.shape())]);
    engine
        .instantiate(&base, &recipe, &shapes, &Facts::default())
        .unwrap()
        .graph
}

fn dir() -> PathBuf {
    kura_engine_tests::engine_root().join("goldens-replay")
}

fn path() -> PathBuf {
    dir().join("replay.jsonl")
}

fn same<T: Serialize>(a: &T, b: &T) -> bool {
    canonical(a).unwrap() == canonical(b).unwrap()
}

fn render_saved(engine: &Engine, doc: &serde_json::Value, inputs: &[InputGen]) -> String {
    // 保存した JSON から読み直して描く（作り直しと同じ経路）
    let g = engine.load(&serde_json::to_vec(doc).unwrap()).unwrap();
    let out = render_with(
        engine,
        &g,
        inputs[0].generate().unwrap(),
        source_of(inputs).unwrap(),
        &NoMonitor,
    )
    .unwrap();
    out.digest().unwrap().to_hex()
}

#[test]
fn saved_documents_replay_to_the_frozen_values() {
    #[allow(clippy::disallowed_methods)]
    let bless = std::env::var("KURA_BLESS").is_ok_and(|v| v == "1");
    let here = format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS);
    let engine = Engine::new().unwrap();
    let frozen: Vec<Line> = std::fs::read_to_string(path())
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let mut failures = String::new();
    // 見本のファイルは 1 つだけ（別のファイルに分けて、照合されない行を作らない）
    if let Ok(entries) = std::fs::read_dir(dir()) {
        for e in entries {
            let name = e.unwrap().file_name().to_string_lossy().to_string();
            if name != "replay.jsonl" {
                let _ = writeln!(
                    failures,
                    "goldens-replay/{name}：replay.jsonl のほかのファイルは置けません"
                );
            }
        }
    }
    // 凍結した見本をすべて作り直す
    let mut seen: BTreeMap<(String, String), ()> = BTreeMap::new();
    for line in &frozen {
        if seen
            .insert((line.name.clone(), line.target.clone()), ())
            .is_some()
        {
            let _ = writeln!(failures, "{}：同じ見本の行が 2 つあります", line.name);
        }
        if line.target != "*" && line.target != here {
            continue;
        }
        let d = render_saved(&engine, &line.doc, &line.inputs);
        if d != line.digest {
            let _ = writeln!(
                failures,
                "{}（{}）：凍結した値 {} と違う結果 {d}",
                line.name, line.target, line.digest
            );
        }
    }
    // 見本はすべて凍結されていること
    let mut append = String::new();
    let names: Vec<&str> = examples().iter().map(|e| e.0).collect();
    for l in &frozen {
        if !names.contains(&l.name.as_str()) {
            let _ = writeln!(failures, "{}：凍結した見本が消えています", l.name);
        }
    }
    for (name, exact, graph, inputs) in examples() {
        let doc: serde_json::Value =
            serde_json::from_slice(&graph.to_canonical_json().unwrap()).unwrap();
        let target = if exact { "*".to_string() } else { here.clone() };
        let mine: Vec<&Line> = frozen.iter().filter(|l| l.name == name).collect();
        // 凍結した文書（古いスキーマのこともある）を今のスキーマへ移すと、見本の文書になること
        let differs = mine.iter().any(|l| {
            let loaded = engine.load(&serde_json::to_vec(&l.doc).unwrap());
            !matches!(&loaded, Ok(g) if same(g, &graph)) || !same(&l.inputs, &inputs)
        });
        if differs {
            let _ = writeln!(
                failures,
                "{name}：凍結した見本と文書か入力が違います（見本は変えずに新しい名前で足す。スキーマの移行が文書を変えていないかも見る）"
            );
            continue;
        }
        if mine.iter().any(|l| l.target == target) || (!exact && here != PRIMARY) {
            continue;
        }
        let digest = render_saved(&engine, &doc, &inputs);
        let line = Line {
            name: name.into(),
            target,
            doc,
            inputs,
            digest,
        };
        append.push_str(&(String::from_utf8(canonical(&line).unwrap()).unwrap() + "\n"));
    }
    if !append.is_empty() {
        if bless && failures.is_empty() {
            std::fs::create_dir_all(path().parent().unwrap()).unwrap();
            let mut all = std::fs::read_to_string(path()).unwrap_or_default();
            all.push_str(&append);
            std::fs::write(path(), all).unwrap();
        } else {
            let _ = write!(
                failures,
                "行が足りません（KURA_BLESS=1 で追記できます）:\n{append}"
            );
        }
    }
    assert!(failures.is_empty(), "\n{failures}");
}
