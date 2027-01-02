//! 画像基本ケース・多レイヤー疎合成・24MP ぼかし/回転/多レイヤーのメモリ煙テスト。

use kura_engine::Graph;
use kura_engine::doc::InputId;
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_test_support::testing::single_node_graph;
use serde_json::json;

use super::harness::*;
use super::m23_paint::{m23_heal_graph, m23_soft_and_gradient_graph};
use super::m24_transform::m24_transform_small_ci_graph;
use super::m25_text_shapes::m25_text_shapes_small_ci_graph;
use super::m26_ml::m26_ml_subject_small_ci_graph;

pub(super) fn cases() -> Vec<Case> {
    vec![
        // プログレッシブの JPEG の読み（値の 3 倍）・回転・平滑な縮小・PNG の書き（fast は 4 倍）
        Case {
            name: "jpeg-rotate-resize-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 1536,
                        h: 1024,
                        seed: 1,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90, "progressive": true }),
            },
            format_in: "jpeg",
            graph: || {
                let mut g =
                    single_node_graph("image.rotate90", 1, json!({ "turn": "cw" })).unwrap();
                g.push_linear(
                    "image.resize",
                    1,
                    json!({ "width": { "px": 512 }, "height": "auto", "filter": "lanczos3" }),
                    0,
                )
                .unwrap();
                g
            },
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
        // PNG の読み・Indexed8 への減色（作業領域が値の数十倍）・PNG の書き
        Case {
            name: "png-indexed8-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Noise {
                        w: 256,
                        h: 256,
                        fmt: PixelFormat::Rgb8,
                        seed: 2,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({}),
            },
            format_in: "png",
            graph: || {
                single_node_graph(
                    "image.convert",
                    1,
                    json!({ "format": "indexed8", "colors": 256, "dither": "errorDiffusion", "matte": [255, 255, 255] }),
                )
                .unwrap()
            },
            format_out: "png",
            opts: || json!({}),
        },
        // WAV の読み・音量・Ogg Vorbis の書き（値の 1.8 倍）
        Case {
            name: "wav-gain-ogg",
            input: Input::Encoded {
                value: || {
                    InputGen::AudioNoise {
                        rate: 44_100,
                        channels: 2,
                        frames: 44_100 * 4,
                        seed: 3,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({}),
            },
            format_in: "wav",
            graph: || single_node_graph("audio.gain", 1, json!({ "db": -3.0 })).unwrap(),
            format_out: "ogg",
            opts: || json!({ "quality": 5 }),
        },
        // WAV の読み・直線位相のイコライザ（M/S の組・65,537 タップ：FFT の作業列・H・設計の一時の領域。M17 段 7）・WAV の書き
        Case {
            name: "wav-eq-linear-wav",
            input: Input::Encoded {
                value: || {
                    InputGen::AudioNoise {
                        rate: 48_000,
                        channels: 2,
                        frames: 48_000 * 4,
                        seed: 4,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({}),
            },
            format_in: "wav",
            graph: || {
                single_node_graph(
                    "audio.eq",
                    1,
                    json!({ "bands": [{ "type": "bell", "freq": 30.0, "gainDb": 4.0, "q": 2.0, "channel": "mid" }],
                        "phase": "linear", "gainDb": 0.0 }),
                )
                .unwrap()
            },
            format_out: "wav",
            opts: || json!({}),
        },
        // WAV の読み・最小位相のイコライザ（8 段。M/S・左右のバンドを含む。状態の表の経路：ストリーミング求解の表と区切りの状態。M17 段 9）・
        // FLAC の書き
        Case {
            name: "wav-eq-minimum-flac",
            input: Input::Encoded {
                value: || {
                    InputGen::AudioNoise {
                        rate: 48_000,
                        channels: 2,
                        frames: 48_000 * 4,
                        seed: 5,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({}),
            },
            format_in: "wav",
            graph: || {
                single_node_graph(
                    "audio.eq",
                    1,
                    json!({ "bands": [
                        { "type": "lowCut", "freq": 40.0, "slope": 24 },
                        { "type": "lowShelf", "freq": 150.0, "gainDb": 4.0, "q": 0.707 },
                        { "type": "bell", "freq": 600.0, "gainDb": -6.0, "q": 2.0, "channel": "mid" },
                        { "type": "highShelf", "freq": 2_500.0, "gainDb": 3.0, "q": 0.707, "channel": "side" },
                        { "type": "bell", "freq": 1_200.0, "gainDb": 2.5, "q": 1.0, "channel": "left" },
                        { "type": "bell", "freq": 5_000.0, "gainDb": -3.0, "q": 0.7 },
                        { "type": "bell", "freq": 9_000.0, "gainDb": 2.0, "q": 1.2, "channel": "right" },
                        { "type": "highCut", "freq": 16_000.0, "slope": 12 }
                    ], "phase": "minimum", "gainDb": -1.0 }),
                )
                .unwrap()
            },
            format_out: "flac",
            opts: || json!({}),
        },
        // WAV の読み・リミッター（先読み 20 ms・リンク。状態の表の経路と確認して修正する段の列。M18 段 3）・FLAC の書き
        Case {
            name: "wav-limit-flac",
            input: Input::Encoded {
                value: || {
                    InputGen::AudioNoise {
                        rate: 48_000,
                        channels: 2,
                        frames: 48_000 * 4,
                        seed: 6,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({}),
            },
            format_in: "wav",
            graph: || {
                single_node_graph(
                    "audio.limit",
                    1,
                    json!({ "ceilingDb": -1.0, "inputGainDb": 12.0, "lookaheadMs": 20.0,
                        "releaseMs": 100.0, "link": 100.0 }),
                )
                .unwrap()
            },
            format_out: "flac",
            opts: || json!({}),
        },
        // WAV の読み・動く EQ（M/S と L/R の動くバンド 8 つ。幅 ±30 dB で係数のキャッシュがいちばん多い形。状態の表の経路。
        // M18 段 4）・FLAC の書き
        Case {
            name: "wav-eq-dynamic-flac",
            input: Input::Encoded {
                value: || {
                    InputGen::AudioNoise {
                        rate: 48_000,
                        channels: 2,
                        frames: 48_000 * 4,
                        seed: 7,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({}),
            },
            format_in: "wav",
            graph: || {
                let moving = |kind: &str, freq: f64, channel: &str, range: f64| {
                    json!({ "type": kind, "freq": freq, "gainDb": 0.0, "q": 1.0, "channel": channel,
                        "dynamic": { "thresholdDb": -40.0, "rangeDb": range, "attackMs": 1.0,
                            "releaseMs": 80.0, "ratio": 8.0 } })
                };
                single_node_graph(
                    "audio.eq",
                    2,
                    json!({ "bands": [
                        moving("lowShelf", 120.0, "all", -30.0),
                        moving("bell", 400.0, "mid", 30.0),
                        moving("bell", 900.0, "side", -30.0),
                        moving("bell", 2_000.0, "left", 30.0),
                        moving("bell", 3_500.0, "right", -30.0),
                        moving("bell", 5_000.0, "all", 30.0),
                        moving("bell", 7_000.0, "mid", -30.0),
                        moving("highShelf", 10_000.0, "all", -30.0),
                    ], "phase": "minimum", "gainDb": 0.0 }),
                )
                .unwrap()
            },
            format_out: "flac",
            opts: || json!({}),
        },
        // WAV の読み・コンプ（パンチ・実効値・比 ∞・M/S・サイドチェーンのフィルタ 2 つ・mix 80%。状態の表の経路。M18 段 6）・
        // FLAC の書き
        Case {
            name: "wav-compress-flac",
            input: Input::Encoded {
                value: || {
                    InputGen::AudioNoise {
                        rate: 48_000,
                        channels: 2,
                        frames: 48_000 * 4,
                        seed: 8,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({}),
            },
            format_in: "wav",
            graph: || {
                single_node_graph(
                    "audio.compress",
                    1,
                    json!({ "style": "punch", "detection": "rms", "thresholdDb": -30.0, "ratio": "inf",
                        "kneeDb": 6.0, "rangeDb": 24.0, "attackMs": 1.0, "releaseMs": 120.0, "holdMs": 10.0,
                        "link": 100.0, "midSide": true, "mix": 80.0, "gainDb": 3.0,
                        "sidechain": [
                            { "type": "lowCut", "freq": 120.0, "slope": 12 },
                            { "type": "bell", "freq": 3_000.0, "gainDb": 6.0, "q": 1.0 }
                        ] }),
                )
                .unwrap()
            },
            format_out: "flac",
            opts: || json!({}),
        },
        // 層の多いアニメの aseprite の読み（ファイル全体 ＋ リンクが指すセル ＋ キャンバス）・反転・APNG の書き
        Case {
            name: "aseprite-flip-apng",
            input: Input::Bytes(layered_aseprite),
            format_in: "aseprite",
            graph: || single_node_graph("image.flip", 1, json!({ "axis": "horizontal" })).unwrap(),
            format_out: "png",
            opts: || json!({}),
        },
        // 1px の市松の 8 連結の塗りつぶし（区間の待ち行列が画素の数に比例する形。集合 2 枚 ＋ 待ち行列の上限）
        Case {
            name: "png-fill-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Checker {
                        w: 2048,
                        h: 2048,
                        fmt: PixelFormat::Gray8,
                        cell: 1,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({}),
            },
            format_in: "png",
            graph: || {
                single_node_graph(
                    "paint.actions",
                    1,
                    json!({ "actions": [{ "type": "fill", "at": { "x": 1024, "y": 1024 },
                        "color": { "rgba": [10, 10, 10, 255] }, "tolerance": 0,
                        "connectivity": "eight", "contiguous": true, "frame": 0 }] }),
                )
                .unwrap()
            },
            format_out: "png",
            opts: || json!({}),
        },
        // M19 段 3：大半径ぼかし（縦帯の流しリング。r > 64）＋アンシャープマスクの作業領域
        Case {
            name: "jpeg-blur-unsharp-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 1536,
                        h: 1024,
                        seed: 9,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || {
                let mut g =
                    single_node_graph("filter.gaussian_blur", 1, json!({ "radius": 100.0 }))
                        .unwrap();
                g.push_linear(
                    "filter.unsharp_mask",
                    1,
                    json!({ "amount": 120.0, "radius": 100.0, "threshold": 0 }),
                    0,
                )
                .unwrap();
                g
            },
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
        // M19 段 4：任意の角度の回転（Lanczos3・広げる。出力タイルごとの線形窓バッファ）
        Case {
            name: "jpeg-rotate-lanczos3-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 1536,
                        h: 1024,
                        seed: 12,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || {
                single_node_graph(
                    "image.rotate",
                    1,
                    json!({ "angle": 17.5, "canvas": "expand", "filter": "lanczos3" }),
                )
                .unwrap()
            },
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
        // M20 段 4：幅優先順に並んだ多レイヤー疎合成（DFS 正規化＋疎な image.blank 0 B 見積もりの常時スモーク）
        Case {
            name: "jpeg-multilayer-bfs-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 1024,
                        h: 768,
                        seed: 20,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || multilayer_graph(1024, 768, 5, true, false, 0.25),
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
        // M23 段 7：柔らかいブラシ・角度グラデーション（ブルーノイズディザ＋512 KiB LUT 閾値確認）・ぼかしブラシの常時スモーク
        Case {
            name: "jpeg-soft-brush-gradient-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 512,
                        h: 384,
                        seed: 23,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || m23_soft_and_gradient_graph(512, 384),
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
        // M23 段 7：動的深さ V-cycle Poisson 修復ブラシの作業領域（bbox_area * 64）常時スモーク
        Case {
            name: "jpeg-heal-poisson-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 512,
                        h: 384,
                        seed: 24,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || m23_heal_graph(512, 384, 96, 120, 90, 200, 150, None),
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
        // M24 段 7：変形 4 操作（遠近の補正→自由変形 expand→ワープ 8×8→ゆがみ多ストローク）の常時スモーク
        Case {
            name: "jpeg-transform-warp-liquify-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 512,
                        h: 384,
                        seed: 25,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || m24_transform_small_ci_graph(512, 384),
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
        // M25 段 7：図形（大判グラデ＋outside ストローク＋16 頂点ベジェ破線）＋4 種同時レイヤー効果の常時スモーク
        Case {
            name: "jpeg-text-shape-effects-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 512,
                        h: 384,
                        seed: 26,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || m25_text_shapes_small_ci_graph(512, 384),
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
        // M26 段 5：非破壊背景削除（image.blank 透明下地＋マスク＋ブラシ修正＋整え＋被写体カーブ）の常時スモーク
        Case {
            name: "jpeg-ml-subject-mask-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 512,
                        h: 384,
                        seed: 27,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || m26_ml_subject_small_ci_graph(512, 384),
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
    ]
}

/// M20 段 4 用の多レイヤー疎合成文書を作る（背景 1＋疎レイヤー `sparse_layers`［各層 ~6〜8% 非ゼロタイル、
/// 中間層 1 つは小オーバーレイ＋ぼかし、最上層は疎マスク付き］＋調整レイヤー `sparse_layers - 1`）。
/// `sparse_layers == 5` が §20.8 の 10 レイヤー基準構成、`10` が 20 レイヤー構成。
pub(super) fn multilayer_graph(
    w: u32,
    h: u32,
    sparse_layers: usize,
    breadth_first: bool,
    rgba_spine: bool,
    top_ev: f64,
) -> Graph {
    use kura_engine::doc::{Node, NodeId, PortRef};
    use kura_engine::geom::IPoint;
    use kura_engine::paint::{Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool};

    let mut g = Graph::new_single();
    fn push_node(
        g: &mut Graph,
        op: &str,
        params: serde_json::Value,
        inputs: Vec<PortRef>,
        seed: u64,
    ) -> NodeId {
        let id = NodeId(g.next_id);
        g.next_id += 1;
        g.nodes.push(Node {
            id,
            op: op.into(),
            v: 1,
            params,
            inputs,
            seed,
            enabled: true,
            meta: None,
        });
        id
    }
    let stroke = |pts: &[(i64, i64)], size: u8, rgba: [u8; 4]| PaintAction::Stroke {
        tool: Tool::Pen,
        color: Some(PaintColor::Rgba(rgba)),
        blend: Blend::Replace,
        brush: Brush {
            shape: BrushShape::Square,
            size,
        },
        pixel_perfect: false,
        frame: 0,
        points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
    };

    let mut spine = PortRef::Input { id: InputId(0) };
    if rgba_spine {
        let conv = push_node(
            &mut g,
            "image.convert",
            json!({ "format": "rgba8", "colors": 256, "dither": "none", "matte": [255, 255, 255] }),
            vec![spine],
            1,
        );
        spine = PortRef::Node { id: conv };
    }

    // 各疎レイヤーの (top_node, mask_node, offset) を作る
    let mut branches: Vec<(NodeId, Option<NodeId>, (i64, i64))> = Vec::with_capacity(sparse_layers);
    let build_branch = |g: &mut Graph, i: usize| -> (NodeId, Option<NodeId>, (i64, i64)) {
        let seed_base = (i as u64 + 1) * 100;
        if i == 2 {
            // 固定素材オーバーレイ相当（面積 ~4% の小画像＋ぼかし）
            let ow = (w / 5).max(16);
            let oh = (h / 5).max(16);
            let blk = push_node(
                g,
                "image.blank",
                json!({ "width": ow, "height": oh, "format": "rgba8", "color": [220, 180, 90, 200] }),
                vec![],
                seed_base + 1,
            );
            let blurred = push_node(
                g,
                "filter.gaussian_blur",
                json!({ "radius": 12.0 }),
                vec![PortRef::Node { id: blk }],
                seed_base + 2,
            );
            return (blurred, None, (i64::from(w / 3), i64::from(h / 3)));
        }
        // 疎な画素レイヤー（全ゼロ image.blank → ~6〜8% タイルを塗るストローク）
        let blk = push_node(
            g,
            "image.blank",
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            seed_base + 1,
        );
        let y0 = ((i as i64 * 7 + 1) * i64::from(h) / ((sparse_layers as i64) * 8 + 2))
            .clamp(16, i64::from(h).saturating_sub(64));
        let x1 = (i64::from(w) * 3 / 4).max(32);
        let painted = push_node(
            g,
            "paint.actions",
            json!({ "actions": [
                stroke(&[(32, y0), (x1, y0 + 24)], 24, [235, 90, 50, 230]),
                stroke(&[(x1 / 2, y0), (x1 / 2 + 240, y0 + 360)], 24, [60, 170, 235, 220]),
            ] }),
            vec![PortRef::Node { id: blk }],
            seed_base + 2,
        );
        let top = if i + 1 == sparse_layers {
            push_node(
                g,
                "adjust.exposure",
                json!({ "ev": top_ev }),
                vec![PortRef::Node { id: painted }],
                seed_base + 3,
            )
        } else {
            painted
        };
        let mask = if i + 1 == sparse_layers {
            let mblk = push_node(
                g,
                "image.blank",
                json!({ "width": w, "height": h, "format": "gray8", "color": [0, 0, 0, 255] }),
                vec![],
                seed_base + 4,
            );
            let mp = push_node(
                g,
                "paint.actions",
                json!({ "actions": [stroke(&[(32, y0), (x1, y0 + 40)], 32, [220, 220, 220, 255])] }),
                vec![PortRef::Node { id: mblk }],
                seed_base + 5,
            );
            Some(mp)
        } else {
            None
        };
        (top, mask, (0, 0))
    };

    let push_adj = |g: &mut Graph, spine: PortRef, i: usize| -> PortRef {
        let seed = (i as u64 + 1) * 100 + 50;
        let adj = match i % 4 {
            0 => push_node(
                g,
                "adjust.exposure",
                json!({ "ev": 0.2 }),
                vec![spine],
                seed,
            ),
            1 => push_node(
                g,
                "adjust.tone",
                json!({ "contrast": 10.0, "highlights": -10.0, "shadows": 12.0 }),
                vec![spine],
                seed,
            ),
            2 => push_node(
                g,
                "adjust.hsl",
                json!({ "mode": "adjust", "saturation": 8.0 }),
                vec![spine],
                seed,
            ),
            _ => push_node(
                g,
                "adjust.vibrance",
                json!({ "vibrance": 12.0 }),
                vec![spine],
                seed,
            ),
        };
        PortRef::Node { id: adj }
    };

    if breadth_first {
        // 幅優先順：全枝を先に投入してから合流＋調整を並べる（DFS 正規化の検証）
        for i in 0..sparse_layers {
            branches.push(build_branch(&mut g, i));
        }
        for (i, (top, mask, (ox, oy))) in branches.into_iter().enumerate() {
            let mut ins = vec![spine, PortRef::Node { id: top }];
            if let Some(m) = mask {
                ins.push(PortRef::Node { id: m });
            }
            let blend = push_node(
                &mut g,
                "layer.blend",
                json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": ox, "y": oy } }),
                ins,
                (i as u64 + 1) * 100 + 40,
            );
            spine = PortRef::Node { id: blend };
            if i + 1 < sparse_layers {
                spine = push_adj(&mut g, spine, i);
            }
        }
    } else {
        for i in 0..sparse_layers {
            let (top, mask, (ox, oy)) = build_branch(&mut g, i);
            let mut ins = vec![spine, PortRef::Node { id: top }];
            if let Some(m) = mask {
                ins.push(PortRef::Node { id: m });
            }
            let blend = push_node(
                &mut g,
                "layer.blend",
                json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": ox, "y": oy } }),
                ins,
                (i as u64 + 1) * 100 + 40,
            );
            spine = PortRef::Node { id: blend };
            if i + 1 < sparse_layers {
                spine = push_adj(&mut g, spine, i);
            }
        }
    }
    g.outputs[0].from = spine;
    g
}

/// 重い画像のケース（M20 段 4：24MP 10 レイヤー・20 レイヤー多レイヤー疎合成。`--release --ignored` で回す）。
pub(super) fn heavy_multilayer_cases() -> Vec<Case> {
    vec![
        Case {
            name: "jpeg-24mp-10layer-sparse-jpeg",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 6000,
                        h: 4000,
                        seed: 21,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || multilayer_graph(6000, 4000, 5, false, false, 0.25),
            format_out: "jpeg",
            opts: || json!({ "quality": 90 }),
        },
        Case {
            name: "jpeg-24mp-10layer-rgba-bfs-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 6000,
                        h: 4000,
                        seed: 22,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || multilayer_graph(6000, 4000, 5, true, true, 0.25),
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
        Case {
            name: "jpeg-24mp-20layer-sparse-jpeg",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 6000,
                        h: 4000,
                        seed: 23,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || multilayer_graph(6000, 4000, 10, true, false, 0.25),
            format_out: "jpeg",
            opts: || json!({ "quality": 90 }),
        },
    ]
}

/// 重い画像のケース（M19 段 3：24MP の最大半径 σ=250 ぼかし。`--release --ignored` で回す）。
pub(super) fn heavy_image_cases() -> Vec<Case> {
    vec![
        Case {
            name: "jpeg-24mp-blur250-jpeg",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 6000,
                        h: 4000,
                        seed: 10,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || {
                single_node_graph("filter.gaussian_blur", 1, json!({ "radius": 250.0 })).unwrap()
            },
            format_out: "jpeg",
            opts: || json!({ "quality": 90 }),
        },
        Case {
            name: "jpeg-24mp-rgba-blur250-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 6000,
                        h: 4000,
                        seed: 11,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || {
                let mut g = single_node_graph(
                    "image.convert",
                    1,
                    json!({ "format": "rgba8", "colors": 256, "dither": "none", "matte": [255, 255, 255] }),
                )
                .unwrap();
                g.push_linear("filter.gaussian_blur", 1, json!({ "radius": 250.0 }), 0)
                    .unwrap();
                g
            },
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
        Case {
            name: "jpeg-24mp-m19-chain-auto-jpeg",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 6000,
                        h: 4000,
                        seed: 15,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || {
                let mut g = Graph::new_single();
                for (op, params) in [
                    (
                        "adjust.auto_levels",
                        json!({ "clip": 0.5, "perChannel": false }),
                    ),
                    ("adjust.exposure", json!({ "ev": 0.35 })),
                    (
                        "adjust.tone",
                        json!({ "contrast": 12.0, "highlights": -15.0, "shadows": 20.0 }),
                    ),
                    (
                        "adjust.curves",
                        json!({ "master": [[0.0, 0.0], [0.25, 0.21], [0.75, 0.80], [1.0, 1.0]] }),
                    ),
                    (
                        "adjust.hsl",
                        json!({ "mode": "adjust", "saturation": 10.0 }),
                    ),
                    ("adjust.vibrance", json!({ "vibrance": 15.0 })),
                    (
                        "filter.vignette",
                        json!({ "amount": -20.0, "midpoint": 50.0, "roundness": 0.0, "feather": 50.0 }),
                    ),
                ] {
                    g.push_linear(op, 1, params, 0).unwrap();
                }
                g
            },
            format_out: "jpeg",
            opts: || json!({ "quality": 90 }),
        },
    ]
}

/// 重い画像のケース（M19 段 4：24MP の任意角度 Lanczos3 回転。`--release --ignored` で回す）。
pub(super) fn heavy_rotate_cases() -> Vec<Case> {
    vec![
        Case {
            name: "jpeg-24mp-rotate-crop-jpeg",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 6000,
                        h: 4000,
                        seed: 13,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || {
                single_node_graph(
                    "image.rotate",
                    1,
                    json!({ "angle": 15.0, "canvas": "crop", "filter": "lanczos3" }),
                )
                .unwrap()
            },
            format_out: "jpeg",
            opts: || json!({ "quality": 90 }),
        },
        Case {
            name: "jpeg-24mp-rotate-expand-png",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 6000,
                        h: 4000,
                        seed: 14,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || {
                single_node_graph(
                    "image.rotate",
                    1,
                    json!({ "angle": 15.0, "canvas": "expand", "filter": "lanczos3" }),
                )
                .unwrap()
            },
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
    ]
}

/// NFR-17：子プロセスで読む段だけ・読む描く書くの通しを回したピークから基準を引いた量が、それぞれ読む段の見積もり・
/// 見積もりのピーク（段をまたいで残る部分を含む）× 1.25 ＋ 4 MiB 以下。
pub(super) fn peak_stays_within_the_estimate() {
    run_peak_cases(&cases());
}

/// M19 段 3（docs/editing.md §19.4）：24MP の写真に最大半径 σ=250 のガウスぼかし（Rgb8 と Rgba8）を適用する通しの
/// ピークが見積もり × 1.25 ＋ 4 MiB 以下であることを確認する。重いので `--release --ignored` で回す：
/// `cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_blur250_stays_within_the_estimate -- --ignored --nocapture`。
pub(super) fn photo_24mp_blur250_stays_within_the_estimate() {
    run_peak_cases(&heavy_image_cases());
}

/// M19 段 4（docs/editing.md §19.5）：24MP の写真に任意角度の Lanczos3 回転（`crop` / `expand`）を適用する通しの
/// ピークが見積もり × 1.25 ＋ 4 MiB 以下であることを確認する。重いので `--release --ignored` で回す：
/// `cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_rotate_stays_within_the_estimate -- --ignored --nocapture`。
pub(super) fn photo_24mp_rotate_stays_within_the_estimate() {
    run_peak_cases(&heavy_rotate_cases());
}

/// M20 段 4（docs/editing.md §20.4・§20.8）：24MP 10 レイヤー（疎＋調整、RGBA8 幅優先含む）・20 レイヤーの
/// 通しのピークが見積もり × 1.25 ＋ 4 MiB 以下であることを確認する。重いので `--release --ignored` で回す：
/// `cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_multilayer_stays_within_the_estimate -- --ignored --nocapture`。
pub(super) fn photo_24mp_multilayer_stays_within_the_estimate() {
    run_peak_cases(&heavy_multilayer_cases());
}
