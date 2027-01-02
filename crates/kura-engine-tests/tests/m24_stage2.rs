//! M24 段 2（E82）：制御格子ワープ `image.warp` v1 の受け入れテスト（docs/editing.md §24.3・§17 E82）。
//!
//! - E82-1: 制御点の完全補間・`1×1`〜`8×8`（非正方含む）・恒等（`SpaceMap::Identity`/`Numeric::Exact`/タイル共有）・
//!   引数検証（範囲外・個数不一致・`NaN`/`Inf`・`previewLevel > 3`・不正 `previewBounds`）・5 プリセット純粋生成
//! - E82-2: Catmull-Rom 1/8 オーバーシュートの双 3 次 Bézier 16 制御点凸包完全包含・`canvas: expand` 出力矩形・
//!   オーバーシュート端に対する `Reach::Warp` `render_area`（`fallbacks == 0`）
//! - E82-3: 自己交差折り畳みワープの決定的 z-order（昇順最後優先・1/3/16 スレッド 1 ビット一致）・
//!   特異ヤコビアン退化パッチの NaN/panic ゼロ・Newton ステップ棄却＆クランプ安全
//! - E82-4: `outside: mask`（`Gray8`/`Gray16` 形式維持・非 Gray 7 形式の `BadInput` 拒否・線形 50% カバレッジ補間
//!   `128`/`32768`・`ColorSpaceAssumed` 警告ゼロ・`mask.refine` 直結）
//! - E82-5: `SpaceMap::Reset` と `MetadataDropped` 警告（恒等時の `grid`/`pivot`/`slices` 維持対比）・
//!   全 9 形式 × 1/3/16 スレッド決定性（E1）・`Frames` 持ち上げ・`work_bytes` 有界確認
//! - E82-6: `Reach::Warp` 複数タイル `render_area == render`（`fallbacks == 0`）・`Engine::delta` 局所化と
//!   `clamp_edge` 辺接触フォールバック・`Preview::Scaled`（`previewBounds`/`previewLevel`・`check_levels` E32）
//! - `bench_m24_stage2_24mp_level2_nfr11`（`#[ignore]`）：24MP（6000×4000）レベル 2・3 スレッド `--release` で
//!   `3×3` 格子・`8×8` 格子の双方が `p95 ≤ 25 ms` を達成する実測検証

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use kura_engine::doc::{Graph, InputId, NodeId, OutputId};
use kura_engine::geom::{IPoint, IRect};
use kura_engine::imaging::warp::{OutsideFill, TransformCanvas, WarpFilter};
use kura_engine::mapping::SpaceMap;
use kura_engine::op::{InferCx, Numeric, Op};
use kura_engine::ops::image::warp::{
    WARP_COORD_MAX, WARP_COORD_MIN, Warp, WarpParams, WarpPreset, output_bounds_exact,
    uniform_warp_grid, warp_preset_grid,
};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::preview::{MAX_LEVEL, Preview, scale_len, scale_point};
use kura_engine::render::region::{Area, Reach};
use kura_engine::render::{Engine, InputValue};
use kura_engine::shape::{Dim, Shape};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Frames, Grid, Image, ImageMeta, PixelFormat, Raster, Slice};
use kura_engine::{Digest, IssueCode, Limits, NoMonitor, Value};
use kura_test_support::testing::bench::pen;
use kura_test_support::testing::preview::check_levels;
use kura_test_support::testing::region::check_region;
use kura_test_support::testing::single_node_graph;
use serde_json::json;

fn engine() -> Engine {
    Engine::new().unwrap()
}

fn pool(n: usize) -> rayon::ThreadPool {
    rayon::ThreadPoolBuilder::new()
        .num_threads(n)
        .build()
        .unwrap()
}

fn render_single(
    eng: &Engine,
    params: serde_json::Value,
    input: Value,
) -> (Value, Vec<kura_engine::Issue>) {
    let g = single_node_graph("image.warp", 1, params).unwrap();
    let shapes = BTreeMap::from([(InputId(0), input.shape())]);
    let plan = eng.compile(&g, &shapes).unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: input,
            source: Digest([77; 32]),
        },
    )]);
    let mut out = eng.render(&plan, &inputs, &NoMonitor).unwrap();
    (out.outputs.swap_remove(0).value, out.warnings)
}

fn render_single_in_pool(
    eng: &Engine,
    params: serde_json::Value,
    input: Value,
    threads: usize,
) -> Value {
    let g = single_node_graph("image.warp", 1, params).unwrap();
    let shapes = BTreeMap::from([(InputId(0), input.shape())]);
    let plan = eng.compile(&g, &shapes).unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: input,
            source: Digest([77; 32]),
        },
    )]);
    let p = pool(threads);
    p.install(|| {
        eng.render(&plan, &inputs, &NoMonitor)
            .unwrap()
            .outputs
            .swap_remove(0)
            .value
    })
}

fn single_image(w: u32, h: u32, fmt: PixelFormat, fill: &[u8]) -> Value {
    let px = Raster::from_tile_fn(w, h, fmt, None, &NoMonitor, |t, out| {
        for chunk in out.chunks_exact_mut(fill.len()) {
            chunk.copy_from_slice(fill);
        }
        let _ = t;
        Ok(())
    })
    .unwrap();
    Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }))
}

fn compile_err(eng: &Engine, params: serde_json::Value, shape: Shape) -> Vec<IssueCode> {
    let g = single_node_graph("image.warp", 1, params).unwrap();
    let shapes = BTreeMap::from([(InputId(0), shape)]);
    match eng.compile(&g, &shapes) {
        Err(issues) => issues.0.into_iter().map(|i| i.code).collect(),
        Ok(_) => panic!("compile 失敗を期待したが成功した"),
    }
}

/// E82-1：恒等・`1×1`〜`8×8` 非正方格子・引数検証・5 プリセット純粋生成。
#[test]
fn e82_1_identity_grids_validation_and_presets() {
    let eng = engine();
    let src = InputGen::Noise {
        w: 64,
        h: 48,
        fmt: PixelFormat::Rgb8,
        seed: 8201,
    }
    .generate()
    .unwrap();
    let rgb_shape = src.shape();

    // 1. 恒等（既定 3×3 均一格子）：SpaceMap::Identity・Numeric::Exact・タイル共有・警告ゼロ
    let g_id = single_node_graph("image.warp", 1, json!({})).unwrap();
    let plan_id = eng
        .compile(&g_id, &BTreeMap::from([(InputId(0), rgb_shape)]))
        .unwrap();
    assert_eq!(
        plan_id.node_inferred(NodeId(1)).unwrap().space,
        SpaceMap::Identity
    );
    assert_eq!(Warp::numeric_for(&WarpParams::default()), Numeric::Exact);
    assert_eq!(
        Warp::reach(&WarpParams::default(), std::slice::from_ref(&rgb_shape)),
        Reach::Same
    );
    let (out_id, warn_id) = render_single(&eng, json!({}), src.clone());
    assert!(warn_id.is_empty(), "恒等ワープは警告ゼロ: {warn_id:?}");
    assert_eq!(out_id, src);

    // 2. 非正方含む 1×1, 1×8, 8×1, 5×3, 8×8 格子すべてが恒等＆非恒等で正常動作
    for (cols, rows) in [(1u8, 1u8), (1, 8), (8, 1), (5, 3), (8, 8)] {
        let uni = uniform_warp_grid(cols, rows);
        let p_uni = json!({ "cols": cols, "rows": rows, "points": uni });
        let (o_uni, w_uni) = render_single(&eng, p_uni, src.clone());
        assert_eq!(o_uni, src, "{cols}x{rows} 均一格子は恒等");
        assert!(w_uni.is_empty());

        let pts = warp_preset_grid(WarpPreset::Wave, cols, rows, 0.45);
        let p_wave = json!({
            "cols": cols,
            "rows": rows,
            "points": pts,
            "canvas": "expand",
            "filter": "bilinear",
        });
        let (o_wave, _) = render_single(&eng, p_wave, src.clone());
        let Value::Image(img) = o_wave else {
            panic!();
        };
        assert_eq!(img.px.format(), PixelFormat::Rgba8);
        assert!(img.px.width() >= 64 && img.px.height() >= 48);
    }

    // 3. 制御点補間：均一格子の中央点を (+0.1, +0.1) へ動かした位置に元の中心色が正確に写る
    let mark = Value::Image(Arc::new(Image {
        px: Raster::from_tile_fn(40, 40, PixelFormat::Rgba8, None, &NoMonitor, |t, out| {
            for ly in 0..t.h as usize {
                let gy = t.y as usize + ly;
                for lx in 0..t.w as usize {
                    let gx = t.x as usize + lx;
                    let off = (ly * t.w as usize + lx) * 4;
                    let is_center = (18..=21).contains(&gx) && (18..=21).contains(&gy);
                    if is_center {
                        out[off..off + 4].copy_from_slice(&[250, 10, 20, 255]);
                    } else {
                        out[off..off + 4].copy_from_slice(&[10, 20, 240, 255]);
                    }
                }
            }
            Ok(())
        })
        .unwrap(),
        meta: ImageMeta::default(),
    }));
    let mut pts_2x2 = uniform_warp_grid(2, 2);
    // (i=1, j=1) はインデックス 4。元の (0.5, 0.5) = (20, 20) を (0.65, 0.60) = (26, 24) へ移動
    pts_2x2[4] = [0.65, 0.60];
    let (moved, _) = render_single(
        &eng,
        json!({
            "cols": 2,
            "rows": 2,
            "points": pts_2x2,
            "canvas": "keep",
            "outside": "transparent",
            "filter": "nearest",
        }),
        mark,
    );
    let Value::Image(moved_img) = moved else {
        panic!();
    };
    let px_at_target = moved_img.px.pixel(26, 24).unwrap();
    assert_eq!(
        px_at_target,
        &[250, 10, 20, 255],
        "制御点移動先 (26,24) に元中心色が正確に写る"
    );

    // 4. バリデーション拒否一覧
    for bad in [
        json!({ "cols": 0, "rows": 3, "points": uniform_warp_grid(3, 3) }),
        json!({ "cols": 9, "rows": 3, "points": uniform_warp_grid(3, 3) }),
        json!({ "cols": 3, "rows": 0, "points": uniform_warp_grid(3, 3) }),
        json!({ "cols": 3, "rows": 9, "points": uniform_warp_grid(3, 3) }),
        json!({ "cols": 3, "rows": 3, "points": uniform_warp_grid(2, 2) }),
        json!({ "cols": 1, "rows": 1, "points": [[-4.1, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]] }),
        json!({ "cols": 1, "rows": 1, "points": [[0.0, 0.0], [5.1, 0.0], [0.0, 1.0], [1.0, 1.0]] }),
        json!({ "cols": 1, "rows": 1, "points": uniform_warp_grid(1, 1), "previewLevel": 4 }),
        json!({ "cols": 1, "rows": 1, "points": uniform_warp_grid(1, 1), "previewBounds": { "x": 0, "y": 0, "w": 0, "h": 10 } }),
    ] {
        let codes = compile_err(&eng, bad.clone(), rgb_shape);
        assert!(
            codes
                .iter()
                .any(|c| matches!(c, IssueCode::OutOfRange | IssueCode::BadParams)),
            "不正引数 {bad} の拒否コード: {codes:?}"
        );
    }
    // NaN / Inf は直接 Op::infer でも OutOfRange
    let cx = InferCx {
        limits: eng.limits(),
    };
    let mut nan_p = WarpParams::default();
    nan_p.points[0] = [f64::NAN, 0.0];
    assert!(
        Warp::infer(&nan_p, std::slice::from_ref(&rgb_shape), &cx)
            .unwrap_err()
            .0
            .iter()
            .any(|i| i.code == IssueCode::OutOfRange)
    );
    let mut inf_p = WarpParams::default();
    inf_p.points[1] = [0.0, f64::INFINITY];
    assert!(
        Warp::infer(&inf_p, std::slice::from_ref(&rgb_shape), &cx)
            .unwrap_err()
            .0
            .iter()
            .any(|i| i.code == IssueCode::OutOfRange)
    );

    // 5. 全 5 プリセットの純粋生成検証
    for preset in [
        WarpPreset::Arch,
        WarpPreset::Flag,
        WarpPreset::Bulge,
        WarpPreset::Fisheye,
        WarpPreset::Wave,
    ] {
        assert_eq!(
            warp_preset_grid(preset, 3, 3, 0.0),
            uniform_warp_grid(3, 3),
            "{preset:?} bend=0"
        );
        for bend in [-1.0, 0.5, 1.0] {
            let g = warp_preset_grid(preset, 3, 3, bend);
            assert_eq!(g.len(), 16);
            assert!(
                g.iter()
                    .all(|&[x, y]| (WARP_COORD_MIN..=WARP_COORD_MAX).contains(&x)
                        && (WARP_COORD_MIN..=WARP_COORD_MAX).contains(&y))
            );
        }
    }
}

/// E82-2：Catmull-Rom 1/8 オーバーシュートの Bézier 凸包包含と `canvas: expand`・`Reach::Warp`（`fallbacks == 0`）。
#[test]
fn e82_2_catmull_rom_overshoot_contained_by_bezier_hull_and_reach() {
    let eng = engine();
    let src = single_image(120, 80, PixelFormat::Rgba8, &[200, 120, 40, 255]);
    // 上端 4 点：[0, 0.5], [1/3, 0.0], [2/3, 0.0], [1, 0.5]
    // 制御点だけの min_y は 0.0 だが、中央セル上辺は 1/8 * (-0.5) = -0.0625 (-5.0 px) へオーバーシュートする
    let mut pts = uniform_warp_grid(3, 3);
    pts[0][1] = 0.5;
    pts[1][1] = 0.0;
    pts[2][1] = 0.0;
    pts[3][1] = 0.5;
    let p = WarpParams {
        cols: 3,
        rows: 3,
        points: pts.clone(),
        canvas: TransformCanvas::Expand,
        outside: OutsideFill::Transparent,
        filter: WarpFilter::Lanczos3,
        preview_bounds: None,
        preview_level: 0,
    };
    let (x0, y0, ow, oh) = output_bounds_exact(&p, 120, 80);
    // 制御点最小は y=0 だが Bézier 制御点は -0.5/6 * 80 = -6.667 -> floor = -7
    assert!(
        y0 <= -6,
        "Catmull-Rom 1/8 オーバーシュートを Bézier 凸包が負方向へ包含するはず: x0={x0}, y0={y0}, ow={ow}, oh={oh}"
    );
    let params = json!({
        "cols": 3,
        "rows": 3,
        "points": pts,
        "canvas": "expand",
        "outside": "transparent",
        "filter": "lanczos3",
    });
    let g = single_node_graph("image.warp", 1, params).unwrap();
    let plan = eng
        .compile(&g, &BTreeMap::from([(InputId(0), src.shape())]))
        .unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: src.clone(),
            source: Digest([2; 32]),
        },
    )]);
    let full = eng
        .render(&plan, &inputs, &NoMonitor)
        .unwrap()
        .outputs
        .swap_remove(0)
        .value;
    let Value::Image(full_img) = &full else {
        panic!();
    };
    // オーバーシュートバンド（y0..0 のローカル座標 y = 0..(-y0)）に実際に不透明画素が描かれて取りこぼされていない
    let top_band_h = (-y0) as u32;
    let mut non_transparent_in_overshoot = 0usize;
    for y in 0..top_band_h {
        for x in 0..full_img.px.width() {
            if full_img.px.pixel(x, y).unwrap()[3] > 128 {
                non_transparent_in_overshoot += 1;
            }
        }
    }
    assert!(
        non_transparent_in_overshoot > 50,
        "オーバーシュートバンドに十分な画素が描かれること: {non_transparent_in_overshoot}"
    );

    // オーバーシュート端領域だけを render_area で要求しても fallbacks == 0 かつ full と完全一致
    let fin = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(src, Digest([2; 32])).unwrap(),
    )]);
    let mut cache = NodeCache::new(64 << 20);
    let area = Area::rect(0, IRect::new(0, 0, full_img.px.width(), top_band_h + 8));
    let got = eng
        .render_area(
            &plan,
            &fin,
            &mut cache,
            &AreaRequest {
                output: OutputId(0),
                area: area.clone(),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        got.stats.fallbacks, 0,
        "オーバーシュート端も fallbacks == 0"
    );
    check_region(&got.value, &full, &area).unwrap();
}

/// E82-3：自己交差折り畳みワープの決定的 z-order（1/3/16 スレッド一致）と退化パッチの安全性。
#[test]
fn e82_3_self_intersection_zorder_and_degenerate_patch_safety() {
    let eng = engine();
    let src = InputGen::Noise {
        w: 64,
        h: 56,
        fmt: PixelFormat::Rgba8,
        seed: 8203,
    }
    .generate()
    .unwrap();

    // 強い折り畳み（右下の制御点を左上へ引き戻し、複数セルが重なり合う）
    let mut folded = uniform_warp_grid(3, 3);
    folded[5] = [0.85, 0.85];
    folded[10] = [0.15, 0.15];
    folded[15] = [0.25, 0.25];
    let params = json!({
        "cols": 3,
        "rows": 3,
        "points": folded,
        "canvas": "expand",
        "outside": "transparent",
        "filter": "lanczos3",
    });
    let r1 = render_single_in_pool(&eng, params.clone(), src.clone(), 1);
    let r3 = render_single_in_pool(&eng, params.clone(), src.clone(), 3);
    let r16 = render_single_in_pool(&eng, params, src.clone(), 16);
    assert_eq!(r1, r3, "折り畳みワープ 1T == 3T");
    assert_eq!(r1, r16, "折り畳みワープ 1T == 16T");

    // 退化パッチ（全制御点が同一点・全点が 1 直線上）でも panic / NaN ゼロで完了
    for deg in [
        vec![[0.5, 0.5]; 16],
        (0..16).map(|k| [k as f64 / 15.0, 0.5]).collect::<Vec<_>>(),
    ] {
        let p_deg = json!({
            "cols": 3,
            "rows": 3,
            "points": deg,
            "canvas": "keep",
            "outside": "transparent",
            "filter": "lanczos3",
        });
        let (out, _) = render_single(&eng, p_deg, src.clone());
        let Value::Image(img) = out else {
            panic!();
        };
        assert_eq!((img.px.width(), img.px.height()), (64, 56));
    }
}

/// E82-4：`outside: mask`（Gray8/Gray16 維持・非 Gray 7 形式拒否・線形 50% カバレッジ・警告ゼロ・mask.refine 直結）。
#[test]
fn e82_4_outside_mask_linear_coverage_and_rejections() {
    let eng = engine();

    // 1. 非 Gray 7 形式はすべて BadInput（恒等格子でも拒否）
    for fmt in [
        PixelFormat::Rgb8,
        PixelFormat::Rgba8,
        PixelFormat::Rgb16,
        PixelFormat::Rgba16,
        PixelFormat::GrayA8,
        PixelFormat::GrayA16,
        PixelFormat::Indexed8,
    ] {
        let shape = Shape::Image {
            w: Dim::Exact(16),
            h: Dim::Exact(16),
            fmt,
        };
        let codes = compile_err(&eng, json!({ "outside": "mask" }), shape);
        assert!(
            codes.contains(&IssueCode::BadInput),
            "{fmt:?} は outside: mask で BadInput: {codes:?}"
        );
    }

    // 2. Gray8 / Gray16 で左半分 0・右半分最大値のステップ境界を厳密 +0.5 px 平行移動（1×1 全点 +0.5/W）
    // 線形カバレッジ 50% なら Gray8 は 128、Gray16 は 32768（sRGB ガンマなら 188 付近へ膨らむため明確に区別できる）
    let (w, h) = (32u32, 16u32);
    let shift_x = 0.5 / f64::from(w);
    let shifted_1x1 = vec![
        [shift_x, 0.0],
        [1.0 + shift_x, 0.0],
        [shift_x, 1.0],
        [1.0 + shift_x, 1.0],
    ];
    let p_mask = json!({
        "cols": 1,
        "rows": 1,
        "points": shifted_1x1,
        "canvas": "keep",
        "outside": "mask",
        "filter": "bilinear",
    });

    // Gray8
    let step8 = Value::Image(Arc::new(Image {
        px: Raster::from_tile_fn(w, h, PixelFormat::Gray8, None, &NoMonitor, |t, out| {
            for ly in 0..t.h as usize {
                for lx in 0..t.w as usize {
                    let gx = t.x as usize + lx;
                    out[ly * t.w as usize + lx] = if gx < 16 { 0 } else { 255 };
                }
            }
            Ok(())
        })
        .unwrap(),
        meta: ImageMeta::default(),
    }));
    let (out8, warn8) = render_single(&eng, p_mask.clone(), step8);
    assert!(
        !warn8.iter().any(|i| i.code == IssueCode::ColorSpaceAssumed),
        "outside: mask は ColorSpaceAssumed 警告を出さない: {warn8:?}"
    );
    let Value::Image(img8) = &out8 else {
        panic!();
    };
    assert_eq!(img8.px.format(), PixelFormat::Gray8);
    let mid8 = img8.px.pixel(16, 8).unwrap()[0];
    assert!(
        (127..=128).contains(&mid8),
        "Gray8 線形 50% カバレッジは 127..=128（ガンマ 188 ではない）: got {mid8}"
    );

    // Gray16
    let step16 = Value::Image(Arc::new(Image {
        px: Raster::from_tile_fn(w, h, PixelFormat::Gray16, None, &NoMonitor, |t, out| {
            for ly in 0..t.h as usize {
                for lx in 0..t.w as usize {
                    let gx = t.x as usize + lx;
                    let v: u16 = if gx < 16 { 0 } else { 65535 };
                    let off = (ly * t.w as usize + lx) * 2;
                    out[off..off + 2].copy_from_slice(&v.to_le_bytes());
                }
            }
            Ok(())
        })
        .unwrap(),
        meta: ImageMeta::default(),
    }));
    let (out16, warn16) = render_single(&eng, p_mask.clone(), step16);
    assert!(
        !warn16
            .iter()
            .any(|i| i.code == IssueCode::ColorSpaceAssumed)
    );
    let Value::Image(img16) = &out16 else {
        panic!();
    };
    assert_eq!(img16.px.format(), PixelFormat::Gray16);
    let b16 = img16.px.pixel(16, 8).unwrap();
    let mid16 = u16::from_le_bytes([b16[0], b16[1]]);
    assert!(
        (32767..=32768).contains(&mid16),
        "Gray16 線形 50% カバレッジは 32767..=32768: got {mid16}"
    );

    // 3. image.warp(outside: mask) -> mask.refine チェーンが型整合して通る
    let mut chain = Graph::new_single();
    chain.push_linear("image.warp", 1, p_mask, 1).unwrap();
    chain
        .push_linear(
            "mask.refine",
            1,
            json!({ "feather": 2.0, "invert": true }),
            2,
        )
        .unwrap();
    let plan = eng
        .compile(&chain, &BTreeMap::from([(InputId(0), out8.shape())]))
        .unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: out8,
            source: Digest([4; 32]),
        },
    )]);
    let refined = eng
        .render(&plan, &inputs, &NoMonitor)
        .unwrap()
        .outputs
        .swap_remove(0)
        .value;
    let Value::Image(ref_img) = refined else {
        panic!();
    };
    assert_eq!(ref_img.px.format(), PixelFormat::Gray8);
}

/// E82-5：`SpaceMap::Reset`＋`MetadataDropped`・全 9 形式 × 1/3/16 スレッド決定性・`Frames` 持ち上げ・`work_bytes` 有界。
#[test]
fn e82_5_metadata_reset_all_formats_determinism_frames_and_work_bytes() {
    let eng = engine();

    // 1. メタデータを持つ画像に対する恒等 vs 非恒等（MetadataDropped 警告と grid/pivot/slices 破棄）
    let meta = ImageMeta {
        grid: Some(Grid {
            cell_w: 16,
            cell_h: 16,
            offset_x: 0,
            offset_y: 0,
            gap_x: 0,
            gap_y: 0,
        }),
        pivot: Some(IPoint { x: 10, y: 12 }),
        slices: vec![Slice {
            name: "body".into(),
            rect: IRect::new(2, 2, 12, 12),
            center: None,
            pivot: None,
        }],
        ..ImageMeta::default()
    };
    let base_img = Value::Image(Arc::new(Image {
        px: Raster::from_tile_fn(32, 24, PixelFormat::Rgba8, None, &NoMonitor, |_, out| {
            out.fill(180);
            Ok(())
        })
        .unwrap(),
        meta,
    }));

    // 恒等：メタ維持・警告なし
    let (id_out, id_warn) = render_single(&eng, json!({}), base_img.clone());
    assert!(id_warn.is_empty());
    let Value::Image(id_i) = id_out else {
        panic!();
    };
    assert!(id_i.meta.grid.is_some());
    assert!(id_i.meta.pivot.is_some());
    assert_eq!(id_i.meta.slices.len(), 1);

    // 非恒等：SpaceMap::Reset -> grid/pivot/slices 破棄 + MetadataDropped 警告
    let p_non = json!({
        "cols": 3,
        "rows": 3,
        "points": warp_preset_grid(WarpPreset::Arch, 3, 3, 0.5),
        "canvas": "keep",
        "filter": "nearest",
    });
    let (non_out, non_warn) = render_single(&eng, p_non.clone(), base_img);
    assert!(
        non_warn
            .iter()
            .any(|i| i.code == IssueCode::MetadataDropped),
        "非恒等ワープは MetadataDropped 警告を発行: {non_warn:?}"
    );
    let Value::Image(non_i) = non_out else {
        panic!();
    };
    assert!(non_i.meta.grid.is_none());
    assert!(non_i.meta.pivot.is_none());
    assert!(non_i.meta.slices.is_empty());

    // 2. 全 9 形式 × 1/3/16 スレッド 1 ビット完全一致
    let p_det = json!({
        "cols": 3,
        "rows": 3,
        "points": warp_preset_grid(WarpPreset::Flag, 3, 3, 0.45),
        "canvas": "expand",
        "outside": "transparent",
        "filter": "lanczos3",
    });
    for (idx, fmt) in [
        PixelFormat::Rgb8,
        PixelFormat::Rgba8,
        PixelFormat::Rgb16,
        PixelFormat::Rgba16,
        PixelFormat::Gray8,
        PixelFormat::GrayA8,
        PixelFormat::Gray16,
        PixelFormat::GrayA16,
        PixelFormat::Indexed8,
    ]
    .into_iter()
    .enumerate()
    {
        let src = InputGen::Noise {
            w: 36,
            h: 28,
            fmt,
            seed: 8250 + idx as u64,
        }
        .generate()
        .unwrap();
        let a = render_single_in_pool(&eng, p_det.clone(), src.clone(), 1);
        let b = render_single_in_pool(&eng, p_det.clone(), src.clone(), 3);
        let c = render_single_in_pool(&eng, p_det.clone(), src, 16);
        assert_eq!(a, b, "{fmt:?} 1T == 3T");
        assert_eq!(a, c, "{fmt:?} 1T == 16T");
    }

    // 3. Frames 持ち上げ（Lift::PerFrame）
    let mk_frame = |seed| {
        let Value::Image(img) = (InputGen::Noise {
            w: 24,
            h: 20,
            fmt: PixelFormat::Rgba8,
            seed,
        })
        .generate()
        .unwrap() else {
            panic!();
        };
        img.px.clone()
    };
    let frames = Value::Frames(Arc::new(
        Frames::full(
            vec![
                (mk_frame(8259), 40),
                (mk_frame(8260), 60),
                (mk_frame(8261), 80),
            ],
            ImageMeta::default(),
            0,
        )
        .unwrap(),
    ));
    let (out_frames, _) = render_single(&eng, p_non, frames);
    let Value::Frames(fs) = out_frames else {
        panic!("Frames 出力を期待");
    };
    assert_eq!(fs.frames().len(), 3);
    assert_eq!(fs.frames()[0].duration_ms, 40);
    assert_eq!(fs.frames()[2].duration_ms, 80);

    // 4. work_bytes 有界確認（24MP 8×8 格子でも極端な値にならない）
    let s24 = Shape::Image {
        w: Dim::Exact(6000),
        h: Dim::Exact(4000),
        fmt: PixelFormat::Rgb8,
    };
    let p_8x8 = WarpParams {
        cols: 8,
        rows: 8,
        points: warp_preset_grid(WarpPreset::Wave, 8, 8, 0.5),
        canvas: TransformCanvas::Keep,
        outside: OutsideFill::Transparent,
        filter: WarpFilter::Lanczos3,
        preview_bounds: None,
        preview_level: 0,
    };
    let out_s = Warp::infer(
        &p_8x8,
        std::slice::from_ref(&s24),
        &InferCx {
            limits: &Limits::default(),
        },
    )
    .unwrap()
    .shape;
    let w = Warp::work_bytes(&p_8x8, &[s24], &out_s);
    assert!(
        w.shared > 0 && w.shared < (32 << 20),
        "shared = {}",
        w.shared
    );
    assert!(
        w.per_task > 0 && w.per_task < (32 << 20),
        "per_task = {}",
        w.per_task
    );
}

/// E82-6：`Reach::Warp` 複数タイル `render_area == render`（`fallbacks == 0`）・`Engine::delta`・`Preview::Scaled`（E32）。
#[test]
fn e82_6_region_delta_and_preview_levels() {
    let eng = engine();
    let big = InputGen::Noise {
        w: 600,
        h: 520,
        fmt: PixelFormat::Rgba8,
        seed: 8260,
    }
    .generate()
    .unwrap();
    let fin = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(big.clone(), Digest([60; 32])).unwrap(),
    )]);
    let plain = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: big.clone(),
            source: Digest([60; 32]),
        },
    )]);

    // 1. 複数タイル（expand・keep+clamp・負原点 previewBounds・折り畳み）すべて render_area == render かつ fallbacks == 0
    let mut folded = uniform_warp_grid(2, 2);
    folded[4] = [0.85, 0.85];
    folded[5] = [0.25, 0.45];
    let region_cases = [
        (
            "arch-expand",
            json!({
                "cols": 3,
                "rows": 3,
                "points": warp_preset_grid(WarpPreset::Arch, 3, 3, 0.5),
                "canvas": "expand",
                "outside": "transparent",
                "filter": "lanczos3",
            }),
        ),
        (
            "wave-keep-clamp",
            json!({
                "cols": 4,
                "rows": 3,
                "points": warp_preset_grid(WarpPreset::Wave, 4, 3, 0.4),
                "canvas": "keep",
                "outside": "clamp",
                "filter": "lanczos3",
            }),
        ),
        (
            "neg-preview-bounds",
            json!({
                "cols": 3,
                "rows": 3,
                "points": warp_preset_grid(WarpPreset::Flag, 3, 3, 0.4),
                "canvas": "expand",
                "outside": "transparent",
                "filter": "bilinear",
                "previewBounds": { "x": -12, "y": -20, "w": 624, "h": 560 },
                "previewLevel": 1,
            }),
        ),
        (
            "folded-expand",
            json!({
                "cols": 2,
                "rows": 2,
                "points": folded,
                "canvas": "expand",
                "outside": "transparent",
                "filter": "bilinear",
            }),
        ),
    ];

    for (label, params) in region_cases {
        let g = single_node_graph("image.warp", 1, params).unwrap();
        let plan = eng
            .compile(&g, &BTreeMap::from([(InputId(0), big.shape())]))
            .unwrap();
        let full = eng
            .render(&plan, &plain, &NoMonitor)
            .unwrap()
            .outputs
            .swap_remove(0)
            .value;
        let mut cache = NodeCache::new(64 << 20);
        for rect in [
            IRect::new(0, 0, 128, 128),
            IRect::new(220, 210, 140, 130),
            IRect::new(480, 400, 120, 120),
        ] {
            let area = Area::rect(0, rect);
            let got = eng
                .render_area(
                    &plan,
                    &fin,
                    &mut cache,
                    &AreaRequest {
                        output: OutputId(0),
                        area: area.clone(),
                    },
                    None,
                    &NoMonitor,
                )
                .unwrap();
            assert_eq!(got.stats.fallbacks, 0, "{label} {rect:?} fallbacks != 0");
            check_region(&got.value, &full, &area)
                .unwrap_or_else(|e| panic!("{label} {rect:?}: {e}"));
        }
    }

    // 2. Engine::delta：上流 paint の内部変更は出力全体より狭く局所化、clamp 辺接触は出力全体
    let make_paint_then_warp = |pts: &[(i64, i64)]| -> Graph {
        let mut g = Graph::new_single();
        let actions: Vec<_> = pts
            .iter()
            .map(|&(x, y)| pen(vec![IPoint { x, y }], 4, false, [255, 0, 0, 255]))
            .collect();
        g.push_linear("paint.actions", 2, json!({ "actions": actions }), 1)
            .unwrap();
        g.push_linear(
            "image.warp",
            1,
            json!({
                "cols": 4,
                "rows": 4,
                "points": warp_preset_grid(WarpPreset::Wave, 4, 4, 0.35),
                "canvas": "keep",
                "outside": "clamp",
                "filter": "lanczos3",
            }),
            2,
        )
        .unwrap();
        g
    };
    let g_base = make_paint_then_warp(&[(300, 260)]);
    let g_inner = make_paint_then_warp(&[(300, 260), (310, 265)]);
    let p_before = eng
        .compile(&g_base, &BTreeMap::from([(InputId(0), big.shape())]))
        .unwrap();
    let p_inner = eng
        .compile(&g_inner, &BTreeMap::from([(InputId(0), big.shape())]))
        .unwrap();
    let d_inner = eng
        .delta(&p_before, &fin, &p_inner, &fin)
        .unwrap()
        .outputs
        .iter()
        .find(|(id, _)| *id == OutputId(0))
        .unwrap()
        .1
        .clone();
    let Area::Pixels(inner_map) = &d_inner else {
        panic!("内部変更の delta は局所 Pixels のはず: {d_inner:?}");
    };
    let ib = inner_map[&0].bounds().unwrap();
    assert!(
        ib.w < 600 && ib.h < 520,
        "内部変更は出力全体より狭い局所 delta: {ib:?}"
    );

    // 辺接触ストローク（x = 0）
    let g_edge = make_paint_then_warp(&[(300, 260), (0, 260)]);
    let p_edge = eng
        .compile(&g_edge, &BTreeMap::from([(InputId(0), big.shape())]))
        .unwrap();
    let d_edge = eng
        .delta(&p_before, &fin, &p_edge, &fin)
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
            assert!(covered, "clamp 辺接触は出力全体へ保守展開: {rects:?}");
        }
        Area::All => {}
        other => panic!("全面を期待: {other:?}"),
    }

    // 3. Preview::Scaled：レベル 1..=3 の previewBounds（scale_point + scale_len）・previewLevel・E32 check_levels 通過
    assert_eq!(Warp::preview(&WarpParams::default()), Preview::Scaled);
    let wp_expand = WarpParams {
        cols: 3,
        rows: 3,
        points: warp_preset_grid(WarpPreset::Arch, 3, 3, 0.5),
        canvas: TransformCanvas::Expand,
        outside: OutsideFill::Transparent,
        filter: WarpFilter::Lanczos3,
        preview_bounds: None,
        preview_level: 0,
    };
    let full_s = Shape::Image {
        w: Dim::Exact(640),
        h: Dim::Exact(424),
        fmt: PixelFormat::Rgb8,
    };
    let (fx0, fy0, fow, foh) = output_bounds_exact(&wp_expand, 640, 424);
    for level in 1..=MAX_LEVEL {
        let lvl_s = Shape::Image {
            w: Dim::Exact(640 >> level),
            h: Dim::Exact(424 >> level),
            fmt: PixelFormat::Rgb8,
        };
        let scaled = Warp::preview_params(&wp_expand, level, &[lvl_s], &[full_s]);
        assert_eq!(scaled.filter, WarpFilter::Bilinear);
        assert_eq!(scaled.preview_level, level);
        let want_origin = scale_point(IPoint { x: fx0, y: fy0 }, level);
        assert_eq!(
            scaled.preview_bounds,
            Some(IRect::new(
                want_origin.x,
                want_origin.y,
                scale_len(fow as u32, level),
                scale_len(foh as u32, level),
            ))
        );
    }

    let photo = InputGen::Photo {
        w: 640,
        h: 424,
        seed: 8261,
    }
    .generate()
    .unwrap();
    let g_prev = single_node_graph(
        "image.warp",
        1,
        json!({
            "cols": 3,
            "rows": 3,
            "points": warp_preset_grid(WarpPreset::Arch, 3, 3, 0.5),
            "canvas": "expand",
            "outside": "transparent",
            "filter": "lanczos3",
        }),
    )
    .unwrap();
    let plan_prev = eng
        .compile(&g_prev, &BTreeMap::from([(InputId(0), photo.shape())]))
        .unwrap();
    for level in 1..=MAX_LEVEL {
        let lp = eng.plan_level(&plan_prev, level).unwrap();
        assert_eq!(
            lp.fallback, None,
            "レベル {level} がフォールバックせず乗ること"
        );
        assert_eq!(lp.plan.level(), level);
    }
    let photo_fin = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(photo, Digest([61; 32])).unwrap(),
    )]);
    let _ = check_levels(&eng, &plan_prev, &photo_fin, true, 100).unwrap();
}

/// C1 回帰：`iw = 765 (nearest) / 762 (bilinear) / 756 (lanczos3)`・`cols = 3`・セル 0 無変形・
/// 出力タイル `tx = 0` のみの `render_area` で `tile_tight_read_rect` と `Reach::Warp::backward` の `pad` が一致し、
/// ホールタイル `tx = 1` を踏まず `fallbacks == 0` かつ `render` と 1 ビット完全一致する。
#[test]
fn e82_6_c1_tile_boundary_exact_pad_never_reads_hole_tile() {
    let eng = engine();
    for (idx, (iw, filter)) in [
        (765u32, "nearest"),
        (762u32, "bilinear"),
        (756u32, "lanczos3"),
    ]
    .into_iter()
    .enumerate()
    {
        let src = InputGen::Noise {
            w: iw,
            h: 64,
            fmt: PixelFormat::Rgba8,
            seed: 8290 + idx as u64,
        }
        .generate()
        .unwrap();
        // cols = 3, rows = 1：セル 0 の出力右辺を 259 px（256 + 3 px）へ少し伸ばし、最右細分三角形 s1_q = 1.0 を
        // 確実に tx = 0 へ含めつつ、セル 1 の出力左辺は tx = 0 から外す。
        // セル 0 の入力右端は iw / 3 = 255 / 254 / 252 で、pad = R + 1 を足すとちょうど 256（入力タイル tx = 0 のみ有効・tx = 1 は実ホール）。
        let mut pts = uniform_warp_grid(3, 1);
        let edge = 259.0 / f64::from(iw);
        pts[1][0] = edge;
        pts[5][0] = edge;
        // 上流に `adjust.invert` を挟むことで、入力側 `PartialValue` は `Reach::Warp::backward` のタイルだけを描き
        // 範囲外タイル（`tx = 1`）が実ホールになる。もし `tile_tight_read_rect` が 1 px でも超えれば `fallbacks > 0` で即検出される。
        let mut g = Graph::new_single();
        g.push_linear("adjust.invert", 1, json!({}), 1).unwrap();
        g.push_linear(
            "image.warp",
            1,
            json!({
                "cols": 3,
                "rows": 1,
                "points": pts,
                "canvas": "keep",
                "outside": "transparent",
                "filter": filter,
            }),
            2,
        )
        .unwrap();
        let plan = eng
            .compile(&g, &BTreeMap::from([(InputId(0), src.shape())]))
            .unwrap();
        let plain = BTreeMap::from([(
            InputId(0),
            InputValue {
                value: src.clone(),
                source: Digest([90 + idx as u8; 32]),
            },
        )]);
        let fin = BTreeMap::from([(
            InputId(0),
            FingerprintedInput::new(src, Digest([90 + idx as u8; 32])).unwrap(),
        )]);
        let full = eng
            .render(&plan, &plain, &NoMonitor)
            .unwrap()
            .outputs
            .swap_remove(0)
            .value;
        let area = Area::rect(0, IRect::new(0, 0, 256, 64));
        let mut cache = NodeCache::new(64 << 20);
        let got = eng
            .render_area(
                &plan,
                &fin,
                &mut cache,
                &AreaRequest {
                    output: OutputId(0),
                    area: area.clone(),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(
            got.stats.fallbacks, 0,
            "iw={iw} filter={filter} tx=0 でホールタイル踏みなし (fallbacks == 0)"
        );
        check_region(&got.value, &full, &area)
            .unwrap_or_else(|e| panic!("iw={iw} filter={filter}: {e}"));
    }
}

/// 24MP（6000×4000）レベル 2・3 スレッド `--release` 実測（`3×3` 格子と最大 `8×8` 格子の双方が NFR-11 `p95 ≤ 25 ms`）。
///
/// 実行例：`cargo test --release -p kura-engine-tests --test suite m24_stage2::bench_m24_stage2_24mp_level2_nfr11 -- --ignored --nocapture`
#[test]
#[ignore]
#[allow(clippy::disallowed_methods)]
fn bench_m24_stage2_24mp_level2_nfr11() {
    let eng = engine();
    let photo = InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 2402,
    }
    .generate()
    .unwrap();
    let src_digest = Digest([25u8; 32]);
    let fin = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(photo.clone(), src_digest).unwrap(),
    )]);
    let shapes = BTreeMap::from([(InputId(0), photo.shape())]);

    let cases: &[(&str, u8, u8, WarpPreset, &str)] = &[
        (
            "warp-3x3-arch-expand-24mp-level2",
            3,
            3,
            WarpPreset::Arch,
            "expand",
        ),
        (
            "warp-3x3-wave-keep-24mp-level2",
            3,
            3,
            WarpPreset::Wave,
            "keep",
        ),
        (
            "warp-8x8-arch-expand-24mp-level2",
            8,
            8,
            WarpPreset::Arch,
            "expand",
        ),
        (
            "warp-8x8-wave-keep-24mp-level2",
            8,
            8,
            WarpPreset::Wave,
            "keep",
        ),
    ];

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(3)
        .build()
        .unwrap();

    let mut failures = Vec::new();
    for &(label, cols, rows, preset, canvas) in cases {
        let base_pts = warp_preset_grid(preset, cols, rows, 0.45);
        let g0 = single_node_graph(
            "image.warp",
            1,
            json!({
                "cols": cols,
                "rows": rows,
                "points": base_pts,
                "canvas": canvas,
                "outside": "transparent",
                "filter": "lanczos3",
            }),
        )
        .unwrap();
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
            let bend = 0.45 + (iter as f64) * 0.015;
            let pts = warp_preset_grid(preset, cols, rows, bend);
            let g = single_node_graph(
                "image.warp",
                1,
                json!({
                    "cols": cols,
                    "rows": rows,
                    "points": pts,
                    "canvas": canvas,
                    "outside": "transparent",
                    "filter": "lanczos3",
                }),
            )
            .unwrap();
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
                "{label}: 継ぎ目がヒットワープノード 1 個のみ再描画"
            );
            assert_eq!(res.stats.hits, 1, "{label}: 継ぎ目がキャッシュヒット");
            if iter > 3 {
                samples.push(ms);
            }
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        let p50 = samples[samples.len() / 2];
        let p95 = samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
        eprintln!("[M24 Stage 2 24MP L2 3T] {label}: p50 = {p50:.2} ms, p95 = {p95:.2} ms");
        if p95 > 25.0 {
            failures.push(format!("{label}: p95 = {p95:.2} ms > 25.0 ms (NFR-11)"));
        }
    }
    assert!(failures.is_empty(), "NFR-11 超過:\n{}", failures.join("\n"));
}
