//! M21 段 2 受け入れテスト（E70。docs/editing.md §21.3・§21.7）：
//!
//! 1. `mask.wand` v1：`paint::fill::fill_mask`・`fill_work` 共有、全 9 画素形式、`Indexed8` `tolerance == 0` 強制、
//!    `contiguous == true`（`Preview::FullOnly`）／`false`（`Preview::Scaled`・画像内のみクランプ＆画像外維持）、
//!    画像外起点の疎 `Tile::Zero`。
//! 2. `Downscale` / `resize_smooth` ゼロタイル短絡：サポート窓全 `Tile::Zero` タイルのみ O(1) で `Tile::Zero` 化し、
//!    `Box`/`Bilinear`/`Lanczos3`・タイル境界ハロー・`Indexed8` 非ゼロパレット 0 を含め従来結果と 1 ビットも変わらないこと。
//! 3. `mask.color_range` v1：全引数 `Origin::Free`、整数ユークリッド RGB 距離・16bit `×257`・透明画素除外・フェザー単調性・範囲描画。
//! 4. `mask.fill` v1：`over` の `layer.blend` v1 完全一致、`replace` 乗算済み重み補間（透明下地黒フリンジなし）、
//!    恒等時形式維持・形式昇格規則・マスク外 `base` タイル共有・不透明黒 `Tile::Zero` 非誤短絡・範囲描画・変更範囲。
//! 5. `mask.erase` v1：不透明自動アルファ昇格・恒等時形式維持・新規消去 `[0,0,0,0]` ゼロタイル圧縮・既存透明 RGB 保持・
//!    範囲描画・変更範囲。
//! 6. マスク付き調整ダイヤモンド（`mask.wand` / `mask.color_range` → `mask.refine` → `layer.blend`・`mask.fill`・`mask.erase`）の
//!    E18・E31・E32・E4 結合検証。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::doc::{Graph, InputId, Node, NodeId, OutputId, PortRef};
use kura_engine::geom::{IPoint, IRect};
use kura_engine::imaging::resample::{Filter, resize_smooth};
use kura_engine::monitor::NoMonitor;
use kura_engine::paint::fill::{Connectivity, fill_mask, fill_work};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::estimate::EstimateSpec;
use kura_engine::render::preview::{MAX_LEVEL, Preview, downscale};
use kura_engine::render::region::{Area, Base};
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits};
use kura_engine::shape::{Dim, Shape};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Image, ImageMeta, Palette, PixelFormat, Raster, Value};
use kura_engine::{Digest, IssueCode};
use kura_test_support::testing::region::check_region;
use kura_test_support::testing::{multi_node_graph, render_multi_with};
use serde_json::json;

fn engine() -> Engine {
    Engine::new().unwrap()
}

fn plain(v: Value) -> BTreeMap<InputId, InputValue> {
    BTreeMap::from([(
        InputId(0),
        InputValue {
            value: v,
            source: Digest::default(),
        },
    )])
}

fn fin(v: Value) -> BTreeMap<InputId, FingerprintedInput> {
    BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(v, Digest::default()).unwrap(),
    )])
}

fn shapes(v: &Value) -> BTreeMap<InputId, Shape> {
    BTreeMap::from([(InputId(0), v.shape())])
}

fn image_of(v: &Value) -> &Image {
    match v {
        Value::Image(img) => img,
        _ => panic!("expected image"),
    }
}

fn push_node(g: &mut Graph, op: &str, params: serde_json::Value, inputs: Vec<PortRef>) -> NodeId {
    let id = NodeId(g.next_id);
    g.next_id += 1;
    g.nodes.push(Node {
        id,
        op: op.to_string(),
        v: 1,
        params,
        inputs,
        seed: u64::from(id.0) + 1,
        enabled: true,
        meta: None,
    });
    id
}

fn read_gray(r: &Raster, x: u32, y: u32) -> u16 {
    let px = r.pixel(x, y).unwrap();
    match r.format() {
        PixelFormat::Gray8 => u16::from(px[0]),
        PixelFormat::Gray16 => u16::from_le_bytes([px[0], px[1]]),
        other => panic!("expected gray, got {other:?}"),
    }
}

fn round_div_u128(n: u128, d: u128) -> u128 {
    (2 * n + d) / (2 * d)
}

fn render_one(eng: &Engine, op: &str, params: serde_json::Value, inputs: Vec<Value>) -> Value {
    let g = multi_node_graph(op, 1, params, inputs.len()).unwrap();
    render_multi_with(eng, &g, &inputs, Digest::default(), &NoMonitor).unwrap()
}

// =========================================================================
// 1. mask.wand v1：fill_mask 共有・9 形式・Indexed8・Preview 分岐・画像外
// =========================================================================

#[test]
fn e70_mask_wand_connectivity_formats_and_out_of_bounds() {
    let eng = engine();

    // 4 連結 vs 8 連結 vs 非隣接（contiguous = false）が fill_mask と完全ビット一致
    let diagonal = Value::Image(Arc::new(Image {
        px: Raster::from_rows(
            5,
            5,
            PixelFormat::Gray8,
            None,
            &[
                10, 90, 90, 90, 10, //
                90, 12, 90, 90, 90, //
                90, 90, 11, 90, 90, //
                90, 90, 90, 90, 90, //
                10, 90, 90, 90, 10,
            ],
        )
        .unwrap(),
        meta: ImageMeta::default(),
    }));
    for &(conn_str, conn, contiguous, fmt_str, max_v) in &[
        ("four", Connectivity::Four, true, "gray8", 255u16),
        ("eight", Connectivity::Eight, true, "gray8", 255u16),
        ("four", Connectivity::Four, false, "gray16", 65_535u16),
    ] {
        let out = render_one(
            &eng,
            "mask.wand",
            json!({
                "at": { "x": 0, "y": 0 },
                "tolerance": 3,
                "connectivity": conn_str,
                "contiguous": contiguous,
                "format": fmt_str,
            }),
            vec![diagonal.clone()],
        );
        let px = &image_of(&out).px;
        let expected = fill_mask(
            &image_of(&diagonal).px,
            (0, 0),
            3,
            conn,
            contiguous,
            &NoMonitor,
        )
        .unwrap()
        .unwrap();
        for y in 0..5 {
            for x in 0..5 {
                let want = if expected.get(i64::from(x), i64::from(y)) {
                    max_v
                } else {
                    0
                };
                assert_eq!(
                    read_gray(px, x, y),
                    want,
                    "({x},{y}) conn={conn_str} contiguous={contiguous}"
                );
            }
        }
    }

    // 全 9 形式で fill_mask と完全一致（Indexed8 は tolerance == 0 のみ受理）
    for fmt in [
        PixelFormat::Gray8,
        PixelFormat::GrayA8,
        PixelFormat::Rgb8,
        PixelFormat::Rgba8,
        PixelFormat::Gray16,
        PixelFormat::GrayA16,
        PixelFormat::Rgb16,
        PixelFormat::Rgba16,
        PixelFormat::Indexed8,
    ] {
        let src = InputGen::Noise {
            w: 18,
            h: 14,
            fmt,
            seed: 400 + fmt as u64,
        }
        .generate()
        .unwrap();
        let tol = if fmt == PixelFormat::Indexed8 { 0 } else { 40 };
        for contiguous in [true, false] {
            let out = render_one(
                &eng,
                "mask.wand",
                json!({
                    "at": { "x": 5, "y": 4 },
                    "tolerance": tol,
                    "connectivity": "eight",
                    "contiguous": contiguous,
                }),
                vec![src.clone()],
            );
            let px = &image_of(&out).px;
            let expected = fill_mask(
                &image_of(&src).px,
                (5, 4),
                tol,
                Connectivity::Eight,
                contiguous,
                &NoMonitor,
            )
            .unwrap()
            .unwrap();
            for y in 0..14 {
                for x in 0..18 {
                    let want = if expected.get(i64::from(x), i64::from(y)) {
                        255
                    } else {
                        0
                    };
                    assert_eq!(read_gray(px, x, y), want, "{fmt:?} contiguous={contiguous}");
                }
            }
        }
    }

    // Indexed8 に tolerance != 0 は BadParams で拒否
    let indexed = InputGen::Noise {
        w: 16,
        h: 16,
        fmt: PixelFormat::Indexed8,
        seed: 410,
    }
    .generate()
    .unwrap();
    let bad_idx = multi_node_graph(
        "mask.wand",
        1,
        json!({ "at": { "x": 0, "y": 0 }, "tolerance": 1 }),
        1,
    )
    .unwrap();
    let err = eng.compile(&bad_idx, &shapes(&indexed)).err().unwrap();
    assert_eq!(err.0[0].code, IssueCode::BadParams);

    // 画像外の起点は全タイル Tile::Zero（NodeCache 計上 0 B）
    let large = Value::Image(Arc::new(Image {
        px: Raster::filled(600, 300, PixelFormat::Rgb8, None, &[80, 90, 100]).unwrap(),
        meta: ImageMeta::default(),
    }));
    for at in [
        IPoint { x: -1, y: 10 },
        IPoint { x: 600, y: 0 },
        IPoint { x: 10, y: 300 },
    ] {
        let g = multi_node_graph("mask.wand", 1, json!({ "at": at }), 1).unwrap();
        let plan = eng.compile(&g, &shapes(&large)).unwrap();
        let mut cache = NodeCache::new(64 * 1024 * 1024);
        let out = eng
            .render_cached(
                &plan,
                &fin(large.clone()),
                &mut cache,
                &RenderOptions::default(),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(cache.bytes(), 0, "画像外 wand は 0 B の疎ゼロタイルのはず");
        let px = &image_of(&out.outputs[0].value).px;
        for ty in 0..px.tiles_y() {
            for tx in 0..px.tiles_x() {
                assert!(px.is_zero_tile(tx, ty));
            }
        }
    }

    // Preview 分岐（contiguous: true → FullOnly, false → Scaled）＋画像内外の preview_params 規則
    let wand_op = eng
        .registry()
        .all()
        .into_iter()
        .find(|o| o.id() == "mask.wand" && o.version() == 1)
        .unwrap();
    let p_contig = wand_op.parse(&json!({ "contiguous": true })).unwrap();
    let p_global = wand_op.parse(&json!({ "contiguous": false })).unwrap();
    assert_eq!(
        wand_op.preview(p_contig.as_ref()).unwrap(),
        Preview::FullOnly
    );
    assert_eq!(wand_op.preview(p_global.as_ref()).unwrap(), Preview::Scaled);

    // 25×25 画像で level 2（7×7）へ写像するとき：
    // - 等倍内 (24, 24) は [0, 6] に収まる
    // - 等倍外 (25, 5) や (-1, 5) はレベルでも必ず画像外（>= 7 または < 0）を保つ
    let full_s = vec![Shape::Image {
        w: Dim::Exact(25),
        h: Dim::Exact(25),
        fmt: PixelFormat::Rgb8,
    }];
    let lvl_s = vec![Shape::Image {
        w: Dim::Exact(7),
        h: Dim::Exact(7),
        fmt: PixelFormat::Rgb8,
    }];
    let in_p = wand_op
        .parse(&json!({ "at": { "x": 24, "y": 24 }, "contiguous": false }))
        .unwrap();
    let scaled_in = wand_op
        .preview_params(in_p.as_ref(), 2, &lvl_s, &full_s)
        .unwrap();
    let scaled_in_json = wand_op.params_json(scaled_in.as_ref()).unwrap();
    let sx = scaled_in_json["at"]["x"].as_i64().unwrap();
    let sy = scaled_in_json["at"]["y"].as_i64().unwrap();
    assert!((0..7).contains(&sx) && (0..7).contains(&sy));

    for oob in [IPoint { x: 25, y: 5 }, IPoint { x: -1, y: 5 }] {
        let p = wand_op
            .parse(&json!({ "at": oob, "contiguous": false }))
            .unwrap();
        for level in 1..=MAX_LEVEL {
            let lw = 25u64.div_ceil(1 << level);
            let ls = vec![Shape::Image {
                w: Dim::Exact(lw),
                h: Dim::Exact(lw),
                fmt: PixelFormat::Rgb8,
            }];
            let sp = wand_op
                .preview_params(p.as_ref(), level, &ls, &full_s)
                .unwrap();
            let sj = wand_op.params_json(sp.as_ref()).unwrap();
            let x = sj["at"]["x"].as_i64().unwrap();
            let y = sj["at"]["y"].as_i64().unwrap();
            assert!(
                x < 0 || x >= lw as i64 || y < 0 || y >= lw as i64,
                "等倍で画像外 ({oob:?}) なのにレベル {level} ({lw}×{lw}) で画像内 ({x},{y}) になった"
            );
        }
    }

    // work_bytes が fill_work を反映して見積もりに乗る
    let g_contig = multi_node_graph(
        "mask.wand",
        1,
        json!({ "at": { "x": 10, "y": 10 }, "contiguous": true }),
        1,
    )
    .unwrap();
    let g_global = multi_node_graph(
        "mask.wand",
        1,
        json!({ "at": { "x": 10, "y": 10 }, "contiguous": false }),
        1,
    )
    .unwrap();
    let est_c = eng
        .estimate(
            &eng.compile(&g_contig, &shapes(&large)).unwrap(),
            &EstimateSpec::new(3),
            None,
        )
        .unwrap();
    let est_g = eng
        .estimate(
            &eng.compile(&g_global, &shapes(&large)).unwrap(),
            &EstimateSpec::new(3),
            None,
        )
        .unwrap();
    assert!(est_c.nodes[0].work >= fill_work(600, 300, true));
    assert!(est_g.nodes[0].work >= fill_work(600, 300, false));
    assert!(est_c.nodes[0].work > est_g.nodes[0].work);
}

// =========================================================================
// 2. Downscale / resize_smooth ゼロタイル短絡：1 ビット不変＋境界ハロー健全性
// =========================================================================

#[test]
fn e70_downscale_zero_tile_shortcut_matches_exact_across_formats() {
    // 1024×768（4×3 タイル）でタイル (0, 0) の右端 x = 255（タイル (1, 0) との境目！）にだけ非ゼロ画素を置く。
    // 同じ画素内容で「疎な Raster（大半が Tile::Zero）」と「全タイル密な Raster（to_rows → from_tile_fn）」を
    // それぞれ縮小して 1 ビットも変わらないことを確認する。
    for fmt in [
        PixelFormat::Gray8,
        PixelFormat::Gray16,
        PixelFormat::Rgba8,
        PixelFormat::Rgba16,
        PixelFormat::GrayA8,
        PixelFormat::Rgb8,
    ] {
        let mut sparse = Raster::zeroed(1024, 768, fmt, None).unwrap();
        let bpp = fmt.bytes_per_pixel();
        {
            let tile = sparse.try_tile_mut(0, 0).unwrap();
            // タイル (0, 0) の右端 x = 255, y = 255（隣接 3 タイルの境界）に非ゼロ画素を書く
            for y in 250..256usize {
                for x in 250..256usize {
                    let off = (y * 256 + x) * bpp;
                    for b in &mut tile[off..off + bpp] {
                        *b = 200;
                    }
                }
            }
        }
        assert!(sparse.is_zero_tile(3, 2));

        // 密な参照（全タイルを Tile::Data に実体化しないよう、別の素朴比較として各行コピーの密画像を作る）
        let rows = sparse.to_rows().unwrap();
        let dense = Raster::from_rows(1024, 768, fmt, None, &rows).unwrap();

        for level in 1..=MAX_LEVEL {
            let ds = downscale(&sparse, level, &NoMonitor, None).unwrap();
            let dd = downscale(&dense, level, &NoMonitor, None).unwrap();
            assert_eq!(
                ds.to_rows().unwrap(),
                dd.to_rows().unwrap(),
                "downscale {fmt:?} level={level} で 1 ビットでも差が出てはいけない"
            );
            // 複数タイルが残るレベルでは離れた右下タイルは必ず Tile::Zero で保たれる
            if ds.tiles_x() > 1 && ds.tiles_y() > 1 {
                assert!(
                    ds.is_zero_tile(ds.tiles_x() - 1, ds.tiles_y() - 1),
                    "downscale {fmt:?} level={level} の遠方タイルが Tile::Zero でない"
                );
            }
        }

        // Box / Bilinear / Lanczos3（境界ハロー跨ぎ）すべてで完全一致
        for filter in [Filter::Box, Filter::Bilinear, Filter::Lanczos3] {
            let rs = resize_smooth(&sparse, 513, 385, filter, &NoMonitor).unwrap();
            let rd = resize_smooth(&dense, 513, 385, filter, &NoMonitor).unwrap();
            assert_eq!(
                rs.to_rows().unwrap(),
                rd.to_rows().unwrap(),
                "resize_smooth {fmt:?} {filter:?} でハロー境界に差が出てはいけない"
            );
            // 遠方タイル (2, 1) はサポート外なので Tile::Zero
            assert!(rs.is_zero_tile(2, 1), "{fmt:?} {filter:?} 遠方タイル");
        }
    }

    // 2560×2560 の疎 Gray8 でレベル 1〜3（レベル 3 でも 320×320 = 2×2 タイル）の遠方タイルが Tile::Zero のまま保たれる
    let mut big_sparse = Raster::zeroed(2560, 2560, PixelFormat::Gray8, None).unwrap();
    big_sparse.try_tile_mut(0, 0).unwrap()[0] = 255;
    for level in 1..=MAX_LEVEL {
        let ds = downscale(&big_sparse, level, &NoMonitor, None).unwrap();
        assert!(ds.tiles_x() >= 2 && ds.tiles_y() >= 2);
        assert!(
            ds.is_zero_tile(ds.tiles_x() - 1, ds.tiles_y() - 1),
            "2560×2560 Gray8 level={level} の遠方タイルが Tile::Zero でない"
        );
    }

    // Indexed8：palette[0] が非ゼロ不透明赤 [255, 0, 0, 255] のときは Tile::Zero でも短絡しない！
    let red_pal = Palette {
        colors: vec![[255, 0, 0, 255], [0, 255, 0, 255]],
    };
    let idx_red = Raster::zeroed(512, 512, PixelFormat::Indexed8, Some(red_pal)).unwrap();
    assert!(idx_red.is_zero_tile(0, 0));
    let ds_red = downscale(&idx_red, 1, &NoMonitor, None).unwrap();
    assert_eq!(ds_red.format(), PixelFormat::Rgba8);
    assert_eq!(ds_red.pixel(0, 0).unwrap(), &[255, 0, 0, 255]);
    assert!(!ds_red.is_zero_tile(0, 0));

    // Indexed8：palette[0] == [0, 0, 0, 0] なら短絡して Tile::Zero
    let clear_pal = Palette {
        colors: vec![[0, 0, 0, 0], [255, 255, 255, 255]],
    };
    let idx_clear = Raster::zeroed(512, 512, PixelFormat::Indexed8, Some(clear_pal)).unwrap();
    let ds_clear = downscale(&idx_clear, 1, &NoMonitor, None).unwrap();
    assert!(ds_clear.is_zero_tile(0, 0));
}

// =========================================================================
// 3. mask.color_range v1：凍結式・16bit・透明除外・単調性・範囲描画
// =========================================================================

fn ref_color_range_8(
    rgba: [u8; 4],
    has_alpha: bool,
    target: [u8; 3],
    tol: u8,
    soft: u8,
    max_v: u16,
) -> u16 {
    if has_alpha && rgba[3] == 0 {
        return 0;
    }
    let dr = u64::from(rgba[0].abs_diff(target[0]));
    let dg = u64::from(rgba[1].abs_diff(target[1]));
    let db = u64::from(rgba[2].abs_diff(target[2]));
    let d = (dr * dr + dg * dg + db * db).isqrt();
    let t = u64::from(tol);
    let s = u64::from(soft);
    if d <= t {
        max_v
    } else if s == 0 || d >= t + s {
        0
    } else {
        round_div_u128(u128::from(t + s - d) * u128::from(max_v), u128::from(s)) as u16
    }
}

#[test]
fn e70_mask_color_range_exact_formula_16bit_transparency_and_region() {
    let eng = engine();

    // 1. Rgba8：透明画素 (a == 0) は tolerance=255 でも常に 0、それ以外は凍結式と完全一致
    let mut rgba_bytes = Vec::new();
    for i in 0..=255u8 {
        rgba_bytes.extend_from_slice(&[i, 128, 64, if i.is_multiple_of(17) { 0 } else { 255 }]);
    }
    let strip = Value::Image(Arc::new(Image {
        px: Raster::from_rows(256, 1, PixelFormat::Rgba8, None, &rgba_bytes).unwrap(),
        meta: ImageMeta::default(),
    }));
    let out8 = render_one(
        &eng,
        "mask.color_range",
        json!({ "color": [100, 128, 64], "tolerance": 20, "softness": 40, "format": "gray8" }),
        vec![strip.clone()],
    );
    let out16 = render_one(
        &eng,
        "mask.color_range",
        json!({ "color": [100, 128, 64], "tolerance": 20, "softness": 40, "format": "gray16" }),
        vec![strip.clone()],
    );
    let px8 = &image_of(&out8).px;
    let px16 = &image_of(&out16).px;
    for x in 0..256u32 {
        let i = x as u8;
        let p = [i, 128, 64, if i.is_multiple_of(17) { 0 } else { 255 }];
        assert_eq!(
            read_gray(px8, x, 0),
            ref_color_range_8(p, true, [100, 128, 64], 20, 40, 255)
        );
        assert_eq!(
            read_gray(px16, x, 0),
            ref_color_range_8(p, true, [100, 128, 64], 20, 40, 65_535)
        );
    }

    // 透明画素は color=[0,0,0], tolerance=255 でも 0
    let clear = Value::Image(Arc::new(Image {
        px: Raster::zeroed(300, 270, PixelFormat::Rgba8, None).unwrap(),
        meta: ImageMeta::default(),
    }));
    let out_clear = render_one(
        &eng,
        "mask.color_range",
        json!({ "color": [0, 0, 0], "tolerance": 255, "softness": 0 }),
        vec![clear],
    );
    let clear_px = &image_of(&out_clear).px;
    for ty in 0..clear_px.tiles_y() {
        for tx in 0..clear_px.tiles_x() {
            assert!(clear_px.is_zero_tile(tx, ty));
        }
    }

    // 2. softness 単調性（距離 0..=80 で単調非増加）
    let mut mono_bytes = Vec::new();
    for d in 0..=80u8 {
        mono_bytes.extend_from_slice(&[d, 0, 0]);
    }
    let mono = Value::Image(Arc::new(Image {
        px: Raster::from_rows(81, 1, PixelFormat::Rgb8, None, &mono_bytes).unwrap(),
        meta: ImageMeta::default(),
    }));
    let mono_out = render_one(
        &eng,
        "mask.color_range",
        json!({ "color": [0, 0, 0], "tolerance": 15, "softness": 45, "format": "gray16" }),
        vec![mono],
    );
    let mpx = &image_of(&mono_out).px;
    let mut prev = 65_535u16;
    for x in 0..=80 {
        let v = read_gray(mpx, x, 0);
        assert!(v <= prev, "x={x}: {v} > {prev}");
        prev = v;
    }
    assert_eq!(read_gray(mpx, 15, 0), 65_535);
    assert_eq!(read_gray(mpx, 60, 0), 0);

    // 3. 16 ビット入力の ×257 スケール＋範囲描画一致（fallbacks == 0）
    let src16 = InputGen::Noise {
        w: 300,
        h: 270,
        fmt: PixelFormat::Rgb16,
        seed: 420,
    }
    .generate()
    .unwrap();
    let g = multi_node_graph(
        "mask.color_range",
        1,
        json!({ "color": [128, 64, 192], "tolerance": 24, "softness": 32, "format": "gray16" }),
        1,
    )
    .unwrap();
    let plan = eng.compile(&g, &shapes(&src16)).unwrap();
    let full = eng
        .render(&plan, &plain(src16.clone()), &NoMonitor)
        .unwrap();
    let mut cache = NodeCache::new(0);
    let area = Area::rect(0, IRect::new(240, 240, 60, 30));
    let part = eng
        .render_area(
            &plan,
            &fin(src16.clone()),
            &mut cache,
            &AreaRequest {
                output: OutputId(0),
                area: area.clone(),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(part.stats.fallbacks, 0);
    check_region(&part.value, &full.outputs[0].value, &area).unwrap();

    // 全引数が Origin::Free
    let cr_op = eng
        .registry()
        .all()
        .into_iter()
        .find(|o| o.id() == "mask.color_range" && o.version() == 1)
        .unwrap();
    assert!(
        cr_op
            .schema()
            .params
            .iter()
            .all(|s| s.origin == kura_engine::op::Origin::Free)
    );
}

// =========================================================================
// 4. mask.fill v1：over == layer.blend・replace 乗算済み補間・形式昇格・共有
// =========================================================================

fn ref_fill_replace(b: [u32; 4], src: [u32; 4], o: u64, m: u64) -> [u32; 4] {
    let m_eff = round_div_u128(u128::from(o) * u128::from(m), 65_535);
    if m_eff == 0 {
        return b;
    }
    let w_s = u128::from(src[3]) * m_eff;
    let w_b = u128::from(b[3]) * (65_535 - m_eff);
    let w_out = w_s + w_b;
    let a_out = round_div_u128(w_out, 65_535) as u32;
    if a_out == 0 {
        return [0, 0, 0, 0];
    }
    [
        round_div_u128(u128::from(src[0]) * w_s + u128::from(b[0]) * w_b, w_out) as u32,
        round_div_u128(u128::from(src[1]) * w_s + u128::from(b[1]) * w_b, w_out) as u32,
        round_div_u128(u128::from(src[2]) * w_s + u128::from(b[2]) * w_b, w_out) as u32,
        a_out,
    ]
}

#[test]
fn e70_mask_fill_over_replace_format_promotion_and_zero_copy() {
    let eng = engine();

    // 1. "over" は layer.blend(base, image.blank(color), mask) と全形式で 1 ビット完全一致
    for fmt in [
        PixelFormat::Gray8,
        PixelFormat::GrayA8,
        PixelFormat::Rgb8,
        PixelFormat::Rgba8,
        PixelFormat::Gray16,
        PixelFormat::GrayA16,
        PixelFormat::Rgb16,
        PixelFormat::Rgba16,
        PixelFormat::Indexed8,
    ] {
        let base = InputGen::Noise {
            w: 40,
            h: 32,
            fmt,
            seed: 500 + fmt as u64,
        }
        .generate()
        .unwrap();
        let mask = InputGen::Noise {
            w: 40,
            h: 32,
            fmt: PixelFormat::Gray8,
            seed: 550,
        }
        .generate()
        .unwrap();
        // Gray 入力でも有彩色・無彩色両方チェック
        for color in [[200u8, 200, 200, 180], [220, 60, 30, 180]] {
            let fill_out = render_one(
                &eng,
                "mask.fill",
                json!({ "color": color, "opacity": 0.75, "blend": "over" }),
                vec![base.clone(), mask.clone()],
            );
            let blank_fmt = if color[0] == color[1] && color[1] == color[2] {
                "grayA8"
            } else {
                "rgba8"
            };
            let top = render_one(
                &eng,
                "image.blank",
                json!({ "width": 40, "height": 32, "format": blank_fmt, "color": color }),
                vec![],
            );
            let blend_out = render_one(
                &eng,
                "layer.blend",
                json!({ "mode": "normal", "opacity": 0.75 }),
                vec![base.clone(), top, mask.clone()],
            );
            assert_eq!(
                image_of(&fill_out).px.format(),
                image_of(&blend_out).px.format(),
                "{fmt:?} color={color:?}"
            );
            assert_eq!(
                fill_out.digest().unwrap(),
                blend_out.digest().unwrap(),
                "mask.fill(over) と layer.blend が食い違った: {fmt:?} color={color:?}"
            );
        }
    }

    // 2. "replace" の乗算済み重み補間：透明下地 [0,0,0,0] へ赤 [255,0,0,255] を 50% マスクで塗っても黒フリンジゼロ
    let clear_base = Value::Image(Arc::new(Image {
        px: Raster::from_rows(
            4,
            1,
            PixelFormat::Rgba8,
            None,
            &[
                0, 0, 0, 0, // 完全透明
                10, 20, 30, 0, // RGB 付き透明
                20, 180, 60, 128, // 半透明
                40, 80, 120, 255, // 不透明
            ],
        )
        .unwrap(),
        meta: ImageMeta::default(),
    }));
    let half_mask = Value::Image(Arc::new(Image {
        px: Raster::from_rows(4, 1, PixelFormat::Gray8, None, &[128, 0, 128, 255]).unwrap(),
        meta: ImageMeta::default(),
    }));
    let rep_out = render_one(
        &eng,
        "mask.fill",
        json!({ "color": [255, 0, 0, 255], "opacity": 1.0, "blend": "replace" }),
        vec![clear_base.clone(), half_mask],
    );
    let rpx = &image_of(&rep_out).px;
    // x=0：透明下地 + 赤 50% → [255, 0, 0, 128]（黒ずみなし！）
    assert_eq!(rpx.pixel(0, 0).unwrap(), &[255, 0, 0, 128]);
    // x=1：マスク 0 → 元の透明 RGB [10, 20, 30, 0] をそのまま保持
    assert_eq!(rpx.pixel(1, 0).unwrap(), &[10, 20, 30, 0]);
    // x=2：独立 u128 参照式と一致
    let want2 = ref_fill_replace([20, 180, 60, 128], [255, 0, 0, 255], 65_535, 128 * 257);
    assert_eq!(
        rpx.pixel(2, 0).unwrap(),
        &[
            want2[0] as u8,
            want2[1] as u8,
            want2[2] as u8,
            want2[3] as u8
        ]
    );
    // x=3：マスク 255 → 完全に赤
    assert_eq!(rpx.pixel(3, 0).unwrap(), &[255, 0, 0, 255]);

    // 3. 形式昇格表と恒等時の形式維持（Indexed8 含む）
    let rgb8 = InputGen::Noise {
        w: 16,
        h: 16,
        fmt: PixelFormat::Rgb8,
        seed: 560,
    }
    .generate()
    .unwrap();
    let gray8 = InputGen::Noise {
        w: 16,
        h: 16,
        fmt: PixelFormat::Gray8,
        seed: 561,
    }
    .generate()
    .unwrap();
    let idx8 = InputGen::Noise {
        w: 16,
        h: 16,
        fmt: PixelFormat::Indexed8,
        seed: 562,
    }
    .generate()
    .unwrap();
    let m16 = Value::Image(Arc::new(Image {
        px: Raster::filled(16, 16, PixelFormat::Gray8, None, &[255]).unwrap(),
        meta: ImageMeta::default(),
    }));
    // 恒等（opacity=0 または over+a=0）は Indexed8 を維持しビット一致
    for params in [
        json!({ "color": [255, 0, 0, 255], "opacity": 0.0, "blend": "replace" }),
        json!({ "color": [255, 0, 0, 0], "opacity": 1.0, "blend": "over" }),
    ] {
        let out = render_one(&eng, "mask.fill", params, vec![idx8.clone(), m16.clone()]);
        assert_eq!(image_of(&out).px.format(), PixelFormat::Indexed8);
        assert_eq!(out.digest().unwrap(), idx8.digest().unwrap());
    }
    // Gray8 + replace + 半透明灰 → GrayA8、Gray8 + over + 半透明灰 → Gray8
    assert_eq!(
        image_of(&render_one(
            &eng,
            "mask.fill",
            json!({ "color": [80, 80, 80, 128], "opacity": 1.0, "blend": "replace" }),
            vec![gray8.clone(), m16.clone()],
        ))
        .px
        .format(),
        PixelFormat::GrayA8
    );
    assert_eq!(
        image_of(&render_one(
            &eng,
            "mask.fill",
            json!({ "color": [80, 80, 80, 128], "opacity": 1.0, "blend": "over" }),
            vec![gray8.clone(), m16.clone()],
        ))
        .px
        .format(),
        PixelFormat::Gray8
    );
    // Rgb8 + replace + 半透明 → Rgba8（不透明黒 Tile::Zero はマスク外で [0,0,0,255] に展開され Tile::Zero 誤短絡しない）
    let black_rgb = Value::Image(Arc::new(Image {
        px: Raster::zeroed(512, 256, PixelFormat::Rgb8, None).unwrap(),
        meta: ImageMeta::default(),
    }));
    let small_mask = Value::Image(Arc::new(Image {
        px: Raster::filled(64, 64, PixelFormat::Gray8, None, &[255]).unwrap(),
        meta: ImageMeta::default(),
    }));
    let promoted = render_one(
        &eng,
        "mask.fill",
        json!({ "color": [255, 0, 0, 0], "opacity": 1.0, "blend": "replace" }),
        vec![black_rgb, small_mask.clone()],
    );
    let ppx = &image_of(&promoted).px;
    assert_eq!(ppx.format(), PixelFormat::Rgba8);
    assert_eq!(ppx.pixel(10, 10).unwrap(), &[0, 0, 0, 0]);
    assert_eq!(ppx.pixel(300, 10).unwrap(), &[0, 0, 0, 255]);
    assert!(!ppx.is_zero_tile(1, 0));

    // 4. マスク外・Tile::Zero マスクのタイルは O(1) で base タイルを共有
    let big_rgba = InputGen::Noise {
        w: 512,
        h: 256,
        fmt: PixelFormat::Rgba8,
        seed: 565,
    }
    .generate()
    .unwrap();
    let filled = render_one(
        &eng,
        "mask.fill",
        json!({ "color": [0, 255, 0, 200], "opacity": 1.0, "blend": "over" }),
        vec![big_rgba.clone(), small_mask],
    );
    assert!(
        image_of(&filled)
            .px
            .shares_tile(&image_of(&big_rgba).px, 1, 0),
        "マスク外のタイル (1, 0) は base と O(1) 共有するはず"
    );

    // 5. delta：形式変化（Rgb8 → Rgba8）が Area::All を返すこと
    let mut g0 = Graph::new_single();
    let m0 = push_node(
        &mut g0,
        "image.blank",
        json!({ "width": 8, "height": 8, "format": "gray8", "color": [255, 255, 255, 255] }),
        vec![],
    );
    let f0 = push_node(
        &mut g0,
        "mask.fill",
        json!({ "color": [255, 0, 0, 128], "opacity": 0.0, "blend": "replace" }),
        vec![PortRef::Input { id: InputId(0) }, PortRef::Node { id: m0 }],
    );
    g0.outputs[0].from = PortRef::Node { id: f0 };
    let mut g1 = g0.clone();
    g1.nodes[1].params["opacity"] = json!(1.0);
    let p0 = eng.compile(&g0, &shapes(&rgb8)).unwrap();
    let p1 = eng.compile(&g1, &shapes(&rgb8)).unwrap();
    let d = eng.delta(&p0, &fin(rgb8.clone()), &p1, &fin(rgb8)).unwrap();
    assert!(d.outputs[0].1.is_all(), "形式変化時の delta は Area::All");
}

// =========================================================================
// 5. mask.erase v1：アルファ昇格・ゼロタイル圧縮・既存透明 RGB 保持
// =========================================================================

#[test]
fn e70_mask_erase_alpha_promotion_zero_compaction_and_rgb_preservation() {
    let eng = engine();

    // 1. 不透明形式の自動アルファ昇格と恒等時（opacity == 0）の形式維持
    for &(in_fmt, want_fmt) in &[
        (PixelFormat::Gray8, PixelFormat::GrayA8),
        (PixelFormat::GrayA8, PixelFormat::GrayA8),
        (PixelFormat::Gray16, PixelFormat::GrayA16),
        (PixelFormat::GrayA16, PixelFormat::GrayA16),
        (PixelFormat::Rgb8, PixelFormat::Rgba8),
        (PixelFormat::Rgba8, PixelFormat::Rgba8),
        (PixelFormat::Rgb16, PixelFormat::Rgba16),
        (PixelFormat::Rgba16, PixelFormat::Rgba16),
        (PixelFormat::Indexed8, PixelFormat::Rgba8),
    ] {
        let base = InputGen::Noise {
            w: 24,
            h: 20,
            fmt: in_fmt,
            seed: 600 + in_fmt as u64,
        }
        .generate()
        .unwrap();
        let mask = InputGen::Noise {
            w: 24,
            h: 20,
            fmt: PixelFormat::Gray8,
            seed: 620,
        }
        .generate()
        .unwrap();
        let out = render_one(
            &eng,
            "mask.erase",
            json!({ "opacity": 0.6 }),
            vec![base.clone(), mask.clone()],
        );
        assert_eq!(image_of(&out).px.format(), want_fmt, "{in_fmt:?}");

        let id_out = render_one(
            &eng,
            "mask.erase",
            json!({ "opacity": 0.0 }),
            vec![base.clone(), mask],
        );
        assert_eq!(image_of(&id_out).px.format(), in_fmt);
        assert_eq!(id_out.digest().unwrap(), base.digest().unwrap());
    }

    // 2. 既存透明 RGB 保持 vs 新規完全消去 [0,0,0,0] ＋ タイル全消去の Tile::Zero 圧縮
    let base = Value::Image(Arc::new(Image {
        px: Raster::from_rows(
            4,
            1,
            PixelFormat::Rgba8,
            None,
            &[
                123, 45, 67, 0, // 元から a_in == 0 → RGB 保持
                200, 100, 50, 255, // m == 255 で新規完全消去 → [0, 0, 0, 0]
                200, 100, 50, 200, // m == 128 で半消去 → RGB 保持、a のみ減衰
                90, 80, 70, 0, // m == 0 → RGB 保持
            ],
        )
        .unwrap(),
        meta: ImageMeta::default(),
    }));
    let mask = Value::Image(Arc::new(Image {
        px: Raster::from_rows(4, 1, PixelFormat::Gray8, None, &[255, 255, 128, 0]).unwrap(),
        meta: ImageMeta::default(),
    }));
    let erased = render_one(
        &eng,
        "mask.erase",
        json!({ "opacity": 1.0 }),
        vec![base, mask],
    );
    let epx = &image_of(&erased).px;
    assert_eq!(epx.pixel(0, 0).unwrap(), &[123, 45, 67, 0]);
    assert_eq!(epx.pixel(1, 0).unwrap(), &[0, 0, 0, 0]);
    let want_a2 = round_div_u128(200 * (65_535 - 128 * 257), 65_535) as u8;
    assert_eq!(epx.pixel(2, 0).unwrap(), &[200, 100, 50, want_a2]);
    assert_eq!(epx.pixel(3, 0).unwrap(), &[90, 80, 70, 0]);

    // タイル全体を消去すると Tile::Zero へ再圧縮される＋マスク外タイルは共有
    let two_tile = Value::Image(Arc::new(Image {
        px: Raster::filled(512, 256, PixelFormat::Rgba8, None, &[200, 150, 100, 255]).unwrap(),
        meta: ImageMeta::default(),
    }));
    let left_full = Value::Image(Arc::new(Image {
        px: Raster::filled(256, 256, PixelFormat::Gray8, None, &[255]).unwrap(),
        meta: ImageMeta::default(),
    }));
    let erased2 = render_one(
        &eng,
        "mask.erase",
        json!({ "opacity": 1.0 }),
        vec![two_tile.clone(), left_full.clone()],
    );
    let e2px = &image_of(&erased2).px;
    assert!(e2px.is_zero_tile(0, 0), "全消去された左タイルは Tile::Zero");
    assert!(
        e2px.shares_tile(&image_of(&two_tile).px, 1, 0),
        "マスク外の右タイルは base と O(1) 共有"
    );

    // 不透明黒 Rgb8 の Tile::Zero はマスク外で [0,0,0,255] に昇格し Tile::Zero に誤短絡しない
    let black_rgb = Value::Image(Arc::new(Image {
        px: Raster::zeroed(512, 256, PixelFormat::Rgb8, None).unwrap(),
        meta: ImageMeta::default(),
    }));
    let erased_rgb = render_one(
        &eng,
        "mask.erase",
        json!({ "opacity": 1.0 }),
        vec![black_rgb, left_full],
    );
    let erpx = &image_of(&erased_rgb).px;
    assert_eq!(erpx.format(), PixelFormat::Rgba8);
    assert!(erpx.is_zero_tile(0, 0), "全消去された左タイルは Tile::Zero");
    assert!(!erpx.is_zero_tile(1, 0), "マスク外不透明黒は [0,0,0,255]");
    assert_eq!(erpx.pixel(300, 10).unwrap(), &[0, 0, 0, 255]);
}

// =========================================================================
// 6. マスク付き調整ダイヤモンド E18 / E31 / E32 / E4 結合検証
// =========================================================================

#[test]
fn e70_masked_adjustment_diamond_e18_e31_e32_e4_integration() {
    let eng = engine();
    let photo = InputGen::Photo {
        w: 512,
        h: 384,
        seed: 71,
    }
    .generate()
    .unwrap();

    // ダイヤモンド A：mask.wand(contiguous=true) → mask.refine → layer.blend(base, adjust.exposure(base), mask)
    // ＋ 下流に mask.fill / mask.erase を重ねた実戦的マスク文書
    let build_diamond = |ev: f64, feather: f64, wand_contig: bool| {
        let mut g = Graph::new_single();
        let adj = push_node(
            &mut g,
            "adjust.exposure",
            json!({ "ev": ev }),
            vec![PortRef::Input { id: InputId(0) }],
        );
        let wand = push_node(
            &mut g,
            "mask.wand",
            json!({
                "at": { "x": 120, "y": 100 },
                "tolerance": 36,
                "connectivity": "four",
                "contiguous": wand_contig,
            }),
            vec![PortRef::Input { id: InputId(0) }],
        );
        let refine = push_node(
            &mut g,
            "mask.refine",
            json!({ "morph": 3, "feather": feather, "invert": false }),
            vec![PortRef::Node { id: wand }],
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            json!({ "mode": "normal", "opacity": 0.85 }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: adj },
                PortRef::Node { id: refine },
            ],
        );
        let cr = push_node(
            &mut g,
            "mask.color_range",
            json!({ "color": [180, 120, 90], "tolerance": 30, "softness": 24 }),
            vec![PortRef::Node { id: blend }],
        );
        let fill = push_node(
            &mut g,
            "mask.fill",
            json!({ "color": [30, 80, 160, 180], "opacity": 0.4, "blend": "over" }),
            vec![PortRef::Node { id: blend }, PortRef::Node { id: cr }],
        );
        let erase = push_node(
            &mut g,
            "mask.erase",
            json!({ "opacity": 0.25 }),
            vec![PortRef::Node { id: fill }, PortRef::Node { id: refine }],
        );
        g.outputs[0].from = PortRef::Node { id: erase };
        (g, adj, wand, refine, cr)
    };

    let (g1, adj_id, wand_id, refine_id, cr_id) = build_diamond(0.8, 4.0, true);
    let (g2, _, _, _, _) = build_diamond(-0.4, 4.0, true);
    let p1 = eng.compile(&g1, &shapes(&photo)).unwrap();
    let p2 = eng.compile(&g2, &shapes(&photo)).unwrap();

    // E18：render_area（タイル跨ぎ部分矩形＋Base 継ぎはぎ）が render と完全一致、fallbacks == 0
    let full1 = eng.render(&p1, &plain(photo.clone()), &NoMonitor).unwrap();
    let full2 = eng.render(&p2, &plain(photo.clone()), &NoMonitor).unwrap();
    let fi = fin(photo.clone());
    let mut cache = NodeCache::new(64 * 1024 * 1024);
    for rect in [
        IRect::new(0, 0, 200, 200),
        IRect::new(220, 220, 200, 140),
        IRect::new(256, 0, 256, 384),
    ] {
        let area = Area::rect(0, rect);
        let part = eng
            .render_area(
                &p1,
                &fi,
                &mut cache,
                &AreaRequest {
                    output: OutputId(0),
                    area: area.clone(),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(part.stats.fallbacks, 0);
        check_region(&part.value, &full1.outputs[0].value, &area).unwrap();
    }

    // E31：ev 変更時の delta が全変更画素を覆い、継ぎはぎ render_area が完全一致
    let delta = eng.delta(&p1, &fi, &p2, &fi).unwrap();
    let full1_area = eng
        .render_area(
            &p1,
            &fi,
            &mut cache,
            &AreaRequest {
                output: OutputId(0),
                area: Area::All,
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    let patched = eng
        .render_area(
            &p2,
            &fi,
            &mut cache,
            &AreaRequest {
                output: OutputId(0),
                area: Area::All,
            },
            Some(&Base {
                value: &full1_area.value,
                changed: &delta.outputs[0].1,
            }),
            &NoMonitor,
        )
        .unwrap();
    check_region(&patched.value, &full2.outputs[0].value, &Area::All).unwrap();

    // E32：plan_level(2) で contiguous=true の mask.wand のみ等倍に残り、adjust.exposure と mask.color_range はレベル 2
    let lp1 = eng.plan_level(&p1, 2).unwrap();
    assert!(lp1.fallback.is_none());
    assert_eq!(lp1.plan.node_level(wand_id), Some(0));
    assert_eq!(lp1.plan.node_level(adj_id), Some(2));
    assert_eq!(lp1.plan.node_level(refine_id), Some(2));
    assert_eq!(lp1.plan.node_level(cr_id), Some(2));
    // Input(0)（adj・blend が共有）と wand（refine が参照）の境界 2 箇所に共有 Downscale 継ぎ目が入る
    assert_eq!(lp1.seams.len(), 2);
    assert!(
        lp1.seams
            .iter()
            .any(|(p, _)| *p == PortRef::Input { id: InputId(0) })
    );
    assert!(
        lp1.seams
            .iter()
            .any(|(p, _)| *p == PortRef::Node { id: wand_id })
    );

    // 1/3/16 スレッド決定性
    let mut digests = Vec::new();
    for threads in [1usize, 3, 16] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        let d = pool.install(|| {
            let mut c = NodeCache::new(64 * 1024 * 1024);
            eng.render_cached(
                &lp1.plan,
                &fi,
                &mut c,
                &RenderOptions {
                    verify_hits: true,
                    ..RenderOptions::default()
                },
                &NoMonitor,
            )
            .unwrap()
            .outputs[0]
                .value
                .digest()
                .unwrap()
        });
        digests.push(d);
    }
    assert_eq!(digests[0], digests[1]);
    assert_eq!(digests[1], digests[2]);

    // contiguous=false（Preview::Scaled）のときは等倍ユーザーノード 0 個（Input(0) の入口縮小 1 箇所のみ）で全ノードがレベル 2
    let (g_scaled, _, wand_scaled_id, _, _) = build_diamond(0.8, 4.0, false);
    let p_scaled = eng.compile(&g_scaled, &shapes(&photo)).unwrap();
    let lp_scaled = eng.plan_level(&p_scaled, 2).unwrap();
    assert!(lp_scaled.fallback.is_none());
    assert_eq!(lp_scaled.seam, None);
    assert_eq!(lp_scaled.plan.node_level(wand_scaled_id), Some(2));
    assert_eq!(lp_scaled.seams.len(), 1);
    assert_eq!(lp_scaled.seams[0].0, PortRef::Input { id: InputId(0) });

    // E4：EditSession（エディタ経路）と batch（compile + render）が計画・ダイジェスト・PNG バイト列で完全一致
    let mut sess =
        EditSession::open(&eng, &g1, Digest::default(), HistoryLimits::default()).unwrap();
    sess.commit(
        &eng,
        Edit::SetParam {
            node: adj_id,
            key: "ev".into(),
            value: json!(-0.4),
        },
        CommitMode::Step,
    )
    .unwrap();
    let snap_plan = eng
        .compile_snapshot(sess.current(), &shapes(&photo), None)
        .unwrap();
    let mut ed_cache = NodeCache::new(64 * 1024 * 1024);
    let ed_out = eng
        .render_cached(
            &snap_plan,
            &fi,
            &mut ed_cache,
            &RenderOptions {
                digests: true,
                verify_hits: true,
                ..RenderOptions::default()
            },
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        ed_out.outputs[0].value.digest().unwrap(),
        full2.outputs[0].value.digest().unwrap()
    );
    let codecs = kura_engine::codec::CodecSet::pinned();
    let png_ed = codecs
        .encode_bytes(&ed_out.outputs[0].value, "png", &json!({}), &NoMonitor)
        .unwrap();
    let png_batch = codecs
        .encode_bytes(&full2.outputs[0].value, "png", &json!({}), &NoMonitor)
        .unwrap();
    assert_eq!(
        png_ed.0, png_batch.0,
        "E4: エディタ経路と一括経路の PNG バイト列一致"
    );
}
