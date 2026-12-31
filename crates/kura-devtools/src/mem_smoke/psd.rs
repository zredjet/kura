//! M22 レイヤー付き PSD 書き出し・展開読み・目視サンプル生成のメモリ煙テスト。

use std::collections::BTreeMap;
use std::path::Path;

use kura_engine::codec::CodecSet;
use kura_engine::doc::{DecodeOptions, InputId, OutputId};
use kura_engine::render::InputValue;
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_engine::{Digest, Graph, NoMonitor, Value};
use serde_json::json;

use super::audio::RESULT_MARK;
use super::batch::BUDGET_ENV;
use super::harness::*;

/// M22 段 4 用：背景＋`pairs` 組の（疎画素レイヤー［非通常合成モード含む］＋マスク付き調整レイヤー［E1 焼き込み］）
/// ＝合計 `1 + 2 * pairs` 層のスキーマ 5 レイヤー文書を組み立てる。
pub(super) fn psd_multilayer_graph(w: u32, h: u32, pairs: usize) -> Graph {
    use kura_engine::doc::{LayerRole, Node, NodeId, NodeMeta, PortRef};
    use kura_engine::geom::IPoint;
    use kura_engine::paint::{Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool};

    let mut g = Graph::new_single();
    let push_node = |g: &mut Graph,
                     op: &str,
                     v: u16,
                     params: serde_json::Value,
                     inputs: Vec<PortRef>,
                     seed: u64,
                     meta: Option<NodeMeta>|
     -> NodeId {
        let id = NodeId(g.next_id);
        g.next_id += 1;
        g.nodes.push(Node {
            id,
            op: op.to_string(),
            v,
            enabled: true,
            params,
            inputs,
            seed,
            meta,
        });
        id
    };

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

    let modes = ["normal", "multiply", "screen", "overlay", "softLight"];
    let mut spine = PortRef::Input { id: InputId(0) };

    for i in 0..pairs {
        let seed_base = (i as u64 + 1) * 200;
        // 1. 疎な画素レイヤー（全面 Tile::Zero → 一部ストローク）
        let blk = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            seed_base + 1,
            None,
        );
        let y0 = ((i as i64 * 7 + 1) * i64::from(h) / ((pairs as i64) * 8 + 2))
            .clamp(16, i64::from(h).saturating_sub(64));
        let x1 = (i64::from(w) * 3 / 4).max(32);
        let painted = push_node(
            &mut g,
            "paint.actions",
            1,
            json!({ "actions": [
                stroke(&[(32, y0), (x1, y0 + 24)], 24, [235, 90, 50, 230]),
                stroke(&[(x1 / 2, y0), (x1 / 2 + 240, y0 + 360)], 24, [60, 170, 235, 220]),
            ] }),
            vec![PortRef::Node { id: blk }],
            seed_base + 2,
            None,
        );
        let mode = modes[i % modes.len()];
        let px_blend = push_node(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": mode, "opacity": 0.85, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            vec![spine, PortRef::Node { id: painted }],
            seed_base + 3,
            Some(NodeMeta {
                name: Some(format!("画素レイヤー {}", i + 1)),
                locked: false,
                role: Some(LayerRole::Pixel),
            }),
        );
        spine = PortRef::Node { id: px_blend };

        // 2. マスク付き調整レイヤー（E1 焼き込み対象）
        let adj = match i % 4 {
            0 => push_node(
                &mut g,
                "adjust.exposure",
                1,
                json!({ "ev": 0.2 }),
                vec![spine],
                seed_base + 10,
                None,
            ),
            1 => push_node(
                &mut g,
                "adjust.tone",
                1,
                json!({ "contrast": 10.0, "highlights": -10.0, "shadows": 12.0 }),
                vec![spine],
                seed_base + 10,
                None,
            ),
            2 => push_node(
                &mut g,
                "adjust.hsl",
                1,
                json!({ "mode": "adjust", "saturation": 8.0 }),
                vec![spine],
                seed_base + 10,
                None,
            ),
            _ => push_node(
                &mut g,
                "adjust.vibrance",
                1,
                json!({ "vibrance": 12.0 }),
                vec![spine],
                seed_base + 10,
                None,
            ),
        };
        let mut adj_ins = vec![spine, PortRef::Node { id: adj }];
        if i % 2 == 1 {
            let shape_mask = push_node(
                &mut g,
                "mask.shape",
                1,
                json!({
                    "kind": "rect",
                    "rect": {
                        "x": i64::from(w / 6) * 256,
                        "y": i64::from(h / 6) * 256,
                        "w": i64::from(w / 2) * 256,
                        "h": i64::from(h / 2) * 256
                    },
                    "antialias": true,
                    "format": "gray8"
                }),
                vec![spine],
                seed_base + 11,
                None,
            );
            adj_ins.push(PortRef::Node { id: shape_mask });
        }
        let adj_blend = push_node(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "normal", "opacity": 0.75, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            adj_ins,
            seed_base + 12,
            Some(NodeMeta {
                name: Some(format!("調整レイヤー {}", i + 1)),
                locked: false,
                role: Some(LayerRole::Adjustment),
            }),
        );
        spine = PortRef::Node { id: adj_blend };
    }
    g.outputs[0].from = spine;
    g
}

/// M22 段 4（E75・NFR-17）：小寸多レイヤー文書の `psd-kura-enc/1` 書き出し（通常予算成功＋狭予算安全拒否）常時スモーク。
pub(super) fn psd_export_small_smoke() {
    use kura_core::edit::export_psd::export_graph_to_psd_file;
    use kura_core::edit::{EngineRuntime, RuntimeConfig};
    use kura_engine::budget::Class;
    use kura_engine::codec::psd;

    let dir = tempfile::tempdir().unwrap();
    let val = InputGen::Photo {
        w: 512,
        h: 384,
        seed: 41,
    }
    .generate()
    .unwrap();
    let shape = val.shape();
    let graph = psd_multilayer_graph(512, 384, 3);
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: val,
            source: Digest([41u8; 32]),
        },
    )]);
    let shapes = BTreeMap::from([(InputId(0), shape)]);

    let rt = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(128 * MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let out_psd = dir.path().join("small_7layers.psd");
    let res = export_graph_to_psd_file(
        &rt,
        &graph,
        OutputId(0),
        &inputs,
        &shapes,
        &out_psd,
        Class::Bulk,
        0,
        &NoMonitor,
    )
    .unwrap();
    assert_eq!((res.width, res.height, res.depth), (512, 384, 8));
    assert_eq!(res.layer_count, 7, "背景＋3組(画素+調整)=7層");
    let doc = psd::inspect_layers_path(&out_psd, &kura_engine::Limits::default())
        .unwrap()
        .expect("PSD として再読込できる");
    assert_eq!(doc.nodes.len(), 7);

    // 狭予算（1 MiB）ではパニックせず Limit で安全拒否し、一時ファイルも残さない
    let tight = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let tight_dir = dir.path().join("tight");
    std::fs::create_dir_all(&tight_dir).unwrap();
    let err = export_graph_to_psd_file(
        &tight,
        &graph,
        OutputId(0),
        &inputs,
        &shapes,
        &tight_dir.join("fail.psd"),
        Class::Bulk,
        0,
        &NoMonitor,
    )
    .unwrap_err();
    assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
    assert_eq!(std::fs::read_dir(&tight_dir).unwrap().count(), 0);
}

/// M22 段 4：24MP 多レイヤー PSD 書き出し用子プロセス（`psd_export_24mp_multilayer_stays_within_budget` が起動）。
pub(super) fn psd_export_child() {
    use kura_core::edit::export_psd::export_graph_to_psd_file;
    use kura_core::edit::{EngineRuntime, RuntimeConfig};
    use kura_engine::budget::Class;
    use kura_engine::codec::psd;

    let (Some(stage), Some(file)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
    else {
        return;
    };
    let budget_bytes: u64 = std::env::var(BUDGET_ENV)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4096 * MIB);
    if stage == "base" {
        return;
    }
    let path = Path::new(&file);
    let out_dir = path.parent().unwrap();
    let codecs = CodecSet::pinned();
    let rt = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(budget_bytes),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let limits = rt.bulk(|e| e.limits().clone());
    let (val, _) = codecs
        .decode_path(path, "jpeg", &DecodeOptions::default(), &limits, &NoMonitor)
        .unwrap();
    let shape = val.shape();
    let graph = psd_multilayer_graph(6000, 4000, 5);
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: val,
            source: Digest([42u8; 32]),
        },
    )]);
    let shapes = BTreeMap::from([(InputId(0), shape)]);
    let t0 = std::time::Instant::now();
    let out_psd = out_dir.join(format!("out_{stage}.psd"));
    let res = export_graph_to_psd_file(
        &rt,
        &graph,
        OutputId(0),
        &inputs,
        &shapes,
        &out_psd,
        Class::Bulk,
        0,
        &NoMonitor,
    );
    let secs = t0.elapsed().as_secs_f64();
    match stage.as_str() {
        "run" => {
            let r = res.expect("4 GiB 予算内で 24MP 11 層 PSD を書き出せる");
            let doc = psd::inspect_layers_path(&out_psd, &limits)
                .unwrap()
                .expect("書き出した 24MP PSD を再解析できる");
            assert_eq!((doc.width, doc.height, doc.nodes.len()), (6000, 4000, 11));
            println!(
                "{RESULT_MARK}{}",
                json!({
                    "size_bytes": r.size_bytes,
                    "layer_count": r.layer_count,
                    "seconds": secs,
                })
            );
        }
        "tight" => {
            let err = res.unwrap_err();
            assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
            assert!(!out_psd.exists());
            println!(
                "{RESULT_MARK}{}",
                json!({ "rejected": "Limit", "seconds": secs })
            );
        }
        other => panic!("unknown stage: {other}"),
    }
}

/// M22 段 4（E75・NFR-17）：24MP（6000×4000）11 層（背景 1＋疎画素 5＋調整 5）の
/// `psd-kura-enc/1` 書き出し実測（4 GiB 予算内完了＋128 MiB 狭予算での安全拒否）。
/// `cargo test --release -p kura-devtools mem_smoke::tests::psd_export_24mp_multilayer_stays_within_budget -- --ignored --nocapture`
pub(super) fn psd_export_24mp_multilayer_stays_within_budget() {
    let dir = tempfile::tempdir().unwrap();
    let photo = InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 42,
    }
    .generate()
    .unwrap();
    let (jpeg, _) = CodecSet::pinned()
        .encode_bytes(&photo, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
        .unwrap();
    let src_path = dir.path().join("photo_24mp.jpg");
    std::fs::write(&src_path, &jpeg).unwrap();
    drop(photo);
    drop(jpeg);

    let exe = std::env::current_exe().unwrap();
    let run = |stage: &str, budget: u64| -> Option<(u64, serde_json::Value)> {
        let out = time_l()
            .arg(&exe)
            .args([
                "--exact",
                "mem_smoke::tests::psd_export_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(CASE_ENV, stage)
            .env(FILE_ENV, &src_path)
            .env(BUDGET_ENV, budget.to_string())
            .output()
            .ok()?;
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let footprint = stderr
            .lines()
            .find(|l| l.contains("peak memory footprint"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())?;
        assert!(out.status.success(), "{stage}: {stderr}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout
            .lines()
            .find_map(|l| l.strip_prefix(RESULT_MARK))
            .and_then(|l| serde_json::from_str(l).ok())
            .unwrap_or_else(|| json!({}));
        Some((footprint, got))
    };

    let Some((base, _)) = run("base", 4096 * MIB) else {
        eprintln!("/usr/bin/time -l が使えないため 24MP PSD 書き出し実測を見送ります");
        return;
    };
    let (peak, got) = run("run", 4096 * MIB).unwrap();
    let used = peak.saturating_sub(base);
    eprintln!(
        "24MP 11 層 PSD 書き出し（予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・出力 {:.1} MiB・{} 層・{:.2} 秒",
        mib(used),
        mib(base),
        mib(got["size_bytes"].as_u64().unwrap_or(0)),
        got["layer_count"].as_u64().unwrap_or(0),
        got["seconds"].as_f64().unwrap_or(0.0),
    );
    assert!(
        used <= 4096 * MIB,
        "24MP 11 層 PSD 書き出しピーク {:.1} MiB が 4 GiB 予算を超過",
        mib(used)
    );

    let (tight_peak, tight_got) = run("tight", 128 * MIB).unwrap();
    let tight_used = tight_peak.saturating_sub(base);
    eprintln!(
        "24MP 11 層 PSD 狭予算（128 MiB）: 結果 {}・ピーク {:.1} MiB・{:.2} 秒",
        tight_got["rejected"],
        mib(tight_used),
        tight_got["seconds"].as_f64().unwrap_or(0.0),
    );
    assert_eq!(tight_got["rejected"], "Limit");
}

/// M22 段 7 共通：PSD を `unfold_initial_layers` で展開し、1 パス `shapes_path_batch` → `EstimateSpec`
/// （同一ファイル `input_file_group` 重複排除）→ `admit_bulk` → 1 パス `decode_path_batch` → `render` を通す。
pub(super) fn run_psd_unfold_and_render(
    rt: &kura_core::edit::EngineRuntime,
    codecs: &CodecSet,
    psd_path: &Path,
) -> Result<(kura_engine::render::Rendered, u64, u64, u64, usize, u64), kura_engine::EngineError> {
    use kura_core::edit::editor::layers::unfold_initial_layers;
    use kura_engine::render::estimate::{EstimateSpec, Source};

    let limits = rt.bulk(|e| e.limits().clone());
    let unfolded = unfold_initial_layers(psd_path, "psd", &limits)
        .map_err(|e| kura_engine::EngineError::Internal(format!("PSD 展開に失敗: {e}")))?
        .ok_or_else(|| {
            kura_engine::EngineError::Internal("レイヤー展開対象ではありません".into())
        })?;
    let graph = unfolded.graph;
    let opts: Vec<DecodeOptions> = graph.inputs.iter().map(|s| s.decode.clone()).collect();
    let (shapes_vec, dec_id) =
        codecs.shapes_path_batch(psd_path, "psd", &opts, &limits, &NoMonitor)?;
    assert_eq!(dec_id, "psd-kura-dec/1");
    let shapes: BTreeMap<InputId, kura_engine::Shape> = graph
        .inputs
        .iter()
        .zip(shapes_vec)
        .map(|(slot, shape)| (slot.id, shape))
        .collect();
    let plan = rt.bulk(|e| e.compile(&graph, &shapes))?;
    let file_len = std::fs::metadata(psd_path).map_or(0, |m| m.len());

    // 同一ファイル file_groups 重複排除あり／なしの見積もりを両方計算して重複排除効果を検証する
    let mut spec_dedup = EstimateSpec::new(TASKS as u64);
    let mut spec_nodedup = EstimateSpec::new(TASKS as u64);
    for slot in &graph.inputs {
        let src = Source::Decode {
            codecs,
            format: "psd",
        };
        spec_dedup = spec_dedup
            .input(slot.id, src)
            .input_len(slot.id, file_len)
            .input_file_group(slot.id, 0);
        // 重複排除なし（各スロット別ファイル扱い）との比較用
        spec_nodedup = spec_nodedup
            .input(slot.id, src)
            .input_len(slot.id, file_len)
            .input_file_group(slot.id, u64::from(slot.id.0));
    }
    let est_nodedup = rt.bulk(|e| e.estimate(&plan, &spec_nodedup, None))?;
    let admission = rt.admit_bulk(&plan, spec_dedup, &NoMonitor)?;
    let est_dedup = admission.estimate;
    let decoded = codecs.decode_path_batch(psd_path, "psd", &opts, &limits, &NoMonitor)?;
    let src_digest = Digest(*blake3::hash(psd_path.as_os_str().as_encoded_bytes()).as_bytes());
    let inputs: BTreeMap<InputId, InputValue> = graph
        .inputs
        .iter()
        .zip(decoded)
        .map(|(slot, (value, _))| {
            (
                slot.id,
                InputValue {
                    value,
                    source: src_digest,
                },
            )
        })
        .collect();
    let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor))?;
    drop(admission.lease);
    Ok((
        rendered,
        est_dedup.peak,
        est_dedup.decode,
        est_nodedup.decode,
        graph.inputs.len(),
        file_len,
    ))
}

/// M22 段 7（E74・NFR-17）：小寸多レイヤー PSD の展開・1 パス `shapes_batch`/`decode_batch`・
/// `EstimateSpec` `file_groups` 重複排除・描画一致・狭予算 `Limit` 安全拒否の常時スモーク。
pub(super) fn psd_read_small_smoke() {
    use kura_core::edit::export_psd::export_graph_to_psd_file;
    use kura_core::edit::{EngineRuntime, RuntimeConfig};
    use kura_engine::budget::Class;

    let dir = tempfile::tempdir().unwrap();
    let val = InputGen::Photo {
        w: 512,
        h: 384,
        seed: 43,
    }
    .generate()
    .unwrap();
    let shape = val.shape();
    let graph = psd_multilayer_graph(512, 384, 3);
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: val,
            source: Digest([43u8; 32]),
        },
    )]);
    let shapes = BTreeMap::from([(InputId(0), shape)]);
    let rt = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(256 * MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let orig_plan = rt.bulk(|e| e.compile(&graph, &shapes)).unwrap();
    let orig_out = rt
        .bulk(|e| e.render(&orig_plan, &inputs, &NoMonitor))
        .unwrap();

    let psd_path = dir.path().join("small_read_7layers.psd");
    export_graph_to_psd_file(
        &rt,
        &graph,
        OutputId(0),
        &inputs,
        &shapes,
        &psd_path,
        Class::Bulk,
        0,
        &NoMonitor,
    )
    .unwrap();

    let codecs = CodecSet::pinned();
    let (rendered, est_peak, est_dec, est_nodedup_dec, slots, file_len) =
        run_psd_unfold_and_render(&rt, &codecs, &psd_path).unwrap();
    assert!(slots >= 7, "少なくとも 7 スロットあるはず: {slots}");
    assert!(file_len > 0);
    assert!(
        est_dec < est_nodedup_dec,
        "file_groups 重複排除が効いていません: dedup={est_dec} vs nodedup={est_nodedup_dec}"
    );
    assert!(est_peak > 0);
    let (Value::Image(orig_img), Value::Image(back_img)) =
        (&orig_out.outputs[0].value, &rendered.outputs[0].value)
    else {
        panic!("出力が画像ではありません");
    };
    assert_eq!(
        (orig_img.px.width(), orig_img.px.height()),
        (back_img.px.width(), back_img.px.height())
    );
    // 展開 PSD は canvas_blank(Rgba8) 起点のため全画素 RGB と alpha==255 の 1 ビット完全一致を照合する
    let orig_rows = orig_img.px.to_rows().unwrap();
    let back_rows = back_img.px.to_rows().unwrap();
    let obpp = orig_img.px.format().bytes_per_pixel();
    let bbpp = back_img.px.format().bytes_per_pixel();
    for p in 0..(orig_img.px.width() as usize * orig_img.px.height() as usize) {
        let o = &orig_rows[p * obpp..(p + 1) * obpp];
        let b = &back_rows[p * bbpp..(p + 1) * bbpp];
        assert_eq!(
            &b[..3],
            &o[..3],
            "画素 {p} の RGB が元グラフと一致しません（orig={o:?}, back={b:?}）"
        );
        if bbpp == 4 {
            assert_eq!(b[3], 255, "画素 {p} のアルファが 255 ではありません");
        }
    }

    // 狭予算（1 MiB）でパニックせず EngineError::Limit 安全拒否
    let tight = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let err = run_psd_unfold_and_render(&tight, &codecs, &psd_path).unwrap_err();
    assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
}

/// M22 段 7：24MP 多レイヤー PSD 展開読み込み＋描画用子プロセス（`psd_read_24mp_multilayer_stays_within_budget` が起動）。
pub(super) fn psd_read_child() {
    use kura_core::edit::{EngineRuntime, RuntimeConfig};

    let (Some(stage), Some(file)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
    else {
        return;
    };
    let budget_bytes: u64 = std::env::var(BUDGET_ENV)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4096 * MIB);
    if stage == "base" {
        return;
    }
    let psd_path = Path::new(&file);
    let codecs = CodecSet::pinned();
    let rt = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(budget_bytes),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let t0 = std::time::Instant::now();
    let res = run_psd_unfold_and_render(&rt, &codecs, psd_path);
    let secs = t0.elapsed().as_secs_f64();
    match stage.as_str() {
        "run" => {
            let (rendered, est_peak, est_dec, est_nodedup_dec, slots, file_len) =
                res.expect("4 GiB 予算内で 24MP 11 層 PSD を展開・1 パス読込・描画できる");
            let out_shape = rendered.outputs[0].value.shape();
            assert_eq!(
                out_shape,
                kura_engine::Shape::Image {
                    w: kura_engine::shape::Dim::Exact(6000),
                    h: kura_engine::shape::Dim::Exact(4000),
                    fmt: PixelFormat::Rgba8,
                }
            );
            assert!(
                est_dec < est_nodedup_dec,
                "24MP PSD の file_groups 重複排除が効いていません"
            );
            println!(
                "{RESULT_MARK}{}",
                json!({
                    "est_peak": est_peak,
                    "est_decode": est_dec,
                    "est_nodedup_decode": est_nodedup_dec,
                    "slots": slots,
                    "file_len": file_len,
                    "seconds": secs,
                })
            );
        }
        "tight" => {
            let err = res.unwrap_err();
            assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
            println!(
                "{RESULT_MARK}{}",
                json!({ "rejected": "Limit", "seconds": secs })
            );
        }
        other => panic!("unknown stage: {other}"),
    }
}

/// M22 段 7（E74・NFR-17）：24MP（6000×4000）11 層 PSD のレイヤー展開読み込み＋1 パス
/// `shapes_batch`/`decode_batch`＋`EstimateSpec` `file_groups` 重複排除＋全層描画通し実測
/// （4 GiB 予算内・見積もり内完了＋128 MiB 狭予算での `Limit` 安全拒否）。
/// `MallocSpaceEfficient=1 cargo test --release -p kura-devtools mem_smoke::tests::psd_read_24mp_multilayer_stays_within_budget -- --ignored --nocapture`
pub(super) fn psd_read_24mp_multilayer_stays_within_budget() {
    use kura_core::edit::export_psd::export_graph_to_psd_file;
    use kura_core::edit::{EngineRuntime, RuntimeConfig};
    use kura_engine::budget::Class;

    let dir = tempfile::tempdir().unwrap();
    let photo = InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 42,
    }
    .generate()
    .unwrap();
    let shape = photo.shape();
    let graph = psd_multilayer_graph(6000, 4000, 5);
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: photo,
            source: Digest([42u8; 32]),
        },
    )]);
    let shapes = BTreeMap::from([(InputId(0), shape)]);
    let prep_rt = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(4096 * MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let psd_path = dir.path().join("photo_24mp_11layers.psd");
    export_graph_to_psd_file(
        &prep_rt,
        &graph,
        OutputId(0),
        &inputs,
        &shapes,
        &psd_path,
        Class::Bulk,
        0,
        &NoMonitor,
    )
    .unwrap();
    drop(inputs);
    drop(prep_rt);

    let exe = std::env::current_exe().unwrap();
    let run = |stage: &str, budget: u64| -> Option<(u64, serde_json::Value)> {
        let out = time_l()
            .arg(&exe)
            .args([
                "--exact",
                "mem_smoke::tests::psd_read_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(CASE_ENV, stage)
            .env(FILE_ENV, &psd_path)
            .env(BUDGET_ENV, budget.to_string())
            .output()
            .ok()?;
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let footprint = stderr
            .lines()
            .find(|l| l.contains("peak memory footprint"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())?;
        assert!(out.status.success(), "{stage}: {stderr}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout
            .lines()
            .find_map(|l| l.strip_prefix(RESULT_MARK))
            .and_then(|l| serde_json::from_str(l).ok())
            .unwrap_or_else(|| json!({}));
        Some((footprint, got))
    };

    let Some((base, _)) = run("base", 4096 * MIB) else {
        eprintln!("/usr/bin/time -l が使えないため 24MP PSD 読み込み実測を見送ります");
        return;
    };
    let (peak, got) = run("run", 4096 * MIB).unwrap();
    let used = peak.saturating_sub(base);
    let est_peak = got["est_peak"].as_u64().unwrap_or(0);
    let est_dec = got["est_decode"].as_u64().unwrap_or(0);
    let est_nodedup_dec = got["est_nodedup_decode"].as_u64().unwrap_or(0);
    let limit_peak = (est_peak as f64 * 1.25) as u64 + 4 * MIB;
    eprintln!(
        "24MP 11 層 PSD 展開読込＋描画（予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積 {:.1} MiB（読込 {:.1} MiB vs 非重複排除 {:.1} MiB）・入力 {:.1} MiB・{} スロット・{:.2} 秒",
        mib(used),
        mib(base),
        mib(est_peak),
        mib(est_dec),
        mib(est_nodedup_dec),
        mib(got["file_len"].as_u64().unwrap_or(0)),
        got["slots"].as_u64().unwrap_or(0),
        got["seconds"].as_f64().unwrap_or(0.0),
    );
    assert!(
        used <= 4096 * MIB,
        "24MP 11 層 PSD 読込＋描画ピーク {:.1} MiB が 4 GiB 予算を超過",
        mib(used)
    );
    assert!(
        used <= limit_peak,
        "24MP 11 層 PSD 読込＋描画ピーク {:.1} MiB が見積×1.25+4 MiB ({:.1} MiB) を超過",
        mib(used),
        mib(limit_peak)
    );

    let (tight_peak, tight_got) = run("tight", 128 * MIB).unwrap();
    let tight_used = tight_peak.saturating_sub(base);
    eprintln!(
        "24MP 11 層 PSD 読込狭予算（128 MiB）: 結果 {}・ピーク {:.1} MiB・{:.2} 秒",
        tight_got["rejected"],
        mib(tight_used),
        tight_got["seconds"].as_f64().unwrap_or(0.0),
    );
    assert_eq!(tight_got["rejected"], "Limit");
}

/// M22 段 7：利用者の実アプリ（Pixelmator Pro / Photoshop）目視確認用サンプル PSD と比較用 PNG を
/// git 管理外 `notes.local/m22-verify-sample/` へ出力し、`psd-kura-dec/1` 読み戻し再合成との 1 ビット一致を検証する。
pub(super) fn generate_m22_verify_sample() {
    use std::sync::Arc;

    use kura_core::edit::export_psd::export_graph_to_psd_file;
    use kura_core::edit::{EngineRuntime, RuntimeConfig};
    use kura_engine::budget::Class;
    use kura_engine::codec::psd;
    use kura_engine::doc::{
        Expand, FormatChoice, Graph, InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta,
        OutputSpec, PortRef, RULES, SCHEMA, WorkingColorSpace,
    };
    use kura_engine::geom::IPoint;
    use kura_engine::imaging::color::{ColorSpace, standard_icc};
    use kura_engine::paint::{Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool};
    use kura_engine::value::{Image, ImageMeta, Raster};

    let out_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../notes.local/m22-verify-sample");
    std::fs::create_dir_all(&out_dir).unwrap();

    let (w, h) = (1200u32, 800u32);
    let p3_icc = standard_icc(ColorSpace::DisplayP3);

    // 1. 背景：夕焼け〜海グラデーション＋カラーバー（Display P3 1200×800 RGBA8）
    let mut bg_raw = vec![0u8; (w as usize) * (h as usize) * 4];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) as usize) * 4;
            let u = x as f64 / (w - 1) as f64;
            let v = y as f64 / (h - 1) as f64;
            let mut r = (240.0 * (1.0 - v) + 28.0 * v + 15.0 * u).clamp(0.0, 255.0) as u8;
            let mut g =
                (115.0 * (1.0 - v) + 92.0 * v + 90.0 * u * (1.0 - v)).clamp(0.0, 255.0) as u8;
            let mut b = (75.0 * (1.0 - v) + 185.0 * v + 45.0 * (1.0 - u)).clamp(0.0, 255.0) as u8;
            // 下部にカラー参照パッチバンドを配置
            if (710..770).contains(&y) && (40..1160).contains(&x) {
                let band = ((x - 40) / 140) % 8;
                let patch = match band {
                    0 => [235, 55, 55],
                    1 => [245, 165, 35],
                    2 => [245, 225, 50],
                    3 => [55, 195, 95],
                    4 => [45, 175, 225],
                    5 => [70, 95, 235],
                    6 => [180, 75, 220],
                    _ => [235, 235, 235],
                };
                r = patch[0];
                g = patch[1];
                b = patch[2];
            }
            bg_raw[off] = r;
            bg_raw[off + 1] = g;
            bg_raw[off + 2] = b;
            bg_raw[off + 3] = 255;
        }
    }
    let bg_val = Value::Image(Arc::new(Image {
        px: Raster::from_rows(w, h, PixelFormat::Rgba8, None, &bg_raw).unwrap(),
        meta: ImageMeta {
            icc: Some(Arc::clone(&p3_icc)),
            dpi: Some((144, 144)),
            ..ImageMeta::default()
        },
    }));

    // 2. 固定素材 1：320×220 グラフィックカード（透過外周付き）
    let (f1w, f1h) = (320u32, 220u32);
    let mut f1_raw = vec![0u8; (f1w as usize) * (f1h as usize) * 4];
    for y in 0..f1h {
        for x in 0..f1w {
            let off = ((y * f1w + x) as usize) * 4;
            let in_box = x >= 16 && x < f1w - 16 && y >= 16 && y < f1h - 16;
            if !in_box {
                continue;
            }
            let stripe = ((x + y) / 20) % 2 == 0;
            f1_raw[off] = if stripe { 245 } else { 85 };
            f1_raw[off + 1] = if stripe { 195 } else { 220 };
            f1_raw[off + 2] = if stripe { 65 } else { 245 };
            f1_raw[off + 3] = 235;
        }
    }
    let fixed1_val = Value::Image(Arc::new(Image {
        px: Raster::from_rows(f1w, f1h, PixelFormat::Rgba8, None, &f1_raw).unwrap(),
        meta: ImageMeta {
            icc: Some(Arc::clone(&p3_icc)),
            ..ImageMeta::default()
        },
    }));

    // 3. 固定素材 2：280×280 円形メダリオン（クリッピング基底用）
    let (f2w, f2h) = (280u32, 280u32);
    let mut f2_raw = vec![0u8; (f2w as usize) * (f2h as usize) * 4];
    let (cx, cy, r_sq) = (140i64, 140i64, 125i64 * 125i64);
    for y in 0..f2h {
        for x in 0..f2w {
            let dx = i64::from(x) - cx;
            let dy = i64::from(y) - cy;
            if dx * dx + dy * dy <= r_sq {
                let off = ((y * f2w + x) as usize) * 4;
                f2_raw[off] = 230;
                f2_raw[off + 1] = 238;
                f2_raw[off + 2] = 248;
                f2_raw[off + 3] = 255;
            }
        }
    }
    let fixed2_val = Value::Image(Arc::new(Image {
        px: Raster::from_rows(f2w, f2h, PixelFormat::Rgba8, None, &f2_raw).unwrap(),
        meta: ImageMeta {
            icc: Some(Arc::clone(&p3_icc)),
            ..ImageMeta::default()
        },
    }));

    let h0 = Digest(*blake3::hash(b"m22-sample-bg").as_bytes());
    let h1 = Digest(*blake3::hash(b"m22-sample-fixed1").as_bytes());
    let h2 = Digest(*blake3::hash(b"m22-sample-fixed2").as_bytes());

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
                role: InputRole::Fixed { hash: h1 },
                decode: DecodeOptions::default(),
            },
            InputSlot {
                id: InputId(2),
                role: InputRole::Fixed { hash: h2 },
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

    let push = |g: &mut Graph,
                op: &str,
                v: u16,
                params: serde_json::Value,
                inputs: Vec<PortRef>,
                seed: u64,
                meta: Option<NodeMeta>|
     -> NodeId {
        let id = NodeId(g.next_id);
        g.next_id += 1;
        g.nodes.push(Node {
            id,
            op: op.into(),
            v,
            params,
            inputs,
            seed,
            enabled: true,
            meta,
        });
        id
    };
    let meta = |name: &str, role: LayerRole, locked: bool| {
        Some(NodeMeta {
            name: Some(name.into()),
            locked,
            role: Some(role),
        })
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

    // 層 1：手描き画素レイヤー（乗算）
    let px_blk = push(
        &mut g,
        "image.blank",
        1,
        json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
        vec![],
        10,
        None,
    );
    let px_paint = push(
        &mut g,
        "paint.actions",
        1,
        json!({ "actions": [
            stroke(&[(80, 520), (340, 440), (620, 560), (960, 470)], 44, [55, 90, 210, 220]),
            stroke(&[(140, 580), (480, 500), (880, 610)], 36, [215, 75, 120, 210]),
        ] }),
        vec![PortRef::Node { id: px_blk }],
        11,
        None,
    );
    let l_pixel = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "multiply", "opacity": 217.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
        vec![spine, PortRef::Node { id: px_paint }],
        12,
        meta("手描きストローク（乗算）", LayerRole::Pixel, false),
    );
    spine = PortRef::Node { id: l_pixel };

    // 層 2：固定素材画像レイヤー（スクリーン＋楕円フェザー -2 マスク）
    let f1_m_shape = push(
        &mut g,
        "mask.shape",
        1,
        json!({
            "kind": "ellipse",
            "rect": { "x": 110 * 256, "y": 80 * 256, "w": 340 * 256, "h": 240 * 256 },
            "antialias": true,
            "format": "gray8"
        }),
        vec![spine],
        20,
        None,
    );
    let f1_m_ref = push(
        &mut g,
        "mask.refine",
        1,
        json!({ "morph": 0, "feather": 12.0, "invert": false }),
        vec![PortRef::Node { id: f1_m_shape }],
        21,
        None,
    );
    let l_fixed = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "screen", "opacity": 224.0 / 255.0, "offset": { "x": 120, "y": 90 }, "composite": "over" }),
        vec![
            spine,
            PortRef::Input { id: InputId(1) },
            PortRef::Node { id: f1_m_ref },
        ],
        22,
        meta("固定素材カード（スクリーン）", LayerRole::Image, false),
    );
    spine = PortRef::Node { id: l_fixed };

    // 層 3：案 E1 焼き込み済みマスク付き調整レイヤー（ソフトライト＋楕円フェザーマスク）
    let adj_tone = push(
        &mut g,
        "adjust.tone",
        1,
        json!({ "contrast": 24.0, "highlights": -18.0, "shadows": 22.0 }),
        vec![spine],
        30,
        None,
    );
    let adj_m_shape = push(
        &mut g,
        "mask.shape",
        1,
        json!({
            "kind": "ellipse",
            "rect": { "x": 260 * 256, "y": 140 * 256, "w": 680 * 256, "h": 460 * 256 },
            "antialias": true,
            "format": "gray8"
        }),
        vec![spine],
        31,
        None,
    );
    let adj_m_ref = push(
        &mut g,
        "mask.refine",
        1,
        json!({ "morph": 0, "feather": 18.0, "invert": false }),
        vec![PortRef::Node { id: adj_m_shape }],
        32,
        None,
    );
    let l_adj = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "softLight", "opacity": 204.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
        vec![
            spine,
            PortRef::Node { id: adj_tone },
            PortRef::Node { id: adj_m_ref },
        ],
        33,
        meta(
            "トーン調整（ソフトライト・E1焼き込み）",
            LayerRole::Adjustment,
            false,
        ),
    );
    spine = PortRef::Node { id: l_adj };

    // 層 4：クリッピングマスクチェーン（円形メダリオン基底＋オーバーレイ縞＋カラー塗り）
    let clip_b0 = push(
        &mut g,
        "image.blank",
        1,
        json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
        vec![],
        40,
        None,
    );
    let clip_l0 = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 780, "y": 110 }, "composite": "over" }),
        vec![
            PortRef::Node { id: clip_b0 },
            PortRef::Input { id: InputId(2) },
        ],
        41,
        None,
    );
    let c1_blk = push(
        &mut g,
        "image.blank",
        1,
        json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
        vec![],
        42,
        None,
    );
    let c1_paint = push(
        &mut g,
        "paint.actions",
        1,
        json!({ "actions": [
            stroke(&[(740, 120), (1080, 420)], 38, [255, 85, 45, 235]),
            stroke(&[(740, 240), (1080, 100)], 34, [45, 195, 255, 230]),
        ] }),
        vec![PortRef::Node { id: c1_blk }],
        43,
        None,
    );
    let clip_c1 = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "overlay", "opacity": 230.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "atop" }),
        vec![
            PortRef::Node { id: clip_l0 },
            PortRef::Node { id: c1_paint },
        ],
        44,
        meta("クリップ子・斜線（オーバーレイ）", LayerRole::Pixel, false),
    );
    let c2_blk = push(
        &mut g,
        "image.blank",
        1,
        json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
        vec![],
        45,
        None,
    );
    let c2_paint = push(
        &mut g,
        "paint.actions",
        1,
        json!({ "actions": [
            stroke(&[(780, 260), (1060, 260)], 110, [245, 70, 195, 190]),
        ] }),
        vec![PortRef::Node { id: c2_blk }],
        46,
        None,
    );
    let clip_c2 = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "color", "opacity": 199.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "atop" }),
        vec![
            PortRef::Node { id: clip_c1 },
            PortRef::Node { id: c2_paint },
        ],
        47,
        meta("クリップ子・色味（カラー）", LayerRole::Pixel, false),
    );
    let l_clip_rep = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "normal", "opacity": 245.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
        vec![spine, PortRef::Node { id: clip_c2 }],
        48,
        meta(
            "クリッピング基底・メダリオン",
            LayerRole::ClippedBase,
            false,
        ),
    );
    spine = PortRef::Node { id: l_clip_rep };

    // 層 5：分離グループ（オーバーレイ＋矩形フェザーマスク＋子 2 層）
    let iso_blk = push(
        &mut g,
        "image.blank",
        1,
        json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
        vec![],
        50,
        None,
    );
    let iso_c1_blk = push(
        &mut g,
        "image.blank",
        1,
        json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
        vec![],
        51,
        None,
    );
    let iso_c1_paint = push(
        &mut g,
        "paint.actions",
        1,
        json!({ "actions": [
            stroke(&[(480, 180), (660, 180), (660, 340), (480, 340), (480, 180)], 40, [250, 210, 65, 225]),
        ] }),
        vec![PortRef::Node { id: iso_c1_blk }],
        52,
        None,
    );
    let iso_c1 = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "normal", "opacity": 230.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
        vec![
            PortRef::Node { id: iso_blk },
            PortRef::Node { id: iso_c1_paint },
        ],
        53,
        meta("分離子・金色フレーム", LayerRole::Pixel, false),
    );
    let iso_c2_blk = push(
        &mut g,
        "image.blank",
        1,
        json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
        vec![],
        54,
        None,
    );
    let iso_c2_paint = push(
        &mut g,
        "paint.actions",
        1,
        json!({ "actions": [
            stroke(&[(520, 220), (620, 300)], 46, [60, 225, 250, 220]),
        ] }),
        vec![PortRef::Node { id: iso_c2_blk }],
        55,
        None,
    );
    let iso_c2 = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "hardLight", "opacity": 217.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
        vec![
            PortRef::Node { id: iso_c1 },
            PortRef::Node { id: iso_c2_paint },
        ],
        56,
        meta("分離子・シアン光（ハードライト）", LayerRole::Pixel, true),
    );
    let iso_m_shape = push(
        &mut g,
        "mask.shape",
        1,
        json!({
            "kind": "rect",
            "rect": { "x": 450 * 256, "y": 150 * 256, "w": 260 * 256, "h": 240 * 256 },
            "antialias": true,
            "format": "gray8"
        }),
        vec![spine],
        57,
        None,
    );
    let iso_m_ref = push(
        &mut g,
        "mask.refine",
        1,
        json!({ "morph": 0, "feather": 8.0, "invert": false }),
        vec![PortRef::Node { id: iso_m_shape }],
        58,
        None,
    );
    let l_iso = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "overlay", "opacity": 224.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
        vec![
            spine,
            PortRef::Node { id: iso_c2 },
            PortRef::Node { id: iso_m_ref },
        ],
        59,
        meta(
            "分離グループ（オーバーレイ）",
            LayerRole::IsolatedGroup,
            false,
        ),
    );
    spine = PortRef::Node { id: l_iso };

    // 層 6：通過グループ（composite = "mix"＋マスク＋子 2 層［スクリーン画素＋E1 焼き込み HSL 調整］）
    let pt_entry = spine;
    let pt_c1_blk = push(
        &mut g,
        "image.blank",
        1,
        json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
        vec![],
        60,
        None,
    );
    let pt_c1_paint = push(
        &mut g,
        "paint.actions",
        1,
        json!({ "actions": [
            stroke(&[(200, 380), (1020, 380)], 30, [255, 240, 180, 185]),
        ] }),
        vec![PortRef::Node { id: pt_c1_blk }],
        61,
        None,
    );
    let pt_c1 = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "screen", "opacity": 199.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
        vec![pt_entry, PortRef::Node { id: pt_c1_paint }],
        62,
        meta(
            "通過子・ハイライトバンド（スクリーン）",
            LayerRole::Pixel,
            false,
        ),
    );
    let pt_c2_hsl = push(
        &mut g,
        "adjust.hsl",
        1,
        json!({ "mode": "adjust", "hue": 14.0, "saturation": 18.0 }),
        vec![PortRef::Node { id: pt_c1 }],
        63,
        None,
    );
    let pt_c2 = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "normal", "opacity": 191.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
        vec![PortRef::Node { id: pt_c1 }, PortRef::Node { id: pt_c2_hsl }],
        64,
        meta(
            "通過子・色相彩度（E1焼き込み）",
            LayerRole::Adjustment,
            false,
        ),
    );
    let pt_m_shape = push(
        &mut g,
        "mask.shape",
        1,
        json!({
            "kind": "rect",
            "rect": { "x": 160 * 256, "y": 320 * 256, "w": 880 * 256, "h": 140 * 256 },
            "antialias": true,
            "format": "gray8"
        }),
        vec![pt_entry],
        65,
        None,
    );
    let pt_m_ref = push(
        &mut g,
        "mask.refine",
        1,
        json!({ "morph": 0, "feather": 16.0, "invert": false }),
        vec![PortRef::Node { id: pt_m_shape }],
        66,
        None,
    );
    let l_pt = push(
        &mut g,
        "layer.blend",
        2,
        json!({ "mode": "normal", "opacity": 217.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "mix" }),
        vec![
            pt_entry,
            PortRef::Node { id: pt_c2 },
            PortRef::Node { id: pt_m_ref },
        ],
        67,
        meta(
            "通過グループ（仕上げバンド）",
            LayerRole::PassThroughGroup,
            false,
        ),
    );
    spine = PortRef::Node { id: l_pt };

    g.outputs[0].from = spine;
    g.sort_dfs().unwrap();

    let inputs = BTreeMap::from([
        (
            InputId(0),
            InputValue {
                value: bg_val.clone(),
                source: h0,
            },
        ),
        (
            InputId(1),
            InputValue {
                value: fixed1_val.clone(),
                source: h1,
            },
        ),
        (
            InputId(2),
            InputValue {
                value: fixed2_val.clone(),
                source: h2,
            },
        ),
    ]);
    let shapes = BTreeMap::from([
        (InputId(0), bg_val.shape()),
        (InputId(1), fixed1_val.shape()),
        (InputId(2), fixed2_val.shape()),
    ]);

    let rt = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(1024 * MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();

    // Kura 合成参照 PNG を書き出す（Display P3 ICC 保持）
    let plan = rt.bulk(|e| e.compile(&g, &shapes)).unwrap();
    let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
    let ref_val = &rendered.outputs[0].value;
    let codecs = CodecSet::pinned();
    let (png_bytes, _) = codecs
        .encode_bytes(
            ref_val,
            "png",
            &json!({ "compression": "balanced" }),
            &NoMonitor,
        )
        .unwrap();
    let png_path = out_dir.join("kura-m22-layers-reference.png");
    std::fs::write(&png_path, &png_bytes).unwrap();

    // psd-kura-enc/1 でレイヤー付き PSD を書き出す
    let psd_path = out_dir.join("kura-m22-layers-sample.psd");
    let exp = export_graph_to_psd_file(
        &rt,
        &g,
        OutputId(0),
        &inputs,
        &shapes,
        &psd_path,
        Class::Bulk,
        0,
        &NoMonitor,
    )
    .unwrap();

    // psd-kura-dec/1 で読み戻し＋再合成し、参照 PNG と 1 ビット完全一致を照合
    let limits = rt.bulk(|e| e.limits().clone());
    let doc = psd::inspect_layers_path(&psd_path, &limits)
        .unwrap()
        .expect("書き出したサンプル PSD のレイヤーツリーを読める");
    let (back_rendered, _, _, _, slots, _) =
        run_psd_unfold_and_render(&rt, &codecs, &psd_path).unwrap();
    let (png_decoded, _) = codecs
        .decode_path(
            &png_path,
            "png",
            &DecodeOptions::default(),
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let (Value::Image(back_img), Value::Image(png_img)) =
        (&back_rendered.outputs[0].value, &png_decoded)
    else {
        panic!("画像出力ではありません");
    };
    assert_eq!(back_img.px.format(), png_img.px.format());
    assert_eq!(
        (back_img.px.width(), back_img.px.height()),
        (png_img.px.width(), png_img.px.height())
    );
    let back_rows = back_img.px.to_rows().unwrap();
    let png_rows = png_img.px.to_rows().unwrap();
    assert_eq!(
        back_rows, png_rows,
        "サンプル PSD の psd-kura-dec/1 読み戻し再合成画素が参照 PNG と 1 ビット一致しません"
    );
    // Display P3 ICC (1039) と DPI (1005) も PSD ヘッダに保持されていることを確認
    let (flat_psd, _) = codecs
        .decode_path(
            &psd_path,
            "psd",
            &DecodeOptions::default(),
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(flat_img) = flat_psd else {
        panic!("平坦 PSD 出力が画像ではありません");
    };
    assert_eq!(
        flat_img.meta.icc.as_deref(),
        Some(p3_icc.as_ref()),
        "Display P3 ICC (1039) が PSD に保持されていません"
    );
    assert_eq!(
        flat_img.meta.dpi,
        Some((144, 144)),
        "DPI (1005) が PSD に保持されていません"
    );
    let px_hash = Digest(*blake3::hash(&back_rows).as_bytes());
    eprintln!(
        "M22 実アプリ確認用サンプル出力完了:\n  PSD: {} ({} bytes, {}×{}, {}bit, {} レイヤーレコード, トップ {} 要素, 展開 {} スロット, 警告 {} 件)\n  PNG: {} ({} bytes)\n  psd-kura-dec/1 読み戻し再合成 vs 参照 PNG: 全画素 1 ビット完全一致 ({px_hash:?})・Display P3 ICC(1039) ＆ DPI(144) 保持確認済み",
        psd_path.display(),
        exp.size_bytes,
        exp.width,
        exp.height,
        exp.depth,
        exp.layer_count,
        doc.nodes.len(),
        slots,
        doc.warnings.len(),
        png_path.display(),
        png_bytes.len(),
    );
}
