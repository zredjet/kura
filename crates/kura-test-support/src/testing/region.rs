//! 範囲と変わった範囲のテスト・ファズの補助（段 10。E18・E31）：ランダムなチェーンと編集、範囲の外を壊した値、範囲だけを
//! 有効にした値、前後の値の差が範囲に入るかの照合、範囲の描画と全体の描画の照合。
//!
//! テスト用の補助だが本番のビルドにも入る（`pub mod testing`）ので、ここでも panic しない。

use std::collections::BTreeMap;
use std::sync::Arc;

use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::Rng;
use serde_json::json;

use kura_engine::doc::{Dither, Graph, InputId, Node, NodeId, PortRef, QUANTIZE_VERSION, Quantize};
use kura_engine::error::EngineError;
use kura_engine::geom::{ANCHOR_NAMES, Anchor, IPoint, IRect, Length, Ratio};
use kura_engine::monitor::NoMonitor;
use kura_engine::paint::{Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool};
use kura_engine::render::Engine;
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache};
use kura_engine::render::region::{Area, Rects, Tiles, frames_of, map_rasters_region, tiles_in};
use kura_engine::shape::{Fullness, Shape};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Audio, PixelFormat, Raster, TILE, Value};

/// `0..n` の一様な乱数（n が 0 なら 0）。
pub fn below(r: &mut ChaCha8Rng, n: u64) -> u64 {
    ((u128::from(r.next_u64()) * u128::from(n.max(1))) >> 64) as u64
}

/// チェーンの入力の作り方：画像（いろいろな形式・タイルの境をまたぐ大きさ）・フレームの列・トリムしたフレームの列・シート・音声。
pub fn random_input(r: &mut ChaCha8Rng) -> InputGen {
    let fmt = PixelFormat::ALL[below(r, PixelFormat::ALL.len() as u64) as usize];
    let sizes = [1u32, 7, 64, 255, 256, 257, 300, 520];
    let w = sizes[below(r, sizes.len() as u64) as usize];
    let h = sizes[below(r, sizes.len() as u64) as usize].min(300);
    match below(r, 8) {
        0..=3 => InputGen::Noise {
            w,
            h,
            fmt,
            seed: r.next_u64(),
        },
        4 => InputGen::NoiseFrames {
            w: w.min(40),
            h: h.min(40),
            fmt,
            count: 1 + below(r, 3) as u32,
            seed: r.next_u64(),
        },
        5 => InputGen::TrimmedFrames {
            w: 4 + w.min(36),
            h: 4 + h.min(36),
            fmt,
            count: 1 + below(r, 3) as u32,
            seed: r.next_u64(),
        },
        6 => InputGen::Sheet {
            cols: 1 + below(r, 4) as u32,
            rows: 1 + below(r, 3) as u32,
            cell: 4 + below(r, 20) as u32,
        },
        _ => InputGen::AudioNoise {
            rate: [8_000u32, 22_050, 44_100][below(r, 3) as usize],
            channels: 1 + below(r, 2) as u16,
            frames: 1 + below(r, 6_000),
            seed: r.next_u64(),
        },
    }
}

/// 画像の形の (幅, 高さ, 形式, フレームの数)。音声は None。
fn image_dims(shape: &Shape) -> Option<(u64, u64, PixelFormat, u64)> {
    match *shape {
        Shape::Image { w, h, fmt } => Some((w.max(), h.max(), fmt, 1)),
        Shape::Frames {
            w, h, fmt, count, ..
        } => Some((w.max(), h.max(), fmt, count.max())),
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => None,
    }
}

fn color(r: &mut ChaCha8Rng) -> [u8; 4] {
    let a = if below(r, 2) == 0 {
        255
    } else {
        below(r, 256) as u8
    };
    [
        r.next_u32() as u8,
        r.next_u32() as u8,
        r.next_u32() as u8,
        a,
    ]
}

/// ランダムなストローク（フレーム `frames` 枚のどれか。色は形式に合わせる）。
pub fn random_stroke(
    r: &mut ChaCha8Rng,
    w: u64,
    h: u64,
    fmt: PixelFormat,
    frames: u64,
) -> PaintAction {
    let span = |r: &mut ChaCha8Rng, n: u64| below(r, n + 20) as i64 - 10;
    let points: Vec<IPoint> = (0..1 + below(r, 4))
        .map(|_| IPoint {
            x: span(r, w),
            y: span(r, h),
        })
        .collect();
    let indexed = fmt == PixelFormat::Indexed8;
    let alpha = fmt.has_alpha() || indexed;
    let eraser = alpha && below(r, 5) == 0;
    let (tool, color, blend) = if eraser {
        (Tool::Eraser, None, Blend::Replace)
    } else if indexed {
        (
            Tool::Pen,
            Some(PaintColor::Index(below(r, 4) as u8)),
            Blend::Replace,
        )
    } else {
        let c = color(r);
        let gray = matches!(
            fmt,
            PixelFormat::Gray8 | PixelFormat::GrayA8 | PixelFormat::Gray16 | PixelFormat::GrayA16
        );
        let c = if gray { [c[0], c[0], c[0], c[3]] } else { c };
        let (c, blend) = if below(r, 3) == 0 {
            (c, Blend::Over)
        } else if fmt.has_alpha() {
            (c, Blend::Replace)
        } else {
            ([c[0], c[1], c[2], 255], Blend::Replace)
        };
        (Tool::Pen, Some(PaintColor::Rgba(c)), blend)
    };
    PaintAction::Stroke {
        tool,
        color,
        blend,
        brush: Brush {
            shape: if below(r, 2) == 0 {
                BrushShape::Square
            } else {
                BrushShape::Circle
            },
            size: 1 + below(r, 9) as u8,
        },
        pixel_perfect: below(r, 3) == 0,
        frame: below(r, frames.max(1)) as u32,
        points: PointList(points),
    }
}

/// ランダムな塗りつぶし（全体に依る動作）。
fn random_fill(r: &mut ChaCha8Rng, w: u64, h: u64, fmt: PixelFormat, frames: u64) -> PaintAction {
    let color = if fmt == PixelFormat::Indexed8 {
        PaintColor::Index(below(r, 4) as u8)
    } else if fmt.has_alpha() {
        PaintColor::Rgba(color(r))
    } else {
        let c = color(r);
        let gray = matches!(fmt, PixelFormat::Gray8 | PixelFormat::Gray16);
        PaintColor::Rgba(if gray {
            [c[0], c[0], c[0], 255]
        } else {
            [c[0], c[1], c[2], 255]
        })
    };
    PaintAction::Fill {
        at: IPoint {
            x: below(r, w.max(1)) as i64,
            y: below(r, h.max(1)) as i64,
        },
        color,
        tolerance: 0,
        connectivity: kura_engine::paint::Connectivity::Four,
        contiguous: below(r, 2) == 0,
        frame: below(r, frames.max(1)) as u32,
    }
}

/// 形 `shape` の値に適用するランダムな操作 1 つ（操作 ID と引数）。`global` なら全体に依る操作（trim・Indexed8 への convert・
/// 塗りつぶし・正規化）もときどき選ぶ。
pub fn random_op(
    r: &mut ChaCha8Rng,
    shape: &Shape,
    global: bool,
) -> (&'static str, serde_json::Value) {
    let Some((w, h, fmt, frames)) = image_dims(shape) else {
        let frames = match shape {
            Shape::Audio { frames, .. } => frames.max(),
            _ => 0,
        };
        return match below(r, if global { 8 } else { 7 }) {
            0 => (
                "audio.gain",
                json!({ "db": below(r, 200) as f64 / 10.0 - 10.0 }),
            ),
            1 => {
                let start = below(r, frames / 2 + 1);
                ("audio.trim", json!({ "start": start, "end": null }))
            }
            2 | 3 => (
                "audio.fade",
                json!({ "fadeIn": below(r, frames / 2 + 1), "fadeOut": below(r, frames / 2 + 1), "curve": if below(r, 2) == 0 { "linear" } else { "equalPower" } }),
            ),
            4 => ("audio.mono", json!({})),
            5 => {
                let a = below(r, frames.max(2) - 1);
                (
                    "audio.set_loop",
                    json!({ "loop": { "start": a, "end": a + 1 + below(r, frames.max(2) - a - 1) } }),
                )
            }
            6 => {
                let rate = [8_000u32, 11_025, 16_000, 44_100][below(r, 4) as usize];
                ("audio.resample", json!({ "rate": rate }))
            }
            _ => (
                "audio.normalize",
                json!({ "target": -20.0, "peakLimit": null }),
            ),
        };
    };
    let is_image = matches!(shape, Shape::Image { .. });
    let full_frames = matches!(
        shape,
        Shape::Image { .. }
            | Shape::Frames {
                full: Fullness::Full,
                ..
            }
    );
    let rect = |r: &mut ChaCha8Rng| {
        let x = below(r, w) as i64;
        let y = below(r, h) as i64;
        let rw = 1 + below(r, w - x as u64) as u32;
        let rh = 1 + below(r, h - y as u64) as u32;
        IRect::new(x, y, rw, rh)
    };
    loop {
        let pick = below(r, 16);
        match pick {
            0 if full_frames => {
                return ("image.crop", json!({ "rect": rect(r) }));
            }
            1 if full_frames => {
                let axis = if below(r, 2) == 0 {
                    "horizontal"
                } else {
                    "vertical"
                };
                return ("image.flip", json!({ "axis": axis }));
            }
            2 if full_frames => {
                let turn = ["cw", "ccw", "half"][below(r, 3) as usize];
                return ("image.rotate90", json!({ "turn": turn }));
            }
            3 if full_frames => {
                let x = below(r, 60) as i64 - 30;
                let y = below(r, 60) as i64 - 30;
                let rw = 1 + below(r, w + 40) as u32;
                let rh = 1 + below(r, h + 40) as u32;
                let fill = if below(r, 2) == 0 {
                    serde_json::Value::Null
                } else {
                    json!(color(r))
                };
                return (
                    "image.canvas",
                    json!({ "rect": IRect::new(x, y, rw, rh), "fill": fill }),
                );
            }
            4 if full_frames => {
                let len = |r: &mut ChaCha8Rng, n: u64| match below(r, 4) {
                    0 => Length::Auto,
                    1 => Length::Scale(Ratio {
                        num: 1 + below(r, 3) as u32,
                        den: 1 + below(r, 3) as u32,
                    }),
                    _ => Length::Px(1 + below(r, n * 2) as u32),
                };
                let mut width = len(r, w);
                let height = len(r, h);
                if width == Length::Auto && height == Length::Auto {
                    width = Length::Px(1 + below(r, w * 2) as u32);
                }
                let filter = ["nearest", "box", "bilinear", "lanczos3"][below(r, 4) as usize];
                return (
                    "image.resize",
                    json!({ "width": width, "height": height, "filter": filter }),
                );
            }
            5 | 6 => {
                let formats = [
                    "gray8", "grayA8", "rgb8", "rgba8", "gray16", "grayA16", "rgb16", "rgba16",
                ];
                let indexed = global && below(r, 4) == 0;
                let format = if indexed {
                    "indexed8"
                } else {
                    formats[below(r, formats.len() as u64) as usize]
                };
                let dither = ["none", "ordered", "errorDiffusion"][below(r, 3) as usize];
                let matte = [r.next_u32() as u8, 7, 9];
                return (
                    "image.convert",
                    json!({ "format": format, "colors": 2 + below(r, 30), "dither": dither, "matte": matte }),
                );
            }
            7 if fmt == PixelFormat::Indexed8 => {
                let entries: Vec<serde_json::Value> = (0..1 + below(r, 2))
                    .map(|i| json!({ "index": i as u8, "color": color(r) }))
                    .collect();
                return ("palette.replace", json!({ "entries": entries }));
            }
            8 => {
                let cw = 1 + below(r, w) as u32;
                let ch = 1 + below(r, h) as u32;
                return (
                    "meta.set_grid",
                    json!({ "grid": { "cellW": cw, "cellH": ch, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 } }),
                );
            }
            9 => {
                return (
                    "meta.set_pivot",
                    json!({ "pivot": { "x": below(r, w + 1), "y": below(r, h + 1) } }),
                );
            }
            10 | 11 => {
                let mut actions: Vec<PaintAction> = (0..1 + below(r, 3))
                    .map(|_| random_stroke(r, w, h, fmt, frames))
                    .collect();
                if global && below(r, 4) == 0 {
                    actions.push(random_fill(r, w, h, fmt, frames));
                }
                return ("paint.actions", json!({ "actions": actions }));
            }
            12 if global && is_image => {
                return (
                    "image.trim_alpha",
                    json!({ "threshold": below(r, 20), "mode": "union" }),
                );
            }
            // 余白：足す・削る（各辺は長さの半分未満なので 1 以上が残る）・比
            13 if full_frames => {
                let side = |r: &mut ChaCha8Rng, n: u64| match below(r, 5) {
                    0 => json!({ "scale": { "num": below(r, 3), "den": 1 + below(r, 4) } }),
                    1 => json!({ "px": -(below(r, (n.max(1) - 1) / 2 + 1) as i64) }),
                    _ => json!({ "px": below(r, 40) }),
                };
                let (top, right) = (side(r, h), side(r, w));
                let (bottom, left) = (side(r, h), side(r, w));
                let fill = if below(r, 2) == 0 {
                    serde_json::Value::Null
                } else {
                    json!(color(r))
                };
                return (
                    "image.pad",
                    json!({ "top": top, "right": right, "bottom": bottom, "left": left, "fill": fill }),
                );
            }
            // 大きさと 9 点（2 倍くらいまで）。切ってよいかは半々（切れる大きさで拒否されれば選び直す）
            14 if full_frames => {
                let len = |r: &mut ChaCha8Rng, n: u64| match below(r, 7) {
                    0 => json!({ "px": 1 + below(r, n + 40) }),
                    1 => json!({ "scale": { "num": 1 + below(r, 2), "den": 1 + below(r, 3) } }),
                    2 => json!("keep"),
                    3 => json!({ "multipleOf": 1 + below(r, 32) }),
                    4 => json!("pow2"),
                    5 => json!("longest"),
                    _ => json!({ "px": n + below(r, 30) }),
                };
                let (width, height) = (len(r, w), len(r, h));
                let anchor = ANCHOR_NAMES[below(r, ANCHOR_NAMES.len() as u64) as usize];
                let fill = if below(r, 2) == 0 {
                    serde_json::Value::Null
                } else {
                    json!(color(r))
                };
                return (
                    "image.fit_canvas",
                    json!({ "width": width, "height": height, "anchor": anchor, "fill": fill, "allowCrop": below(r, 2) == 0 }),
                );
            }
            // 9 点のピボット（画像の中に収まるずれ）
            15 => {
                let i = below(r, Anchor::ALL.len() as u64) as usize;
                let (ax, ay) = Anchor::ALL[i].factors();
                let base = |n: u64, a: i64| (n as i64).saturating_mul(a) / 2;
                let x = below(r, w + 1) as i64 - base(w, ax);
                let y = below(r, h + 1) as i64 - base(h, ay);
                return (
                    "meta.anchor_pivot",
                    json!({ "anchor": ANCHOR_NAMES[i], "offset": { "x": x, "y": y } }),
                );
            }
            _ => continue,
        }
    }
}

/// ランダムなチェーン：形 `shape` の入力に、compile が通る操作を `len` 個まで線形につなぐ（通らない操作は 16 回まで選び直す）。
/// 音声の入力では、ときどき出力に量子化（8・16・24 ビット、TPDF・ディザなし）を付ける。
pub fn random_chain(
    engine: &Engine,
    r: &mut ChaCha8Rng,
    shape: &Shape,
    len: usize,
    global: bool,
) -> Graph {
    let mut g = Graph::new_single();
    let shapes = BTreeMap::from([(InputId(0), *shape)]);
    for _ in 0..len {
        for _ in 0..16 {
            let now = engine
                .compile(&g, &shapes)
                .ok()
                .and_then(|p| p.output_shapes().first().map(|o| o.1))
                .unwrap_or(*shape);
            let (op, params) = random_op(r, &now, global);
            let mut next = g.clone();
            if next.push_linear(op, 1, params, r.next_u64()).is_err() {
                continue;
            }
            if engine.compile(&next, &shapes).is_ok() {
                g = next;
                break;
            }
        }
    }
    // 量子化の選びは、ノードのシードから作った別の乱数で引く（`r` の並びを変えず、ほかのテストの文書を変えない）
    let mut q = kura_engine::determinism::rng(
        g.nodes
            .iter()
            .fold(len as u64, |a, n| a.rotate_left(7) ^ n.seed),
    );
    if matches!(shape, Shape::Audio { .. })
        && below(&mut q, 3) == 0
        && let Some(out) = g.outputs.first_mut()
    {
        out.quantize = Some(Quantize {
            v: QUANTIZE_VERSION,
            bits: [8u16, 16, 24][below(&mut q, 3) as usize],
            dither: if below(&mut q, 2) == 0 {
                Dither::Tpdf
            } else {
                Dither::None
            },
            seed: q.next_u64(),
        });
    }
    g
}

/// ランダムな編集の種類（テストで、どれも起きたかを数える）。前の 7 つはノード 1 つの引数・追記・有効の切り替え、
/// `fill` は canvas・pad・fit_canvas の fill だけの変更、`seed` はシードだけの変更、後ろの 4 つは構造の編集操作（置き換え・消す・
/// 動かす・足す）。
pub const EDIT_KINDS: &[&str] = &[
    "params", "append", "middle", "toggle", "fade", "loop", "meta", "fill", "seed", "replace",
    "remove", "move", "add",
];

/// [`random_step`] の編集操作の種類（[`EDIT_KINDS`] と、2〜3 操作をまとめた `multi`）。
pub const STEP_KINDS: &[&str] = &[
    "params", "append", "middle", "toggle", "fade", "loop", "meta", "fill", "seed", "replace",
    "remove", "move", "add", "multi",
];

/// ランダムな編集：ノード 1 つの引数の引き直し・描画への追記・途中の動作の差し替え・有効の切り替え・フェードの長さ・
/// ループ点・メタデータ・canvas の fill だけ・シードだけの変更と、線形の列の構造の編集操作（別の操作への置き換え・消す・動かす・
/// 足す。つなぎは並びの順に変換する）。compile が通るものを返す（16 回試して通らなければ None）。返すのは (編集した文書, 種類)。
pub fn random_edit(
    engine: &Engine,
    r: &mut ChaCha8Rng,
    g: &Graph,
    input: &Shape,
) -> Option<(Graph, &'static str)> {
    let shapes = BTreeMap::from([(InputId(0), *input)]);
    let plan = engine.compile(g, &shapes).ok()?;
    // 位置 k（ノード k の前）の値の形
    let shape_at = |k: usize| match k.checked_sub(1).and_then(|p| g.nodes.get(p)) {
        Some(n) => plan.node_shape(n.id),
        None => Some(*input),
    };
    let len = g.nodes.len();
    // 構造の編集操作は 5 回に 1 回（空の列には足すだけ）。ほかはノード 1 つの編集操作（引数・追記・有効の切り替えなどの 7 つ。fill だけ・
    // シードだけは、引数・有効の切り替えの編集操作の一部として引く）。どちらにするかは先に決め、通らなければ同じ側で選び直す
    let structural = len == 0 || below(r, 5) == 0;
    for _ in 0..16 {
        let pick = match (len, structural) {
            (0, _) => 12,
            (_, true) => 9 + below(r, 4),
            (_, false) => below(r, 7),
        };
        let i = below(r, len.max(1) as u64) as usize;
        let mut next = g.clone();
        let kind;
        if pick >= 9 {
            match pick {
                9 => {
                    kind = "replace";
                    let node = next.nodes.get_mut(i)?;
                    let (op, params) = random_op(r, &shape_at(i)?, true);
                    if op == node.op {
                        continue;
                    }
                    (node.op, node.v, node.params) = (op.to_string(), 1, params);
                }
                10 => {
                    kind = "remove";
                    next.nodes.remove(i);
                }
                11 if len >= 2 => {
                    kind = "move";
                    let mut to = below(r, len as u64 - 1) as usize;
                    if to >= i {
                        to += 1;
                    }
                    let n = next.nodes.remove(i);
                    next.nodes.insert(to, n);
                }
                12 => {
                    kind = "add";
                    let at = below(r, len as u64 + 1) as usize;
                    let (op, params) = random_op(r, &shape_at(at)?, true);
                    let id = kura_engine::doc::NodeId(next.next_id);
                    next.next_id = next.next_id.checked_add(1)?;
                    next.nodes.insert(
                        at,
                        kura_engine::doc::Node {
                            id,
                            op: op.to_string(),
                            v: 1,
                            params,
                            inputs: vec![kura_engine::doc::PortRef::Input { id: InputId(0) }],
                            seed: r.next_u64(),
                            enabled: true,
                            meta: None,
                        },
                    );
                }
                _ => continue,
            }
            relink(&mut next);
        } else {
            let (Some(node), Some(slot)) = (g.nodes.get(i), next.nodes.get_mut(i)) else {
                continue;
            };
            let in_shape = shape_at(i)?;
            let (w, h, fmt, frames) =
                image_dims(&in_shape).unwrap_or((1, 1, PixelFormat::Rgba8, 1));
            match pick {
                0 if matches!(
                    node.op.as_str(),
                    "image.canvas" | "image.pad" | "image.fit_canvas"
                ) && below(r, 2) == 0 =>
                {
                    // fill だけを変える（持ち上げた canvas の param_change は、フレームの列の全フレームに広げる。pad・fit_canvas も
                    // canvas と同じ）
                    kind = "fill";
                    let mut p = node.params.clone();
                    p["fill"] = if below(r, 3) == 0 {
                        serde_json::Value::Null
                    } else {
                        json!(color(r))
                    };
                    slot.params = p;
                }
                0 => {
                    kind = "params";
                    let (op, params) = random_op(r, &in_shape, true);
                    if op != node.op {
                        continue;
                    }
                    slot.params = params;
                }
                1 | 2 if node.op == "paint.actions" => {
                    let Some(list) = node.params.get("actions").and_then(|a| a.as_array()) else {
                        continue;
                    };
                    let mut list = list.clone();
                    let stroke = serde_json::to_value(random_stroke(r, w, h, fmt, frames)).ok()?;
                    if below(r, 2) == 0 || list.len() < 2 {
                        kind = "append";
                        list.push(stroke);
                    } else {
                        kind = "middle";
                        let k = below(r, list.len() as u64 - 1) as usize;
                        list[k] = stroke;
                    }
                    slot.params = json!({ "actions": list });
                }
                3 if below(r, 3) == 0 => {
                    kind = "seed";
                    slot.seed = r.next_u64();
                }
                3 => {
                    kind = "toggle";
                    slot.enabled = !node.enabled;
                }
                4 if node.op == "audio.fade" => {
                    kind = "fade";
                    let mut p = node.params.clone();
                    let n = match in_shape {
                        Shape::Audio { frames, .. } => frames.max(),
                        _ => continue,
                    };
                    if below(r, 2) == 0 {
                        p["fadeIn"] = json!(below(r, n / 2 + 1));
                    } else {
                        p["fadeOut"] = json!(below(r, n / 2 + 1));
                    }
                    slot.params = p;
                }
                5 if node.op == "audio.set_loop" => {
                    kind = "loop";
                    let n = match in_shape {
                        Shape::Audio { frames, .. } => frames.max(),
                        _ => continue,
                    };
                    let a = below(r, n.max(2) - 1);
                    slot.params = json!({ "loop": { "start": a, "end": a + 1 } });
                }
                6 if node.op.starts_with("meta.") => {
                    kind = "meta";
                    let (op, params) = random_op(r, &in_shape, false);
                    if op != node.op {
                        continue;
                    }
                    slot.params = params;
                }
                _ => continue,
            }
        }
        if engine.compile(&next, &shapes).is_ok() {
            return Some((next, kind));
        }
    }
    None
}

/// ランダムな編集操作：ふつうは [`random_edit`] を 1 回、4 回に 1 回は 2〜3 回まとめて適用する（途中のバージョンをスキップする。1 操作で複数の
/// ノードが変わる。種類は `multi`）。どれも適用できなければ None。
pub fn random_step(
    engine: &Engine,
    r: &mut ChaCha8Rng,
    g: &Graph,
    input: &Shape,
) -> Option<(Graph, &'static str)> {
    if below(r, 4) != 0 {
        return random_edit(engine, r, g, input);
    }
    let mut now = random_edit(engine, r, g, input)?.0;
    for _ in 0..1 + below(r, 2) {
        match random_edit(engine, r, &now, input) {
            Some((next, _)) => now = next,
            None => break,
        }
    }
    Some((now, "multi"))
}

/// テストの次の編集操作：ふつうは [`random_step`]、6 回に 1 回は入力の値だけを替える（`make` のシードを替えた同じ形の値。種類は
/// `input`）。返すのは (文書, 種類, 入力の値)。
pub fn random_step_or_input(
    engine: &Engine,
    r: &mut ChaCha8Rng,
    g: &Graph,
    make: &InputGen,
    input: &Value,
) -> Option<(Graph, &'static str, Value)> {
    if below(r, 6) == 0
        && let Some(other) = reseeded(make, r.next_u64()).and_then(|m| m.generate().ok())
        && other.shape() == input.shape()
    {
        return Some((g.clone(), "input", other));
    }
    let (next, kind) = random_step(engine, r, g, &input.shape())?;
    Some((next, kind, input.clone()))
}

/// 線形の列のつなぎを、並びの順に変換する（ノード k の入力 0 はノード k − 1 の出力、先頭は入力 0。出力 0 は最後のノード）。
fn relink(g: &mut Graph) {
    let mut from = PortRef::Input { id: InputId(0) };
    for n in &mut g.nodes {
        match n.inputs.first_mut() {
            Some(first) => *first = from,
            None => n.inputs.push(from),
        }
        from = PortRef::Node { id: n.id };
    }
    if let Some(out) = g.outputs.first_mut() {
        out.from = from;
    }
}

/// 分岐 DAG へノードを 1 つ足す補助（ID あふれは None）。
fn push_dag_node(
    g: &mut Graph,
    op: &str,
    v: u16,
    params: serde_json::Value,
    inputs: Vec<PortRef>,
    seed: u64,
    enabled: bool,
) -> Option<NodeId> {
    let id = NodeId(g.next_id);
    g.next_id = g.next_id.checked_add(1)?;
    g.nodes.push(Node {
        id,
        op: op.into(),
        v,
        params,
        inputs,
        seed,
        enabled,
        meta: None,
    });
    Some(id)
}

/// `image.blank` の形式名に合う色（全ゼロ透明・黒・ランダム色）。
fn blank_color(r: &mut ChaCha8Rng, fmt: &str, prefer_zero: bool) -> [u8; 4] {
    let is_gray = matches!(fmt, "gray8" | "grayA8" | "gray16" | "grayA16");
    let has_alpha = matches!(fmt, "rgba8" | "rgba16" | "grayA8" | "grayA16");
    if prefer_zero && has_alpha {
        return [0, 0, 0, 0];
    }
    if prefer_zero {
        return [0, 0, 0, 255];
    }
    let c = color(r);
    let a = if has_alpha { c[3] } else { 255 };
    if is_gray {
        [c[0], c[0], c[0], a]
    } else {
        [c[0], c[1], c[2], a]
    }
}

/// DAG の 1 本のブランチに適用できる軽い画像操作 1 つ（`filter.gaussian_blur`・`adjust.*`・`paint.actions`・
/// `image.flip`・`palette.replace`・`global` 時は `image.trim_alpha`・`adjust.auto_levels`・`image.convert`）。
fn random_branch_op(
    r: &mut ChaCha8Rng,
    shape: &Shape,
    global: bool,
) -> Option<(&'static str, serde_json::Value)> {
    let Shape::Image { w, h, fmt } = *shape else {
        return None;
    };
    let (w, h) = (w.max(), h.max());
    let pick = below(r, if global { 10 } else { 7 });
    Some(match pick {
        0 | 1 => (
            "paint.actions",
            json!({ "actions": [random_stroke(r, w, h, fmt, 1)] }),
        ),
        2 => (
            "filter.gaussian_blur",
            json!({ "radius": 1.0 + below(r, 12) as f64 * 0.5 }),
        ),
        3 => (
            "adjust.exposure",
            json!({ "ev": below(r, 20) as f64 * 0.1 - 1.0 }),
        ),
        4 => ("adjust.invert", json!({})),
        5 => (
            "image.flip",
            json!({ "axis": if below(r, 2) == 0 { "horizontal" } else { "vertical" } }),
        ),
        6 if fmt == PixelFormat::Indexed8 => (
            "palette.replace",
            json!({ "entries": [{ "index": 0, "color": color(r) }] }),
        ),
        6 => ("adjust.posterize", json!({ "levels": 3 + below(r, 6) })),
        7 => (
            "adjust.auto_levels",
            json!({ "clip": 0.01, "perChannel": false }),
        ),
        8 => (
            "image.trim_alpha",
            json!({ "threshold": 4, "mode": "union" }),
        ),
        _ => (
            "image.convert",
            json!({ "format": "indexed8", "colors": 8, "dither": "none", "matte": [0, 0, 0] }),
        ),
    })
}

/// ランダムな分岐 DAG（M20 段 2。E18・E31・E64）：
/// 1 枚の画像のメインチェーンに、`image.blank` ブランチ・ダイヤモンド共有ブランチ（メインチェーンから分岐して合流）・任意 `mask` ブランチを持つ
/// `layer.blend` を `layers` 段まで重ねる。画像以外の形は [`random_chain`] に委譲する。
pub fn random_dag(
    engine: &Engine,
    r: &mut ChaCha8Rng,
    shape: &Shape,
    layers: usize,
    global: bool,
) -> Graph {
    if !matches!(shape, Shape::Image { .. }) {
        return random_chain(engine, r, shape, layers.max(1), global);
    }
    let shapes = BTreeMap::from([(InputId(0), *shape)]);
    let mut g = Graph::new_single();
    let mut spine = PortRef::Input { id: InputId(0) };

    let try_push = |g: &mut Graph,
                    op: &str,
                    params: serde_json::Value,
                    inputs: Vec<PortRef>,
                    seed: u64,
                    enabled: bool,
                    update_out: bool|
     -> Option<PortRef> {
        let mut cand = g.clone();
        let id = push_dag_node(&mut cand, op, 1, params, inputs, seed, enabled)?;
        if update_out && let Some(out) = cand.outputs.first_mut() {
            out.from = PortRef::Node { id };
        }
        let plan = engine.compile(&cand, &shapes).ok()?;
        if plan.cost() > 1 << 22 {
            return None;
        }
        *g = cand;
        Some(PortRef::Node { id })
    };

    let shape_of = |g: &Graph, port: PortRef| -> Option<Shape> {
        let plan = engine.compile(g, &shapes).ok()?;
        match port {
            PortRef::Input { id } => shapes.get(&id).copied(),
            PortRef::Node { id } => plan.node_shape(id),
        }
    };

    // メインチェーンに 0〜1 個の初期操作を置く（paint や調整）
    if below(r, 2) == 0
        && let Some((op, params)) = random_branch_op(r, shape, false)
        && let Some(next_spine) =
            try_push(&mut g, op, params, vec![spine], r.next_u64(), true, true)
    {
        spine = next_spine;
    }

    for _ in 0..layers.max(1) {
        let Some(spine_shape) = shape_of(&g, spine) else {
            break;
        };
        let Shape::Image {
            w: bw,
            h: bh,
            fmt: spine_fmt,
        } = spine_shape
        else {
            break;
        };
        let (bw, bh) = (bw.max() as u32, bh.max() as u32);
        let mut cand = g.clone();

        // 任意 mask ブランチ（50%：Gray8 / Gray16。mask.shape / mask.color_range / mask.wand / image.blank 起点＋mask.refine）
        let mut built_mask: Option<PortRef> = None;
        if below(r, 2) == 0 {
            let mfmt = if below(r, 3) == 0 { "gray16" } else { "gray8" };
            let m_pick = below(r, if global { 4 } else { 3 });
            let m_init = match m_pick {
                0 => {
                    let kind = ["empty", "rect", "ellipse"][below(r, 3) as usize];
                    let rx = (below(r, u64::from(bw).max(1)) as i64 - 8) * 256;
                    let ry = (below(r, u64::from(bh).max(1)) as i64 - 8) * 256;
                    let rw = (1 + below(r, u64::from(bw).max(1))) * 256;
                    let rh = (1 + below(r, u64::from(bh).max(1))) * 256;
                    push_dag_node(
                        &mut cand,
                        "mask.shape",
                        1,
                        json!({
                            "kind": kind,
                            "rect": { "x": rx, "y": ry, "w": rw, "h": rh },
                            "antialias": below(r, 2) == 0,
                            "format": mfmt,
                        }),
                        vec![spine],
                        r.next_u64(),
                        true,
                    )
                }
                1 => push_dag_node(
                    &mut cand,
                    "mask.color_range",
                    1,
                    json!({
                        "color": [below(r, 256), below(r, 256), below(r, 256)],
                        "tolerance": below(r, 80),
                        "softness": below(r, 60),
                        "format": mfmt,
                    }),
                    vec![spine],
                    r.next_u64(),
                    true,
                ),
                2 => {
                    let mw = [bw, bw.clamp(1, 180), bw.saturating_add(32)][below(r, 3) as usize];
                    let mh = [bh, bh.clamp(1, 160), bh.saturating_add(24)][below(r, 3) as usize];
                    let mc = match below(r, 3) {
                        0 => [255, 255, 255, 255],
                        1 => [0, 0, 0, 255],
                        _ => [160, 160, 160, 255],
                    };
                    push_dag_node(
                        &mut cand,
                        "image.blank",
                        1,
                        json!({ "width": mw, "height": mh, "format": mfmt, "color": mc }),
                        vec![],
                        r.next_u64(),
                        true,
                    )
                }
                _ => {
                    let tol = if spine_fmt == PixelFormat::Indexed8 {
                        0
                    } else {
                        below(r, 64)
                    };
                    push_dag_node(
                        &mut cand,
                        "mask.wand",
                        1,
                        json!({
                            "at": {
                                "x": below(r, u64::from(bw).max(1)) as i64,
                                "y": below(r, u64::from(bh).max(1)) as i64,
                            },
                            "tolerance": tol,
                            "connectivity": if below(r, 2) == 0 { "four" } else { "eight" },
                            "contiguous": below(r, 2) == 0,
                            "format": mfmt,
                        }),
                        vec![spine],
                        r.next_u64(),
                        true,
                    )
                }
            };
            if let Some(m_id) = m_init {
                let mut m_port = PortRef::Node { id: m_id };
                if below(r, 2) == 0 {
                    let mask_fmt = if mfmt == "gray16" {
                        PixelFormat::Gray16
                    } else {
                        PixelFormat::Gray8
                    };
                    let (op, params) = match below(r, if global { 5 } else { 4 }) {
                        0 => (
                            "paint.actions",
                            json!({ "actions": [random_stroke(r, u64::from(bw), u64::from(bh), mask_fmt, 1)] }),
                        ),
                        1 => (
                            "mask.refine",
                            json!({
                                "morph": below(r, 9) as i32 - 4,
                                "feather": (below(r, 8) as f64) * 0.5,
                                "invert": below(r, 2) == 0,
                            }),
                        ),
                        2 => ("filter.gaussian_blur", json!({ "radius": 3.0 })),
                        3 => ("adjust.invert", json!({})),
                        _ => (
                            "image.trim_alpha",
                            json!({ "threshold": 1, "mode": "union" }),
                        ),
                    };
                    let mut next = cand.clone();
                    if let Some(id) =
                        push_dag_node(&mut next, op, 1, params, vec![m_port], r.next_u64(), true)
                        && engine.compile(&next, &shapes).is_ok()
                    {
                        cand = next;
                        m_port = PortRef::Node { id };
                    }
                }
                built_mask = Some(m_port);
            }
        }

        let opacity = match below(r, 6) {
            0 => 0.0,
            1 => 1.0,
            _ => (15 + below(r, 80)) as f64 / 100.0,
        };
        let enabled = below(r, 7) != 0;
        // マスクがあるときは時折 mask.fill / mask.erase を合流操作として選ぶ（M21 段 2）
        let merge_choice = if built_mask.is_some() { below(r, 5) } else { 0 };
        let merged_id = match (merge_choice, built_mask) {
            (3, Some(m_port)) => push_dag_node(
                &mut cand,
                "mask.fill",
                1,
                json!({
                    "color": color(r),
                    "opacity": opacity,
                    "blend": if below(r, 2) == 0 { "over" } else { "replace" },
                }),
                vec![spine, m_port],
                r.next_u64(),
                enabled,
            ),
            (4, Some(m_port)) => push_dag_node(
                &mut cand,
                "mask.erase",
                1,
                json!({ "opacity": opacity }),
                vec![spine, m_port],
                r.next_u64(),
                enabled,
            ),
            _ => {
                // top ブランチ：35% はメインチェーンから分岐するダイヤモンド、65% は image.blank 起点の独立ブランチ
                let top = if below(r, 100) < 35 {
                    let mut cur = spine;
                    let cur_shape = spine_shape;
                    if let Some((op, params)) = random_branch_op(r, &cur_shape, global)
                        && let Some(id) =
                            push_dag_node(&mut cand, op, 1, params, vec![cur], r.next_u64(), true)
                    {
                        cur = PortRef::Node { id };
                    }
                    cur
                } else {
                    let fmts = ["rgba8", "rgba16", "rgb8", "gray8", "grayA8"];
                    let fmt = fmts[below(r, fmts.len() as u64) as usize];
                    let tw = [bw, bw.clamp(1, 120), 64, 270.min(bw + 40)][below(r, 4) as usize];
                    let th = [bh, bh.clamp(1, 100), 64, 260.min(bh + 40)][below(r, 4) as usize];
                    let prefer_zero = below(r, 2) == 0;
                    let c = blank_color(r, fmt, prefer_zero);
                    let Some(blank_id) = push_dag_node(
                        &mut cand,
                        "image.blank",
                        1,
                        json!({ "width": tw, "height": th, "format": fmt, "color": c }),
                        vec![],
                        r.next_u64(),
                        true,
                    ) else {
                        continue;
                    };
                    let mut cur = PortRef::Node { id: blank_id };
                    // 0〜2 個のブランチ操作（ブラシ塗り・ぼかし・反転など）
                    let steps = below(r, 3);
                    for _ in 0..steps {
                        let Ok(plan) = engine.compile(&cand, &shapes) else {
                            break;
                        };
                        let cur_shape = match cur {
                            PortRef::Node { id } => plan.node_shape(id),
                            PortRef::Input { id } => shapes.get(&id).copied(),
                        };
                        if let Some(cs) = cur_shape
                            && let Some((op, params)) = random_branch_op(r, &cs, global)
                        {
                            let mut next = cand.clone();
                            if let Some(id) = push_dag_node(
                                &mut next,
                                op,
                                1,
                                params,
                                vec![cur],
                                r.next_u64(),
                                true,
                            ) && engine.compile(&next, &shapes).is_ok()
                            {
                                cand = next;
                                cur = PortRef::Node { id };
                            }
                        }
                    }
                    cur
                };
                let mut blend_inputs = vec![spine, top];
                if let Some(m_port) = built_mask {
                    blend_inputs.push(m_port);
                }
                let offset = match below(r, 5) {
                    0 => IPoint { x: 0, y: 0 },
                    1 => IPoint {
                        x: -(below(r, 80) as i64),
                        y: -(below(r, 60) as i64),
                    },
                    2 => IPoint {
                        x: (below(r, u64::from(bw) + 40)) as i64,
                        y: (below(r, u64::from(bh) + 40)) as i64,
                    },
                    3 => IPoint {
                        x: i64::from(bw) + 100,
                        y: i64::from(bh) + 100,
                    },
                    _ => IPoint {
                        x: below(r, u64::from(bw).max(1)) as i64 - 20,
                        y: below(r, u64::from(bh).max(1)) as i64 - 20,
                    },
                };
                let mode = [
                    "normal",
                    "darken",
                    "multiply",
                    "colorBurn",
                    "linearBurn",
                    "lighten",
                    "screen",
                    "colorDodge",
                    "linearDodge",
                    "overlay",
                    "softLight",
                    "hardLight",
                    "difference",
                    "exclusion",
                    "subtract",
                    "divide",
                    "hue",
                    "saturation",
                    "color",
                    "luminosity",
                ][below(r, 20) as usize];
                let composite = ["over", "atop", "mix"][below(r, 3) as usize];
                push_dag_node(
                    &mut cand,
                    "layer.blend",
                    2,
                    json!({ "mode": mode, "composite": composite, "opacity": opacity, "offset": offset }),
                    blend_inputs,
                    r.next_u64(),
                    enabled,
                )
            }
        };
        if let Some(blend_id) = merged_id {
            if let Some(out) = cand.outputs.first_mut() {
                out.from = PortRef::Node { id: blend_id };
            }
            if let Ok(plan) = engine.compile(&cand, &shapes)
                && plan.cost() <= 1 << 22
            {
                g = cand;
                spine = PortRef::Node { id: blend_id };
            }
        }
    }

    g
}

/// 分岐 DAG の 1 操作編集（トポロジを維持したまま `layer.blend` の不透明度・位置・有効化、
/// 各ブランチの `paint.actions` ブラシ追記、`image.blank` の色、単一入力ノードの引数・有効化を変える）。
fn random_dag_edit_once(
    engine: &Engine,
    r: &mut ChaCha8Rng,
    g: &Graph,
    input: &Shape,
) -> Option<(Graph, &'static str)> {
    if g.nodes.is_empty() {
        return None;
    }
    let shapes = BTreeMap::from([(InputId(0), *input)]);
    let plan = engine.compile(g, &shapes).ok()?;
    let port_shape = |port: &PortRef| -> Option<Shape> {
        match port {
            PortRef::Input { id } => shapes.get(id).copied(),
            PortRef::Node { id } => plan.node_shape(*id),
        }
    };
    for _ in 0..24 {
        let i = below(r, g.nodes.len() as u64) as usize;
        let mut next = g.clone();
        let node = next.nodes.get_mut(i)?;
        let kind: &'static str = match node.op.as_str() {
            "layer.blend" => match below(r, 5) {
                0 => {
                    let opacity = match below(r, 5) {
                        0 => 0.0,
                        1 => 1.0,
                        _ => (10 + below(r, 85)) as f64 / 100.0,
                    };
                    node.params["opacity"] = json!(opacity);
                    "blend_opacity"
                }
                1 => {
                    let (bw, bh) = node
                        .inputs
                        .first()
                        .and_then(port_shape)
                        .and_then(|s| image_dims(&s))
                        .map(|(w, h, _, _)| (w, h))
                        .unwrap_or((256, 256));
                    let offset = IPoint {
                        x: below(r, bw + 120) as i64 - 40,
                        y: below(r, bh + 120) as i64 - 40,
                    };
                    node.params["offset"] = json!(offset);
                    "blend_offset"
                }
                2 if node.v >= 2 => {
                    let mode = [
                        "normal",
                        "darken",
                        "multiply",
                        "colorBurn",
                        "linearBurn",
                        "lighten",
                        "screen",
                        "colorDodge",
                        "linearDodge",
                        "overlay",
                        "softLight",
                        "hardLight",
                        "difference",
                        "exclusion",
                        "subtract",
                        "divide",
                        "hue",
                        "saturation",
                        "color",
                        "luminosity",
                    ][below(r, 20) as usize];
                    node.params["mode"] = json!(mode);
                    "blend_mode"
                }
                3 if node.v >= 2 => {
                    let composite = ["over", "atop", "mix"][below(r, 3) as usize];
                    node.params["composite"] = json!(composite);
                    "blend_composite"
                }
                _ => {
                    node.enabled = !node.enabled;
                    "blend_toggle"
                }
            },
            "paint.actions" => {
                let in_shape = node.inputs.first().and_then(port_shape)?;
                let (w, h, fmt, frames) = image_dims(&in_shape)?;
                let mut list = node
                    .params
                    .get("actions")
                    .and_then(|a| a.as_array())
                    .cloned()
                    .unwrap_or_default();
                let stroke = serde_json::to_value(random_stroke(r, w, h, fmt, frames)).ok()?;
                if below(r, 2) == 0 || list.is_empty() {
                    list.push(stroke);
                } else {
                    let k = below(r, list.len() as u64) as usize;
                    list[k] = stroke;
                }
                node.params = json!({ "actions": list });
                "branch_paint"
            }
            "image.blank" => {
                if below(r, 3) == 0 {
                    let nw = [32u32, 50, 120, 200, 300][below(r, 5) as usize];
                    let nh = [32u32, 50, 100, 180, 280][below(r, 5) as usize];
                    node.params["width"] = json!(nw);
                    node.params["height"] = json!(nh);
                    "blank_size"
                } else {
                    let fmt = node
                        .params
                        .get("format")
                        .and_then(|v| v.as_str())
                        .unwrap_or("rgba8");
                    let prefer_zero = below(r, 3) == 0;
                    let c = blank_color(r, fmt, prefer_zero);
                    node.params["color"] = json!(c);
                    "blank_color"
                }
            }
            "mask.fill" => match below(r, 3) {
                0 => {
                    let opacity = match below(r, 4) {
                        0 => 0.0,
                        1 => 1.0,
                        _ => (10 + below(r, 85)) as f64 / 100.0,
                    };
                    node.params["opacity"] = json!(opacity);
                    "mask_fill_opacity"
                }
                1 => {
                    node.params["color"] = json!(color(r));
                    node.params["blend"] = json!(if below(r, 2) == 0 { "over" } else { "replace" });
                    "mask_fill_params"
                }
                _ => {
                    node.enabled = !node.enabled;
                    "mask_fill_toggle"
                }
            },
            "mask.erase" => {
                if below(r, 2) == 0 {
                    let opacity = match below(r, 4) {
                        0 => 0.0,
                        1 => 1.0,
                        _ => (10 + below(r, 85)) as f64 / 100.0,
                    };
                    node.params["opacity"] = json!(opacity);
                    "mask_erase_opacity"
                } else {
                    node.enabled = !node.enabled;
                    "mask_erase_toggle"
                }
            }
            "mask.color_range" => {
                node.params["tolerance"] = json!(below(r, 80));
                node.params["softness"] = json!(below(r, 60));
                "mask_color_range"
            }
            "palette.replace" => {
                node.params = json!({ "entries": [{ "index": 0, "color": color(r) }] });
                "palette"
            }
            _ if node.inputs.len() == 1 => {
                if below(r, 2) == 0 {
                    node.enabled = !node.enabled;
                    "node_toggle"
                } else {
                    let in_shape = node.inputs.first().and_then(port_shape)?;
                    let (op, params) = random_branch_op(r, &in_shape, false)?;
                    if op != node.op {
                        continue;
                    }
                    node.params = params;
                    "node_params"
                }
            }
            _ => continue,
        };
        if engine.compile(&next, &shapes).is_ok() {
            return Some((next, kind));
        }
    }
    None
}

/// 分岐 DAG のランダムな編集（M20 段 2）：通常は 1 操作、4 回に 1 回は 2 操作を組み合わせた `multi`。
pub fn random_dag_edit(
    engine: &Engine,
    r: &mut ChaCha8Rng,
    g: &Graph,
    input: &Shape,
) -> Option<(Graph, &'static str)> {
    if below(r, 4) != 0 {
        return random_dag_edit_once(engine, r, g, input);
    }
    let (mut now, _) = random_dag_edit_once(engine, r, g, input)?;
    if let Some((next, _)) = random_dag_edit_once(engine, r, &now, input) {
        now = next;
    }
    Some((now, "multi"))
}

/// 同じ作り方でシードだけを替えた入力（形は同じで値が違う。入力の値の変更を試すのに使う）。シードを持たない作り方は None。
pub fn reseeded(make: &InputGen, seed: u64) -> Option<InputGen> {
    let mut out = make.clone();
    match &mut out {
        InputGen::Noise { seed: s, .. }
        | InputGen::NoiseFrames { seed: s, .. }
        | InputGen::TrimmedFrames { seed: s, .. }
        | InputGen::AudioNoise { seed: s, .. } => *s = seed,
        _ => return None,
    }
    Some(out)
}

/// パレットの変化の決まった場合（段 10 の検証の D2。tests/delta.rs・view.rs）：Indexed8 の上流でパレットだけが変わる
/// （palette.replace の引数の変更・外す・入れる、Indexed8 への convert の引数の変更）文書の前後を、後ろに canvas（広げる。
/// fill なし・あり）・反転・最近傍の拡大をつないで作る。返すのは (説明, 前の文書, 後の文書, 入力)。後ろの出力のパレットも
/// 変わるので、変わった範囲は全体になる。
pub fn palette_change_cases() -> Result<Vec<(String, Graph, Graph, Value)>, EngineError> {
    let indexed = InputGen::Noise {
        w: 300,
        h: 300,
        fmt: PixelFormat::Indexed8,
        seed: 5,
    }
    .generate()?;
    let rgba = InputGen::Noise {
        w: 300,
        h: 260,
        fmt: PixelFormat::Rgba8,
        seed: 6,
    }
    .generate()?;
    let tails: Vec<(&str, serde_json::Value)> = vec![
        (
            "image.canvas",
            json!({ "rect": { "x": -300, "y": -300, "w": 900, "h": 900 }, "fill": null }),
        ),
        (
            "image.canvas",
            json!({ "rect": { "x": -20, "y": -10, "w": 600, "h": 330 }, "fill": [10, 20, 30, 255] }),
        ),
        ("image.flip", json!({ "axis": "horizontal" })),
        (
            "image.resize",
            json!({ "width": { "scale": { "num": 2, "den": 1 } }, "height": "auto", "filter": "nearest" }),
        ),
    ];
    let reds = json!({ "entries": [
        { "index": 0, "color": [255, 0, 255, 255] },
        { "index": 1, "color": [0, 255, 0, 255] },
    ] });
    let blue = json!({ "entries": [{ "index": 0, "color": [1, 2, 3, 255] }] });
    let to_indexed = |colors: u32| json!({ "format": "indexed8", "colors": colors, "dither": "none", "matte": [0, 0, 0] });
    let mut out = Vec::new();
    for (tail, tp) in &tails {
        let doc = |head: &str, hp: &serde_json::Value, enabled: bool| {
            let mut g = Graph::new_single();
            let id = g.push_linear(head, 1, hp.clone(), 1)?;
            g.push_linear(tail, 1, tp.clone(), 2)?;
            if let Some(n) = g.nodes.iter_mut().find(|n| n.id == id) {
                n.enabled = enabled;
            }
            Ok::<_, EngineError>(g)
        };
        let cases = [
            (
                "palette.replace の引数",
                doc("palette.replace", &reds, true)?,
                doc("palette.replace", &blue, true)?,
                &indexed,
            ),
            (
                "palette.replace を外す",
                doc("palette.replace", &reds, true)?,
                doc("palette.replace", &reds, false)?,
                &indexed,
            ),
            (
                "palette.replace を入れる",
                doc("palette.replace", &reds, false)?,
                doc("palette.replace", &reds, true)?,
                &indexed,
            ),
            (
                "Indexed8 への convert の引数",
                doc("image.convert", &to_indexed(8), true)?,
                doc("image.convert", &to_indexed(5), true)?,
                &rgba,
            ),
        ];
        for (what, a, b, input) in cases {
            out.push((format!("{what} → {tail} {tp}"), a, b, input.clone()));
        }
    }
    Ok(out)
}

/// 値 `v` の、範囲 `keep` の外の画素・サンプルを乱数に替えた値（Indexed8 はパレットの色の数より小さい番号。メタデータ・形は
/// そのまま）。範囲の外の入力を壊しても範囲の中が変わらないことの確認（E18）に使う。
pub fn corrupt_outside(v: &Value, keep: &Area, seed: u64) -> Result<Value, EngineError> {
    if keep.is_all() || matches!(v, Value::Font(_) | Value::Lut(_)) {
        return Ok(v.clone());
    }
    if let Value::Audio(a) = v {
        let mut r = kura_engine::determinism::rng(seed);
        let planes = a
            .to_planes()?
            .iter()
            .map(|p| {
                Arc::new(
                    p.iter()
                        .enumerate()
                        .map(|(i, s)| {
                            if keep.contains_sample(i as u64) {
                                *s
                            } else {
                                (r.next_u32() as f32 / u32::MAX as f32) * 2.0 - 1.0
                            }
                        })
                        .collect(),
                )
            })
            .collect();
        return Ok(Value::Audio(Arc::new(Audio::new(
            a.rate(),
            planes,
            a.meta.clone(),
        )?)));
    }
    let offsets: BTreeMap<u32, IPoint> = frames_of(v).into_iter().map(|(i, _, o)| (i, o)).collect();
    map_rasters_region(v, &BTreeMap::new(), None, |f, px, _, _| {
        let origin = offsets.get(&f).copied().unwrap_or(IPoint { x: 0, y: 0 });
        let colors = px.palette().map_or(256, |p| p.colors.len());
        let bpp = px.bpp();
        let rects = keep.frame_rects(f).unwrap_or_default();
        px.derive(px.width(), px.height(), &NoMonitor, |t, out| {
            px.read_rect(t, out)?;
            let canvas = IRect::new(origin.x + t.x, origin.y + t.y, t.w, t.h);
            // タイルが範囲にまるごと入るなら壊さない
            if rects.is_whole()
                || rects.rects().iter().any(|q| {
                    q.x <= canvas.x
                        && q.y <= canvas.y
                        && q.right() >= canvas.right()
                        && q.bottom() >= canvas.bottom()
                })
            {
                return Ok(());
            }
            let mut noise = vec![0u8; out.len()];
            kura_engine::determinism::rng_stream(
                seed,
                u64::from(f) << 32 | (t.y as u64) << 16 | t.x as u64,
            )
            .fill_bytes(&mut noise);
            if colors < 256 {
                for b in &mut noise {
                    *b = (usize::from(*b) % colors) as u8;
                }
            }
            let touches = rects.intersects(&canvas);
            for (k, (p, n)) in out
                .chunks_exact_mut(bpp)
                .zip(noise.chunks_exact(bpp))
                .enumerate()
            {
                let x = canvas.x + (k as i64 % i64::from(t.w));
                let y = canvas.y + (k as i64 / i64::from(t.w));
                if touches && rects.contains(x, y) {
                    continue;
                }
                p.copy_from_slice(n);
            }
            Ok(())
        })
    })
}

/// 値 `v` の、範囲 `keep` に重なるタイル（値のタイル）だけを有効にした値（ほかは無効。範囲の描画の入力を作る）。
pub fn only_tiles(v: &Value, keep: &Area) -> Result<Value, EngineError> {
    if matches!(v, Value::Audio(_) | Value::Font(_) | Value::Lut(_)) || keep.is_all() {
        return Ok(v.clone());
    }
    let need = tiles_in(v, keep, TILE);
    map_rasters_region(v, &need, None, |_, px, pick, _| {
        let mut drop = Tiles::all(px.width(), px.height(), TILE);
        drop.subtract(pick)?;
        Ok(px.invalidate(&drop))
    })
}

/// 前後の値 `a`・`b` の差（画素・サンプル）が範囲 `area` に入るかを確認する。形・形式・パレット・フレームの位置が違えば `area` が
/// `All` であること。入らなければ最初の外れの説明。
pub fn check_contains(a: &Value, b: &Value, area: &Area) -> Result<(), String> {
    // 全体か、どのフレームもフレーム全体（`All` を開いたもの）なら、何が変わってもよい
    let whole = |v: &Value| {
        let frames = frames_of(v);
        !frames.is_empty()
            && frames
                .iter()
                .all(|(f, _, _)| area.frame_rects(*f).is_some_and(|r| r.is_whole()))
    };
    if area.is_all() || (whole(a) && whole(b)) {
        return Ok(());
    }
    match (a, b) {
        (Value::Audio(x), Value::Audio(y)) => {
            // 長さだけが変わった音声は、両方にある区間を比べる（長さそのものは値の形で分かる。M13 段 1）
            if x.rate() != y.rate() || x.channels() != y.channels() {
                return Err(
                    "音声のレート・チャンネルが変わったのに範囲が全体ではありません".into(),
                );
            }
            let (xp, yp) = (
                x.to_planes().map_err(|e| e.to_string())?,
                y.to_planes().map_err(|e| e.to_string())?,
            );
            for (p, q) in xp.iter().zip(&yp) {
                for (i, (s, t)) in p.iter().zip(q.iter()).enumerate() {
                    let same = s.to_bits() == t.to_bits() || (s.is_nan() && t.is_nan());
                    if !same && !area.contains_sample(i as u64) {
                        return Err(format!("サンプル {i} が範囲の外で変わりました"));
                    }
                }
            }
            Ok(())
        }
        (Value::Audio(_), _) | (_, Value::Audio(_)) => Err("値の種類が変わりました".into()),
        _ => {
            let (fa, fb) = (frames_of(a), frames_of(b));
            if fa.len() != fb.len() {
                return Err("フレームの数が変わったのに範囲が全体ではありません".into());
            }
            for ((_, p, po), (f, q, qo)) in fa.into_iter().zip(fb) {
                if po != qo
                    || p.width() != q.width()
                    || p.height() != q.height()
                    || p.format() != q.format()
                    || p.palette() != q.palette()
                {
                    return Err(format!(
                        "フレーム {f} の形・形式・パレット・位置が変わったのに範囲が全体ではありません"
                    ));
                }
                if let Some((x, y)) =
                    first_outside(p, q, |x, y| area.contains_pixel(f, qo.x + x, qo.y + y))
                {
                    return Err(format!(
                        "フレーム {f} の画素 ({}, {}) が範囲の外で変わりました",
                        qo.x + x,
                        qo.y + y
                    ));
                }
            }
            Ok(())
        }
    }
}

/// 2 つの値 `a`・`b`（同じ形）が、範囲 `area` の中で同じかを確認する（画素はキャンバスの座標、音声は区間）。違えば説明。
pub fn check_same_inside(a: &Value, b: &Value, area: &Area) -> Result<(), String> {
    if a.shape() != b.shape() {
        return Err(format!(
            "形が違います（{:?} と {:?}）",
            a.shape(),
            b.shape()
        ));
    }
    match (a, b) {
        (Value::Audio(x), Value::Audio(y)) => {
            let (xp, yp) = (
                x.to_planes().map_err(|e| e.to_string())?,
                y.to_planes().map_err(|e| e.to_string())?,
            );
            for (p, q) in xp.iter().zip(&yp) {
                for (i, (s, t)) in p.iter().zip(q.iter()).enumerate() {
                    let same = s.to_bits() == t.to_bits() || (s.is_nan() && t.is_nan());
                    if !same && area.contains_sample(i as u64) {
                        return Err(format!("サンプル {i} が範囲の中で違います"));
                    }
                }
            }
            Ok(())
        }
        _ => {
            for ((_, p, po), (f, q, qo)) in frames_of(a).into_iter().zip(frames_of(b)) {
                if po != qo || p.palette() != q.palette() {
                    return Err(format!("フレーム {f} の位置・パレットが違います"));
                }
                // 範囲の外の違いは無視して、中の違いを探す
                if let Some((x, y)) =
                    first_outside(p, q, |x, y| !area.contains_pixel(f, qo.x + x, qo.y + y))
                {
                    return Err(format!(
                        "フレーム {f} の画素 ({}, {}) が範囲の中で違います",
                        qo.x + x,
                        qo.y + y
                    ));
                }
            }
            Ok(())
        }
    }
}

/// 2 つの同じ形の画素で、`inside` の外にある違う画素（画像の座標）の最初のもの。
fn first_outside(a: &Raster, b: &Raster, inside: impl Fn(i64, i64) -> bool) -> Option<(i64, i64)> {
    let bpp = a.bpp();
    for ty in 0..a.tiles_y() {
        for tx in 0..a.tiles_x() {
            if a.shares_tile(b, tx, ty) {
                continue;
            }
            let rect = a.tile_rect(tx, ty);
            let (ta, tb) = (a.tile(tx, ty), b.tile(tx, ty));
            for (k, (p, q)) in ta.chunks_exact(bpp).zip(tb.chunks_exact(bpp)).enumerate() {
                if p != q {
                    let x = rect.x + (k as i64 % i64::from(rect.w));
                    let y = rect.y + (k as i64 / i64::from(rect.w));
                    if !inside(x, y) {
                        return Some((x, y));
                    }
                }
            }
        }
    }
    None
}

/// 範囲の描画の値の、範囲 `area` に重なる有効なタイルが、全体を描いた値 `full` の同じタイルと同じかを確認する（範囲に
/// 重なるタイルがどれも有効であることも）。違えば説明。
pub fn check_region(
    got: &kura_engine::render::region::PartialValue,
    full: &Value,
    area: &Area,
) -> Result<(), String> {
    if let Value::Audio(want) = full {
        return check_audio_region(got, want, area);
    }
    if got.shape() != full.shape() {
        return Err(format!(
            "範囲の描画の形が違います（{:?} と {:?}）",
            got.shape(),
            full.shape()
        ));
    }
    let need = tiles_in(full, area, TILE);
    for (f, px, _) in frames_of(full) {
        let Some(want) = need.get(&f) else {
            continue;
        };
        let valid = got
            .valid(f)
            .ok_or_else(|| format!("フレーム {f} がありません"))?;
        for (tx, ty) in want.iter() {
            if !valid.contains(tx, ty) {
                return Err(format!(
                    "フレーム {f} のタイル ({tx}, {ty}) が描かれていません"
                ));
            }
            let tile = got.tile(f, tx, ty).map_err(|e| e.to_string())?;
            if tile != px.tile(tx, ty) {
                return Err(format!(
                    "フレーム {f} のタイル ({tx}, {ty}) が全体の描画と違います"
                ));
            }
        }
    }
    Ok(())
}

/// `PartialValue` の公開読み取り API のみを使って、範囲 `area` の中の画素・サンプルが全体の値 `want` と同じかを確認する。
pub fn check_partial_same_inside(
    got: &kura_engine::render::region::PartialValue,
    want: &Value,
    area: &Area,
) -> Result<(), String> {
    if got.shape() != want.shape() {
        return Err(format!(
            "形が違います（{:?} と {:?}）",
            got.shape(),
            want.shape()
        ));
    }
    if let Value::Audio(y) = want {
        let valid = got
            .audio_valid()
            .ok_or_else(|| "音声の範囲の描画が音声ではありません".to_string())?;
        for k in kura_engine::render::audio::chunks_covering(area, y.frames()).iter() {
            if !valid.contains(k) {
                return Err(format!("音声のチャンク {k} が描かれていません"));
            }
            let base = k * kura_engine::value::AUDIO_CHUNK;
            for ch in 0..y.channels() {
                let x = got.audio_chunk(ch, k).map_err(|e| e.to_string())?;
                let y_chunk = y.chunk_data(ch, k).map_err(|e| e.to_string())?;
                for (i, (s, t)) in x.iter().zip(y_chunk.iter()).enumerate() {
                    let sample = (base + i) as u64;
                    let same = s.to_bits() == t.to_bits() || (s.is_nan() && t.is_nan());
                    if !same && area.contains_sample(sample) {
                        return Err(format!("サンプル {sample} が範囲の中で違います"));
                    }
                }
            }
        }
        return Ok(());
    }
    let need = tiles_in(want, area, TILE);
    for (f, q, qo) in frames_of(want) {
        let want_rect = IRect::new(qo.x, qo.y, q.width(), q.height());
        if got.frame_rect(f) != Some(want_rect) || got.palette() != q.palette().map(|p| p.as_ref())
        {
            return Err(format!("フレーム {f} の位置・パレットが違います"));
        }
        let Some(need_tiles) = need.get(&f) else {
            continue;
        };
        let valid = got
            .valid(f)
            .ok_or_else(|| format!("フレーム {f} がありません"))?;
        let bpp = q.bpp();
        for (tx, ty) in need_tiles.iter() {
            if !valid.contains(tx, ty) {
                return Err(format!(
                    "フレーム {f} のタイル ({tx}, {ty}) が描かれていません"
                ));
            }
            let rect = q.tile_rect(tx, ty);
            let ta = got.tile(f, tx, ty).map_err(|e| e.to_string())?;
            let tb = q.tile(tx, ty);
            for (k, (p, r)) in ta.chunks_exact(bpp).zip(tb.chunks_exact(bpp)).enumerate() {
                if p != r {
                    let x = rect.x + (k as i64 % i64::from(rect.w));
                    let y = rect.y + (k as i64 / i64::from(rect.w));
                    if area.contains_pixel(f, qo.x + x, qo.y + y) {
                        return Err(format!(
                            "フレーム {f} の画素 ({}, {}) が範囲の中で違います",
                            qo.x + x,
                            qo.y + y
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// 音声の範囲の描画の値の、範囲 `area` に掛かるチャンクがどれも有効で、全体を描いた値 `want` の同じチャンクとビット単位で
/// 同じかを確認する（M13 段 1。有効なチャンクは範囲の外のものも同じであること。メタデータも同じ）。違えば説明。
pub fn check_audio_region(
    got: &kura_engine::render::region::PartialValue,
    want: &Audio,
    area: &Area,
) -> Result<(), String> {
    let kura_engine::Shape::Audio {
        rate,
        channels,
        frames: kura_engine::shape::Dim::Exact(frames),
    } = got.shape()
    else {
        return Err("音声の範囲の描画が音声ではありません".into());
    };
    if (rate, usize::from(channels), frames as usize)
        != (want.rate(), want.channels(), want.frames())
    {
        return Err(format!(
            "音声の範囲の描画の形が違います（{:?} と {:?}）",
            (rate, usize::from(channels), frames as usize),
            (want.rate(), want.channels(), want.frames())
        ));
    }
    if got.audio_meta() != Some(&want.meta) {
        return Err("音声の範囲の描画のメタデータが違います".into());
    }
    let valid = got
        .audio_valid()
        .ok_or_else(|| "音声の範囲の描画が音声ではありません".to_string())?;
    for k in kura_engine::render::audio::chunks_covering(area, want.frames()).iter() {
        if !valid.contains(k) {
            return Err(format!("音声のチャンク {k} が描かれていません"));
        }
    }
    for k in valid.iter() {
        for ch in 0..want.channels() {
            let (x, y) = (
                got.audio_chunk(ch, k).map_err(|e| e.to_string())?,
                want.chunk_data(ch, k).map_err(|e| e.to_string())?,
            );
            if let Some(i) = x
                .iter()
                .zip(y.iter())
                .position(|(p, q)| p.to_bits() != q.to_bits())
            {
                return Err(format!(
                    "音声のチャンク {k}・チャンネル {ch} のサンプル {} が全体の描画と違います",
                    k * kura_engine::value::AUDIO_CHUNK + i
                ));
            }
        }
    }
    Ok(())
}

/// 出力の値の中のランダムな範囲（1 画素・タイルの境をまたぐ矩形・フレーム全体・ときどき全体）。
pub fn random_area(r: &mut ChaCha8Rng, v: &Value) -> Area {
    if let Value::Audio(a) = v {
        let n = a.frames() as u64;
        let s = below(r, n);
        return Area::span(s, s + 1 + below(r, (n - s).min(3_000)));
    }
    let frames = frames_of(v);
    if frames.is_empty() || below(r, 12) == 0 {
        return Area::All;
    }
    let mut out = Area::Empty;
    for _ in 0..1 + below(r, 2) {
        let (f, px, o) = frames[below(r, frames.len() as u64) as usize];
        let (w, h) = (u64::from(px.width()), u64::from(px.height()));
        let rect = match below(r, 4) {
            0 => IRect::new(o.x + below(r, w) as i64, o.y + below(r, h) as i64, 1, 1),
            1 => {
                // タイルの境をまたぐ
                let x = (below(r, w.div_ceil(256)) * 256) as i64 - 3;
                let y = (below(r, h.div_ceil(256)) * 256) as i64 - 2;
                IRect::new(o.x + x, o.y + y, 6, 5)
            }
            2 => {
                out.union_with(&Area::frame(f, Rects::whole()));
                continue;
            }
            _ => {
                let x = below(r, w) as i64;
                let y = below(r, h) as i64;
                IRect::new(
                    o.x + x,
                    o.y + y,
                    1 + below(r, w - x as u64) as u32,
                    1 + below(r, h - y as u64) as u32,
                )
            }
        };
        out.union_with(&Area::rect(f, rect));
    }
    out
}

/// ファズの照合：文書 `g` を入力 `input` に適用し、ランダムな範囲の描画が全体の描画と同じか（範囲の描画が依存の外を読んで
/// 全体に落ちていないこと）と、ランダムな編集の変わった範囲の推論が前後の差を覆うかを確認する。違えば `Internal`。
pub fn check_region_and_delta(
    engine: &Engine,
    g: &Graph,
    input: &Value,
    seed: u64,
) -> Result<(), EngineError> {
    let inputs = BTreeMap::from([(InputId(0), input.clone())]);
    check_region_and_delta_multi(engine, g, &inputs, seed)
}

/// 0〜N 入力の文書 `g` に対する範囲の描画と変わった範囲の推論の照合（M20 段 8）。
pub fn check_region_and_delta_multi(
    engine: &Engine,
    g: &Graph,
    raw_inputs: &BTreeMap<InputId, Value>,
    seed: u64,
) -> Result<(), EngineError> {
    let mut r = kura_engine::determinism::rng(seed);
    let shapes: BTreeMap<InputId, Shape> =
        raw_inputs.iter().map(|(id, v)| (*id, v.shape())).collect();
    let Ok(plan) = engine.compile(g, &shapes) else {
        return Ok(());
    };
    if plan.cost() > 1 << 22 {
        return Ok(());
    }
    let mut inputs = BTreeMap::new();
    let mut plain = BTreeMap::new();
    for (id, v) in raw_inputs {
        let src = kura_engine::digest::Digest([(id.0 as u8).wrapping_add(1); 32]);
        inputs.insert(*id, FingerprintedInput::new(v.clone(), src)?);
        plain.insert(
            *id,
            kura_engine::render::InputValue {
                value: v.clone(),
                source: src,
            },
        );
    }
    let Ok(full) = engine.render(&plan, &plain, &NoMonitor) else {
        return Ok(());
    };
    let Some(out) = full.outputs.first() else {
        return Ok(());
    };
    let mut cache = NodeCache::new(1 << 24);
    for _ in 0..3 {
        let area = random_area(&mut r, &out.value);
        let req = AreaRequest {
            output: out.id,
            area: area.clone(),
        };
        match engine.render_area(&plan, &inputs, &mut cache, &req, None, &NoMonitor) {
            Ok(got) => {
                if got.stats.fallbacks != 0 {
                    return Err(EngineError::Internal(
                        "範囲の描画が、申告した依存の外（無効なタイル）を読みました".into(),
                    ));
                }
                check_region(&got.value, &out.value, &area).map_err(EngineError::Internal)?;
            }
            Err(EngineError::Internal(m)) => return Err(EngineError::Internal(m)),
            // 範囲の描画は全体の描画が失敗する入力でも通りうるが、逆に全体が描けて範囲が失敗するのはエラー
            Err(e) => {
                return Err(EngineError::Internal(format!(
                    "全体は描けたのに範囲の描画が失敗しました：{e}"
                )));
            }
        }
    }
    // 変わった範囲の推論（単一入力の線形のチェーンは random_step、単一入力の分岐 DAG は random_dag_edit、
    // 0/複数入力は安全に引数・有効/無効・作業色空間を 1 箇所変える）
    let edited = if g.inputs.len() == 1
        && let Some(input0) = raw_inputs.get(&InputId(0))
    {
        let is_linear = g.nodes.iter().all(|n| n.inputs.len() == 1);
        if is_linear {
            random_step(engine, &mut r, g, &input0.shape())
        } else {
            random_dag_edit(engine, &mut r, g, &input0.shape())
        }
    } else {
        let mut next = g.clone();
        let mutated = match below(&mut r, 3) {
            0 => {
                next.working_color_space = match next.working_color_space {
                    None => Some(kura_engine::doc::WorkingColorSpace::DisplayP3),
                    Some(kura_engine::doc::WorkingColorSpace::DisplayP3) => {
                        Some(kura_engine::doc::WorkingColorSpace::Srgb)
                    }
                    Some(kura_engine::doc::WorkingColorSpace::Srgb) => None,
                };
                true
            }
            1 => {
                if let Some(n) = next.nodes.iter_mut().find(|n| n.op == "layer.blend") {
                    n.params["opacity"] = json!((below(&mut r, 101) as f64) / 100.0);
                    true
                } else {
                    false
                }
            }
            _ => {
                if let Some(n) = next.nodes.iter_mut().find(|n| !n.inputs.is_empty()) {
                    n.enabled = !n.enabled;
                    true
                } else {
                    false
                }
            }
        };
        mutated.then_some((next, "multi"))
    };
    if let Some((next, _)) = edited
        && let Ok(next_plan) = engine.compile(&next, &shapes)
        && next_plan.cost() <= 1 << 22
        && let Ok(after) = engine.render(&next_plan, &plain, &NoMonitor)
        && let Some(b) = after.outputs.first()
    {
        let delta = engine.delta(&plan, &inputs, &next_plan, &inputs)?;
        let area = delta
            .outputs
            .iter()
            .find(|(id, _)| *id == out.id)
            .map_or(Area::All, |(_, a)| a.clone());
        let after = after.outputs.iter().find(|o| o.id == out.id).unwrap_or(b);
        check_contains(&out.value, &after.value, &area).map_err(|m| {
            EngineError::Internal(format!("変わった範囲の推論の外で値が変わりました：{m}"))
        })?;
    }
    Ok(())
}

// ---- 音声の範囲の描画の補助（M13 段 1。E37・E38） ----

/// 音声の入力の作り方：長さ 1〜6,000 に加え、チャンクの境の前後（C−3〜C+3）・2C+37・3C 前後。レートは 8 kHz を多めに
/// （resample を軽くする）、チャンネルは 1〜2。
pub fn random_audio_input(r: &mut ChaCha8Rng) -> InputGen {
    let c = kura_engine::value::AUDIO_CHUNK as u64;
    let frames = match below(r, 6) {
        0 | 1 => 1 + below(r, 6_000),
        2 => c - 3 + below(r, 7),
        3 => 2 * c + 37,
        _ => 3 * c - 2 + below(r, 5),
    };
    InputGen::AudioNoise {
        rate: [8_000u32, 8_000, 8_000, 16_000][below(r, 4) as usize],
        channels: 1 + below(r, 2) as u16,
        frames,
        seed: r.next_u64(),
    }
}

/// 長い音声の入力の作り方（ストリームの窓 `STREAM_CHUNKS` が 2〜3 つになる長さ：16C+1〜34C。8 kHz・1〜2 チャンネル（2 は 4 回に
/// 1 回）。E37・E39 のテスト群で、窓をまたぐストリーム・ストリーミング求解を通す。デバッグのビルドで重くならないよう、低いレートで数を絞って使う）。
pub fn random_long_audio_input(r: &mut ChaCha8Rng) -> InputGen {
    let c = kura_engine::value::AUDIO_CHUNK as u64;
    let w = kura_engine::audio::stream::STREAM_CHUNKS as u64 * c;
    InputGen::AudioNoise {
        rate: 8_000,
        channels: if below(r, 4) == 0 { 2 } else { 1 },
        frames: w + 1 + below(r, w + 2 * c),
        seed: r.next_u64(),
    }
}

/// 音声の操作 1 つ（形 `shape` の入力に適用するもの）：ゲイン・トリム（始まり・終わり。始まりは 3 回に 1 回チャンクの倍数で、
/// カーネルのずらしたコピーが入力の実体を別の番号の位置で共有する）・フェード・モノラル・ループ点・リサンプル（軽い比）・正規化
/// （目標・上限）。
pub fn random_audio_op(r: &mut ChaCha8Rng, shape: &Shape) -> (&'static str, serde_json::Value) {
    random_audio_op_in(r, shape, false)
}

/// 試験の状態を運ぶ操作（`testing::stateful` の `test.iir1`。登録しない）のランダムな引数（M17 段 1）。格子は実物（C）・C を
/// 割り切らない値（3·4,096・777）・C より大きい値（2C）・4,096、先読みは 0・1・37・300、ときどき何も変えない引数（Identity）。
/// b1 の引きが 4 の倍数なら、同じ引きから試験のダイナミクスの操作（`testing::dynamics` の `test.dyn`。M18 段 1）の、4 で
/// 割って 2 余ればコンプレッサー（`audio.compress`。M18 段 2）の、8 で割って 3 余ればリミッター（`audio.limit`。M18 段 3）の
/// 引数を作る（乱数の列は変えない）。
pub fn random_stateful_op(r: &mut ChaCha8Rng) -> (&'static str, serde_json::Value) {
    let c = kura_engine::value::AUDIO_CHUNK as u64;
    let grid = [c, 3 * 4_096, 777, 2 * c, 4_096][below(r, 5) as usize];
    let lookahead = [0u64, 1, 37, 300][below(r, 4) as usize];
    let (wet, gain) = match below(r, 8) {
        0 => (0.0, 0.0),
        1 => (0.0, -2.0),
        _ => (
            [0.5, 1.0, 0.8][below(r, 3) as usize],
            [0.0, -3.0, 2.5][below(r, 3) as usize],
        ),
    };
    let (b0, b1, a1) = (below(r, 300), below(r, 200), below(r, 190));
    let link = below(r, 2) == 0;
    if b1.is_multiple_of(4) {
        return random_dyn_op(b0, a1, link, grid, lookahead, wet, gain);
    }
    if b1 % 4 == 2 {
        return random_compress_op(b0, a1, link, lookahead, wet, gain);
    }
    if b1 % 8 == 3 {
        return random_limit_op(b0, a1, link, lookahead);
    }
    (
        crate::testing::stateful::OP_ID,
        json!({
            "b0": b0 as f64 / 100.0 - 1.5,
            "b1": b1 as f64 / 100.0 - 1.0,
            "a1": a1 as f64 / 100.0 - 0.95,
            "lookahead": lookahead,
            "link": link,
            "grid": grid,
            "wet": wet,
            "gainDb": gain,
        }),
    )
}

/// 試験のダイナミクスの操作の引数を、[`random_stateful_op`] の引きから作る（乱数を使わない）：検出・ニー・しきい値は b0、
/// 比・比 ∞・帰還型・release・hold は a1、リンクは `link`（50%）、mix・makeup は wet・gain（wet 0・gain 0 は比 1 で
/// 何も変えない）。M/S はチャンネルの数を知らないので使わない（推論で拒否されると乱数の列が変わる）。
fn random_dyn_op(
    b0: u64,
    a1: u64,
    link: bool,
    grid: u64,
    lookahead: u64,
    wet: f64,
    gain: f64,
) -> (&'static str, serde_json::Value) {
    use crate::testing::dynamics::{DynParams, DynStateParams, OP_ID};
    use kura_engine::audio::dynamics::Detection;
    let identity = wet == 0.0 && gain == 0.0;
    let p = DynParams {
        detection: if b0.is_multiple_of(2) {
            Detection::Peak
        } else {
            Detection::Rms
        },
        rms_ms: 3.0,
        attack_ms: [0.0, 0.5, 5.0][(b0 % 3) as usize],
        release_ms: [20.0, 80.0][(a1 % 2) as usize],
        hold_ms: if a1.is_multiple_of(6) { 1.0 } else { 0.0 },
        knee_db: [0.0, 6.0][(b0 / 2 % 2) as usize],
        threshold_db: -3.0 - (b0 % 30) as f64,
        ratio: if identity {
            1.0
        } else {
            [2.0, 4.0, 10.0][(a1 % 3) as usize]
        },
        limit: !identity && a1.is_multiple_of(7),
        feedback: a1.is_multiple_of(5),
        link: if link { 0.5 } else { 0.0 },
        lookahead,
        grid,
        makeup_db: gain,
        mix: if wet == 0.0 { 1.0 } else { wet },
        ..DynParams::of(&DynStateParams::default())
    };
    (
        OP_ID,
        serde_json::to_value(p).unwrap_or(serde_json::Value::Null),
    )
}

/// コンプレッサー（`audio.compress` v1。M18 段 2）の引数を、[`random_stateful_op`] の引きから作る（乱数を使わない）：
/// スタイル・比・release・hold・range は a1、検出・attack・ニー・しきい値は b0、リンクは `link`（50%）、先読みは
/// `lookahead` × 0.05 ms、mix・出力の利得は wet・gain（wet 0・gain 0 は mix 0 で何も変えない、wet 0・gain −2 は比 1 で
/// 利得だけ）。M/S は b0 を 5 で割って 1 余るとき（ステレオでなければ無視して警告）、サイドチェーン（1.5 kHz のハイシェルフ）は
/// a1 を 7 で割って 3 余るとき。
fn random_compress_op(
    b0: u64,
    a1: u64,
    link: bool,
    lookahead: u64,
    wet: f64,
    gain: f64,
) -> (&'static str, serde_json::Value) {
    use kura_engine::audio::dynamics::Detection;
    use kura_engine::ops::audio::compress::{CompressParams, Ratio, Style};
    let plain = wet == 0.0;
    let p = CompressParams {
        style: [Style::Clean, Style::Punch, Style::Opto][(a1 % 3) as usize],
        detection: if b0.is_multiple_of(2) {
            Detection::Peak
        } else {
            Detection::Rms
        },
        threshold_db: -3.0 - (b0 % 30) as f64,
        ratio: if plain && gain != 0.0 {
            Ratio::Finite(1.0)
        } else {
            [
                Ratio::Finite(2.0),
                Ratio::Finite(4.0),
                Ratio::Finite(10.0),
                Ratio::Infinite,
            ][(a1 % 4) as usize]
        },
        knee_db: [0.0, 6.0][(b0 / 2 % 2) as usize],
        range_db: if a1.is_multiple_of(5) { 12.0 } else { 60.0 },
        attack_ms: [0.005, 0.5, 5.0][(b0 % 3) as usize],
        release_ms: [10.0, 80.0][(a1 / 3 % 2) as usize],
        hold_ms: if a1.is_multiple_of(6) { 1.0 } else { 0.0 },
        lookahead_ms: lookahead as f64 * 0.05,
        link: if link { 50.0 } else { 0.0 },
        mid_side: b0 % 5 == 1,
        sidechain: if a1 % 7 == 3 {
            vec![kura_engine::ops::audio::eq::band(
                kura_engine::ops::audio::eq::BandType::HighShelf,
                1_500.0,
                4.0,
                0.7,
            )]
        } else {
            Vec::new()
        },
        mix: if plain {
            if gain == 0.0 { 0.0 } else { 100.0 }
        } else {
            wet * 100.0
        },
        gain_db: gain,
    };
    (
        "audio.compress",
        serde_json::to_value(p).unwrap_or(serde_json::Value::Null),
    )
}

/// リミッター（`audio.limit` v1。M18 段 3）の引数を、[`random_stateful_op`] の引きから作る（乱数を使わない）：上限・
/// リンクの量は b0、入力の利得・release は a1、リンクは `link`、先読みは `lookahead` × 0.05 ms（0・0.05・1.85・15 ms）。
/// 何も変えない引数はない。
fn random_limit_op(
    b0: u64,
    a1: u64,
    link: bool,
    lookahead: u64,
) -> (&'static str, serde_json::Value) {
    use kura_engine::ops::audio::limit::LimitParams;
    let p = LimitParams {
        ceiling_db: [-1.0, 0.0, -6.0, -0.3][(b0 % 4) as usize],
        input_gain_db: [0.0, 6.0, 12.0, 2.5][(a1 % 4) as usize],
        lookahead_ms: lookahead as f64 * 0.05,
        release_ms: [1.0, 30.0, 200.0][(a1 / 4 % 3) as usize],
        link: if link {
            [50.0, 100.0][(b0 / 4 % 2) as usize]
        } else {
            0.0
        },
    };
    (
        "audio.limit",
        serde_json::to_value(p).unwrap_or(serde_json::Value::Null),
    )
}

/// イコライザのバンドの型（`audio.eq` v1 の綴り）。
const EQ_KINDS: [&str; 8] = [
    "bell",
    "lowShelf",
    "highShelf",
    "lowCut",
    "highCut",
    "notch",
    "bandPass",
    "tilt",
];

/// 整数の値は整数で書く（正規の JSON は 2017.0 を 2017 と書くので、往復で同じ文書になるように）。
fn eq_num(x: f64) -> serde_json::Value {
    let i = x as i64;
    if i as f64 == x { json!(i) } else { json!(x) }
}

/// ランダムなバンド 1 つ（[`random_eq_bands`] の説明の範囲）。`kind`・`slope`・`enabled` を渡せばそれに決める（乱数は同じ数だけ
/// 引く）。
fn random_eq_band(
    r: &mut ChaCha8Rng,
    kind: Option<&'static str>,
    slope: Option<u32>,
    enabled: Option<bool>,
) -> serde_json::Value {
    use kura_engine::ops::audio::eq::{
        FREQ_MAX, FREQ_MIN, GAIN_MAX, Q_MAX, Q_MIN, SHELF_Q_MAX, SLOPES,
    };
    let channels = ["all", "all", "all", "left", "right", "mid", "side"];
    let drawn = EQ_KINDS[below(r, EQ_KINDS.len() as u64) as usize];
    let kind = kind.unwrap_or(drawn);
    let top: u64 = if matches!(kind, "lowCut" | "bandPass") {
        3_000
    } else {
        20_000
    };
    // 20 Hz〜top（0.1 Hz 刻み。低い周波数を多めに：2 回引いた小さいほう）。8 回に 1 回は凍結した範囲の端とそのすぐ内側
    let span = (top - 20) * 10;
    let inner = (200 + below(r, span + 1).min(below(r, span + 1))) as f64 / 10.0;
    let freq_edges = [FREQ_MIN, 10.5, 20_000.0, FREQ_MAX - 0.1, FREQ_MAX];
    let freq = if below(r, 8) == 0 {
        freq_edges[below(r, freq_edges.len() as u64) as usize]
    } else {
        inner
    };
    let gain = match below(r, 16) {
        0 => GAIN_MAX,
        1 => -GAIN_MAX,
        _ => (below(r, 601) as f64 - 300.0) / 10.0,
    };
    let shelf = kind.ends_with("Shelf");
    let q_hi = if shelf { SHELF_Q_MAX } else { Q_MAX };
    let q = match below(r, 16) {
        0 => Q_MIN,
        1 => q_hi,
        _ => (1 + below(r, (q_hi * 10.0) as u64)) as f64 / 10.0,
    };
    let drawn_slope = SLOPES[below(r, SLOPES.len() as u64) as usize];
    let channel = channels[below(r, channels.len() as u64) as usize];
    let drawn_on = below(r, 8) != 0;
    json!({
        "type": kind,
        "freq": eq_num(freq),
        "gainDb": eq_num(gain),
        "q": eq_num(q),
        "slope": slope.unwrap_or(drawn_slope),
        "channel": channel,
        "enabled": enabled.unwrap_or(drawn_on),
    })
}

/// 引数の型 `EqBands { dynamic }` のランダムなバンドの列（E4・ランダムな文書。M18 段 4）。`dynamic` なら、ベル・シェルフの
/// 約 4 つに 1 つへ、乱数を引かずに周波数のビットから決めた動きを足す（乱数の列は [`random_eq_bands`] と同じ）。
pub fn random_eq_bands_for(r: &mut ChaCha8Rng, dynamic: bool) -> serde_json::Value {
    let mut list = random_eq_bands(r);
    if dynamic && let Some(bands) = list.as_array_mut() {
        for b in bands {
            let kind = b.get("type").and_then(serde_json::Value::as_str);
            let Some(bits) = b
                .get("freq")
                .and_then(serde_json::Value::as_f64)
                .map(f64::to_bits)
            else {
                continue;
            };
            if !matches!(kind, Some("bell" | "lowShelf" | "highShelf")) || bits % 4 != 0 {
                continue;
            }
            if let Some(o) = b.as_object_mut() {
                o.insert("dynamic".into(), random_dynamic(bits));
            }
        }
    }
    list
}

/// ビットから決めた動き（範囲の中。幅は −30〜+30 の整数、しきい値は −60〜0 の整数）。
pub fn random_dynamic(bits: u64) -> serde_json::Value {
    let at = |shift: u32, n: u64| (bits >> shift) % n;
    // 整数の値は整数で書く（正規の形と同じ。読み直しても同じ文書）
    serde_json::json!({
        "thresholdDb": eq_num(-60.0 + at(2, 61) as f64),
        "rangeDb": eq_num(at(10, 61) as f64 - 30.0),
        "attackMs": eq_num(0.1 + at(18, 2_500) as f64 / 10.0),
        "releaseMs": eq_num(10.0 + at(30, 2_491) as f64),
        "ratio": eq_num(1.0 + at(42, 100) as f64 * 0.99),
    })
}

/// ランダムなイコライザのバンドの列（M17 段 2。段 9 で凍結した上限まで広げた）。
/// - 本数：8 回に 6 回は 0〜6 個、1 回は 7〜24 個、1 回は上限の前後（4 回に 3 回は 2 次の段の数を 47・48・49 にした列で、49 は
///   読み込みで拒否する。4 回に 1 回は本数の上限を 1 つ超える 25 個）。
/// - 周波数：ローカット・バンドパスは 3 kHz まで（低いレートでもナイキストを超えにくく）、ほかは 20 Hz〜20 kHz（ナイキストを
///   超えれば推論の扱いで止める・外す）。8 回に 1 回は凍結した範囲の端（10 Hz・30 kHz）とそのすぐ内側。
/// - 利得は ±30 dB（0.1 dB 刻み。8 回に 1 回は ±30 の端）、Q は 0.1〜40（シェルフは 0.1〜4。8 回に 1 回は端）。傾きはすべての
///   種類、チャンネルはすべて（「すべて」を多めに）、8 回に 1 回はオフ。
pub fn random_eq_bands(r: &mut ChaCha8Rng) -> serde_json::Value {
    use kura_engine::ops::audio::eq::{MAX_BANDS, MAX_SECTIONS};
    let list: Vec<serde_json::Value> = match below(r, 8) {
        0..=5 => (0..below(r, 7))
            .map(|_| random_eq_band(r, None, None, None))
            .collect(),
        6 => (0..7 + below(r, 18))
            .map(|_| random_eq_band(r, None, None, None))
            .collect(),
        _ if below(r, 4) == 0 => (0..=MAX_BANDS)
            .map(|_| random_eq_band(r, None, None, None))
            .collect(),
        _ => {
            // 段の数の上限の前後：段 1 つのバンドを 0〜4 個、残りを 96 dB/oct（8 段）のカットと端数の傾きのカットで詰める。
            // オフのバンド（数えない）を 1 つ混ぜる
            let target = MAX_SECTIONS - 1 + below(r, 3) as usize;
            let mut list = Vec::new();
            let mut used = 0;
            for _ in 0..below(r, 5) {
                let kind = ["bell", "notch", "tilt", "lowShelf"][below(r, 4) as usize];
                list.push(random_eq_band(r, Some(kind), None, Some(true)));
                used += 1;
            }
            let cut = |r: &mut ChaCha8Rng, slope| {
                let kind = if below(r, 2) == 0 {
                    "lowCut"
                } else {
                    "highCut"
                };
                random_eq_band(r, Some(kind), Some(slope), Some(true))
            };
            while target - used >= 8 {
                list.push(cut(r, 96));
                used += 8;
            }
            // 端数（1〜7 段）：傾きの段の数は 6・12 → 1、18・24 → 2、36 → 3、48 → 4、72 → 6
            let rest = target - used;
            let (slope, extra) = match rest {
                0 => (None, 0),
                1 => (Some(12), 0),
                2 => (Some(24), 0),
                3 => (Some(36), 0),
                4 => (Some(48), 0),
                5 => (Some(48), 1),
                6 => (Some(72), 0),
                _ => (Some(72), 1),
            };
            if let Some(s) = slope {
                list.push(cut(r, s));
            }
            for _ in 0..extra {
                list.push(random_eq_band(r, Some("bell"), None, Some(true)));
            }
            let off = random_eq_band(r, Some("highCut"), Some(96), Some(false));
            let at = below(r, list.len() as u64 + 1) as usize;
            list.insert(at, off);
            list
        }
    };
    serde_json::Value::Array(list)
}

/// ランダムなイコライザの引数（M17 段 9）：バンドの列（[`random_eq_bands`]）・位相（3 回に 1 回は直線）・出力の利得（±30 dB。
/// 8 回に 1 回は端と 0）。
pub fn random_eq_params(r: &mut ChaCha8Rng) -> serde_json::Value {
    use kura_engine::ops::audio::eq::GAIN_MAX;
    // 動くバンド（M18 段 4）は乱数を使わずに足し、直線位相なら外す（組は拒否するので）
    let bands = random_eq_bands_for(r, true);
    let phase = if below(r, 3) == 0 {
        "linear"
    } else {
        "minimum"
    };
    let bands = if phase == "linear" {
        without_dynamic(bands)
    } else {
        bands
    };
    let gain = match below(r, 16) {
        0 => GAIN_MAX,
        1 => -GAIN_MAX,
        2 => 0.0,
        _ => (below(r, 601) as f64 - 300.0) / 10.0,
    };
    json!({ "bands": bands, "phase": phase, "gainDb": eq_num(gain) })
}

/// バンドの列から動き（`dynamic`）を外す（直線位相の組は拒否するので。乱数は使わない）。
fn without_dynamic(bands: serde_json::Value) -> serde_json::Value {
    let serde_json::Value::Array(mut list) = bands else {
        return bands;
    };
    for b in &mut list {
        if let Some(o) = b.as_object_mut() {
            o.remove("dynamic");
        }
    }
    serde_json::Value::Array(list)
}

/// 直線位相のランダムなチェーンのバンド（M17 段 7）：帯域を広げる（周波数 400 Hz 以上・Q 2 まで・傾き 24 dB/oct まで）。FIR の
/// 長さを 48 kHz でも 2^14 + 1 までに抑え、デバッグのビルドで重くしない。動き（M18 段 4）は外す。乱数は使わない。
fn widen_eq_bands(bands: serde_json::Value) -> serde_json::Value {
    let serde_json::Value::Array(list) = bands else {
        return bands;
    };
    let num = |x: f64| {
        let i = x as i64;
        if i as f64 == x { json!(i) } else { json!(x) }
    };
    serde_json::Value::Array(
        list.into_iter()
            .map(|mut b| {
                let f = b["freq"].as_f64().unwrap_or(1_000.0);
                let q = b["q"].as_f64().unwrap_or(0.7);
                let slope = b["slope"].as_u64().unwrap_or(12);
                if let Some(o) = b.as_object_mut() {
                    o.remove("dynamic");
                }
                b["freq"] = num(kura_engine::math::max(f, 400.0));
                b["q"] = num(kura_engine::math::min(q, 2.0));
                b["slope"] = json!(slope.min(24));
                b
            })
            .collect(),
    )
}

/// [`random_audio_op`] の、`stateful` なら 4 回に 1 回は試験の状態を運ぶ操作（[`random_stateful_op`]）を選ぶバージョン（M17 段 1。
/// 試験用のエンジン `testing::stateful::engine` で使う）。`stateful` が偽なら [`random_audio_op`] と同じ乱数の列。
pub fn random_audio_op_in(
    r: &mut ChaCha8Rng,
    shape: &Shape,
    stateful: bool,
) -> (&'static str, serde_json::Value) {
    if stateful && below(r, 4) == 0 {
        // 試験の操作とイコライザ（M17 段 2）を半々に
        if below(r, 2) == 0 {
            // 3 回に 1 回は直線位相（M17 段 7）。乱数の列を変えないよう、利得の引きから決め、バンドは乱数を使わずに広げる。
            // 動くバンド（M18 段 4）も乱数を使わずに足し、直線位相なら外す
            let bands = random_eq_bands_for(r, true);
            let g = below(r, 120);
            let linear = g.is_multiple_of(3);
            return (
                "audio.eq",
                json!({
                    "bands": if linear { widen_eq_bands(bands) } else { bands },
                    "phase": if linear { "linear" } else { "minimum" },
                    "gainDb": (g as f64 - 60.0) / 10.0 + 0.05,
                }),
            );
        }
        return random_stateful_op(r);
    }
    let (rate, frames) = match shape {
        Shape::Audio { rate, frames, .. } => (*rate, frames.max()),
        _ => (8_000, 1),
    };
    let c = kura_engine::value::AUDIO_CHUNK as u64;
    match below(r, 9) {
        0 | 1 => (
            "audio.gain",
            json!({ "db": below(r, 200) as f64 / 10.0 - 10.0 }),
        ),
        2 => {
            let start = if frames > c && below(r, 3) == 0 {
                below(r, frames / 2 / c + 1) * c
            } else {
                below(r, frames / 2 + 1)
            };
            let end = if below(r, 2) == 0 {
                serde_json::Value::Null
            } else {
                json!(start + 1 + below(r, frames.saturating_sub(start)))
            };
            ("audio.trim", json!({ "start": start, "end": end }))
        }
        3 | 4 => (
            "audio.fade",
            json!({ "fadeIn": below(r, frames / 2 + 1), "fadeOut": below(r, frames / 2 + 1), "curve": if below(r, 2) == 0 { "linear" } else { "equalPower" } }),
        ),
        5 => ("audio.mono", json!({})),
        6 => {
            let a = below(r, frames.max(2) - 1);
            (
                "audio.set_loop",
                json!({ "loop": { "start": a, "end": a + 1 + below(r, frames.max(2) - a - 1) } }),
            )
        }
        7 => {
            // デバッグのビルドで軽い比（縮めると窓が大きくなるので、8 kHz からは上げるだけ）
            let to = match rate {
                8_000 => [12_000u32, 16_000][below(r, 2) as usize],
                _ => [8_000u32, 12_000][below(r, 2) as usize],
            };
            ("audio.resample", json!({ "rate": to }))
        }
        _ => {
            let limit = if below(r, 2) == 0 {
                serde_json::Value::Null
            } else {
                json!(-(below(r, 60) as f64) / 10.0)
            };
            (
                "audio.normalize",
                json!({ "target": -(10.0 + below(r, 200) as f64 / 10.0), "peakLimit": limit }),
            )
        }
    }
}

/// ランダムな音声のチェーン：形 `shape` の音声の入力に、compile が通る音声の操作を `len` 個まで線形につなぐ。3 回に 1 回は
/// 出力に量子化（8・16・24 ビット、TPDF・ディザなし）を付ける。
pub fn random_audio_chain(engine: &Engine, r: &mut ChaCha8Rng, shape: &Shape, len: usize) -> Graph {
    audio_chain_of(engine, r, shape, len, &|_| true, false)
}

/// [`random_audio_chain`] の、試験の状態を運ぶ操作を混ぜるバージョン（M17 段 1。`engine` は `testing::stateful::engine`）。
pub fn random_stateful_chain(
    engine: &Engine,
    r: &mut ChaCha8Rng,
    shape: &Shape,
    len: usize,
) -> Graph {
    audio_chain_of(engine, r, shape, len, &|op| op != "audio.resample", true)
}

/// [`random_audio_chain`] の、リサンプルを使わないバージョン（長い音声のテスト群。デバッグのビルドで多相 FIR の全体を描くと重いため）。
pub fn random_long_audio_chain(
    engine: &Engine,
    r: &mut ChaCha8Rng,
    shape: &Shape,
    len: usize,
) -> Graph {
    audio_chain_of(engine, r, shape, len, &|op| op != "audio.resample", false)
}

fn audio_chain_of(
    engine: &Engine,
    r: &mut ChaCha8Rng,
    shape: &Shape,
    len: usize,
    allow: &dyn Fn(&str) -> bool,
    stateful: bool,
) -> Graph {
    let mut g = Graph::new_single();
    let shapes = BTreeMap::from([(InputId(0), *shape)]);
    for _ in 0..len {
        for _ in 0..16 {
            let now = engine
                .compile(&g, &shapes)
                .ok()
                .and_then(|p| p.output_shapes().first().map(|o| o.1))
                .unwrap_or(*shape);
            let (op, params) = random_audio_op_in(r, &now, stateful);
            if !allow(op) {
                continue;
            }
            let mut next = g.clone();
            if next.push_linear(op, 1, params, r.next_u64()).is_err() {
                continue;
            }
            if engine.compile(&next, &shapes).is_ok() {
                g = next;
                break;
            }
        }
    }
    if below(r, 3) == 0
        && let Some(out) = g.outputs.first_mut()
    {
        out.quantize = Some(Quantize {
            v: QUANTIZE_VERSION,
            bits: [8u16, 16, 24][below(r, 3) as usize],
            dither: if below(r, 2) == 0 {
                Dither::Tpdf
            } else {
                Dither::None
            },
            seed: r.next_u64(),
        });
    }
    g
}

/// 音声の編集の種類（テストで、どれも起きたかを数える）。
pub const AUDIO_EDIT_KINDS: &[&str] = &[
    "gain", "fade", "loop", "trim_end", "target", "params", "toggle", "replace", "remove", "add",
];

/// ランダムな音声の編集：ゲインの引数・フェードの長さ・ループ点・トリムの終わり・正規化の目標・ほかの引数の引き直し・
/// 有効の切り替えと、構造の編集操作（置き換え・消す・足す）。compile が通るものを返す（16 回試して通らなければ None）。
pub fn random_audio_edit(
    engine: &Engine,
    r: &mut ChaCha8Rng,
    g: &Graph,
    input: &Shape,
) -> Option<(Graph, &'static str)> {
    random_audio_edit_in(engine, r, g, input, false)
}

/// [`random_audio_edit`] の、試験の状態を運ぶ操作を混ぜるバージョン（M17 段 1）：置き換え・足す・引き直しで試験の操作も選び、試験の
/// 操作のノードには、表に入れない引数（wet・gainDb）だけを変える編集操作 `iir_out` も起きる。`stateful` が偽なら
/// [`random_audio_edit`] と同じ乱数の列。
pub fn random_audio_edit_in(
    engine: &Engine,
    r: &mut ChaCha8Rng,
    g: &Graph,
    input: &Shape,
    stateful: bool,
) -> Option<(Graph, &'static str)> {
    let shapes = BTreeMap::from([(InputId(0), *input)]);
    let plan = engine.compile(g, &shapes).ok()?;
    let shape_at = |k: usize| match k.checked_sub(1).and_then(|p| g.nodes.get(p)) {
        Some(n) => plan.node_shape(n.id),
        None => Some(*input),
    };
    let len = g.nodes.len();
    for _ in 0..16 {
        let i = below(r, len.max(1) as u64) as usize;
        let mut next = g.clone();
        // 6 割はノードの操作に合った引数の編集操作、ほかは有効の切り替え・同じ操作の引き直し・構造の編集操作
        let pick = match (len, below(r, 20)) {
            (0, _) => 9,
            (_, 0..=11) => match g.nodes.get(i).map(|n| n.op.as_str()) {
                Some("audio.gain") => 0,
                Some("audio.fade") => 1,
                Some("audio.set_loop") => 2,
                Some("audio.trim") => 3,
                Some("audio.normalize") => 4,
                _ => 5,
            },
            (_, 12..=14) => 6,
            (_, 15) => 5,
            (_, 16) => 7,
            (_, 17) => 8,
            _ => 9,
        };
        let kind = match pick {
            7 => {
                let node = next.nodes.get_mut(i)?;
                let (op, params) = random_audio_op_in(r, &shape_at(i)?, stateful);
                if op == node.op {
                    continue;
                }
                (node.op, node.v, node.params) = (op.to_string(), 1, params);
                relink(&mut next);
                "replace"
            }
            8 => {
                next.nodes.remove(i);
                relink(&mut next);
                "remove"
            }
            9 => {
                let at = below(r, len as u64 + 1) as usize;
                let (op, params) = random_audio_op_in(r, &shape_at(at)?, stateful);
                let id = kura_engine::doc::NodeId(next.next_id);
                next.next_id = next.next_id.checked_add(1)?;
                next.nodes.insert(
                    at,
                    kura_engine::doc::Node {
                        id,
                        op: op.to_string(),
                        v: 1,
                        params,
                        inputs: vec![kura_engine::doc::PortRef::Input { id: InputId(0) }],
                        seed: r.next_u64(),
                        enabled: true,
                        meta: None,
                    },
                );
                relink(&mut next);
                "add"
            }
            _ => {
                let (Some(node), Some(slot)) = (g.nodes.get(i), next.nodes.get_mut(i)) else {
                    continue;
                };
                let n = match shape_at(i)? {
                    Shape::Audio { frames, .. } => frames.max(),
                    _ => continue,
                };
                match (pick, node.op.as_str()) {
                    (0, "audio.gain") => {
                        slot.params = json!({ "db": below(r, 200) as f64 / 10.0 - 10.0 });
                        "gain"
                    }
                    (1, "audio.fade") => {
                        let mut p = node.params.clone();
                        let key = if below(r, 2) == 0 {
                            "fadeIn"
                        } else {
                            "fadeOut"
                        };
                        p[key] = json!(below(r, n / 2 + 1));
                        slot.params = p;
                        "fade"
                    }
                    (2, "audio.set_loop") => {
                        let a = below(r, n.max(2) - 1);
                        slot.params = json!({ "loop": { "start": a, "end": a + 1 + below(r, n.max(2) - a - 1) } });
                        "loop"
                    }
                    (3, "audio.trim") => {
                        let start = node.params.get("start").and_then(|s| s.as_u64())?;
                        if start >= n {
                            continue;
                        }
                        let end = start + 1 + below(r, n - start);
                        slot.params = json!({ "start": start, "end": end });
                        "trim_end"
                    }
                    (4, "audio.normalize") => {
                        let mut p = node.params.clone();
                        p["target"] = json!(-(10.0 + below(r, 200) as f64 / 10.0));
                        slot.params = p;
                        "target"
                    }
                    // 試験の状態を運ぶ操作の、表に入れない引数だけの編集操作（表を解き直さない）
                    (5, crate::testing::stateful::OP_ID) if below(r, 2) == 0 => {
                        let mut p = node.params.clone();
                        p["wet"] = json!([0.25, 0.5, 1.0][below(r, 3) as usize]);
                        p["gainDb"] = json!(below(r, 60) as f64 / 10.0 - 3.0);
                        slot.params = p;
                        "iir_out"
                    }
                    (5, _) => {
                        let (op, params) = random_audio_op_in(r, &shape_at(i)?, stateful);
                        if op != node.op {
                            continue;
                        }
                        slot.params = params;
                        "params"
                    }
                    (6, _) => {
                        slot.enabled = !node.enabled;
                        "toggle"
                    }
                    _ => continue,
                }
            }
        };
        if engine.compile(&next, &shapes).is_ok() {
            return Some((next, kind));
        }
    }
    None
}

/// 長さ `frames` の音声の中のランダムな区間：1 フレーム・チャンクの境 ±1・終わり・2 つの区間・ときどき全体。
pub fn random_audio_area(r: &mut ChaCha8Rng, frames: u64) -> Area {
    let c = kura_engine::value::AUDIO_CHUNK as u64;
    let n = frames.max(1);
    let one = |r: &mut ChaCha8Rng| -> Area {
        match below(r, 5) {
            0 => {
                let s = below(r, n);
                Area::span(s, s + 1)
            }
            1 => {
                // チャンクの境の前後
                let k = below(r, n.div_ceil(c) + 1) * c;
                Area::span(k.saturating_sub(1 + below(r, 2)), k + 1 + below(r, 2))
            }
            2 => Area::span(n.saturating_sub(1 + below(r, 3_000)), n),
            _ => {
                let s = below(r, n);
                Area::span(s, s + 1 + below(r, (n - s).min(20_000)))
            }
        }
    };
    match below(r, 10) {
        0 => Area::All,
        1 | 2 => one(r).union(&one(r)),
        _ => one(r),
    }
}

/// 音声の値の、範囲 `keep` に掛かるチャンクだけを有効にした値（ほかは無効。範囲の描画の入力を作る）。画像・`All` はそのまま。
pub fn only_chunks(v: &Value, keep: &Area) -> Value {
    match v {
        Value::Audio(a) if !keep.is_all() => {
            let set = kura_engine::render::audio::chunks_covering(keep, a.frames());
            Value::Audio(Arc::new(a.keep_only(&set)))
        }
        _ => v.clone(),
    }
}
