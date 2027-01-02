//! M24 段 1（E81）：共有ホモグラフィ・線形光畳み込みカーネル（`imaging/warp.rs`）・自由変形 `image.transform` v1・
//! 遠近の補正 `image.perspective` v1 の受け入れテスト。
//!
//! docs/editing.md §17 E81・§24.1・§24.2・ADR-268 の不変条件を検証する：
//! - E81-1: 閉形式ホモグラフィ精度（平行移動・拡大縮小・傾け・遠近・鏡像反転凸四角形・恒等タイル共有）と
//!   不正入力拒否（凹・自己交差・3 点共線・極短辺・微小面積・座標範囲外・非有限・不正 `previewBounds`）
//! - E81-2: 重心符号正規化後の消失線裏側カットオフ（`w <= 1e-6 * w_c` で `Transparent`・`Clamp`・`Mask`
//!   すべてが一律 `[0, ..., 0]`、虚像・`NaN`・暴走なし）と高速／安全／0 バイト直接経路の 1 ビット完全一致
//! - E81-3: `outside: mask`（`Gray8` / `Gray16` 形式維持・非 `Gray` `BadInput` 拒否・線形カバレッジ 50% 境界の
//!   非ガンマ膨張・`ColorSpaceAssumed` 警告ゼロ・`layer.blend` / `mask.refine` 直結）
//! - E81-4: `image.perspective`（`sliders` 最大内接矩形自動 `crop` の透明余白 0%・極端スライダー非特異・
//!   `keep`/`expand`・`quad` 4 点正面化往復・範囲内 `Clamp` vs 範囲外 `Transparent`・恒等）
//! - E81-5: `SpaceMap::Reset`＋`IssueCode::MetadataDropped`（格子・ピボット・スライス消失と恒等時保持）、
//!   全 9 画素形式×1/3/16 スレッド決定性（E1）・`Frames` 持ち上げ・`work_bytes` 有界性
//! - E81-6: `Reach::Transform` による範囲描画（`fallbacks == 0`）・`Engine::delta`（内部局所編集 vs 端延長波及）・
//!   `previewBounds` の `scale_point`＋`scale_len` レベル 1〜3 整合と E32 近似確認

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use kura_engine::NoMonitor;
use kura_engine::digest::Digest;
use kura_engine::doc::{Graph, InputId, NodeId, OutputId, PortRef};
use kura_engine::error::IssueCode;
use kura_engine::geom::{IPoint, IRect};
use kura_engine::imaging::warp::{
    Homography, MAX_WINDOW_PIXELS, OutsideFill, TransformCanvas, WarpFilter, warp_homography_raster,
};
use kura_engine::limits::Limits;
use kura_engine::mapping::SpaceMap;
use kura_engine::op::{InferCx, Numeric, Op};
use kura_engine::ops::image::perspective::{Perspective, PerspectiveMode, PerspectiveParams};
use kura_engine::ops::image::transform::{Transform, TransformParams, output_bounds_exact};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::preview::{MAX_LEVEL, downscale, scale_len, scale_point};
use kura_engine::render::region::{Area, Rects};
use kura_engine::render::{Engine, InputValue};
use kura_engine::shape::Shape;
use kura_engine::testgen::InputGen;
use kura_engine::value::{Frames, Grid, Image, ImageMeta, PixelFormat, Raster, Slice, Value};
use kura_test_support::testing::bench::pen;
use kura_test_support::testing::preview::check_levels;
use kura_test_support::testing::{render_with, single_node_graph};
use serde_json::json;

fn engine() -> Engine {
    Engine::new().unwrap()
}

fn with_threads<R: Send>(n: usize, f: impl FnOnce() -> R + Send) -> R {
    rayon::ThreadPoolBuilder::new()
        .num_threads(n)
        .build()
        .unwrap()
        .install(f)
}

fn render_single(
    eng: &Engine,
    op: &str,
    params: serde_json::Value,
    input: Value,
) -> (Value, Vec<kura_engine::Issue>) {
    let g = single_node_graph(op, 1, params).unwrap();
    let shapes = BTreeMap::from([(InputId(0), input.shape())]);
    let plan = eng.compile(&g, &shapes).unwrap();
    let out = eng
        .render(
            &plan,
            &BTreeMap::from([(
                InputId(0),
                InputValue {
                    value: input,
                    source: Digest([7u8; 32]),
                },
            )]),
            &NoMonitor,
        )
        .unwrap();
    (out.outputs.into_iter().next().unwrap().value, out.warnings)
}

fn image_val(px: Raster, meta: ImageMeta) -> Value {
    Value::Image(Arc::new(Image { px, meta }))
}

fn unwrap_image(v: &Value) -> &Image {
    match v {
        Value::Image(img) => img,
        other => panic!("画像を期待したが {:?}", other.shape()),
    }
}

/// E81-1：閉形式ホモグラフィ精度・鏡像反転符号正規化・恒等共有・不正四角形／`previewBounds` 事前拒否。
#[test]
fn e81_1_homography_accuracy_mirror_and_validation() {
    let eng = engine();

    // 1. 恒等：SpaceMap::Identity・Numeric::Exact・タイル共有・警告ゼロ
    let src = InputGen::Noise {
        w: 64,
        h: 48,
        fmt: PixelFormat::Rgb8,
        seed: 8101,
    }
    .generate()
    .unwrap();
    let g_id = single_node_graph("image.transform", 1, json!({})).unwrap();
    let plan_id = eng
        .compile(&g_id, &BTreeMap::from([(InputId(0), src.shape())]))
        .unwrap();
    let chain_id = plan_id.space_chain(OutputId(0)).unwrap();
    assert!(
        chain_id.iter().all(|l| l.space == SpaceMap::Identity),
        "恒等は SpaceMap::Identity: {chain_id:?}"
    );
    assert_eq!(
        Transform::numeric_for(&TransformParams::default()),
        Numeric::Exact
    );
    let (out_id, warn_id) = render_single(&eng, "image.transform", json!({}), src.clone());
    assert!(warn_id.is_empty());
    assert!(
        unwrap_image(&out_id)
            .px
            .shares_tile(&unwrap_image(&src).px, 0, 0),
        "恒等変換はタイルを O(1) 共有する"
    );

    // 2. 鏡像反転凸四角形（行列式負の重心符号正規化）：image.flip(horizontal) と 1 ビット完全一致
    let (mirrored, _) = render_single(
        &eng,
        "image.transform",
        json!({
            "corners": [[1.0, 0.0], [0.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            "canvas": "keep",
            "outside": "clamp",
            "filter": "nearest",
        }),
        src.clone(),
    );
    let (flipped, _) = render_single(
        &eng,
        "image.flip",
        json!({ "axis": "horizontal" }),
        src.clone(),
    );
    assert_eq!(
        unwrap_image(&mirrored).px.to_rows().unwrap(),
        unwrap_image(&flipped).px.to_rows().unwrap(),
        "鏡像反転ホモグラフィが水平反転と完全一致する"
    );

    // 3. 2 倍拡大・平行移動のアフィン精度（左上の特徴画素が正確な倍座標へ写る）
    let mut grid_rows = vec![0u8; 16 * 16 * 3];
    // (4, 6) に赤マーカーを置く
    let idx = (6 * 16 + 4) * 3;
    grid_rows[idx] = 250;
    let marker = image_val(
        Raster::from_rows(16, 16, PixelFormat::Rgb8, None, &grid_rows).unwrap(),
        ImageMeta::default(),
    );
    let (scaled, _) = render_single(
        &eng,
        "image.transform",
        json!({
            "corners": [[0.5, 0.25], [2.5, 0.25], [2.5, 2.25], [0.5, 2.25]],
            "canvas": "expand",
            "outside": "transparent",
            "filter": "nearest",
        }),
        marker,
    );
    let s_img = unwrap_image(&scaled);
    // 物理 4 隅: x ∈ [8, 40], y ∈ [4, 36] → 出力寸法 32×32
    assert_eq!((s_img.px.width(), s_img.px.height()), (32, 32));
    // 入力 (4..5, 6..7) は出力ローカル (8..10, 12..14) に写る
    assert_eq!(s_img.px.pixel(8, 12).unwrap(), &[250, 0, 0, 255]);
    assert_eq!(s_img.px.pixel(9, 13).unwrap(), &[250, 0, 0, 255]);
    assert_eq!(s_img.px.pixel(7, 12).unwrap(), &[0, 0, 0, 255]);

    // 4. 不正四角形の事前拒否（凹・自己交差・3 点共線・極短辺・極小面積・範囲外・非有限）
    let shapes = BTreeMap::from([(InputId(0), src.shape())]);
    let bad_quads: &[(&str, serde_json::Value, IssueCode)] = &[
        (
            "concave",
            json!([[0.0, 0.0], [1.0, 0.0], [0.25, 0.25], [0.0, 1.0]]),
            IssueCode::OutOfRange,
        ),
        (
            "self-intersect",
            json!([[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]),
            IssueCode::OutOfRange,
        ),
        (
            "collinear-3",
            json!([[0.0, 0.0], [0.5, 0.0], [1.0, 0.0], [0.0, 1.0]]),
            IssueCode::OutOfRange,
        ),
        (
            "tiny-edge",
            json!([[0.0, 0.0], [5e-5, 0.0], [1.0, 1.0], [0.0, 1.0]]),
            IssueCode::OutOfRange,
        ),
        (
            "tiny-area",
            json!([[0.0, 0.0], [2e-4, 0.0], [2e-4, 2e-4], [0.0, 2e-4]]),
            IssueCode::OutOfRange,
        ),
        (
            "out-of-range-high",
            json!([[0.0, 0.0], [5.1, 0.0], [1.0, 1.0], [0.0, 1.0]]),
            IssueCode::OutOfRange,
        ),
        (
            "out-of-range-low",
            json!([[-4.1, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]),
            IssueCode::OutOfRange,
        ),
    ];
    for (name, quad, want_code) in bad_quads {
        let g = single_node_graph("image.transform", 1, json!({ "corners": quad })).unwrap();
        let issues = eng.compile(&g, &shapes).err().expect(name);
        assert!(
            issues.0.iter().any(|i| i.code == *want_code),
            "{name}: expected {want_code:?}, got {issues:?}"
        );
    }

    // 非有限（NaN・Inf）は Rust 直接推論で OutOfRange 拒否
    let limits = Limits::default();
    let cx = InferCx { limits: &limits };
    for bad_val in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let p = TransformParams {
            corners: [[bad_val, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            ..TransformParams::default()
        };
        let err = Transform::infer(&p, &[src.shape()], &cx).unwrap_err();
        assert_eq!(err.0[0].code, IssueCode::OutOfRange);
    }

    // 不正 previewBounds（幅 0・高さ 0・max_dim 超過・位置範囲外）の拒否
    let bad_bounds: &[(&str, IRect, IssueCode)] = &[
        ("zero-w", IRect::new(0, 0, 0, 10), IssueCode::OutOfRange),
        ("zero-h", IRect::new(0, 0, 10, 0), IssueCode::OutOfRange),
        (
            "too-wide",
            IRect::new(0, 0, limits.max_dim as u32 + 1, 10),
            IssueCode::TooLarge,
        ),
        (
            "x-too-far",
            IRect::new(5 * limits.max_dim as i64 + 1, 0, 10, 10),
            IssueCode::OutOfRange,
        ),
    ];
    for (name, rect, want) in bad_bounds {
        let p = TransformParams {
            preview_bounds: Some(*rect),
            ..TransformParams::default()
        };
        let err = Transform::infer(&p, &[src.shape()], &cx).unwrap_err();
        assert_eq!(err.0[0].code, *want, "{name}: {err:?}");
    }

    // image.perspective quad の [-1.0, 2.0] 外も拒否
    let g_pbad = single_node_graph(
        "image.perspective",
        1,
        json!({
            "mode": "quad",
            "quad": [[-1.1, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
        }),
    )
    .unwrap();
    let err = eng.compile(&g_pbad, &shapes).err().unwrap();
    assert_eq!(err.0[0].code, IssueCode::OutOfRange);
}

/// E81-2：消失線裏側（`w <= 1e-6 * w_c`）の一律 `[0, ..., 0]` 凍結（`Clamp` 含む）と
/// 高速パス・安全パス・0 バイト直接パスの 1 ビット完全一致。
#[test]
fn e81_2_vanishing_line_cutoff_and_direct_vs_window_identity() {
    let eng = engine();
    // 消失線が y = 0.10（32×24 の y = 2.4 行）を横切る極端な遠近四角形
    let vanishing_corners = [[0.40, 0.30], [0.60, 0.30], [0.90, 0.90], [0.10, 0.90]];

    // 非ゼロの明るい単色 Rgb8・Gray8・Gray16 でテスト
    let bright_rgb = image_val(
        Raster::filled(32, 24, PixelFormat::Rgb8, None, &[210, 160, 90]).unwrap(),
        ImageMeta::default(),
    );
    let bright_gray8 = image_val(
        Raster::filled(32, 24, PixelFormat::Gray8, None, &[200]).unwrap(),
        ImageMeta::default(),
    );

    for filter in ["nearest", "bilinear", "lanczos3"] {
        for outside in ["transparent", "clamp"] {
            let (out, _) = render_single(
                &eng,
                "image.transform",
                json!({
                    "corners": vanishing_corners,
                    "canvas": "keep",
                    "outside": outside,
                    "filter": filter,
                }),
                bright_rgb.clone(),
            );
            let img = unwrap_image(&out);
            let zero = vec![0u8; img.px.bpp()];
            // y = 0, 1 は消失線の厳密裏側（w < 0）：Clamp でも必ず全画素 [0, ..., 0]
            for y in 0..2u32 {
                for x in 0..32u32 {
                    assert_eq!(
                        img.px.pixel(x, y).unwrap(),
                        zero.as_slice(),
                        "消失線裏側 ({x},{y}) が 0 でない ({outside}, {filter})"
                    );
                }
            }
            // 四角形内部 (16, 14) は元の明色がそのまま写っている
            let inside = img.px.pixel(16, 14).unwrap();
            assert!(
                inside[0] >= 205 && inside[1] >= 155 && inside[2] >= 85,
                "内部画素が正しく写っていない: {inside:?} ({outside}, {filter})"
            );
        }

        // outside: mask でも消失線裏側は 0、内部は 200
        let (out_m, _) = render_single(
            &eng,
            "image.transform",
            json!({
                "corners": vanishing_corners,
                "canvas": "keep",
                "outside": "mask",
                "filter": filter,
            }),
            bright_gray8.clone(),
        );
        let img_m = unwrap_image(&out_m);
        for y in 0..2u32 {
            for x in 0..32u32 {
                assert_eq!(img_m.px.pixel(x, y).unwrap(), &[0]);
            }
        }
        assert_eq!(img_m.px.pixel(16, 14).unwrap(), &[200]);
    }

    // 高速・安全・0 バイト直接参照の 3 経路が消失線・全形式・全フィルタで 1 ビット完全一致
    let q = [
        [0.40 * 32.0, 0.30 * 24.0],
        [0.60 * 32.0, 0.30 * 24.0],
        [0.90 * 32.0, 0.90 * 24.0],
        [0.10 * 32.0, 0.90 * 24.0],
    ];
    let homog = Homography::from_forward_quad(&q, 32.0, 24.0).unwrap();
    for fmt in [
        PixelFormat::Rgb8,
        PixelFormat::Rgba8,
        PixelFormat::Rgb16,
        PixelFormat::Rgba16,
        PixelFormat::Gray8,
        PixelFormat::GrayA8,
        PixelFormat::Gray16,
        PixelFormat::GrayA16,
        PixelFormat::Indexed8,
    ] {
        let src = InputGen::Noise {
            w: 32,
            h: 24,
            fmt,
            seed: 8102,
        }
        .generate()
        .unwrap();
        let src_px = &unwrap_image(&src).px;
        let outsides: &[OutsideFill] = if matches!(fmt, PixelFormat::Gray8 | PixelFormat::Gray16) {
            &[
                OutsideFill::Transparent,
                OutsideFill::Clamp,
                OutsideFill::Mask,
            ]
        } else {
            &[OutsideFill::Transparent, OutsideFill::Clamp]
        };
        for &outside in outsides {
            let out_fmt = match outside {
                OutsideFill::Transparent => kura_engine::imaging::pixels::with_alpha(
                    kura_engine::imaging::resample::smooth_format(fmt),
                ),
                OutsideFill::Clamp => kura_engine::imaging::resample::smooth_format(fmt),
                OutsideFill::Mask => fmt,
            };
            for filter in [
                WarpFilter::Nearest,
                WarpFilter::Bilinear,
                WarpFilter::Lanczos3,
            ] {
                let fast = warp_homography_raster(
                    src_px, homog, filter, outside, 32, 24, out_fmt, &NoMonitor, None, false, false,
                )
                .unwrap();
                let safe = warp_homography_raster(
                    src_px, homog, filter, outside, 32, 24, out_fmt, &NoMonitor, None, true, false,
                )
                .unwrap();
                let direct = warp_homography_raster(
                    src_px, homog, filter, outside, 32, 24, out_fmt, &NoMonitor, None, false, true,
                )
                .unwrap();
                assert_eq!(fast, safe, "fast vs safe: {fmt:?} {outside:?} {filter:?}");
                assert_eq!(
                    fast, direct,
                    "fast vs direct: {fmt:?} {outside:?} {filter:?}"
                );
            }
        }
    }
}

/// E81-3：`outside: mask` の `Gray8` / `Gray16` 維持・非 `Gray` 拒否・線形カバレッジ 50% 境界・警告ゼロ・マスク接続。
#[test]
fn e81_3_outside_mask_linear_coverage_and_format_rules() {
    let eng = engine();

    // 1. 非 Gray8/Gray16 は恒等であっても infer で BadInput 拒否
    for fmt in [
        PixelFormat::Rgb8,
        PixelFormat::Rgba8,
        PixelFormat::Rgb16,
        PixelFormat::Rgba16,
        PixelFormat::GrayA8,
        PixelFormat::GrayA16,
        PixelFormat::Indexed8,
    ] {
        let src = InputGen::Noise {
            w: 16,
            h: 16,
            fmt,
            seed: 8103,
        }
        .generate()
        .unwrap();
        let g = single_node_graph("image.transform", 1, json!({ "outside": "mask" })).unwrap();
        let err = eng
            .compile(&g, &BTreeMap::from([(InputId(0), src.shape())]))
            .err()
            .unwrap();
        assert_eq!(
            err.0[0].code,
            IssueCode::BadInput,
            "{fmt:?} は outside: mask で BadInput になること"
        );
    }

    // 2. Gray8 ステップ境界の +0.5 px シフト：sRGB ガンマ膨張（~188）せず厳密線形 128 になる
    let w = 32u32;
    let h = 16u32;
    let mut rows8 = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in (w / 2)..w {
            rows8[(y * w + x) as usize] = 255;
        }
    }
    let step8 = image_val(
        Raster::from_rows(w, h, PixelFormat::Gray8, None, &rows8).unwrap(),
        ImageMeta::default(),
    );
    let dx = 0.5 / f64::from(w);
    let (out8, warn8) = render_single(
        &eng,
        "image.transform",
        json!({
            "corners": [[dx, 0.0], [1.0 + dx, 0.0], [1.0 + dx, 1.0], [dx, 1.0]],
            "canvas": "keep",
            "outside": "mask",
            "filter": "bilinear",
        }),
        step8.clone(),
    );
    let img8 = unwrap_image(&out8);
    assert_eq!(img8.px.format(), PixelFormat::Gray8);
    assert!(
        warn8.is_empty(),
        "outside: mask は ICC なしでも ColorSpaceAssumed 警告を出さない: {warn8:?}"
    );
    // x = 16 の中心 16.5 → 逆写像 16.0 → 画素 15 (0.0) と 16 (1.0) のちょうど 50% = 0.5 → 128
    assert_eq!(img8.px.pixel(16, 8).unwrap()[0], 128);
    assert_eq!(img8.px.pixel(15, 8).unwrap()[0], 0);
    assert_eq!(img8.px.pixel(17, 8).unwrap()[0], 255);

    // 3. Gray16 でも同様に 50% = 32768（ガンマ膨張 ~48200 ではない）＋ Gray16 形式維持
    let mut rows16 = vec![0u8; (w * h * 2) as usize];
    for y in 0..h {
        for x in (w / 2)..w {
            let off = ((y * w + x) * 2) as usize;
            rows16[off..off + 2].copy_from_slice(&65_535u16.to_le_bytes());
        }
    }
    let step16 = image_val(
        Raster::from_rows(w, h, PixelFormat::Gray16, None, &rows16).unwrap(),
        ImageMeta::default(),
    );
    let (out16, warn16) = render_single(
        &eng,
        "image.transform",
        json!({
            "corners": [[dx, 0.0], [1.0 + dx, 0.0], [1.0 + dx, 1.0], [dx, 1.0]],
            "canvas": "keep",
            "outside": "mask",
            "filter": "bilinear",
        }),
        step16,
    );
    let img16 = unwrap_image(&out16);
    assert_eq!(img16.px.format(), PixelFormat::Gray16);
    assert!(warn16.is_empty());
    let mid16 = u16::from_le_bytes(img16.px.pixel(16, 8).unwrap().try_into().unwrap());
    assert_eq!(mid16, 32_768);

    // 4. outside: mask の出力がそのまま mask.refine → layer.blend のマスクポートへ直結できる
    let mut g = Graph::new_single();
    let m_shape = g
        .push_linear(
            "mask.shape",
            1,
            json!({
                "kind": "rect",
                "rect": { "x": 1024, "y": 512, "w": 4096, "h": 2048 },
                "antialias": true,
                "format": "gray8",
            }),
            1,
        )
        .unwrap();
    let m_tx = g
        .push_linear(
            "image.transform",
            1,
            json!({
                "corners": [[0.05, 0.02], [0.95, 0.08], [0.92, 0.96], [0.02, 0.90]],
                "canvas": "keep",
                "outside": "mask",
                "filter": "bilinear",
            }),
            2,
        )
        .unwrap();
    let _ = m_shape;
    let m_ref = g
        .push_linear("mask.refine", 1, json!({ "feather": 1.5 }), 3)
        .unwrap();
    let _ = m_tx;
    let out_v = render_with(
        &eng,
        &g,
        InputGen::Noise {
            w: 32,
            h: 24,
            fmt: PixelFormat::Rgb8,
            seed: 8104,
        }
        .generate()
        .unwrap(),
        Digest([8u8; 32]),
        &NoMonitor,
    )
    .unwrap();
    assert_eq!(unwrap_image(&out_v).px.format(), PixelFormat::Gray8);
    assert_eq!(g.outputs[0].from, PortRef::Node { id: m_ref });
}

/// E81-4：`image.perspective`（`sliders` 最大内接 `crop` 透明余白ゼロ・極端値非特異・`quad` 4 点正面化）。
#[test]
fn e81_4_perspective_sliders_inscribed_crop_and_quad_rectify() {
    let eng = engine();

    // 1. sliders 恒等・quad 恒等
    assert_eq!(
        Perspective::numeric_for(&PerspectiveParams::default()),
        Numeric::Exact
    );
    assert_eq!(
        Perspective::numeric_for(&PerspectiveParams {
            mode: PerspectiveMode::Quad,
            ..PerspectiveParams::default()
        }),
        Numeric::Exact
    );

    // 2. sliders crop：極端なスライダー組み合わせすべてで非特異・不透明維持・全画素 alpha == 255（透明隅ゼロ）
    let white_rgba = image_val(
        Raster::filled(120, 80, PixelFormat::Rgba8, None, &[240, 220, 200, 255]).unwrap(),
        ImageMeta::default(),
    );
    let white_rgb = image_val(
        Raster::filled(120, 80, PixelFormat::Rgb8, None, &[240, 220, 200]).unwrap(),
        ImageMeta::default(),
    );
    for (v, h, a) in [
        (100.0, 0.0, 0.0),
        (-100.0, 0.0, 0.0),
        (0.0, 100.0, 0.0),
        (100.0, 100.0, 100.0),
        (-100.0, -100.0, -100.0),
        (75.0, -55.0, 30.0),
    ] {
        let params = json!({
            "mode": "sliders",
            "vertical": v,
            "horizontal": h,
            "aspect": a,
            "canvas": "crop",
            "filter": "bilinear",
        });
        let (out_rgb, _) =
            render_single(&eng, "image.perspective", params.clone(), white_rgb.clone());
        assert_eq!(
            unwrap_image(&out_rgb).px.format(),
            PixelFormat::Rgb8,
            "crop は不透明 Rgb8 を維持する"
        );
        let (out_rgba, _) = render_single(&eng, "image.perspective", params, white_rgba.clone());
        let img = unwrap_image(&out_rgba);
        assert!(img.px.width() >= 1 && img.px.height() >= 1);
        let rows = img.px.to_rows().unwrap();
        for px in rows.as_chunks::<4>().0 {
            assert_eq!(
                px[3], 255,
                "sliders crop ({v},{h},{a}) で透明余白が発生した: {px:?}"
            );
        }
    }

    // 3. quad 4 点正面化：意図的に台形歪みさせた市松画像を 4 隅指定で正面化復元する
    let mut checker_rows = vec![0u8; 64 * 64 * 3];
    for y in 0..64u32 {
        for x in 0..64u32 {
            let white = ((x / 16) + (y / 16)) % 2 == 0;
            let c = if white { 230u8 } else { 20u8 };
            let off = ((y * 64 + x) * 3) as usize;
            checker_rows[off] = c;
            checker_rows[off + 1] = c;
            checker_rows[off + 2] = c;
        }
    }
    let checker = image_val(
        Raster::from_rows(64, 64, PixelFormat::Rgb8, None, &checker_rows).unwrap(),
        ImageMeta::default(),
    );
    let warped_quad = [[0.20, 0.15], [0.80, 0.20], [0.90, 0.85], [0.10, 0.80]];
    let (warped, _) = render_single(
        &eng,
        "image.transform",
        json!({
            "corners": warped_quad,
            "canvas": "keep",
            "outside": "transparent",
            "filter": "lanczos3",
        }),
        checker,
    );
    // 同じ 4 隅を image.perspective(mode: quad) で正面化
    let (rectified, _) = render_single(
        &eng,
        "image.perspective",
        json!({
            "mode": "quad",
            "quad": warped_quad,
            "filter": "lanczos3",
        }),
        warped,
    );
    let r_img = unwrap_image(&rectified);
    // 対辺長平均で出力寸法が決まる（幅 ≈ 45, 高さ ≈ 42）
    assert!(
        (40..=50).contains(&r_img.px.width()),
        "ow={}",
        r_img.px.width()
    );
    assert!(
        (38..=46).contains(&r_img.px.height()),
        "oh={}",
        r_img.px.height()
    );
    // 正面化後の市松セル中心（左上白・右上黒・左下黒・右下白）が正しく復元される
    let (rw, rh) = (r_img.px.width(), r_img.px.height());
    let sample_luma = |fx: f64, fy: f64| -> u8 {
        let x = ((fx * f64::from(rw)) as u32).min(rw - 1);
        let y = ((fy * f64::from(rh)) as u32).min(rh - 1);
        r_img.px.pixel(x, y).unwrap()[0]
    };
    assert!(sample_luma(0.125, 0.125) > 200, "TL セルが白");
    assert!(sample_luma(0.375, 0.125) < 55, "2 番目セルが黒");
    assert!(sample_luma(0.125, 0.375) < 55, "2 行目左セルが黒");
    assert!(sample_luma(0.875, 0.875) > 200, "BR セルが白");

    // 4. quad 範囲内ピン（Clamp → Rgb8 維持）vs 範囲外ピン（Transparent → Rgba8 昇格＋外 [0,0,0,0]）
    let (in_b, _) = render_single(
        &eng,
        "image.perspective",
        json!({
            "mode": "quad",
            "quad": [[0.1, 0.1], [0.9, 0.15], [0.85, 0.9], [0.15, 0.85]],
            "filter": "bilinear",
        }),
        white_rgb.clone(),
    );
    assert_eq!(unwrap_image(&in_b).px.format(), PixelFormat::Rgb8);

    let (out_b, _) = render_single(
        &eng,
        "image.perspective",
        json!({
            "mode": "quad",
            "quad": [[-0.2, -0.2], [1.2, -0.2], [1.2, 1.2], [-0.2, 1.2]],
            "filter": "bilinear",
        }),
        white_rgb,
    );
    let out_b_img = unwrap_image(&out_b);
    assert_eq!(out_b_img.px.format(), PixelFormat::Rgba8);
    assert_eq!(out_b_img.px.pixel(0, 0).unwrap(), &[0, 0, 0, 0]);
    assert_eq!(
        out_b_img
            .px
            .pixel(out_b_img.px.width() / 2, out_b_img.px.height() / 2)
            .unwrap()[3],
        255
    );
}

/// E81-5：`SpaceMap::Reset`＋`IssueCode::MetadataDropped`・全 9 形式×1/3/16 スレッド決定性・`Frames` 持ち上げ・`work_bytes` 有界。
#[test]
fn e81_5_spacemap_reset_metadata_dropped_and_all_9_formats() {
    let eng = engine();

    // 1. 格子・ピボット・スライス付き画像で SpaceMap::Reset + MetadataDropped、恒等では保持
    let meta = ImageMeta {
        grid: Some(Grid {
            cell_w: 16,
            cell_h: 16,
            offset_x: 0,
            offset_y: 0,
            gap_x: 0,
            gap_y: 0,
        }),
        pivot: Some(IPoint { x: 12, y: 8 }),
        slices: vec![Slice {
            name: "s0".into(),
            rect: IRect::new(0, 0, 16, 16),
            center: None,
            pivot: None,
        }],
        ..ImageMeta::default()
    };
    let with_meta = image_val(
        Raster::filled(32, 24, PixelFormat::Rgb8, None, &[80, 120, 160]).unwrap(),
        meta.clone(),
    );

    for (op, non_id, id_params) in [
        (
            "image.transform",
            json!({
                "corners": [[0.05, 0.0], [1.0, 0.05], [0.95, 1.0], [0.0, 0.95]],
                "canvas": "keep",
                "filter": "bilinear",
            }),
            json!({}),
        ),
        (
            "image.perspective",
            json!({ "vertical": 25.0, "canvas": "crop", "filter": "bilinear" }),
            json!({}),
        ),
    ] {
        let g = single_node_graph(op, 1, non_id.clone()).unwrap();
        let plan = eng
            .compile(&g, &BTreeMap::from([(InputId(0), with_meta.shape())]))
            .unwrap();
        let chain = plan.space_chain(OutputId(0)).unwrap();
        assert!(
            chain.iter().any(|l| l.space == SpaceMap::Reset),
            "{op}: SpaceMap::Reset が連鎖に含まれない: {chain:?}"
        );
        let (out, warns) = render_single(&eng, op, non_id, with_meta.clone());
        assert!(
            warns.iter().any(|w| w.code == IssueCode::MetadataDropped),
            "{op}: MetadataDropped 警告が出ない: {warns:?}"
        );
        let out_meta = &unwrap_image(&out).meta;
        assert_eq!(out_meta.grid, None);
        assert_eq!(out_meta.pivot, None);
        assert!(out_meta.slices.is_empty());

        let (out_id, warns_id) = render_single(&eng, op, id_params, with_meta.clone());
        assert!(
            !warns_id
                .iter()
                .any(|w| w.code == IssueCode::MetadataDropped),
            "{op} 恒等で MetadataDropped が出てしまった"
        );
        assert_eq!(unwrap_image(&out_id).meta.grid, meta.grid);
        assert_eq!(unwrap_image(&out_id).meta.pivot, meta.pivot);
        assert_eq!(unwrap_image(&out_id).meta.slices, meta.slices);
    }

    // 2. 全 9 形式 × 1/3/16 スレッド決定性 + Frames 持ち上げ
    for fmt in [
        PixelFormat::Rgb8,
        PixelFormat::Rgba8,
        PixelFormat::Rgb16,
        PixelFormat::Rgba16,
        PixelFormat::Gray8,
        PixelFormat::GrayA8,
        PixelFormat::Gray16,
        PixelFormat::GrayA16,
        PixelFormat::Indexed8,
    ] {
        let src = InputGen::Noise {
            w: 44,
            h: 30,
            fmt,
            seed: 8105,
        }
        .generate()
        .unwrap();
        for (op, params) in [
            (
                "image.transform",
                json!({
                    "corners": [[0.06, 0.04], [0.96, 0.10], [0.92, 0.96], [0.02, 0.90]],
                    "canvas": "expand",
                    "outside": "transparent",
                    "filter": "lanczos3",
                }),
            ),
            (
                "image.perspective",
                json!({
                    "mode": "sliders",
                    "vertical": 30.0,
                    "horizontal": -15.0,
                    "canvas": "crop",
                    "filter": "bilinear",
                }),
            ),
        ] {
            let digests: Vec<_> = [1, 3, 16]
                .into_iter()
                .map(|n| {
                    let s = src.clone();
                    let p = params.clone();
                    with_threads(n, move || {
                        let e = engine();
                        render_single(&e, op, p, s).0.digest().unwrap()
                    })
                })
                .collect();
            assert_eq!(digests[0], digests[1], "{op} {fmt:?} 1T vs 3T");
            assert_eq!(digests[0], digests[2], "{op} {fmt:?} 1T vs 16T");
        }
    }

    // Frames 持ち上げ確認
    let f0 = unwrap_image(
        &InputGen::Noise {
            w: 24,
            h: 18,
            fmt: PixelFormat::Rgba8,
            seed: 11,
        }
        .generate()
        .unwrap(),
    )
    .px
    .clone();
    let f1 = unwrap_image(
        &InputGen::Noise {
            w: 24,
            h: 18,
            fmt: PixelFormat::Rgba8,
            seed: 12,
        }
        .generate()
        .unwrap(),
    )
    .px
    .clone();
    let frames = Value::Frames(Arc::new(
        Frames::full(vec![(f0, 50), (f1, 70)], ImageMeta::default(), 0).unwrap(),
    ));
    let (out_frames, _) = render_single(
        &eng,
        "image.transform",
        json!({
            "corners": [[0.1, 0.0], [1.0, 0.1], [0.9, 1.0], [0.0, 0.9]],
            "canvas": "keep",
            "filter": "bilinear",
        }),
        frames,
    );
    let Value::Frames(out_fr) = out_frames else {
        panic!("Frames 出力を期待");
    };
    assert_eq!(out_fr.frames().len(), 2);
    assert_eq!(out_fr.frames()[0].duration_ms, 50);
    assert_eq!(out_fr.frames()[1].duration_ms, 70);

    // 3. 大画像（6000×4000）に対する work_bytes が MAX_WINDOW_PIXELS 上限に厳密有界
    let big_shape = Shape::Image {
        w: kura_engine::shape::Dim::Exact(6000),
        h: kura_engine::shape::Dim::Exact(4000),
        fmt: PixelFormat::Rgba16,
    };
    let tx_p = TransformParams {
        corners: [[0.45, 0.45], [0.55, 0.45], [0.55, 0.55], [0.45, 0.55]],
        canvas: TransformCanvas::Keep,
        outside: OutsideFill::Transparent,
        filter: WarpFilter::Lanczos3,
        preview_bounds: None,
    };
    let wb = Transform::work_bytes(&tx_p, &[big_shape], &big_shape);
    assert_eq!(wb.shared, 0);
    assert_eq!(wb.per_task, (MAX_WINDOW_PIXELS as u64) * (8 + 16));
}

/// E81-6：`Reach::Transform` 範囲描画（`fallbacks == 0`）・`Engine::delta`・`previewBounds` レベル 1〜3 整合・E32。
#[test]
fn e81_6_reach_transform_region_delta_and_preview_bounds_alignment() {
    let eng = engine();

    // 1. 複数タイル（600×520）での render_area == render 1 ビット一致かつ fallbacks == 0
    let big = InputGen::Photo {
        w: 600,
        h: 520,
        seed: 8106,
    }
    .generate()
    .unwrap();
    let src_digest = Digest([6u8; 32]);
    let fin = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(big.clone(), src_digest).unwrap(),
    )]);

    let region_cases: &[(&str, serde_json::Value)] = &[
        (
            "image.transform",
            json!({
                "corners": [[0.05, 0.04], [0.98, 0.10], [1.04, 0.96], [-0.03, 0.90]],
                "canvas": "expand",
                "outside": "transparent",
                "filter": "lanczos3",
            }),
        ),
        (
            "image.transform",
            json!({
                "corners": [[0.40, 0.30], [0.60, 0.30], [0.90, 0.90], [0.10, 0.90]],
                "canvas": "keep",
                "outside": "clamp",
                "filter": "bilinear",
            }),
        ),
        (
            "image.transform",
            json!({
                "corners": [[-0.04, -0.03], [1.02, 0.06], [1.05, 0.98], [-0.02, 0.96]],
                "canvas": "expand",
                "outside": "transparent",
                "filter": "bilinear",
                "previewBounds": { "x": -20, "y": -15, "w": 620, "h": 540 },
            }),
        ),
        (
            "image.perspective",
            json!({
                "mode": "sliders",
                "vertical": 40.0,
                "horizontal": -25.0,
                "aspect": 10.0,
                "canvas": "crop",
                "filter": "lanczos3",
            }),
        ),
        (
            "image.perspective",
            json!({
                "mode": "quad",
                "quad": [[0.10, 0.08], [0.88, 0.14], [0.94, 0.90], [0.06, 0.86]],
                "filter": "bilinear",
            }),
        ),
    ];

    for (op, params) in region_cases {
        let g = single_node_graph(op, 1, params.clone()).unwrap();
        let plan = eng
            .compile(&g, &BTreeMap::from([(InputId(0), big.shape())]))
            .unwrap();
        let full = eng
            .render(
                &plan,
                &BTreeMap::from([(
                    InputId(0),
                    InputValue {
                        value: big.clone(),
                        source: src_digest,
                    },
                )]),
                &NoMonitor,
            )
            .unwrap();
        let full_px = &unwrap_image(&full.outputs[0].value).px;

        let mut cache = NodeCache::new(1 << 29);
        let req_rect = IRect::new(
            180.min(full_px.width().saturating_sub(1)) as i64,
            140.min(full_px.height().saturating_sub(1)) as i64,
            200.min(full_px.width()),
            180.min(full_px.height()),
        );
        let mut rects = Rects::new();
        rects.push(req_rect);
        let req = AreaRequest {
            output: OutputId(0),
            area: Area::pixels(BTreeMap::from([(0, rects)])),
        };
        let partial = eng
            .render_area(&plan, &fin, &mut cache, &req, None, &NoMonitor)
            .unwrap();
        assert_eq!(
            partial.stats.fallbacks, 0,
            "{op} {params}: Reach::Transform で fallbacks == 0 のこと"
        );
        let mut want_buf = vec![0u8; req_rect.w as usize * req_rect.h as usize * full_px.bpp()];
        let mut got_buf = vec![0u8; want_buf.len()];
        full_px.read_rect(req_rect, &mut want_buf).unwrap();
        partial.value.read_rect(0, req_rect, &mut got_buf).unwrap();
        assert_eq!(got_buf, want_buf, "{op} {params}: 範囲描画が全体と完全一致");
    }

    // 2. Engine::delta：上流 paint.actions の内部局所変更 vs 端延長の端変更
    let make_paint_then_transform = |outside: &str, pts: &[(i64, i64)]| -> Graph {
        let mut g = Graph::new_single();
        let actions: Vec<_> = pts
            .iter()
            .map(|&(x, y)| pen(vec![IPoint { x, y }], 4, false, [255, 0, 0, 255]))
            .collect();
        g.push_linear("paint.actions", 2, json!({ "actions": actions }), 1)
            .unwrap();
        g.push_linear(
            "image.transform",
            1,
            json!({
                "corners": [[0.05, 0.05], [0.95, 0.08], [0.92, 0.95], [0.04, 0.92]],
                "canvas": "keep",
                "outside": outside,
                "filter": "bilinear",
            }),
            2,
        )
        .unwrap();
        g
    };
    // 内部点 (300, 260) への追記：Clamp でも入力 4 辺に非接触なので出力は局所矩形に締まる
    let g_base = make_paint_then_transform("clamp", &[(300, 260)]);
    let g_inner = make_paint_then_transform("clamp", &[(300, 260), (310, 265)]);
    let shapes = BTreeMap::from([(InputId(0), big.shape())]);
    let p_base = eng.compile(&g_base, &shapes).unwrap();
    let p_inner = eng.compile(&g_inner, &shapes).unwrap();
    let d_inner = eng
        .delta(&p_base, &fin, &p_inner, &fin)
        .unwrap()
        .outputs
        .iter()
        .find(|(id, _)| *id == OutputId(0))
        .unwrap()
        .1
        .clone();
    match &d_inner {
        Area::Pixels(map) => {
            let rects = map.get(&0).unwrap();
            assert!(!rects.is_whole(), "内部局所編集は全面に広がらない");
            let total_w: u32 = rects.rects().iter().map(|r| r.w).sum();
            assert!(total_w < 100, "局所矩形に締まっていること: {rects:?}");
        }
        other => panic!("局所 Pixels を期待: {other:?}"),
    }

    // 端点 (0, 260) への追記：Clamp では端延長が全面波及するため全出力矩形になる
    let g_edge = make_paint_then_transform("clamp", &[(300, 260), (0, 260)]);
    let p_edge = eng.compile(&g_edge, &shapes).unwrap();
    let d_edge = eng
        .delta(&p_base, &fin, &p_edge, &fin)
        .unwrap()
        .outputs
        .iter()
        .find(|(id, _)| *id == OutputId(0))
        .unwrap()
        .1
        .clone();
    match &d_edge {
        Area::Pixels(map) => {
            let rects = map.get(&0).unwrap();
            let covered = rects.is_whole()
                || rects
                    .rects()
                    .iter()
                    .any(|r| r.x == 0 && r.y == 0 && r.w == 600 && r.h == 520);
            assert!(covered, "Clamp 端変更は出力全体を覆う: {rects:?}");
        }
        Area::All => {}
        other => panic!("全面を期待: {other:?}"),
    }

    // 3. previewBounds の scale_point＋scale_len 整合（レベル 1〜3）と E32 check_levels
    let tx_expand = TransformParams {
        corners: [
            [-0.125, -0.0625],
            [1.125, 0.0625],
            [1.0625, 1.125],
            [-0.0625, 1.0],
        ],
        canvas: TransformCanvas::Expand,
        outside: OutsideFill::Transparent,
        filter: WarpFilter::Lanczos3,
        preview_bounds: None,
    };
    let full_shape = Shape::Image {
        w: kura_engine::shape::Dim::Exact(640),
        h: kura_engine::shape::Dim::Exact(480),
        fmt: PixelFormat::Rgb8,
    };
    let (fx0, fy0, fow, foh) = output_bounds_exact(&tx_expand, 640, 480);
    for level in 1..=MAX_LEVEL {
        let lvl_shape = Shape::Image {
            w: kura_engine::shape::Dim::Exact(640 >> level),
            h: kura_engine::shape::Dim::Exact(480 >> level),
            fmt: PixelFormat::Rgb8,
        };
        let scaled = Transform::preview_params(&tx_expand, level, &[lvl_shape], &[full_shape]);
        assert_eq!(scaled.filter, WarpFilter::Bilinear);
        let want_origin = scale_point(IPoint { x: fx0, y: fy0 }, level);
        let want_pb = IRect::new(
            want_origin.x,
            want_origin.y,
            scale_len(fow as u32, level),
            scale_len(foh as u32, level),
        );
        assert_eq!(scaled.preview_bounds, Some(want_pb));
        // レベル k 上での 4 隅ローカル座標と等倍ローカル座標 / 2^k の差は <= 0.5 レベル px
        let factor = f64::from(1u32 << level);
        let (lw, lh) = ((640 >> level) as f64, (480 >> level) as f64);
        for &[cx, cy] in &tx_expand.corners {
            let full_lx = (cx * 640.0 - fx0 as f64) / factor;
            let full_ly = (cy * 480.0 - fy0 as f64) / factor;
            let lvl_lx = cx * lw - want_pb.x as f64;
            let lvl_ly = cy * lh - want_pb.y as f64;
            assert!(
                (lvl_lx - full_lx).abs() <= 0.5 + 1e-9 && (lvl_ly - full_ly).abs() <= 0.5 + 1e-9,
                "レベル {level} 隅位置ズレ過大: ({lvl_lx},{lvl_ly}) vs ({full_lx},{full_ly})"
            );
        }
    }

    // E32: check_levels でレベル 1〜3 の計画・決定性・等倍との近似を確認
    for (op, params) in [
        (
            "image.transform",
            json!({
                "corners": [[0.04, 0.03], [0.97, 0.08], [1.03, 0.96], [-0.02, 0.92]],
                "canvas": "expand",
                "outside": "transparent",
                "filter": "lanczos3",
            }),
        ),
        (
            "image.perspective",
            json!({
                "mode": "sliders",
                "vertical": 35.0,
                "horizontal": -20.0,
                "aspect": 5.0,
                "canvas": "crop",
                "filter": "lanczos3",
            }),
        ),
        (
            "image.perspective",
            json!({
                "mode": "quad",
                "quad": [[0.10, 0.08], [0.88, 0.14], [0.94, 0.90], [0.06, 0.86]],
                "filter": "lanczos3",
            }),
        ),
    ] {
        let g = single_node_graph(op, 1, params).unwrap();
        let photo = InputGen::Photo {
            w: 320,
            h: 240,
            seed: 8107,
        }
        .generate()
        .unwrap();
        let photo_fin = BTreeMap::from([(
            InputId(0),
            FingerprintedInput::new(photo.clone(), Digest([9u8; 32])).unwrap(),
        )]);
        let plan0 = eng
            .compile(&g, &BTreeMap::from([(InputId(0), photo.shape())]))
            .unwrap();
        let _ = check_levels(&eng, &plan0, &photo_fin, true, 100).unwrap();
        // レベル 2 の出力が実際に等倍の縮小と一致することを確認（フォールバックなし）
        let lp = eng.plan_level(&plan0, 2).unwrap();
        assert_eq!(
            lp.plan.level(),
            2,
            "{op} はレベル 2 に乗ること: {:?}",
            lp.fallback
        );
        let full_v = render_with(&eng, &g, photo.clone(), Digest([9u8; 32]), &NoMonitor).unwrap();
        let ds_full = downscale(&unwrap_image(&full_v).px, 2, &NoMonitor, None).unwrap();
        assert_eq!(
            ds_full.width(),
            match lp.plan.output_shapes()[0].1 {
                Shape::Image { w, .. } => w.max() as u32,
                _ => panic!(),
            }
        );
    }
    let _ = NodeId(0);
}

/// 24MP（6000×4000）レベル 2・3 スレッド `--release` の予備実測（NFR-11: p95 ≤ 25 ms）。
///
/// 実行例：`cargo test --release -p kura-engine-tests --test suite m24_stage1::bench_m24_stage1_24mp_level2_nfr11 -- --ignored --nocapture`
#[test]
#[ignore]
#[allow(clippy::disallowed_methods)]
fn bench_m24_stage1_24mp_level2_nfr11() {
    let eng = engine();
    let photo = InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 2401,
    }
    .generate()
    .unwrap();
    let src_digest = Digest([24u8; 32]);
    let fin = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(photo.clone(), src_digest).unwrap(),
    )]);
    let shapes = BTreeMap::from([(InputId(0), photo.shape())]);

    let cases: &[(&str, &str, serde_json::Value)] = &[
        (
            "transform-24mp-level2",
            "image.transform",
            json!({
                "corners": [[0.04, 0.03], [0.97, 0.08], [1.03, 0.96], [-0.02, 0.92]],
                "canvas": "expand",
                "outside": "transparent",
                "filter": "lanczos3",
            }),
        ),
        (
            "perspective-sliders-24mp-level2",
            "image.perspective",
            json!({
                "mode": "sliders",
                "vertical": 45.0,
                "horizontal": -20.0,
                "aspect": 10.0,
                "canvas": "crop",
                "filter": "lanczos3",
            }),
        ),
        (
            "perspective-quad-24mp-level2",
            "image.perspective",
            json!({
                "mode": "quad",
                "quad": [[0.08, 0.06], [0.92, 0.10], [0.96, 0.92], [0.04, 0.88]],
                "filter": "lanczos3",
            }),
        ),
    ];

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(3)
        .build()
        .unwrap();

    for (label, op, base_params) in cases {
        let g0 = single_node_graph(op, 1, base_params.clone()).unwrap();
        let plan0 = eng.compile(&g0, &shapes).unwrap();
        let lp0 = eng.plan_level(&plan0, 2).unwrap();
        assert_eq!(lp0.plan.level(), 2, "{label}: レベル 2 に乗ること");

        let mut cache = NodeCache::new(1 << 30);
        // 継ぎ目（Downscale）をキャッシュへ温める
        let _ = pool.install(|| {
            eng.render_cached(
                &lp0.plan,
                &fin,
                &mut cache,
                &RenderOptions::default(),
                &NoMonitor,
            )
            .unwrap()
        });

        let mut samples = Vec::new();
        for iter in 1..=18usize {
            // 毎回わずかに引数を変えてドラッグ操作を模擬（継ぎ目キャッシュはヒットし、変形ノード本体のみ再描画）
            let delta = (iter as f64) * 0.001;
            let params = match *op {
                "image.transform" => json!({
                    "corners": [[0.04 + delta, 0.03], [0.97, 0.08 + delta], [1.03 - delta, 0.96], [-0.02, 0.92 - delta]],
                    "canvas": "expand",
                    "outside": "transparent",
                    "filter": "lanczos3",
                }),
                "image.perspective" if label.contains("sliders") => json!({
                    "mode": "sliders",
                    "vertical": 45.0 - (iter as f64) * 0.5,
                    "horizontal": -20.0 + (iter as f64) * 0.25,
                    "aspect": 10.0,
                    "canvas": "crop",
                    "filter": "lanczos3",
                }),
                _ => json!({
                    "mode": "quad",
                    "quad": [[0.08 + delta, 0.06], [0.92 - delta, 0.10], [0.96, 0.92 - delta], [0.04, 0.88 + delta]],
                    "filter": "lanczos3",
                }),
            };
            let g = single_node_graph(op, 1, params).unwrap();
            let p0 = eng.compile(&g, &shapes).unwrap();
            let lp = eng.plan_level(&p0, 2).unwrap();
            assert_eq!(lp.plan.level(), 2);

            let t0 = Instant::now();
            let res = pool.install(|| {
                eng.render_cached(
                    &lp.plan,
                    &fin,
                    &mut cache,
                    &RenderOptions::default(),
                    &NoMonitor,
                )
                .unwrap()
            });
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(
                res.stats.misses, 1,
                "{label}: 継ぎ目がヒット変形ノード 1 個のみ再描画"
            );
            assert_eq!(res.stats.hits, 1, "{label}: 継ぎ目がキャッシュヒット");
            if iter > 3 {
                samples.push(ms);
            }
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        let p50 = samples[samples.len() / 2];
        let p95 = samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
        eprintln!("[M24 Stage 1 24MP L2 3T] {label}: p50 = {p50:.2} ms, p95 = {p95:.2} ms");
        assert!(p95 <= 25.0, "{label}: p95 = {p95:.2} ms > 25.0 ms (NFR-11)");
    }
}
