//! M21 マスク・M20 段 8 Display P3 広色域固定素材のメモリ煙テスト。

use std::collections::BTreeMap;
use std::path::Path;

use kura_engine::codec::CodecSet;
use kura_engine::doc::{DecodeOptions, InputId, OutputId};
use kura_engine::render::estimate::{EstimateSpec, Sink, Source};
use kura_engine::render::{Engine, InputValue};
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_engine::{Digest, Graph, NoMonitor, Value};
use serde_json::json;

use super::harness::*;
use super::image_basic::multilayer_graph;

/// M21（docs/editing.md §21.2・§21.7）：24MP 写真へのマスク構成 3 ケース
/// 1. `jpeg-24mp-mask-refine-jpeg`：`mask.shape(ellipse)` → `mask.paint` → `mask.refine(morph=25, feather=20)` → `layer.blend`
/// 2. `jpeg-24mp-mask-wand-fill-jpeg`：`mask.wand(contiguous=true)` → `mask.refine(morph=10, feather=12)` → マスク付き `adjust.curves`（`layer.blend`）＋`mask.color_range` → `mask.fill`
/// 3. `jpeg-24mp-mask-erase-png`：`mask.wand(contiguous=false)` ＋ `mask.shape(path)` → `mask.combine(add)` → `mask.erase`（自動 RGBA8 昇格・PNG 出力）
pub(super) fn heavy_mask_cases() -> Vec<Case> {
    use kura_engine::doc::{Node, NodeId, PortRef};
    use kura_engine::geom::IPoint;
    use kura_engine::paint::{FixedPointList, PointList};
    vec![
        Case {
            name: "jpeg-24mp-mask-refine-jpeg",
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
            graph: || {
                let mut g = Graph::new_single();
                let mut add = |op: &str, params: serde_json::Value, inputs: Vec<PortRef>| {
                    let id = NodeId(g.next_id);
                    g.next_id += 1;
                    g.nodes.push(Node {
                        id,
                        op: op.into(),
                        v: 1,
                        params,
                        inputs,
                        seed: 0,
                        enabled: true,
                        meta: None,
                    });
                    id
                };
                let adj = add(
                    "adjust.exposure",
                    json!({ "ev": 0.65 }),
                    vec![PortRef::Input { id: InputId(0) }],
                );
                let shp = add(
                    "mask.shape",
                    json!({
                        "kind": "ellipse",
                        "rect": { "x": 1500 * 256, "y": 1000 * 256, "w": 1800 * 256, "h": 1400 * 256 },
                        "antialias": true,
                        "format": "gray8"
                    }),
                    vec![PortRef::Input { id: InputId(0) }],
                );
                let pnt = add(
                    "mask.paint",
                    json!({
                        "actions": [{
                            "mode": "add",
                            "value": 255,
                            "brush": { "shape": "circle", "size": 81 },
                            "points": PointList(vec![IPoint { x: 1600, y: 1200 }, IPoint { x: 2400, y: 1800 }]),
                        }]
                    }),
                    vec![PortRef::Node { id: shp }],
                );
                let rfn = add(
                    "mask.refine",
                    json!({ "morph": 25, "feather": 20.0, "invert": false }),
                    vec![PortRef::Node { id: pnt }],
                );
                let blend = add(
                    "layer.blend",
                    json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": 0, "y": 0 } }),
                    vec![
                        PortRef::Input { id: InputId(0) },
                        PortRef::Node { id: adj },
                        PortRef::Node { id: rfn },
                    ],
                );
                g.outputs[0].from = PortRef::Node { id: blend };
                g
            },
            format_out: "jpeg",
            opts: || json!({ "quality": 90 }),
        },
        Case {
            name: "jpeg-24mp-mask-wand-fill-jpeg",
            input: Input::Encoded {
                value: || {
                    InputGen::Photo {
                        w: 6000,
                        h: 4000,
                        seed: 7,
                    }
                    .generate()
                    .unwrap()
                },
                write_opts: || json!({ "quality": 90 }),
            },
            format_in: "jpeg",
            graph: || {
                let mut g = Graph::new_single();
                let mut add = |op: &str, params: serde_json::Value, inputs: Vec<PortRef>| {
                    let id = NodeId(g.next_id);
                    g.next_id += 1;
                    g.nodes.push(Node {
                        id,
                        op: op.into(),
                        v: 1,
                        params,
                        inputs,
                        seed: 0,
                        enabled: true,
                        meta: None,
                    });
                    id
                };
                let curves = add(
                    "adjust.curves",
                    json!({ "master": [[0.0, 0.0], [0.25, 0.21], [0.75, 0.82], [1.0, 1.0]] }),
                    vec![PortRef::Input { id: InputId(0) }],
                );
                let wand = add(
                    "mask.wand",
                    json!({
                        "at": { "x": 3000, "y": 2000 },
                        "tolerance": 45,
                        "connectivity": "four",
                        "contiguous": true,
                        "format": "gray8"
                    }),
                    vec![PortRef::Input { id: InputId(0) }],
                );
                let rfn = add(
                    "mask.refine",
                    json!({ "morph": 10, "feather": 12.0, "invert": false }),
                    vec![PortRef::Node { id: wand }],
                );
                let blend = add(
                    "layer.blend",
                    json!({ "mode": "normal", "opacity": 0.9, "offset": { "x": 0, "y": 0 } }),
                    vec![
                        PortRef::Input { id: InputId(0) },
                        PortRef::Node { id: curves },
                        PortRef::Node { id: rfn },
                    ],
                );
                let cr = add(
                    "mask.color_range",
                    json!({ "color": [110, 140, 180], "tolerance": 36, "softness": 16, "format": "gray8" }),
                    vec![PortRef::Node { id: blend }],
                );
                let fill = add(
                    "mask.fill",
                    json!({ "color": [230, 150, 70, 200], "opacity": 0.65, "blend": "over" }),
                    vec![PortRef::Node { id: blend }, PortRef::Node { id: cr }],
                );
                g.outputs[0].from = PortRef::Node { id: fill };
                g
            },
            format_out: "jpeg",
            opts: || json!({ "quality": 90 }),
        },
        Case {
            name: "jpeg-24mp-mask-erase-png",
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
            graph: || {
                let mut g = Graph::new_single();
                let mut add = |op: &str, params: serde_json::Value, inputs: Vec<PortRef>| {
                    let id = NodeId(g.next_id);
                    g.next_id += 1;
                    g.nodes.push(Node {
                        id,
                        op: op.into(),
                        v: 1,
                        params,
                        inputs,
                        seed: 0,
                        enabled: true,
                        meta: None,
                    });
                    id
                };
                let wand = add(
                    "mask.wand",
                    json!({
                        "at": { "x": 3000, "y": 2000 },
                        "tolerance": 32,
                        "connectivity": "four",
                        "contiguous": false,
                        "format": "gray8"
                    }),
                    vec![PortRef::Input { id: InputId(0) }],
                );
                let poly = FixedPointList(vec![
                    IPoint {
                        x: 800 * 256,
                        y: 600 * 256,
                    },
                    IPoint {
                        x: 4200 * 256,
                        y: 900 * 256,
                    },
                    IPoint {
                        x: 3800 * 256,
                        y: 3200 * 256,
                    },
                    IPoint {
                        x: 1100 * 256,
                        y: 2900 * 256,
                    },
                ]);
                let shp = add(
                    "mask.shape",
                    json!({
                        "kind": "path",
                        "path": [poly],
                        "fillRule": "nonzero",
                        "antialias": true,
                        "format": "gray8"
                    }),
                    vec![PortRef::Input { id: InputId(0) }],
                );
                let comb = add(
                    "mask.combine",
                    json!({ "mode": "add" }),
                    vec![PortRef::Node { id: wand }, PortRef::Node { id: shp }],
                );
                let erase = add(
                    "mask.erase",
                    json!({ "opacity": 0.85 }),
                    vec![
                        PortRef::Input { id: InputId(0) },
                        PortRef::Node { id: comb },
                    ],
                );
                g.outputs[0].from = PortRef::Node { id: erase };
                g
            },
            format_out: "png",
            opts: || json!({ "compression": "fast" }),
        },
    ]
}

/// M21（docs/editing.md §21.2・§21.7）：24MP 写真へのマスク構成 3 ケース（`mask.refine`・`mask.wand`＋`mask.fill`・
/// `mask.combine`＋`mask.erase`）の通しピークが見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 以下であり、
/// 狭予算 128 MiB では落ちずに `EngineError::Limit` で安全拒否されることを確認する。
pub(super) fn photo_24mp_mask_stage1_stays_within_the_estimate() {
    const GIB: u64 = 1 << 30;
    let cases = heavy_mask_cases();
    // 各ケースが見積もり 4 GiB 以内かつ狭予算 128 MiB で Limit 拒否されることを検証
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::new().unwrap();
    let codecs = CodecSet::pinned();
    let narrow = std::sync::Arc::new(kura_engine::budget::MemoryBudget::new(128 * MIB));
    for case in &cases {
        let file = dir.path().join(format!("{}.{}", case.name, case.format_in));
        std::fs::write(&file, case.input.bytes(case.format_in)).unwrap();
        let est = estimate(case, &file);
        assert!(
            est.peak <= 4 * GIB,
            "{}: 見積もり {:.1} MiB が 4 GiB を超えています",
            case.name,
            mib(est.peak)
        );
        let (shape, _) = codecs
            .shape_path(
                &file,
                case.format_in,
                &DecodeOptions::default(),
                engine.limits(),
            )
            .unwrap();
        let plan = engine
            .compile(&(case.graph)(), &BTreeMap::from([(InputId(0), shape)]))
            .unwrap();
        let opts = (case.opts)();
        let len = std::fs::metadata(&file).unwrap().len();
        let spec = EstimateSpec::new(TASKS as u64)
            .digests(true)
            .input(
                InputId(0),
                Source::Decode {
                    codecs: &codecs,
                    format: case.format_in,
                },
            )
            .input_len(InputId(0), len)
            .output(
                OutputId(0),
                Sink::Encode {
                    codecs: &codecs,
                    format: case.format_out,
                    opts: &opts,
                },
            );
        let denied = engine.admit(
            &plan,
            &spec,
            &narrow,
            kura_engine::budget::Class::Bulk,
            &NoMonitor,
        );
        assert!(
            matches!(denied, Err(kura_engine::EngineError::Limit(_))),
            "{}: 狭予算 128 MiB で Limit 拒否されませんでした: {denied:?}",
            case.name
        );
    }
    run_peak_cases(&cases);
}

/// M20 段 8：作業色空間 Display P3（広色域 Adobe RGB 主入力＋sRGB `InputRole::Fixed` 固定素材 2 枚）＋
/// 10 レイヤー疎／固定／ダイヤモンド調整＋`color.convert(srgb)` 文書を組み立てる。
pub(super) fn multilayer_color_fixed_graph(
    w: u32,
    h: u32,
    fixed1_hash: Digest,
    fixed2_hash: Digest,
    top_ev: f64,
    end_convert_srgb: bool,
) -> Graph {
    use kura_engine::doc::{
        Expand, FormatChoice, InputRole, InputSlot, Node, NodeId, OutputSpec, PortRef, RULES,
        SCHEMA, WorkingColorSpace,
    };
    use kura_engine::geom::IPoint;
    use kura_engine::paint::{Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool};
    let mut g = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![
            InputSlot {
                id: InputId(0),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            },
            InputSlot {
                id: InputId(1),
                role: InputRole::Fixed { hash: fixed1_hash },
                decode: DecodeOptions::default(),
            },
            InputSlot {
                id: InputId(2),
                role: InputRole::Fixed { hash: fixed2_hash },
                decode: DecodeOptions::default(),
            },
        ],
        nodes: Vec::new(),
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Input { id: InputId(0) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 1,
        working_color_space: Some(WorkingColorSpace::DisplayP3),
    };
    let push_node = |g: &mut Graph,
                     op: &str,
                     params: serde_json::Value,
                     inputs: Vec<PortRef>,
                     seed: u64|
     -> NodeId {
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
    };
    let stroke = |pts: &[(i64, i64)], size: u8, rgba: [u8; 4]| PaintAction::Stroke {
        tool: Tool::Pen,
        color: Some(PaintColor::Rgba(rgba)),
        brush: Brush {
            size,
            shape: BrushShape::Circle,
        },
        blend: Blend::Over,
        pixel_perfect: false,
        frame: 0,
        points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
    };

    let mut spine = PortRef::Input { id: InputId(0) };
    let wi = i64::from(w);
    let hi = i64::from(h);
    for i in 0..5usize {
        let sb = (i as u64 + 1) * 100;
        let y0 = ((i as i64 * 7 + 1) * hi / 42).clamp(16, hi - 64);
        let x0 = wi / 20;
        let x1 = wi * 4 / 5;
        let (top_ref, mask_ref, (ox, oy)) = match i {
            1 => (PortRef::Input { id: InputId(1) }, None, (wi / 6, hi / 6)),
            3 => {
                let c1 = push_node(
                    &mut g,
                    "color.convert",
                    json!({ "target": "adobeRgb" }),
                    vec![PortRef::Input { id: InputId(2) }],
                    sb + 1,
                );
                let c2 = push_node(
                    &mut g,
                    "color.convert",
                    json!({ "target": "displayP3" }),
                    vec![PortRef::Node { id: c1 }],
                    sb + 2,
                );
                let bl = push_node(
                    &mut g,
                    "filter.gaussian_blur",
                    json!({ "radius": 8.0 }),
                    vec![PortRef::Node { id: c2 }],
                    sb + 3,
                );
                (PortRef::Node { id: bl }, None, (wi / 2, hi / 3))
            }
            _ => {
                let blk = push_node(
                    &mut g,
                    "image.blank",
                    json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
                    vec![],
                    sb + 1,
                );
                let painted = push_node(
                    &mut g,
                    "paint.actions",
                    json!({ "actions": [
                        stroke(&[(x0, y0), (x1, y0 + hi / 100)], 24, [235, 90, 50, 230]),
                        stroke(&[(wi / 2, y0), (wi / 2 + wi / 30, y0 + hi / 5)], 24, [60, 170, 235, 220]),
                    ] }),
                    vec![PortRef::Node { id: blk }],
                    sb + 2,
                );
                let top = if i == 4 {
                    push_node(
                        &mut g,
                        "adjust.exposure",
                        json!({ "ev": top_ev }),
                        vec![PortRef::Node { id: painted }],
                        sb + 3,
                    )
                } else {
                    painted
                };
                let mask = if i == 4 {
                    let mblk = push_node(
                        &mut g,
                        "image.blank",
                        json!({ "width": w, "height": h, "format": "gray8", "color": [0, 0, 0, 255] }),
                        vec![],
                        sb + 4,
                    );
                    let mp = push_node(
                        &mut g,
                        "paint.actions",
                        json!({ "actions": [stroke(&[(x0, y0), (x1, y0 + hi / 100)], 32, [220, 220, 220, 255])] }),
                        vec![PortRef::Node { id: mblk }],
                        sb + 5,
                    );
                    Some(PortRef::Node { id: mp })
                } else {
                    None
                };
                (PortRef::Node { id: top }, mask, (0, 0))
            }
        };
        let mut ins = vec![spine, top_ref];
        if let Some(m) = mask_ref {
            ins.push(m);
        }
        let blend = push_node(
            &mut g,
            "layer.blend",
            json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": ox, "y": oy } }),
            ins,
            sb + 40,
        );
        spine = PortRef::Node { id: blend };
        if i < 4 {
            spine = match i {
                0 => PortRef::Node {
                    id: push_node(
                        &mut g,
                        "adjust.exposure",
                        json!({ "ev": 0.15 }),
                        vec![spine],
                        sb + 50,
                    ),
                },
                1 => {
                    let toned = push_node(
                        &mut g,
                        "adjust.tone",
                        json!({ "contrast": 10.0, "highlights": -10.0, "shadows": 12.0 }),
                        vec![spine],
                        sb + 50,
                    );
                    let mblk = push_node(
                        &mut g,
                        "image.blank",
                        json!({ "width": w, "height": h, "format": "gray8", "color": [0, 0, 0, 255] }),
                        vec![],
                        sb + 51,
                    );
                    let mp = push_node(
                        &mut g,
                        "paint.actions",
                        json!({ "actions": [stroke(&[(x0, y0), (x1, y0 + hi / 100)], 32, [200, 200, 200, 255])] }),
                        vec![PortRef::Node { id: mblk }],
                        sb + 52,
                    );
                    PortRef::Node {
                        id: push_node(
                            &mut g,
                            "layer.blend",
                            json!({ "mode": "normal", "opacity": 0.90, "offset": { "x": 0, "y": 0 } }),
                            vec![spine, PortRef::Node { id: toned }, PortRef::Node { id: mp }],
                            sb + 53,
                        ),
                    }
                }
                2 => PortRef::Node {
                    id: push_node(
                        &mut g,
                        "adjust.hsl",
                        json!({ "mode": "adjust", "saturation": 8.0 }),
                        vec![spine],
                        sb + 50,
                    ),
                },
                _ => PortRef::Node {
                    id: push_node(
                        &mut g,
                        "adjust.vibrance",
                        json!({ "vibrance": 12.0 }),
                        vec![spine],
                        sb + 50,
                    ),
                },
            };
        }
    }
    if end_convert_srgb {
        let conv = push_node(
            &mut g,
            "color.convert",
            json!({ "target": "srgb" }),
            vec![spine],
            9_901,
        );
        spine = PortRef::Node { id: conv };
    }
    g.outputs[0].from = spine;
    g
}

pub(super) const COLOR_FIXED_CASE: &str = "jpeg-24mp-10layer-p3-fixed-jpeg";

/// 子プロセス（M20 段 8：24MP 色管理 Display P3＋複数固定素材の読む・描く・書く通し）。
pub(super) fn multilayer_color_fixed_child() {
    let (Some(spec), Some(dir_os)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
    else {
        return;
    };
    let Some((name, stage)) = spec.split_once(':') else {
        return;
    };
    if name != COLOR_FIXED_CASE {
        return;
    }
    let dir = Path::new(&dir_os);
    let p0 = dir.join("primary.jpg");
    let p1 = dir.join("fixed1.png");
    let p2 = dir.join("fixed2.png");
    let h1 = Digest(*blake3::hash(&std::fs::read(&p1).unwrap()).as_bytes());
    let h2 = Digest(*blake3::hash(&std::fs::read(&p2).unwrap()).as_bytes());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(TASKS)
        .build()
        .unwrap();
    let engine = Engine::new().unwrap();
    let codecs = CodecSet::pinned();
    let graph = multilayer_color_fixed_graph(6000, 4000, h1, h2, 0.25, true);
    pool.install(|| {
        if stage == "base" {
            return;
        }
        let decode = DecodeOptions::default();
        let files: [(InputId, &Path, &str); 3] = [
            (InputId(0), &p0, "jpeg"),
            (InputId(1), &p1, "png"),
            (InputId(2), &p2, "png"),
        ];
        let mut shapes = BTreeMap::new();
        let mut inputs = BTreeMap::new();
        for &(id, path, fmt) in &files {
            let (shape, _) = codecs
                .shape_path(path, fmt, &decode, engine.limits())
                .unwrap();
            shapes.insert(id, shape);
        }
        let plan = engine.compile(&graph, &shapes).unwrap();
        for &(id, path, fmt) in &files {
            let (value, _) = codecs
                .decode_path(path, fmt, &decode, engine.limits(), &NoMonitor)
                .unwrap();
            inputs.insert(
                id,
                InputValue {
                    value,
                    source: Digest::default(),
                },
            );
        }
        if stage == "decode" {
            return;
        }
        let rendered = engine.render(&plan, &inputs, &NoMonitor).unwrap();
        let (bytes, _) = codecs
            .encode_bytes(
                &rendered.outputs[0].value,
                "jpeg",
                &json!({ "quality": 90 }),
                &NoMonitor,
            )
            .unwrap();
        assert!(!bytes.is_empty());
    });
}

/// M20 段 8（docs/editing.md §20.8〜§20.9・NFR-17）：24MP 10 レイヤー＋`WorkingColorSpace::DisplayP3`
/// （広色域 Adobe RGB 主入力＋sRGB `InputRole::Fixed` 固定素材 2 枚＋`color.convert(srgb)`）の保存通しが
/// 見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 内に収まり、狭予算（128 MiB）では `Limit` で安全拒否されることを確認する。
/// `cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_multilayer_color_fixed_stays_within_the_estimate -- --ignored --nocapture`。
pub(super) fn photo_24mp_multilayer_color_fixed_stays_within_the_estimate() {
    use std::sync::Arc;

    use kura_engine::EngineError;
    use kura_engine::budget::MemoryBudget;
    use kura_engine::imaging::color::{ColorSpace, standard_icc};
    use kura_engine::value::{Image, ImageMeta};

    const GIB: u64 = 1 << 30;
    let dir = tempfile::tempdir().unwrap();
    let codecs = CodecSet::pinned();

    // 1. 広色域 Adobe RGB 24MP JPEG + sRGB 固定素材 PNG × 2 を用意
    let Value::Image(photo_img) = InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 28,
    }
    .generate()
    .unwrap() else {
        panic!("写真値が画像ではありません");
    };
    let primary_val = Value::Image(Arc::new(Image {
        px: photo_img.px.clone(),
        meta: ImageMeta {
            icc: Some(standard_icc(ColorSpace::AdobeRgb)),
            ..ImageMeta::default()
        },
    }));
    let p0 = dir.path().join("primary.jpg");
    std::fs::write(
        &p0,
        codecs
            .encode_bytes(&primary_val, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
            .unwrap()
            .0,
    )
    .unwrap();

    let write_fixed = |name: &str, seed: u64| -> (std::path::PathBuf, Digest) {
        let Value::Image(im) = InputGen::Noise {
            w: 1500,
            h: 1000,
            fmt: PixelFormat::Rgba8,
            seed,
        }
        .generate()
        .unwrap() else {
            panic!("固定素材が画像ではありません");
        };
        let tagged = Value::Image(Arc::new(Image {
            px: im.px.clone(),
            meta: ImageMeta {
                icc: Some(standard_icc(ColorSpace::Srgb)),
                ..ImageMeta::default()
            },
        }));
        let bytes = codecs
            .encode_bytes(
                &tagged,
                "png",
                &json!({ "compression": "fast" }),
                &NoMonitor,
            )
            .unwrap()
            .0;
        let p = dir.path().join(name);
        std::fs::write(&p, &bytes).unwrap();
        (p, Digest(*blake3::hash(&bytes).as_bytes()))
    };
    let (p1, h1) = write_fixed("fixed1.png", 201);
    let (p2, h2) = write_fixed("fixed2.png", 202);

    // 2. 見積もりと狭予算 Limit 確認
    let engine = Engine::new().unwrap();
    let decode = DecodeOptions::default();
    let graph = multilayer_color_fixed_graph(6000, 4000, h1, h2, 0.25, true);
    let files: [(InputId, &Path, &str); 3] = [
        (InputId(0), &p0, "jpeg"),
        (InputId(1), &p1, "png"),
        (InputId(2), &p2, "png"),
    ];
    let mut shapes = BTreeMap::new();
    let mut spec = EstimateSpec::new(TASKS as u64).digests(true);
    for &(id, path, fmt) in &files {
        let (shape, _) = codecs
            .shape_path(path, fmt, &decode, engine.limits())
            .unwrap();
        shapes.insert(id, shape);
        let len = std::fs::metadata(path).unwrap().len();
        spec = spec
            .input(
                id,
                Source::Decode {
                    codecs: &codecs,
                    format: fmt,
                },
            )
            .input_len(id, len);
    }
    let opts = json!({ "quality": 90 });
    let spec = spec.output(
        OutputId(0),
        Sink::Encode {
            codecs: &codecs,
            format: "jpeg",
            opts: &opts,
        },
    );
    let plan = engine.compile(&graph, &shapes).unwrap();
    let est = engine.estimate(&plan, &spec, None).unwrap();
    assert!(
        est.peak <= 4 * GIB,
        "見積もり {:.1} MiB が 4 GiB を超えています",
        mib(est.peak)
    );
    // 狭予算（128 MiB）では Limit で安全拒否されること
    let narrow = Arc::new(MemoryBudget::new(128 * MIB));
    let denied = engine.admit(
        &plan,
        &spec,
        &narrow,
        kura_engine::budget::Class::Bulk,
        &NoMonitor,
    );
    assert!(
        matches!(denied, Err(EngineError::Limit(_))),
        "狭予算 128 MiB で Limit 拒否されませんでした: {denied:?}"
    );

    // 3. 子プロセス実測
    let run_stage = |stage: &str| -> Option<u64> {
        let exe = std::env::current_exe().unwrap();
        let out = time_l()
            .arg(exe)
            .args([
                "--exact",
                "mem_smoke::tests::multilayer_color_fixed_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(CASE_ENV, format!("{COLOR_FIXED_CASE}:{stage}"))
            .env(FILE_ENV, dir.path())
            .output()
            .ok()?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        let fp = stderr
            .lines()
            .find(|l| l.contains("peak memory footprint"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())?;
        assert!(
            out.status.success(),
            "{COLOR_FIXED_CASE}（{stage}）: {stderr}"
        );
        Some(fp)
    };
    let (Some(base), Some(decode_fp), Some(run_fp)) =
        (run_stage("base"), run_stage("decode"), run_stage("run"))
    else {
        eprintln!("/usr/bin/time -l が使えないので見送ります");
        return;
    };
    let (decoded, used) = (decode_fp.saturating_sub(base), run_fp.saturating_sub(base));
    eprintln!(
        "{COLOR_FIXED_CASE}: 読む {:.1} MiB（見積もり {:.1}）・通し {:.1} MiB（見積もり {:.1}：描く {:.1}・書く {:.1}・持ち越し {:.1}＋{:.1}）・基準 {:.1} MiB・狭予算 128 MiB Limit 拒否 OK",
        mib(decoded),
        mib(est.decode),
        mib(used),
        mib(est.peak),
        mib(est.render),
        mib(est.encode),
        mib(est.carried_decode),
        mib(est.carried_render),
        mib(base),
    );
    assert!(
        decoded <= bound(est.decode),
        "{COLOR_FIXED_CASE}: 読む段の実測 {decoded} > 見積もり {} × 1.25 + 4 MiB",
        est.decode
    );
    assert!(
        used <= bound(est.peak),
        "{COLOR_FIXED_CASE}: 通しの実測 {used} > 見積もり {} × 1.25 + 4 MiB",
        est.peak
    );
    assert!(
        used <= 4 * GIB,
        "{COLOR_FIXED_CASE}: 通しの実測 {:.1} MiB > 予算 4 GiB",
        mib(used)
    );
}

/// M20 段 4（docs/editing.md §20.4・§20.9）：現行の `budget::default_reserved`（`min(1 GiB, 予算 / 2)`）で
/// 24MP 10 レイヤー・20 レイヤー（レベル 2 プレビュードラッグ・レベル 0 100% ズーム部分ドラッグ・レベル 0 全体）および
/// 24MP フルサイズ固定素材 3 枚重ねが追い出しスラッシングや `Limit` なく収まることを実測する。
/// `cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_multilayer_editor_reserved_check -- --ignored --nocapture`。
pub(super) fn photo_24mp_multilayer_editor_reserved_check() {
    use kura_engine::budget::{MemoryBudget, default_reserved};
    use kura_engine::geom::IRect;
    use kura_engine::render::cache::{FingerprintedInput, NodeCache};
    use kura_engine::render::estimate::CacheLease;
    use kura_engine::render::region::Area;
    use kura_engine::render::view::ViewRequest;

    const GIB: u64 = 1 << 30;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(TASKS)
        .build()
        .unwrap();
    let engine = Engine::new().unwrap();
    let photo = InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 24,
    }
    .generate()
    .unwrap();
    let shapes = BTreeMap::from([(InputId(0), photo.shape())]);
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(photo.clone(), Digest([24; 32])).unwrap(),
    )]);

    for (label, total_budget) in [("8GB-Mac(2GiB)", 2 * GIB), ("16GB-Mac(4GiB)", 4 * GIB)] {
        let reserved = default_reserved(total_budget);
        assert_eq!(reserved, GIB);
        for (name, sparse_layers, rgba_spine, extra_24mp_fixed) in [
            ("10layer-rgba", 5usize, true, 0usize),
            ("20layer-rgba", 10usize, true, 0usize),
            ("10layer-rgba+3x24MP-fixed", 5usize, true, 3usize),
        ] {
            let budget = MemoryBudget::new(total_budget);
            budget.set_reserved(reserved).unwrap();
            // エディタ実運用（kura-core/src/edit/editor/open.rs の finish_open）と同じ：
            // 入力（主入力＋固定素材）を register_external し、CacheLease::open(&budget, &mut cache, reserved) で開く
            let mut cache = NodeCache::new(0);
            let mut ext = cache.register_external(&photo);
            let mut extra_vals = Vec::with_capacity(extra_24mp_fixed);
            for k in 0..extra_24mp_fixed {
                let fixed = InputGen::Noise {
                    w: 6000,
                    h: 4000,
                    fmt: PixelFormat::Rgba8,
                    seed: 100 + k as u64,
                }
                .generate()
                .unwrap();
                ext += cache.register_external(&fixed);
                extra_vals.push(fixed);
            }
            let mut lease = CacheLease::open(&budget, &mut cache, reserved).unwrap();

            let g0 = multilayer_graph(6000, 4000, sparse_layers, true, rgba_spine, 0.2);
            // 最上層のブランチ（最終 blend の入力 1）の adjust.exposure を focus にする
            let focus_node = match g0.outputs[0].from {
                kura_engine::doc::PortRef::Node { id } => {
                    let last_blend = g0.nodes.iter().find(|n| n.id == id).unwrap();
                    match last_blend.inputs[1] {
                        kura_engine::doc::PortRef::Node { id: top_id } => top_id,
                        _ => unreachable!(),
                    }
                }
                _ => unreachable!(),
            };
            let p0 = engine.compile(&g0, &shapes).unwrap();
            let lp0 = engine.plan_level(&p0, 2).unwrap();
            assert_eq!(lp0.fallback, None);

            // (1) レベル 2 プレビュー初回 + 4 回の最上段ドラッグ
            let spec_lv2 = EstimateSpec::new(TASKS as u64).all_inputs(&lp0.plan, Source::Held);
            let est_lv2 = engine
                .admit_cached(&lp0.plan, &spec_lv2, &inputs, &mut cache, &mut lease)
                .unwrap();
            let req_lv2 = ViewRequest::whole(OutputId(0), Some(focus_node));
            let first_lv2 = pool
                .install(|| {
                    engine.render_view(&lp0.plan, &inputs, &mut cache, &req_lv2, None, &NoMonitor)
                })
                .unwrap();
            lease.settle(&mut cache).unwrap();
            let mut prev_lv2 = first_lv2.view;
            let mut drag_ms = Vec::new();
            for step in 1..=4 {
                let gk = multilayer_graph(
                    6000,
                    4000,
                    sparse_layers,
                    true,
                    rgba_spine,
                    0.2 + 0.1 * step as f64,
                );
                let pk = engine.compile(&gk, &shapes).unwrap();
                let lpk = engine.plan_level(&pk, 2).unwrap();
                let spec = EstimateSpec::new(TASKS as u64).all_inputs(&lpk.plan, Source::Held);
                engine
                    .admit_cached(&lpk.plan, &spec, &inputs, &mut cache, &mut lease)
                    .unwrap();
                let t0 = std::time::Instant::now();
                let vk = pool
                    .install(|| {
                        engine.render_view(
                            &lpk.plan,
                            &inputs,
                            &mut cache,
                            &req_lv2,
                            Some(&prev_lv2),
                            &NoMonitor,
                        )
                    })
                    .unwrap();
                drag_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                lease.settle(&mut cache).unwrap();
                assert_eq!(
                    vk.stats.misses, 2,
                    "{label} {name} lv2 step={step}: 最上段 2 ノードのみ（下層 0 再計算）"
                );
                prev_lv2 = vk.view;
            }
            let lv2_cache_mib = mib(cache.bytes());
            let lv2_pin_mib = mib(cache.pinned_bytes());
            let lv2_evicted = cache.stats().evicted;

            // (2) レベル 0（100% ズーム 1500×1000 ビューポート）初回 + 2 回ドラッグ
            let spec_lv0_vp = EstimateSpec::new(TASKS as u64)
                .all_inputs(&p0, Source::Held)
                .area(
                    OutputId(0),
                    Area::rect(0, IRect::new(2000, 1500, 1500, 1000)),
                );
            let est_lv0_vp = engine
                .admit_cached(&p0, &spec_lv0_vp, &inputs, &mut cache, &mut lease)
                .unwrap();
            let req_lv0_vp = ViewRequest {
                output: OutputId(0),
                area: Area::rect(0, IRect::new(2000, 1500, 1500, 1000)),
                focus: Some(focus_node),
            };
            let first_lv0 = pool
                .install(|| {
                    engine.render_view(&p0, &inputs, &mut cache, &req_lv0_vp, None, &NoMonitor)
                })
                .unwrap();
            lease.settle(&mut cache).unwrap();
            let mut prev_lv0 = first_lv0.view;
            let mut lv0_vp_ms = Vec::new();
            for step in 1..=2 {
                let gk = multilayer_graph(
                    6000,
                    4000,
                    sparse_layers,
                    true,
                    rgba_spine,
                    0.6 + 0.1 * step as f64,
                );
                let pk = engine.compile(&gk, &shapes).unwrap();
                let spec = EstimateSpec::new(TASKS as u64)
                    .all_inputs(&pk, Source::Held)
                    .area(
                        OutputId(0),
                        Area::rect(0, IRect::new(2000, 1500, 1500, 1000)),
                    );
                engine
                    .admit_cached(&pk, &spec, &inputs, &mut cache, &mut lease)
                    .unwrap();
                let t0 = std::time::Instant::now();
                let vk = pool
                    .install(|| {
                        engine.render_view(
                            &pk,
                            &inputs,
                            &mut cache,
                            &req_lv0_vp,
                            Some(&prev_lv0),
                            &NoMonitor,
                        )
                    })
                    .unwrap();
                lv0_vp_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                lease.settle(&mut cache).unwrap();
                prev_lv0 = vk.view;
            }
            let lv0_cache_mib = mib(cache.bytes());
            let lv0_pin_mib = mib(cache.pinned_bytes());

            // (3) レベル 0 全体（admit_cached 通ることの確認）
            let spec_lv0_all = EstimateSpec::new(TASKS as u64).all_inputs(&p0, Source::Held);
            let est_lv0_all = engine
                .admit_cached(&p0, &spec_lv0_all, &inputs, &mut cache, &mut lease)
                .unwrap();
            lease.settle(&mut cache).unwrap();

            eprintln!(
                "reserved-check {label} {name}: ext={:.1}MiB cap={:.0}MiB | lv2 est={:.1}MiB cache={:.1}MiB pin={:.1}MiB evict={lv2_evicted} drag_ms={drag_ms:.2?} | lv0_vp est={:.1}MiB cache={:.1}MiB pin={:.1}MiB drag_ms={lv0_vp_ms:.2?} | lv0_all est={:.1}MiB (budget={:.0}MiB reserved={:.0}MiB)",
                mib(ext),
                mib(cache.capacity()),
                mib(est_lv2.peak),
                lv2_cache_mib,
                lv2_pin_mib,
                mib(est_lv0_vp.peak),
                lv0_cache_mib,
                lv0_pin_mib,
                mib(est_lv0_all.peak),
                mib(total_budget),
                mib(reserved),
            );
            assert!(
                cache.pinned_bytes() <= cache.capacity() / 2 + 1,
                "レベル 0 ピンがキャッシュ上限の 50% を超えない"
            );
            drop(extra_vals);
        }

        // (M20 段 8) 作業色空間 Display P3（広色域 Adobe RGB 主入力＋sRGB 固定素材 2 枚）のエディタ予約枠確認
        {
            use std::sync::Arc;

            use kura_engine::imaging::color::{ColorSpace, standard_icc};
            use kura_engine::value::{Image, ImageMeta};

            let Value::Image(p_img) = &photo else {
                unreachable!();
            };
            let photo_adobe = Value::Image(Arc::new(Image {
                px: p_img.px.clone(),
                meta: ImageMeta {
                    icc: Some(standard_icc(ColorSpace::AdobeRgb)),
                    ..ImageMeta::default()
                },
            }));
            let make_fixed = |seed| {
                let Value::Image(im) = InputGen::Noise {
                    w: 1500,
                    h: 1000,
                    fmt: PixelFormat::Rgba8,
                    seed,
                }
                .generate()
                .unwrap() else {
                    unreachable!();
                };
                Value::Image(Arc::new(Image {
                    px: im.px.clone(),
                    meta: ImageMeta {
                        icc: Some(standard_icc(ColorSpace::Srgb)),
                        ..ImageMeta::default()
                    },
                }))
            };
            let f1 = make_fixed(301);
            let f2 = make_fixed(302);
            let h1 = Digest([0xD1; 32]);
            let h2 = Digest([0xD2; 32]);
            let p3_shapes = BTreeMap::from([
                (InputId(0), photo_adobe.shape()),
                (InputId(1), f1.shape()),
                (InputId(2), f2.shape()),
            ]);
            let p3_inputs = BTreeMap::from([
                (
                    InputId(0),
                    FingerprintedInput::new(photo_adobe.clone(), Digest([0xD0; 32])).unwrap(),
                ),
                (InputId(1), FingerprintedInput::new(f1.clone(), h1).unwrap()),
                (InputId(2), FingerprintedInput::new(f2.clone(), h2).unwrap()),
            ]);

            let budget = MemoryBudget::new(total_budget);
            budget.set_reserved(reserved).unwrap();
            let mut cache = NodeCache::new(0);
            let ext = cache.register_external(&photo_adobe)
                + cache.register_external(&f1)
                + cache.register_external(&f2);
            let mut lease = CacheLease::open(&budget, &mut cache, reserved).unwrap();

            let g0 = multilayer_color_fixed_graph(6000, 4000, h1, h2, 0.2, false);
            let focus_node = match g0.outputs[0].from {
                kura_engine::doc::PortRef::Node { id } => {
                    let last_blend = g0.nodes.iter().find(|n| n.id == id).unwrap();
                    match last_blend.inputs[1] {
                        kura_engine::doc::PortRef::Node { id: top_id } => top_id,
                        _ => unreachable!(),
                    }
                }
                _ => unreachable!(),
            };
            let p0 = engine.compile(&g0, &p3_shapes).unwrap();
            let lp0 = engine.plan_level(&p0, 2).unwrap();
            assert_eq!(lp0.fallback, None);
            let spec_lv2 = EstimateSpec::new(TASKS as u64).all_inputs(&lp0.plan, Source::Held);
            let est_lv2 = engine
                .admit_cached(&lp0.plan, &spec_lv2, &p3_inputs, &mut cache, &mut lease)
                .unwrap();
            let req_lv2 = ViewRequest::whole(OutputId(0), Some(focus_node));
            let first_lv2 = pool
                .install(|| {
                    engine.render_view(
                        &lp0.plan, &p3_inputs, &mut cache, &req_lv2, None, &NoMonitor,
                    )
                })
                .unwrap();
            lease.settle(&mut cache).unwrap();
            let mut prev_lv2 = first_lv2.view;
            let mut drag_ms = Vec::new();
            for step in 1..=4 {
                let gk = multilayer_color_fixed_graph(
                    6000,
                    4000,
                    h1,
                    h2,
                    0.2 + 0.1 * step as f64,
                    false,
                );
                let pk = engine.compile(&gk, &p3_shapes).unwrap();
                let lpk = engine.plan_level(&pk, 2).unwrap();
                let spec = EstimateSpec::new(TASKS as u64).all_inputs(&lpk.plan, Source::Held);
                engine
                    .admit_cached(&lpk.plan, &spec, &p3_inputs, &mut cache, &mut lease)
                    .unwrap();
                let t0 = std::time::Instant::now();
                let vk = pool
                    .install(|| {
                        engine.render_view(
                            &lpk.plan,
                            &p3_inputs,
                            &mut cache,
                            &req_lv2,
                            Some(&prev_lv2),
                            &NoMonitor,
                        )
                    })
                    .unwrap();
                drag_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                lease.settle(&mut cache).unwrap();
                assert_eq!(
                    vk.stats.misses, 2,
                    "{label} 10layer-p3+2xFixed-srgb lv2 step={step}: 最上段 2 ノードのみ（下層＋変換入力 0 再計算）"
                );
                prev_lv2 = vk.view;
            }
            let lv2_cache_mib = mib(cache.bytes());
            let lv2_pin_mib = mib(cache.pinned_bytes());
            let lv2_evicted = cache.stats().evicted;

            let spec_lv0_all = EstimateSpec::new(TASKS as u64).all_inputs(&p0, Source::Held);
            let est_lv0_all = engine
                .admit_cached(&p0, &spec_lv0_all, &p3_inputs, &mut cache, &mut lease)
                .unwrap();
            lease.settle(&mut cache).unwrap();

            eprintln!(
                "reserved-check {label} 10layer-p3+2xFixed-srgb: ext={:.1}MiB cap={:.0}MiB | lv2 est={:.1}MiB cache={:.1}MiB pin={:.1}MiB evict={lv2_evicted} drag_ms={drag_ms:.2?} | lv0_all est={:.1}MiB (budget={:.0}MiB reserved={:.0}MiB)",
                mib(ext),
                mib(cache.capacity()),
                mib(est_lv2.peak),
                lv2_cache_mib,
                lv2_pin_mib,
                mib(est_lv0_all.peak),
                mib(total_budget),
                mib(reserved),
            );
            assert_eq!(
                lv2_evicted, 0,
                "{label} Display P3 レベル 2 で追い出しが起きています"
            );
        }
    }
}
