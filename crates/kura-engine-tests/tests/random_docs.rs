//! ランダムな文書（docs/editing.md §13 の安全）。ChaCha8 で文書と入力を作り、落ちないこと・同じ結果になることを確認する。

// テストの補助関数は #[test] の外にあるので、テストと同じく unwrap などを許す（clippy.toml の allow-*-in-tests が届かない）
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use kura_engine::doc::{Graph, InputId};
use kura_engine::op::{ParamKind, ParamSchema, Unit};
use kura_engine::render::Engine;
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_engine::{NoMonitor, determinism};
use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::Rng;
use serde_json::{Value as J, json};

fn below(r: &mut ChaCha8Rng, n: u64) -> u64 {
    ((u128::from(r.next_u64()) * u128::from(n.max(1))) >> 64) as u64
}

fn random_params(r: &mut ChaCha8Rng, schema: &ParamSchema) -> J {
    let mut map = serde_json::Map::new();
    for spec in &schema.params {
        let v = match &spec.kind {
            // ときどき範囲の外も混ぜる
            // フレームの数は音声の長さのあたりを中心に（ときどき端の値）
            ParamKind::Int { min, max, .. } if spec.unit == Unit::Samples => match below(r, 10) {
                0 => json!(*max + 1),
                1 => J::Null,
                _ => json!(*min + below(r, 12_000) as i64),
            },
            ParamKind::Int { min, max, .. } => {
                json!(*min - 2 + below(r, (*max - *min + 5) as u64) as i64)
            }
            ParamKind::FrameRange => match below(r, 6) {
                0 => J::Null,
                1 => json!({ "start": u64::MAX, "end": 1 }),
                _ => {
                    let start = below(r, 8_000);
                    json!({ "start": start, "end": start + below(r, 8_000) })
                }
            },
            ParamKind::Float { min, max, .. } => {
                json!(*min - 1.0 + (max - min + 2.0) * (below(r, 1_000_001) as f64 / 1_000_000.0))
            }
            ParamKind::Bool => json!(below(r, 2) == 1),
            ParamKind::Enum { values } => {
                if below(r, 10) == 0 {
                    json!("nonexistent")
                } else {
                    json!(values[below(r, values.len() as u64) as usize])
                }
            }
            ParamKind::Size => match below(r, 6) {
                0..=2 => J::Null,
                3 => json!({ "w": 0, "h": 1 + below(r, 40) }),
                4 => json!({ "w": u32::MAX, "h": 1 + below(r, 40) }),
                _ => json!({ "w": 1 + below(r, 400), "h": 1 + below(r, 400) }),
            },
            // ときどき端の値（i64・u32 の最大・最小）も混ぜる
            ParamKind::Rect => {
                let edge = |r: &mut ChaCha8Rng, small: i64| match below(r, 12) {
                    0 => i64::MAX,
                    1 => i64::MIN,
                    2 => i64::from(u32::MAX),
                    _ => small,
                };
                let (x, y) = (below(r, 40) as i64 - 2, below(r, 40) as i64 - 2);
                let (x, y) = (edge(r, x), edge(r, y));
                let w = if below(r, 12) == 0 {
                    u32::MAX
                } else {
                    below(r, 40) as u32
                };
                json!({ "x": x, "y": y, "w": w, "h": below(r, 40) })
            }
            ParamKind::Length => match below(r, 6) {
                0 => json!("auto"),
                1 => json!({ "scale": { "num": below(r, 6), "den": below(r, 6) } }),
                2 => json!({ "px": u32::MAX }),
                _ => json!({ "px": below(r, 400) }),
            },
            // 余白：削る・足す・比（ときどき端の値と使えない比）
            ParamKind::Margin => match below(r, 10) {
                0 => json!({ "scale": { "num": below(r, 6), "den": below(r, 6) } }),
                1 => {
                    let edge = [i64::MIN, i64::MAX, (1i64 << 31) + 1, -(1i64 << 31)];
                    json!({ "px": edge[below(r, 4) as usize] })
                }
                2 => json!({ "scale": { "num": u32::MAX, "den": 1 } }),
                _ => json!({ "px": below(r, 80) as i64 - 40 }),
            },
            // キャンバスの長さの 6 種（ときどき 0・端の値）
            ParamKind::CanvasLength => match below(r, 10) {
                0 => json!("keep"),
                1 => json!("pow2"),
                2 => json!("longest"),
                3 => json!({ "multipleOf": below(r, 40) }),
                4 => json!({ "scale": { "num": below(r, 6), "den": below(r, 6) } }),
                5 => {
                    let edge = [0, u32::MAX];
                    json!({ "px": edge[below(r, 2) as usize] })
                }
                6 => json!({ "multipleOf": u32::MAX }),
                _ => json!({ "px": below(r, 400) }),
            },
            ParamKind::Grid => {
                if below(r, 8) == 0 {
                    J::Null
                } else {
                    let edge = |r: &mut ChaCha8Rng, n: u64| {
                        if below(r, 16) == 0 {
                            u64::from(u32::MAX)
                        } else {
                            below(r, n)
                        }
                    };
                    json!({
                        "cellW": edge(r, 20), "cellH": edge(r, 20),
                        "offsetX": edge(r, 10), "offsetY": edge(r, 10),
                        "gapX": edge(r, 4), "gapY": edge(r, 4),
                    })
                }
            }
            ParamKind::PaletteEntries => J::Array(
                (0..below(r, 4))
                    .map(|_| json!({ "index": below(r, 24), "color": random_color(r, true) }))
                    .collect(),
            ),
            ParamKind::Color { alpha } => {
                if *alpha && below(r, 3) == 0 {
                    J::Null
                } else {
                    random_color(r, *alpha)
                }
            }
            ParamKind::Point => {
                if below(r, 4) == 0 {
                    J::Null
                } else {
                    json!({ "x": below(r, 70) as i64 - 10, "y": below(r, 70) as i64 - 10 })
                }
            }
            ParamKind::Strokes => J::Array((0..below(r, 4)).map(|_| random_action(r)).collect()),
            // イコライザのバンドの列（M17 段 2）
            ParamKind::EqBands { dynamic } => {
                kura_test_support::testing::region::random_eq_bands_for(r, *dynamic)
            }
            // スペクトログラム帯域編集の領域列（M34a）
            ParamKind::BandRegions => {
                let channels = ["all", "left", "right", "mid", "side"];
                let n = below(r, 4);
                J::Array(
                    (0..n)
                        .map(|_| {
                            let start = below(r, 1_500);
                            let low = 50.0 + below(r, 2_000) as f64 + 0.5;
                            let high = low + 100.0 + below(r, 4_000) as f64 + 0.25;
                            json!({
                                "startFrame": start,
                                "endFrame": start + 100 + below(r, 2_000),
                                "lowHz": low,
                                "highHz": high,
                                "gainDb": -120.0 + below(r, 144) as f64 + 0.5,
                                "featherMs": below(r, 50) as f64 + 0.5,
                                "featherOct": (below(r, 100) as f64 + 0.5) / 100.0,
                                "channel": channels[below(r, channels.len() as u64) as usize],
                            })
                        })
                        .collect(),
                )
            }
            // コンプレッサーの比（M18 段 2）：範囲の数と ∞（ときどき範囲の外）。整数にならない値だけ（正規の JSON は 4.0 を
            // 4 と書くので、整数の値は文書の往復で JSON の数の形が変わる。小数の引数と同じ）
            ParamKind::CompressionRatio { min, max, .. } => match below(r, 8) {
                0 => json!("inf"),
                1 => json!(max + 0.5),
                _ => json!(min + (max - min) * ((below(r, 1_000) as f64 + 0.5) / 1_000.0)),
            },
            // レベル（M19 段 1）：範囲の中の値（ときどき入力の黒と白の逆・範囲の外の gamma）。整数にならない値だけ
            ParamKind::Levels => {
                let u = |r: &mut ChaCha8Rng| (below(r, 1_000) as f64 + 0.5) / 1_000.0;
                match below(r, 8) {
                    0 => json!({ "inBlack": 0.7, "inWhite": 0.3 }),
                    1 => json!({ "gamma": 20.5 }),
                    _ => json!({
                        "inBlack": u(r) * 0.5, "inWhite": 0.5 + u(r) * 0.5, "gamma": 0.1 + u(r) * 3.0,
                        "outBlack": u(r), "outWhite": u(r),
                    }),
                }
            }
            // チャンネルミキサーの行（M19 段 2）：範囲の中の値（ときどき範囲の外の定数・欠けた項目）。整数にならない値だけ
            ParamKind::MixerRow => {
                let pct =
                    |r: &mut ChaCha8Rng, lim: u64| below(r, 2 * lim) as f64 - lim as f64 + 0.25;
                match below(r, 8) {
                    0 => json!({ "r": 0.5, "g": 0.5, "b": 0.5, "constant": 120.5 }),
                    1 => json!({ "r": 50.5 }),
                    _ => json!({
                        "r": pct(r, 200), "g": pct(r, 200), "b": pct(r, 200), "constant": pct(r, 100),
                    }),
                }
            }
            // カーブ（M19 段 1）：2〜5 点（ときどき x が増えない列・範囲の外の y）
            ParamKind::Curve => {
                let u = |r: &mut ChaCha8Rng| (below(r, 1_000) as f64 + 0.5) / 1_000.0;
                match below(r, 8) {
                    0 => json!([[0.5, 0.1], [0.5, 0.2]]),
                    1 => json!([[0.25, 1.5], [0.75, 0.5]]),
                    _ => {
                        let n = 2 + below(r, 4);
                        J::Array(
                            (0..n)
                                .map(|k| json!([(k as f64 + u(r)) / n as f64, u(r)]))
                                .collect(),
                        )
                    }
                }
            }
            // 正規化 4 隅座標（M24 段 1）：凸・鏡像反転・ときどき凹／範囲外（整数でない小数で正規 JSON 往復を保つ）
            ParamKind::Quad => {
                let d = |r: &mut ChaCha8Rng| (below(r, 40) as f64 - 20.0 + 0.5) / 100.0;
                match below(r, 8) {
                    0 => json!([[0.05, 0.05], [0.95, 0.05], [0.25, 0.25], [0.05, 0.95]]),
                    1 => json!([[-4.5, 0.05], [0.95, 0.05], [0.95, 0.95], [0.05, 0.95]]),
                    2 => json!([
                        [0.95 + d(r), 0.05 + d(r)],
                        [0.05 + d(r), 0.05 + d(r)],
                        [0.05 + d(r), 0.95 + d(r)],
                        [0.95 + d(r), 0.95 + d(r)],
                    ]),
                    _ => json!([
                        [0.05 + d(r), 0.05 + d(r)],
                        [0.95 + d(r), 0.05 + d(r)],
                        [0.95 + d(r), 0.95 + d(r)],
                        [0.05 + d(r), 0.95 + d(r)],
                    ]),
                }
            }
            // 正規化ワープ制御格子（M24 段 2）：cols/rows に整合した非整数小数点列（ときどき個数不一致・範囲外）
            ParamKind::WarpGrid => {
                let cols = map
                    .get("cols")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(3)
                    .clamp(1, 8) as usize;
                let rows = map
                    .get("rows")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(3)
                    .clamp(1, 8) as usize;
                match below(r, 10) {
                    0 => json!([[0.05, 0.05], [0.95, 0.05]]),
                    1 => json!([[-4.5, 0.05], [0.95, 0.05], [0.05, 0.95], [0.95, 0.95]]),
                    _ => {
                        let mut pts = Vec::with_capacity((cols + 1) * (rows + 1));
                        for j in 0..=rows {
                            for i in 0..=cols {
                                let dx = (below(r, 30) as f64 - 15.0 + 0.5) / 100.0;
                                let dy = (below(r, 30) as f64 - 15.0 + 0.5) / 100.0;
                                let x = (i as f64 / cols as f64) + dx;
                                let y = (j as f64 / rows as f64) + dy;
                                // 整数ちょうどを避ける（正規 JSON 往復で int/float 形が変わらないようにする）
                                let nx = if x.fract() == 0.0 { x + 0.005 } else { x };
                                let ny = if y.fract() == 0.0 { y + 0.005 } else { y };
                                pts.push(json!([nx, ny]));
                            }
                        }
                        J::Array(pts)
                    }
                }
            }
            // ゆがみストローク列（M24 段 3）：正当な 6 モードストローク（ときどき範囲外・不正継続）
            ParamKind::LiquifyStrokes => {
                let tools = [
                    "push",
                    "bloat",
                    "pinch",
                    "twirlCw",
                    "twirlCcw",
                    "reconstruct",
                ];
                let n = below(r, 3);
                J::Array(
                    (0..n)
                        .map(|_| {
                            let tool = tools[below(r, tools.len() as u64) as usize];
                            let size = match below(r, 10) {
                                0 => 0,
                                _ => 1 + below(r, 32),
                            };
                            let x0 = (below(r, 40) as i64) * 256 + 128;
                            let y0 = (below(r, 40) as i64) * 256 + 128;
                            let dx = (below(r, 20) as i64 - 10) * 256;
                            let dy = (below(r, 20) as i64 - 10) * 256;
                            let pts = format!("{x0},{y0};{dx},{dy}");
                            json!({
                                "tool": tool,
                                "size": size,
                                "hardness": below(r, 101),
                                "strength": 1 + below(r, 100),
                                "spacing": 15,
                                "points": pts,
                                "carryRem": 0,
                                "skipFirst": false,
                            })
                        })
                        .collect(),
                )
            }
            // テキスト・可変軸・ベクター塗り・文字縁取り（M25 段 1）
            ParamKind::Text { .. } => {
                let samples = ["", "Hello", "日本語テスト", "「縦横」AV fi\n2行目"];
                json!(samples[below(r, samples.len() as u64) as usize])
            }
            ParamKind::IntList { .. } => json!([]),
            ParamKind::FontVariations => match below(r, 4) {
                0 => json!([{ "tag": "wght", "value": 700.5 }]),
                _ => json!([]),
            },
            ParamKind::VectorFill => match below(r, 4) {
                0 => json!({ "kind": "none" }),
                1 => json!({
                    "kind": "linearGradient",
                    "start": [0.05, 0.05],
                    "end": [0.95, 0.95],
                    "stops": [
                        { "offset": 0.05, "color": random_color(r, true) },
                        { "offset": 0.95, "color": random_color(r, true) },
                    ]
                }),
                _ => json!({ "kind": "solid", "color": random_color(r, true) }),
            },
            ParamKind::TextStroke => match below(r, 3) {
                0 => json!({
                    "color": random_color(r, true),
                    "width": 2.5,
                    "join": "round",
                }),
                _ => J::Null,
            },
            ParamKind::ShapeSpec => match below(r, 4) {
                0 => json!({ "kind": "rect", "width": 120.5, "height": 80.5 }),
                1 => {
                    json!({ "kind": "roundedRect", "width": 120.5, "height": 80.5, "radius": 12.5 })
                }
                2 => {
                    json!({ "kind": "star", "width": 100.5, "height": 100.5, "points": 5, "innerRatio": 0.45, "rotationDeg": 15.5 })
                }
                _ => json!({ "kind": "line", "x1": 10.5, "y1": 10.5, "x2": 90.5, "y2": 50.5 }),
            },
            ParamKind::VectorStroke => match below(r, 3) {
                0 => json!({
                    "color": random_color(r, true),
                    "width": 4.5,
                    "align": "outside",
                    "cap": "round",
                    "join": "round",
                    "miterLimit": 4.5,
                    "dash": [8.5, 4.5],
                    "dashOffset": 1.5,
                }),
                _ => J::Null,
            },
            ParamKind::LayerEffectSpec => match below(r, 3) {
                0 => match spec.key {
                    "stroke" => {
                        let pos = ["outside", "center", "inside"][below(r, 3) as usize];
                        json!({
                            "enabled": below(r, 4) != 0,
                            "position": pos,
                            "width": 1 + below(r, 8),
                            "color": random_color(r, true),
                            "opacity": below(r, 101),
                        })
                    }
                    "dropShadow" => json!({
                        "enabled": below(r, 4) != 0,
                        "offsetX": below(r, 25) as i64 - 12,
                        "offsetY": below(r, 25) as i64 - 12,
                        "blur": below(r, 8),
                        "spread": below(r, 4),
                        "color": random_color(r, true),
                        "opacity": below(r, 101),
                    }),
                    "outerGlow" => json!({
                        "enabled": below(r, 4) != 0,
                        "blur": below(r, 8),
                        "spread": below(r, 4),
                        "color": random_color(r, true),
                        "opacity": below(r, 101),
                    }),
                    "innerGlow" => json!({
                        "enabled": below(r, 4) != 0,
                        "blur": below(r, 8),
                        "choke": below(r, 4),
                        "color": random_color(r, true),
                        "opacity": below(r, 101),
                    }),
                    _ => J::Null,
                },
                _ => J::Null,
            },
            ParamKind::PreviewPad => match below(r, 5) {
                0 => json!([below(r, 12), below(r, 12), below(r, 12), below(r, 12)]),
                _ => J::Null,
            },
            _ => spec.default.clone(),
        };
        map.insert(spec.key.to_string(), v);
    }
    if below(r, 20) == 0 {
        map.insert("unexpected".into(), json!(1));
    }
    J::Object(map)
}

fn random_color(r: &mut ChaCha8Rng, alpha: bool) -> J {
    // 灰色・不透明もそれなりに出す（形式の制約を通るものを混ぜる）
    let gray = below(r, 3) == 0;
    let v = below(r, 256);
    let c: Vec<u64> = (0..3)
        .map(|_| if gray { v } else { below(r, 256) })
        .collect();
    if alpha {
        let a = if below(r, 2) == 0 { 255 } else { below(r, 256) };
        json!([c[0], c[1], c[2], a])
    } else {
        json!([c[0], c[1], c[2]])
    }
}

fn random_action(r: &mut ChaCha8Rng) -> J {
    let color = match below(r, 4) {
        0 => J::Null,
        1 => json!({ "index": below(r, 20) }),
        _ => json!({ "rgba": random_color(r, true) }),
    };
    let frame = below(r, 3);
    if below(r, 3) == 0 {
        return json!({
            "type": "fill",
            "at": { "x": below(r, 60) as i64 - 5, "y": below(r, 60) as i64 - 5 },
            "color": if color.is_null() { json!({ "rgba": [0, 0, 0, 0] }) } else { color },
            "tolerance": below(r, 50),
            "connectivity": if below(r, 2) == 0 { "four" } else { "eight" },
            "contiguous": below(r, 2) == 0,
            "frame": frame,
        });
    }
    let points: Vec<kura_engine::geom::IPoint> = (0..1 + below(r, 6))
        .map(|_| kura_engine::geom::IPoint {
            x: below(r, 80) as i64 - 10,
            y: below(r, 80) as i64 - 10,
        })
        .collect();
    json!({
        "type": "stroke",
        "tool": if below(r, 4) == 0 { "eraser" } else { "pen" },
        "color": color,
        "blend": if below(r, 3) == 0 { "over" } else { "replace" },
        "brush": { "shape": if below(r, 2) == 0 { "square" } else { "circle" }, "size": below(r, 12) },
        "pixelPerfect": below(r, 2) == 0,
        "frame": frame,
        "points": kura_engine::paint::PointList(points).pack(),
    })
}

fn random_input(r: &mut ChaCha8Rng) -> InputGen {
    let fmt = PixelFormat::ALL[below(r, PixelFormat::ALL.len() as u64) as usize];
    let (w, h) = (1 + below(r, 300) as u32, 1 + below(r, 300) as u32);
    match below(r, 4) {
        0 => InputGen::Noise {
            w,
            h,
            fmt,
            seed: r.next_u64(),
        },
        1 => InputGen::NoiseFrames {
            w: w.min(40),
            h: h.min(40),
            fmt,
            count: 1 + below(r, 3) as u32,
            seed: r.next_u64(),
        },
        2 => InputGen::Sheet {
            cols: 1 + below(r, 4) as u32,
            rows: 1 + below(r, 3) as u32,
            cell: 1 + below(r, 20) as u32,
        },
        _ => InputGen::AudioNoise {
            rate: 8_000 + below(r, 40_000) as u32,
            channels: 1 + below(r, 3) as u16,
            frames: below(r, 5_000),
            seed: r.next_u64(),
        },
    }
}

#[test]
fn random_documents_never_panic_and_repeat() {
    let engine = Engine::new().unwrap();
    let catalog = engine.registry().catalog();
    let mut r = determinism::rng(0x6b75_7261);
    let (mut rendered, mut rejected) = (0, 0);
    for _ in 0..400 {
        let source = random_input(&mut r);
        let Ok(input) = source.generate() else {
            continue;
        };
        let mut g = Graph::new_single();
        let audio = matches!(input, kura_engine::Value::Audio(_));
        for _ in 0..1 + below(&mut r, 4) {
            // 4 回に 3 回は入力の種類（音声か画像か）に合う操作から選ぶ（合わない組み合わせも残す）
            let mut op = &catalog[below(&mut r, catalog.len() as u64) as usize];
            for _ in 0..8 {
                if op.id.starts_with("audio.") == audio || below(&mut r, 4) == 0 {
                    break;
                }
                op = &catalog[below(&mut r, catalog.len() as u64) as usize];
            }
            let params = random_params(&mut r, &op.schema);
            g.push_linear(op.id, op.version, params, r.next_u64())
                .unwrap();
            if below(&mut r, 8) == 0 {
                let last = g.nodes.len() - 1;
                g.nodes[last].enabled = false;
            }
        }
        // 文書は JSON を往復しても同じ
        let back = engine.load(&g.to_canonical_json().unwrap()).unwrap();
        assert_eq!(back, g);
        let shapes = BTreeMap::from([(InputId(0), input.shape())]);
        let Ok(_plan) = engine.compile(&g, &shapes) else {
            rejected += 1;
            continue;
        };
        let a = kura_test_support::testing::render_with(
            &engine,
            &g,
            input.clone(),
            Default::default(),
            &NoMonitor,
        );
        let b = kura_test_support::testing::render_with(
            &engine,
            &g,
            input.clone(),
            Default::default(),
            &NoMonitor,
        );
        match (a, b) {
            (Ok(a), Ok(b)) => {
                assert_eq!(a.digest().unwrap(), b.digest().unwrap());
                rendered += 1;
            }
            (Err(a), Err(b)) => {
                // 推論で通っても実行で範囲を確認する操作がある（大きさの決まらない入力）。内部エラーは出ないこと
                assert!(!matches!(a, kura_engine::EngineError::Internal(_)), "{a}");
                assert_eq!(a.to_string(), b.to_string());
            }
            (a, b) => panic!("2 回の結果が違う: {a:?} / {b:?}"),
        }
    }
    // 偏りすぎていないこと（どちらもそれなりに起きる）
    assert!(
        rendered > 40 && rejected > 40,
        "rendered {rendered}, rejected {rejected}"
    );
}

#[test]
fn garbage_documents_are_errors_not_panics() {
    let engine = Engine::new().unwrap();
    let mut r = determinism::rng(7);
    let base = Graph::new_single().to_canonical_json().unwrap();
    for _ in 0..2_000 {
        let mut bytes = base.clone();
        for _ in 0..1 + below(&mut r, 6) {
            let i = below(&mut r, bytes.len() as u64) as usize;
            bytes[i] = r.next_u32() as u8;
        }
        let _ = engine.load(&bytes);
    }
}
