//! `bench edit` の枝分かれ多レイヤー・固定素材・色管理（M20 段 8。docs/editing.md §20.8〜§20.9・requirements.md NFR-11・NFR-16・NFR-28・ADR-261）：
//!
//! - 基準構成（24MP 6000×4000・10 レイヤー）：24MP JPEG 写真（`Rgb8` 下地、`layer.blend` の不透明下地維持）1
//!   ＋`Rgba8` 疎な画素／`InputRole::Fixed` PNG 素材レイヤー 5（疎な画素レイヤー 3［非ゼロタイル充填率 5〜10%］＋
//!   `InputRole::Fixed` PNG 素材 2［面積 ~6.25%］）＋調整レイヤー 4（ダイヤモンドのマスク付き調整
//!   `layer.blend(base, adjust.tone(base), mask)` を含む）。純 `Rgba8` 背骨は `mem_smoke` の
//!   `jpeg-24mp-10layer-rgba-bfs-png` で別途検証済み。
//! - NFR-11（24MP 写真の段 2 プレビュー、1500×1000。p95 ≤ 25 ms）：
//!   1. `photo-layers10-top`：10 レイヤー構成の最上段の枝の 1 手（判定。背骨ピンヒットで下層再計算 0 回）。
//!   2. `photo-layers10-p3-top`：色管理有効（`WorkingColorSpace::DisplayP3`：広色域 Adobe RGB 主入力＋sRGB 固定素材 2 枚＋
//!      枝の `color.convert`）での 10 レイヤー最上段 1 手（判定。変換済み入力ピン保持込みで下層再計算 0 回）。
//!   3. `photo-layers10-mid`：10 レイヤー中段（5 層目 `adjust.hsl`）の 1 手（参考記録。下半分はピンヒット、上半分のみ再合成）。
//!   4. `photo-layers20-top`：20 レイヤー構成（背景 1＋疎／固定 10＋調整 9）の最上段の枝の 1 手（判定。背骨ピンヒットで下層再計算 0 回）。
//!
//!   ※すべてのスイープは初期パラメータと一致せず、キャッシュヒットを 1 回も混ぜない。
//! - NFR-28（24MP 等倍保存 JPEG q90 で増える時間。同じ回の空グラフ保存との差の中央値。ADR-261）：
//!   - 判定：`photo-save-layers10`（500 ms）・`photo-save-layers10-p3`（900 ms）・`photo-save-layers20`（1,000 ms）。
//!   - 各レコードの `extra` に `base_p50_ms`・`total_p50_ms`・`total_max_ms`・`delta_signed_p50_ms`・`render_p50_ms`・
//!     `encode_p50_ms`・`base_encode_p50_ms`・`estimate_peak_mib` を出力する。
//! - NFR-16：判定スレッド数で枝分かれ 10 レイヤー＋固定素材＋`WorkingColorSpace::DisplayP3`＋`color.convert` を含む
//!   エディタ／保存の経路を、別エンジン（1・一括・16 スレッド）とダイジェスト・バイト列で完全一致照合する。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use kura_engine::Digest;
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId,
    OutputId, OutputSpec, PortRef, RULES, SCHEMA, WorkingColorSpace,
};
use kura_engine::geom::IPoint;
use kura_engine::imaging::color::{ColorSpace, standard_icc};
use kura_engine::paint::{Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool};
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::session::Edit;
use kura_engine::shape::{Dim, Shape};
use kura_engine::testgen::InputGen;
use kura_engine::testing::bench::cases::{EditFn, PHOTO_LEVEL, save_jpeg};
use kura_engine::testing::bench::path::Step;
use kura_engine::testing::bench::{PHOTO_FALLBACK, Stats, measure};
use kura_engine::value::{Image, ImageMeta, PixelFormat};
use kura_engine::{EngineError, Limits, NoMonitor, Value};
use serde_json::{Value as J, json};

use super::batch::{match_record, save_fresh_multi, save_once_multi_timed};
use super::editor::{Editor, check_paths};
use super::report::{Record, emit};
use super::{Ctx, Photo, clock, load1};

const MIB: f64 = (1u64 << 20) as f64;

fn at(case: &str) -> impl Fn(EngineError) -> String + '_ {
    move |e| format!("{case}: {e}")
}

fn hash(bytes: &[u8]) -> Digest {
    Digest(*blake3::hash(bytes).as_bytes())
}

fn set(node: NodeId, key: &'static str, f: impl Fn(usize) -> J + Send + Sync + 'static) -> EditFn {
    Arc::new(move |i| Edit::SetParam {
        node,
        key: key.into(),
        value: f(i),
    })
}

/// 符号付き `f64` 標本列の最近順位法の中央値（50%）。空なら `0.0`。
fn median_signed(mut xs: Vec<f64>) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    xs.sort_by(f64::total_cmp);
    let rank = (50 * xs.len()).div_ceil(100).clamp(1, xs.len());
    xs[rank - 1]
}

/// 多レイヤーベンチ用の入力一式（主入力 JPEG・広色域 Adobe RGB 主入力 JPEG・sRGB 固定素材 PNG × 2）。
struct LayerAssets {
    w: u32,
    h: u32,
    photo: Photo,
    photo_source: Digest,
    photo_adobe_path: PathBuf,
    photo_adobe_value: Value,
    photo_adobe_source: Digest,
    fixed1_path: PathBuf,
    fixed1_value: Value,
    fixed1_hash: Digest,
    fixed2_path: PathBuf,
    fixed2_value: Value,
    fixed2_hash: Digest,
}

impl LayerAssets {
    fn prepare(ctx: &mut Ctx) -> Result<Self, String> {
        let photo = ctx.photo()?.clone();
        let (w, h) = match photo.value.shape() {
            Shape::Image {
                w: Dim::Exact(w),
                h: Dim::Exact(h),
                ..
            } => (
                u32::try_from(w).map_err(|_| "写真の幅が大きすぎます".to_string())?,
                u32::try_from(h).map_err(|_| "写真の高さが大きすぎます".to_string())?,
            ),
            other => return Err(format!("写真の形が想定外です: {other:?}")),
        };
        let photo_bytes = std::fs::read(&photo.path).map_err(|e| e.to_string())?;
        let photo_source = hash(&photo_bytes);

        // 広色域 Adobe RGB 主入力（Display P3 作業色空間で 24MP 入力境界変換＋変換済みピン保持を実経路で通す）
        let photo_adobe_path = ctx.tmp.join("m20-photo-adobe.jpg");
        let photo_adobe_bytes = if photo_adobe_path.is_file() {
            std::fs::read(&photo_adobe_path).map_err(|e| e.to_string())?
        } else {
            let Value::Image(img) = &photo.value else {
                return Err("写真が画像値ではありません".into());
            };
            let tagged = Value::Image(Arc::new(Image {
                px: img.px.clone(),
                meta: ImageMeta {
                    icc: Some(standard_icc(ColorSpace::AdobeRgb)),
                    ..img.meta.clone()
                },
            }));
            let (bytes, _) = ctx
                .codecs
                .encode_bytes(&tagged, "jpeg", &save_jpeg(), &NoMonitor)
                .map_err(|e| format!("Adobe RGB JPEG を作れません: {e}"))?;
            std::fs::write(&photo_adobe_path, &bytes).map_err(|e| e.to_string())?;
            bytes
        };
        let photo_adobe_source = hash(&photo_adobe_bytes);
        let (photo_adobe_value, _) = ctx
            .codecs
            .decode_path(
                &photo_adobe_path,
                "jpeg",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .map_err(|e| format!("Adobe RGB JPEG を読めません: {e}"))?;
        if !matches!(&photo_adobe_value, Value::Image(img) if img.meta.icc.is_some()) {
            return Err("Adobe RGB JPEG の ICC プロファイルが保持されていません".into());
        }

        // 固定素材 PNG × 2（面積 ~6.25%、sRGB ICC 付き）
        let fw = (w / 4).max(16);
        let fh = (h / 4).max(16);
        let (fixed1_path, fixed1_value, fixed1_hash) =
            prepare_fixed_png(ctx, "m20-fixed-1.png", fw, fh, 0x201)?;
        let (fixed2_path, fixed2_value, fixed2_hash) =
            prepare_fixed_png(ctx, "m20-fixed-2.png", fw, fh, 0x202)?;

        Ok(Self {
            w,
            h,
            photo,
            photo_source,
            photo_adobe_path,
            photo_adobe_value,
            photo_adobe_source,
            fixed1_path,
            fixed1_value,
            fixed1_hash,
            fixed2_path,
            fixed2_value,
            fixed2_hash,
        })
    }

    fn preview_inputs(
        &self,
        adobe_primary: bool,
    ) -> Result<BTreeMap<InputId, FingerprintedInput>, EngineError> {
        let (primary_val, primary_src) = if adobe_primary {
            (self.photo_adobe_value.clone(), self.photo_adobe_source)
        } else {
            (self.photo.value.clone(), self.photo_source)
        };
        Ok(BTreeMap::from([
            (
                InputId(0),
                FingerprintedInput::new(primary_val, primary_src)?,
            ),
            (
                InputId(1),
                FingerprintedInput::new(self.fixed1_value.clone(), self.fixed1_hash)?,
            ),
            (
                InputId(2),
                FingerprintedInput::new(self.fixed2_value.clone(), self.fixed2_hash)?,
            ),
        ]))
    }
}

fn prepare_fixed_png(
    ctx: &Ctx,
    filename: &str,
    w: u32,
    h: u32,
    seed: u64,
) -> Result<(PathBuf, Value, Digest), String> {
    let path = ctx.tmp.join(filename);
    let bytes = if path.is_file() {
        std::fs::read(&path).map_err(|e| e.to_string())?
    } else {
        let raw = InputGen::Noise {
            w,
            h,
            fmt: PixelFormat::Rgba8,
            seed,
        }
        .generate()
        .map_err(|e| format!("固定素材を作れません: {e}"))?;
        let Value::Image(img) = raw else {
            return Err("固定素材が画像値ではありません".into());
        };
        let tagged = Value::Image(Arc::new(Image {
            px: img.px.clone(),
            meta: ImageMeta {
                icc: Some(standard_icc(ColorSpace::Srgb)),
                ..ImageMeta::default()
            },
        }));
        let (enc, _) = ctx
            .codecs
            .encode_bytes(
                &tagged,
                "png",
                &json!({ "compression": "fast" }),
                &NoMonitor,
            )
            .map_err(|e| format!("固定素材 PNG を書けません: {e}"))?;
        std::fs::write(&path, &enc).map_err(|e| e.to_string())?;
        enc
    };
    let digest = hash(&bytes);
    let (value, _) = ctx
        .codecs
        .decode_path(
            &path,
            "png",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .map_err(|e| format!("固定素材 PNG を読めません: {e}"))?;
    Ok((path, value, digest))
}

struct LayerDoc {
    graph: Graph,
    top_node: NodeId,
    mid_node: NodeId,
}

/// 枝分かれ多レイヤー文書を組み立てる（`sparse_layers = 5` で 10 レイヤー、`10` で 20 レイヤー）。
///
/// - 背景写真 1（`InputId(0)`）
/// - 疎な画素／固定素材レイヤー `sparse_layers` 枚（疎な画素レイヤーは非ゼロタイル充填率 ~6〜8%、
///   固定素材レイヤー 2 枚は `InputRole::Fixed` の `InputId(1)`・`InputId(2)`、最上層は `adjust.exposure`＋疎な `Gray8` マスク）
/// - 調整レイヤー `sparse_layers - 1` 枚（`i % 4 == 1` にダイヤモンドのマスク付き調整 `layer.blend(spine, adjust.tone(spine), mask)`、
///   中段 `i == sparse_layers / 2` に `adjust.hsl`）
#[allow(clippy::too_many_arguments)]
fn build_multilayer_doc(
    w: u32,
    h: u32,
    fixed1_hash: Digest,
    fixed2_hash: Digest,
    sparse_layers: usize,
    working_color_space: Option<WorkingColorSpace>,
    use_color_convert_branch: bool,
    end_convert_srgb: bool,
) -> Result<LayerDoc, EngineError> {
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
        working_color_space,
    };

    let push_node =
        |g: &mut Graph, op: &str, params: J, inputs: Vec<PortRef>, seed: u64| -> NodeId {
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

    let wi = i64::from(w);
    let hi = i64::from(h);
    let brush_sz = if w >= 1024 { 24u8 } else { 4u8 };
    let mask_sz = if w >= 1024 { 32u8 } else { 6u8 };

    let mut spine = PortRef::Input { id: InputId(0) };
    let mut top_node: Option<NodeId> = None;
    let mut mid_node: Option<NodeId> = None;
    let mid_target = sparse_layers / 2;

    for i in 0..sparse_layers {
        let seed_base = (i as u64 + 1) * 100;
        let y0 =
            ((i as i64 * 7 + 1) * hi / ((sparse_layers as i64) * 8 + 2)).clamp(4, (hi - 8).max(4));
        let x0 = (wi / 20).max(2);
        let x1 = (wi * 4 / 5).max(x0 + 4);
        let dy_h = (hi / 100).max(1);
        let dx_v = (wi / 30).max(2);
        let dy_v = (hi / 5).max(4);

        let (top_ref, mask_ref, offset) = match i % 5 {
            1 => {
                // 固定素材レイヤー 1（InputId(1)）
                let ox = (wi / 6) + (i as i64) * 4;
                let oy = hi / 6;
                (PortRef::Input { id: InputId(1) }, None, (ox, oy))
            }
            3 => {
                // 固定素材レイヤー 2（InputId(2)）＋軽いぼかし（色管理時は color.convert 往復も枝に含める）
                let src = if use_color_convert_branch && i == 3 {
                    let c1 = push_node(
                        &mut g,
                        "color.convert",
                        json!({ "target": "adobeRgb" }),
                        vec![PortRef::Input { id: InputId(2) }],
                        seed_base + 1,
                    );
                    let c2 = push_node(
                        &mut g,
                        "color.convert",
                        json!({ "target": "displayP3" }),
                        vec![PortRef::Node { id: c1 }],
                        seed_base + 2,
                    );
                    PortRef::Node { id: c2 }
                } else {
                    PortRef::Input { id: InputId(2) }
                };
                let blurred = push_node(
                    &mut g,
                    "filter.gaussian_blur",
                    json!({ "radius": 8.0 }),
                    vec![src],
                    seed_base + 3,
                );
                let ox = wi / 2;
                let oy = (hi / 3) + (i as i64) * 4;
                (PortRef::Node { id: blurred }, None, (ox, oy))
            }
            _ => {
                // 疎な画素レイヤー（全ゼロ image.blank → 非ゼロタイル充填率 ~6〜8% の筆跡）
                let blk = push_node(
                    &mut g,
                    "image.blank",
                    json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
                    vec![],
                    seed_base + 1,
                );
                let painted = push_node(
                    &mut g,
                    "paint.actions",
                    json!({ "actions": [
                        stroke(&[(x0, y0), (x1, (y0 + dy_h).min(hi - 1))], brush_sz, [235, 90, 50, 230]),
                        stroke(&[(wi / 2, y0), ((wi / 2 + dx_v).min(wi - 1), (y0 + dy_v).min(hi - 1))], brush_sz, [60, 170, 235, 220]),
                    ] }),
                    vec![PortRef::Node { id: blk }],
                    seed_base + 2,
                );
                let top = if i + 1 == sparse_layers {
                    let exp = push_node(
                        &mut g,
                        "adjust.exposure",
                        json!({ "ev": 0.20 }),
                        vec![PortRef::Node { id: painted }],
                        seed_base + 3,
                    );
                    top_node = Some(exp);
                    exp
                } else {
                    painted
                };
                let mask = if i + 1 == sparse_layers {
                    let mblk = push_node(
                        &mut g,
                        "image.blank",
                        json!({ "width": w, "height": h, "format": "gray8", "color": [0, 0, 0, 255] }),
                        vec![],
                        seed_base + 4,
                    );
                    let mp = push_node(
                        &mut g,
                        "paint.actions",
                        json!({ "actions": [
                            stroke(&[(x0, y0), (x1, (y0 + dy_h).min(hi - 1))], mask_sz, [220, 220, 220, 255]),
                        ] }),
                        vec![PortRef::Node { id: mblk }],
                        seed_base + 5,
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
            json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": offset.0, "y": offset.1 } }),
            ins,
            seed_base + 40,
        );
        spine = PortRef::Node { id: blend };

        if i + 1 < sparse_layers {
            let adj_seed = seed_base + 50;
            spine = match i % 4 {
                0 => {
                    let id = push_node(
                        &mut g,
                        "adjust.exposure",
                        json!({ "ev": 0.15 }),
                        vec![spine],
                        adj_seed,
                    );
                    PortRef::Node { id }
                }
                1 => {
                    // ダイヤモンドのマスク付き調整：layer.blend(spine, adjust.tone(spine), mask)
                    let toned = push_node(
                        &mut g,
                        "adjust.tone",
                        json!({ "contrast": 10.0, "highlights": -10.0, "shadows": 12.0 }),
                        vec![spine],
                        adj_seed,
                    );
                    let mblk = push_node(
                        &mut g,
                        "image.blank",
                        json!({ "width": w, "height": h, "format": "gray8", "color": [0, 0, 0, 255] }),
                        vec![],
                        adj_seed + 1,
                    );
                    let mp = push_node(
                        &mut g,
                        "paint.actions",
                        json!({ "actions": [
                            stroke(&[(x0, y0), (x1, (y0 + dy_h).min(hi - 1))], mask_sz, [200, 200, 200, 255]),
                        ] }),
                        vec![PortRef::Node { id: mblk }],
                        adj_seed + 2,
                    );
                    let merged = push_node(
                        &mut g,
                        "layer.blend",
                        json!({ "mode": "normal", "opacity": 0.90, "offset": { "x": 0, "y": 0 } }),
                        vec![spine, PortRef::Node { id: toned }, PortRef::Node { id: mp }],
                        adj_seed + 3,
                    );
                    PortRef::Node { id: merged }
                }
                2 => {
                    let id = push_node(
                        &mut g,
                        "adjust.hsl",
                        json!({ "mode": "adjust", "saturation": 8.0 }),
                        vec![spine],
                        adj_seed,
                    );
                    if mid_node.is_none() || i <= mid_target + 1 {
                        mid_node = Some(id);
                    }
                    PortRef::Node { id }
                }
                _ => {
                    let id = push_node(
                        &mut g,
                        "adjust.vibrance",
                        json!({ "vibrance": 12.0 }),
                        vec![spine],
                        adj_seed,
                    );
                    PortRef::Node { id }
                }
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
    let top_node = top_node
        .ok_or_else(|| EngineError::Internal("最上層の編集ノードが見つかりません".into()))?;
    let mid_node =
        mid_node.ok_or_else(|| EngineError::Internal("中段の編集ノードが見つかりません".into()))?;
    Ok(LayerDoc {
        graph: g,
        top_node,
        mid_node,
    })
}

enum Mode {
    /// NFR-11 判定対象（判定スレッド数で合否を付ける）。
    Judged,
    /// 参考記録（中段編集など）。
    Reference,
}

struct PreviewCase {
    case: &'static str,
    item: &'static str,
    graph: Graph,
    adobe_primary: bool,
    node: NodeId,
    edit: EditFn,
    mode: Mode,
    note: &'static str,
    check_nfr16: bool,
    expect_max_misses: Option<u64>,
}

fn preview_cases(
    w: u32,
    h: u32,
    fixed1_hash: Digest,
    fixed2_hash: Digest,
) -> Result<Vec<PreviewCase>, EngineError> {
    let doc10_top = build_multilayer_doc(w, h, fixed1_hash, fixed2_hash, 5, None, false, false)?;
    let doc10_p3 = build_multilayer_doc(
        w,
        h,
        fixed1_hash,
        fixed2_hash,
        5,
        Some(WorkingColorSpace::DisplayP3),
        true,
        false,
    )?;
    let doc10_mid = build_multilayer_doc(w, h, fixed1_hash, fixed2_hash, 5, None, false, false)?;
    let doc20_top = build_multilayer_doc(w, h, fixed1_hash, fixed2_hash, 10, None, false, false)?;

    // どのスイープも初期パラメータ（ev = 0.20, saturation = 8.0）を横切らず、40 回すべて互いに異なる値にする。
    Ok(vec![
        PreviewCase {
            case: "photo-layers10-top",
            item: "10 レイヤー構成（背景 1＋疎／固定 5＋調整 4）の最上段の枝の 1 手",
            graph: doc10_top.graph,
            adobe_primary: false,
            node: doc10_top.top_node,
            edit: set(doc10_top.top_node, "ev", |i| {
                json!(0.25 + 0.01 * ((i % 200) as f64))
            }),
            mode: Mode::Judged,
            note: "背骨ピン保持で下層再計算 0 回",
            check_nfr16: true,
            expect_max_misses: Some(2),
        },
        PreviewCase {
            case: "photo-layers10-p3-top",
            item: "10 レイヤー構成（Display P3 作業色空間・Adobe RGB 主入力＋sRGB 固定素材＋color.convert）の最上段 1 手",
            graph: doc10_p3.graph,
            adobe_primary: true,
            node: doc10_p3.top_node,
            edit: set(doc10_p3.top_node, "ev", |i| {
                json!(0.25 + 0.01 * ((i % 200) as f64))
            }),
            mode: Mode::Judged,
            note: "変換済み入力と背骨をピン保持・下層再計算 0 回",
            check_nfr16: true,
            expect_max_misses: Some(2),
        },
        PreviewCase {
            case: "photo-layers10-mid",
            item: "10 レイヤー構成の中段（5 層目 HSL）の 1 手（参考）",
            graph: doc10_mid.graph,
            adobe_primary: false,
            node: doc10_mid.mid_node,
            edit: set(doc10_mid.mid_node, "saturation", |i| {
                json!(8.5 + 0.25 * ((i % 200) as f64))
            }),
            mode: Mode::Reference,
            note: "下半分はピンヒット・上半分のみ再合成（参考）",
            check_nfr16: false,
            expect_max_misses: None,
        },
        PreviewCase {
            case: "photo-layers20-top",
            item: "20 レイヤー構成（背景 1＋疎／固定 10＋調整 9）の最上段の枝の 1 手",
            graph: doc20_top.graph,
            adobe_primary: false,
            node: doc20_top.top_node,
            edit: set(doc20_top.top_node, "ev", |i| {
                json!(0.25 + 0.01 * ((i % 200) as f64))
            }),
            mode: Mode::Judged,
            note: "背骨ピン保持で下層再計算 0 回",
            check_nfr16: false,
            expect_max_misses: Some(2),
        },
    ])
}

/// 入口：選んだ NFR（11・16・28）に応じて M20 の多レイヤープレビューと保存増分を測る。
pub(super) fn bench(ctx: &mut Ctx, check: bool) -> Result<(), String> {
    let assets = LayerAssets::prepare(ctx)?;
    if ctx.wants(11) || check {
        preview(ctx, &assets, ctx.wants(11), check)?;
    }
    if ctx.wants(28) || check {
        save(ctx, &assets, ctx.wants(28), check)?;
    }
    Ok(())
}

/// NFR-11：24MP 段 2 の多レイヤー・固定素材・色管理プレビュー。
fn preview(ctx: &mut Ctx, assets: &LayerAssets, timed: bool, check: bool) -> Result<(), String> {
    let photo_note = if assets.photo.suffix.is_empty() {
        String::new()
    } else {
        assets.photo.label.clone()
    };
    let cases = preview_cases(assets.w, assets.h, assets.fixed1_hash, assets.fixed2_hash)
        .map_err(|e| e.to_string())?;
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
            let inputs = assets
                .preview_inputs(pc.adobe_primary)
                .map_err(at(pc.case))?;
            let level = PHOTO_LEVEL;
            let item = format!("{}（段 {level}）", pc.item);
            let load = load1();
            let mut editor =
                Editor::open_multi(&rt, &pc.graph, inputs, pc.node, level).map_err(at(pc.case))?;
            let (warmup, n) = if timed {
                (ctx.sizes.edit_warmup, ctx.sizes.edit_n)
            } else {
                (0, 1)
            };
            let c = clock();
            let mut levels = Vec::new();
            let mut max_misses = 0u64;
            let mut total_hits = 0u64;
            let stats = measure(&c, warmup, n, |i| {
                let out = editor.step(Step::Preview((pc.edit)(i)), level)?;
                levels.push(out.level);
                if i >= warmup {
                    max_misses = max_misses.max(out.rendered.stats.misses);
                    total_hits += out.rendered.stats.hits;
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
                }
                r.extra = json!({
                    "max_misses": max_misses,
                    "hits_total": total_hits,
                    "cache_mib": editor.ed.cache().bytes() as f64 / MIB,
                    "pinned_mib": editor.ed.cache().pinned_bytes() as f64 / MIB,
                });
                if let Some(want) = pc.expect_max_misses
                    && max_misses > want
                {
                    r = r.with_note(&format!(
                        "測った回でノード再計算が最大 {max_misses} 回（期待 ≤ {want} 回）"
                    ));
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

/// NFR-28：24MP 等倍保存（JPEG q90）で増える時間（同じ回の空グラフ保存との差の中央値）。
fn save(ctx: &mut Ctx, assets: &LayerAssets, timed: bool, check: bool) -> Result<(), String> {
    let z = ctx.sizes.clone();
    let (warmup, n) = if timed {
        (z.save_warmup, z.save_n)
    } else {
        (0, 1)
    };
    let jpeg_opts = save_jpeg();

    let g_base = Graph::new_single();
    let doc10 = build_multilayer_doc(
        assets.w,
        assets.h,
        assets.fixed1_hash,
        assets.fixed2_hash,
        5,
        None,
        false,
        false,
    )
    .map_err(|e| e.to_string())?;
    let doc10_p3 = build_multilayer_doc(
        assets.w,
        assets.h,
        assets.fixed1_hash,
        assets.fixed2_hash,
        5,
        Some(WorkingColorSpace::DisplayP3),
        true,
        true,
    )
    .map_err(|e| e.to_string())?;
    let doc20 = build_multilayer_doc(
        assets.w,
        assets.h,
        assets.fixed1_hash,
        assets.fixed2_hash,
        10,
        None,
        false,
        false,
    )
    .map_err(|e| e.to_string())?;

    let base_files = [(InputId(0), assets.photo.path.as_path(), assets.photo.format)];
    let multi_files = [
        (InputId(0), assets.photo.path.as_path(), assets.photo.format),
        (InputId(1), assets.fixed1_path.as_path(), "png"),
        (InputId(2), assets.fixed2_path.as_path(), "png"),
    ];
    let p3_files = [
        (InputId(0), assets.photo_adobe_path.as_path(), "jpeg"),
        (InputId(1), assets.fixed1_path.as_path(), "png"),
        (InputId(2), assets.fixed2_path.as_path(), "png"),
    ];

    struct SaveDoc<'a> {
        target_case: &'a str,
        case: &'a str,
        item: &'a str,
        judged: bool,
        graph: &'a Graph,
        files: &'a [(InputId, &'a std::path::Path, &'a str)],
    }

    let docs = [
        SaveDoc {
            target_case: "base",
            case: "photo-save-layers-baseline-jpeg",
            item: "基準保存：空グラフ → JPEG q90（多レイヤー増分基準）",
            judged: false,
            graph: &g_base,
            files: &base_files,
        },
        SaveDoc {
            target_case: "photo-save-layers10",
            case: "photo-save-layers10",
            item: "24MP 等倍保存（JPEG q90）の増分：10 レイヤー構成（背景 1＋疎／固定 5＋調整 4）",
            judged: true,
            graph: &doc10.graph,
            files: &multi_files,
        },
        SaveDoc {
            target_case: "photo-save-layers10-p3",
            case: "photo-save-layers10-p3",
            item: "24MP 等倍保存（JPEG q90）の増分：10 レイヤー構成＋Display P3 作業色空間＋color.convert(srgb)",
            judged: true,
            graph: &doc10_p3.graph,
            files: &p3_files,
        },
        SaveDoc {
            target_case: "photo-save-layers20",
            case: "photo-save-layers20",
            item: "24MP 等倍保存（JPEG q90）の増分：20 レイヤー構成（背景 1＋疎／固定 10＋調整 9）",
            judged: true,
            graph: &doc20.graph,
            files: &multi_files,
        },
    ];

    let threads_list = if timed {
        ctx.bulk_set()
    } else {
        vec![ctx.opts.bulk_threads]
    };

    for threads in threads_list {
        let rt = ctx.runtime(threads)?;
        let judged = threads == ctx.opts.bulk_threads;
        let out_jpg = ctx.tmp.join(format!("m20-save-{threads}.jpg"));
        let c = clock();
        // 計測ループ開始前にロードアベレージを読む（自身の負荷を混ぜない）。
        let load = load1();

        let mut times: [Vec<u64>; 4] = Default::default();
        let mut renders: [Vec<u64>; 4] = Default::default();
        let mut encodes: [Vec<u64>; 4] = Default::default();
        let mut est_peaks: [u64; 4] = [0; 4];
        let mut last: [Vec<u8>; 4] = Default::default();

        for i in 0..warmup + n {
            for step in 0..4 {
                let k = (i + step) % 4;
                let t0 = c();
                let (bytes, est_peak, render_ns, encode_ns) = save_once_multi_timed(
                    &rt,
                    &ctx.codecs,
                    docs[k].graph,
                    docs[k].files,
                    "jpeg",
                    &jpeg_opts,
                    &out_jpg,
                )
                .map_err(at(docs[k].case))?;
                let dt = c().saturating_sub(t0);
                est_peaks[k] = est_peaks[k].max(est_peak);
                if i >= warmup {
                    times[k].push(dt);
                    renders[k].push(render_ns);
                    encodes[k].push(encode_ns);
                }
                if i + 1 == warmup + n {
                    last[k] = bytes;
                }
            }
        }
        let _ = std::fs::remove_file(&out_jpg);

        if timed {
            let base_stats = Stats::from_samples(times[0].clone()).ok_or("基準時間がありません")?;
            let base_render =
                Stats::from_samples(renders[0].clone()).ok_or("基準描画時間がありません")?;
            let base_encode =
                Stats::from_samples(encodes[0].clone()).ok_or("基準符号化時間がありません")?;
            let base_ms = base_stats.p50 as f64 / 1e6;
            let mut base_rec = Record::timed(
                ctx.run,
                28,
                "base",
                docs[0].case,
                &format!("{}（{}）", docs[0].item, assets.photo.label),
                threads,
                base_stats,
                false,
                load,
            )
            .with_note("NFR-28 の差を取る基準（記録）");
            base_rec.extra = json!({
                "render_p50_ms": base_render.p50 as f64 / 1e6,
                "encode_p50_ms": base_encode.p50 as f64 / 1e6,
                "estimate_peak_mib": est_peaks[0] as f64 / MIB,
            });
            ctx.push(base_rec);

            for k in 1..4 {
                let doc = &docs[k];
                let total_stats =
                    Stats::from_samples(times[k].clone()).ok_or("時間がありません")?;
                let render_stats =
                    Stats::from_samples(renders[k].clone()).ok_or("描画時間がありません")?;
                let encode_stats =
                    Stats::from_samples(encodes[k].clone()).ok_or("符号化時間がありません")?;
                let deltas: Vec<u64> = times[k]
                    .iter()
                    .zip(&times[0])
                    .map(|(a, b)| a.saturating_sub(*b))
                    .collect();
                let signed_deltas_ms: Vec<f64> = times[k]
                    .iter()
                    .zip(&times[0])
                    .map(|(a, b)| (*a as f64 - *b as f64) / 1e6)
                    .collect();
                let delta_stats = Stats::from_samples(deltas).ok_or("差の時間がありません")?;
                let mut r = Record::timed(
                    ctx.run,
                    28,
                    doc.target_case,
                    doc.case,
                    &format!("{}（{}）", doc.item, assets.photo.label),
                    threads,
                    delta_stats,
                    judged && doc.judged,
                    load,
                )
                .with_note("同じ回の空グラフ JPEG q90 保存との差の中央値");
                r.extra = json!({
                    "base_p50_ms": base_ms,
                    "total_p50_ms": total_stats.p50 as f64 / 1e6,
                    "total_max_ms": total_stats.max as f64 / 1e6,
                    "delta_signed_p50_ms": median_signed(signed_deltas_ms),
                    "render_p50_ms": render_stats.p50 as f64 / 1e6,
                    "encode_p50_ms": encode_stats.p50 as f64 / 1e6,
                    "base_encode_p50_ms": base_encode.p50 as f64 / 1e6,
                    "estimate_peak_mib": est_peaks[k] as f64 / MIB,
                });
                if !doc.judged {
                    r = r.into_reference();
                }
                ctx.push(r);
            }
            emit(&format!(
                "  NFR-28 保存基準（{threads} スレッド）：JPEG 空 {:.1} ms（符号化 {:.1} ms）",
                base_ms,
                base_encode.p50 as f64 / 1e6,
            ));
        }

        // NFR-16：判定スレッド数の保存出力を別エンジン（1・一括・16 スレッド）とバイト一致照合
        if check && judged {
            for k in 1..4 {
                let doc = &docs[k];
                let mut fresh = Vec::new();
                for t in ctx.check_threads() {
                    let b =
                        save_fresh_multi(&ctx.codecs, doc.graph, doc.files, "jpeg", &jpeg_opts, t)?;
                    fresh.push((t, hash(&b)));
                }
                match_record(
                    ctx,
                    doc.case,
                    "M20 多レイヤー保存の JPEG バイト列",
                    threads,
                    &hash(&last[k]),
                    &fresh,
                );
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
    use kura_engine::value::Raster;

    /// すべての M20 プレビュースイープが初期値と一致せず（NodeCache ヒット混入ゼロ）、40 回すべて互いに異なり、
    /// 最上段の枝の 1 手で下層背骨がピンヒットし再計算が 2 ノード以内（下層 0 再計算）であることを検証する。
    #[test]
    fn preview_sweeps_never_hit_initial_params_and_keep_spine_hits() {
        let h1 = Digest([0x11; 32]);
        let h2 = Digest([0x22; 32]);
        let cases = preview_cases(120, 80, h1, h2).unwrap();
        for pc in &cases {
            let init_node = pc.graph.nodes.iter().find(|n| n.id == pc.node).unwrap();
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

        // 実際に縮小段（PHOTO_LEVEL）で 3 手ドラッグし、最上段ケースが下層 0 再計算（misses <= 2）であることを確かめる
        let rt = runtime(3, 3, Some(1 << 30)).unwrap();
        let photo = InputGen::Photo {
            w: 120,
            h: 80,
            seed: 41,
        }
        .generate()
        .unwrap();
        let Value::Image(img) = &photo else {
            panic!("写真値が画像ではありません");
        };
        let photo_adobe = Value::Image(Arc::new(Image {
            px: img.px.clone(),
            meta: ImageMeta {
                icc: Some(standard_icc(ColorSpace::AdobeRgb)),
                ..ImageMeta::default()
            },
        }));
        let make_fixed = |seed| {
            let v = InputGen::Noise {
                w: 30,
                h: 20,
                fmt: PixelFormat::Rgba8,
                seed,
            }
            .generate()
            .unwrap();
            let Value::Image(im) = v else {
                panic!("固定素材が画像ではありません");
            };
            Value::Image(Arc::new(Image {
                px: im.px.clone(),
                meta: ImageMeta {
                    icc: Some(standard_icc(ColorSpace::Srgb)),
                    ..ImageMeta::default()
                },
            }))
        };
        let f1 = make_fixed(42);
        let f2 = make_fixed(43);

        for pc in &cases {
            let primary = if pc.adobe_primary {
                photo_adobe.clone()
            } else {
                photo.clone()
            };
            let inputs = BTreeMap::from([
                (
                    InputId(0),
                    FingerprintedInput::new(primary, Digest([1; 32])).unwrap(),
                ),
                (InputId(1), FingerprintedInput::new(f1.clone(), h1).unwrap()),
                (InputId(2), FingerprintedInput::new(f2.clone(), h2).unwrap()),
            ]);
            let mut editor =
                Editor::open_multi(&rt, &pc.graph, inputs, pc.node, PHOTO_LEVEL).unwrap();
            for i in 0..3 {
                let out = editor
                    .step(Step::Preview((pc.edit)(i)), PHOTO_LEVEL)
                    .unwrap();
                assert_eq!(out.level, PHOTO_LEVEL, "{}: 段 0 に落ちました", pc.case);
                if let Some(want) = pc.expect_max_misses {
                    assert!(
                        out.rendered.stats.misses <= want,
                        "{}: i={i} で再計算が {} 回（期待 ≤ {want} 回）",
                        pc.case,
                        out.rendered.stats.misses
                    );
                }
                if pc.adobe_primary {
                    assert!(
                        out.rendered.warnings.is_empty(),
                        "{}: 色管理有効ケースで想定外の警告が出ています: {:?}",
                        pc.case,
                        out.rendered.warnings
                    );
                }
            }
            if pc.adobe_primary {
                // JPEG 往復後の ICC 保持と等倍キャッシュ経路の無警告も検証する
                let codecs = kura_engine::codec::CodecSet::pinned();
                let (enc, _) = codecs
                    .encode_bytes(&photo_adobe, "jpeg", &save_jpeg(), &NoMonitor)
                    .unwrap();
                let (back, _) = codecs
                    .decode(
                        &mut std::io::Cursor::new(enc.as_slice()),
                        "jpeg",
                        &DecodeOptions::default(),
                        &Limits::default(),
                        &NoMonitor,
                    )
                    .unwrap();
                assert!(
                    matches!(&back, Value::Image(im) if im.meta.icc.is_some()),
                    "Adobe RGB JPEG の往復で ICC が失われました"
                );
                let full = rt
                    .preview(|e| editor.ed.render(e, false, &NoMonitor))
                    .unwrap();
                assert!(
                    full.warnings.is_empty(),
                    "{}: 等倍描画で警告が出ています: {:?}",
                    pc.case,
                    full.warnings
                );
            }
        }
    }

    /// 24MP 疎レイヤーの非ゼロタイル充填率が仕様（5〜10%）の枠内に収まることを、`image.blank + paint.actions` を
    /// 実際に描画して検証する（6000×4000 は全ゼロ `Tile::Zero` のため軽量・高速）。
    #[test]
    fn sparse_layer_fill_rate_is_within_five_to_ten_percent() {
        let doc = build_multilayer_doc(
            6000,
            4000,
            Digest([1; 32]),
            Digest([2; 32]),
            5,
            None,
            false,
            false,
        )
        .unwrap();
        // 先頭の疎レイヤー（image.blank → paint.actions）だけを取り出して非ゼロタイル率を数える
        let paint_id = doc
            .graph
            .nodes
            .iter()
            .find(|n| n.op == "paint.actions")
            .unwrap()
            .id;
        let mut sub = doc.graph.clone();
        sub.outputs[0].from = PortRef::Node { id: paint_id };
        sub.inputs.clear();
        sub.nodes.retain(|n| n.id.0 <= paint_id.0);
        let engine = kura_engine::render::Engine::new().unwrap();
        let plan = engine.compile(&sub, &BTreeMap::new()).unwrap();
        let rendered = engine.render(&plan, &BTreeMap::new(), &NoMonitor).unwrap();
        let Value::Image(img) = &rendered.outputs[0].value else {
            panic!("画像出力ではありません");
        };
        let px: &Raster = &img.px;
        let total = u64::from(px.tiles_x()) * u64::from(px.tiles_y());
        let mut nonzero = 0u64;
        for ty in 0..px.tiles_y() {
            for tx in 0..px.tiles_x() {
                if !px.is_zero_tile(tx, ty) {
                    nonzero += 1;
                }
            }
        }
        let pct = nonzero as f64 * 100.0 / total as f64;
        assert!(
            (5.0..=10.0).contains(&pct),
            "24MP 疎レイヤーの非ゼロタイル充填率 {pct:.2}% ({nonzero}/{total}) が 5〜10% の外です"
        );
    }

    /// `--quick --only 16,28` が debug でも通り、NFR-28 記録（符号付き差・描画/符号化内訳含む）と NFR-16 が記録される。
    #[test]
    fn quick_m20_layers_bench_runs() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("m20.json");
        let args: Vec<String> = [
            "--quick",
            "--only",
            "16,28",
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
            ("photo-save-layers10", 500.0),
            ("photo-save-layers10-p3", 900.0),
            ("photo-save-layers20", 1000.0),
        ] {
            let rec = records
                .iter()
                .find(|r| r["nfr"] == 28 && r["case"] == case)
                .unwrap_or_else(|| panic!("NFR-28 の記録 {case} がありません"));
            assert_eq!(
                rec["target_ms"].as_f64(),
                Some(want_limit),
                "{case} の目標上限が {want_limit} ms と一致しません: {rec}"
            );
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
        for case in ["photo-layers10-top", "photo-layers10-p3-top"] {
            assert!(
                records
                    .iter()
                    .any(|r| r["nfr"] == 16 && r["case"] == case && r["verdict"] == "pass"),
                "NFR-16 のプレビュー照合 {case} が pass していません"
            );
        }
    }
}
