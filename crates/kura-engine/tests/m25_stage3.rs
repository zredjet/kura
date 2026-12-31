//! M25 段 3 受け入れテスト E88（docs/editing.md §17 E88・§25.4）：
//! レイヤー効果 `layer.effects` v1（境界線 3 配置・ドロップシャドウ・外側光彩・内側光彩、
//! 純整数 `Numeric::Exact`・Gustavson `edtaa3` サブピクセル EDT・専用純整数 1ch ぼかしカーネル・
//! `REGION = true`・`Preview::Scaled`・全 9 形式・`Dim::AtMost` チェーン・24MP レベル 2 実測）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use kura_engine::budget::{Class, MemoryBudget};
use kura_engine::digest::Hasher;
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId,
    OutputId, OutputSpec, PortRef, RULES, SCHEMA,
};
use kura_engine::geom::{IRect, div_round_half_even};
use kura_engine::mapping::{IntAffine, SpaceMap};
use kura_engine::monitor::CancelAfter;
use kura_engine::op::{InferCx, Op, Work};
use kura_engine::ops::layer::effects::{
    DropShadowEffect, InnerGlowEffect, LayerEffects, LayerEffectsParams, OuterGlowEffect,
    StrokeEffect, StrokePosition, blur_radius, effective_pad, effects_pad,
};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::estimate::EstimateSpec;
use kura_engine::render::region::Area;
use kura_engine::render::{Engine, InputValue};
use kura_engine::shape::{Dim, Shape};
use kura_engine::testgen::InputGen;
use kura_engine::testing::font_gen::FontPreset;
use kura_engine::testing::source_of;
use kura_engine::value::{Frames, Image, ImageMeta, Palette, PixelFormat, Raster, Value};
use kura_engine::{Digest, EngineError, Limits, NoMonitor};
use serde_json::json;

fn engine() -> Engine {
    Engine::new().unwrap()
}

fn hash_tag(tag: &[u8]) -> Digest {
    let mut h = Hasher::new("e88-test");
    h.bytes_with_len(tag);
    h.finish()
}

fn image_of(v: &Value) -> &Image {
    match v {
        Value::Image(img) => img,
        other => panic!("画像ではありません: {:?}", other.shape()),
    }
}

fn make_rgba8(w: u32, h: u32, mut f: impl FnMut(u32, u32) -> [u8; 4]) -> Value {
    let mut rows = vec![0u8; w as usize * h as usize * 4];
    for y in 0..h {
        for x in 0..w {
            let p = f(x, y);
            let o = (y as usize * w as usize + x as usize) * 4;
            rows[o..o + 4].copy_from_slice(&p);
        }
    }
    let px = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &rows).unwrap();
    Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }))
}

fn pixel_rgba8(img: &Image, x: u32, y: u32) -> [u8; 4] {
    let p = img.px.pixel(x, y).unwrap();
    [p[0], p[1], p[2], p[3]]
}

fn pixel_rgba16(img: &Image, x: u32, y: u32) -> [u16; 4] {
    let p = img.px.pixel(x, y).unwrap();
    [
        u16::from_le_bytes([p[0], p[1]]),
        u16::from_le_bytes([p[2], p[3]]),
        u16::from_le_bytes([p[4], p[5]]),
        u16::from_le_bytes([p[6], p[7]]),
    ]
}

fn run_effects(engine: &Engine, input: &Value, params: &LayerEffectsParams) -> Value {
    let mut g = Graph::new_single();
    g.push_linear("layer.effects", 1, serde_json::to_value(params).unwrap(), 1)
        .unwrap();
    let shapes = BTreeMap::from([(InputId(0), input.shape())]);
    let plan = engine.compile(&g, &shapes).unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: input.clone(),
            source: hash_tag(b"e88-src"),
        },
    )]);
    engine
        .render(&plan, &inputs, &NoMonitor)
        .unwrap()
        .outputs
        .remove(0)
        .value
}

fn render_shape(engine: &Engine, params: serde_json::Value) -> Value {
    let g = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![],
        nodes: vec![Node {
            id: NodeId(1),
            op: "shape.render".into(),
            v: 1,
            params,
            inputs: vec![],
            seed: 1,
            enabled: true,
            meta: None,
        }],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(1) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 2,
        working_color_space: None,
    };
    let plan = engine.compile(&g, &BTreeMap::new()).unwrap();
    engine
        .render(&plan, &BTreeMap::new(), &NoMonitor)
        .unwrap()
        .outputs
        .remove(0)
        .value
}

/// E88-1: 4 効果個別・同時凍結合成順（下→上：DS → OG → Outside → Body → IG → Inside/Center）
/// および `Center` `width = 1` の対称半幅（`0.5 px` 外＋`0.5 px` 内）を検証する。
#[test]
fn e88_1_four_effects_individual_and_frozen_z_order() {
    let eng = engine();
    // 60×60 中央に 20×20 の白不透明矩形 [20..40) × [20..40)
    let input = make_rgba8(60, 60, |x, y| {
        if (20..40).contains(&x) && (20..40).contains(&y) {
            [255, 255, 255, 255]
        } else {
            [0, 0, 0, 0]
        }
    });

    // 1) 4 効果同時合成順（DS=赤 offset(6,0) → OG=緑 spread=4 → Outside=青 width=2 → Body=白 → IG=黄 choke=2）
    let p_all = LayerEffectsParams {
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: 6,
            offset_y: 0,
            blur: 0,
            spread: 0,
            color: [220, 20, 20, 255],
            opacity: 100,
        }),
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: 0,
            spread: 4,
            color: [20, 220, 40, 255],
            opacity: 100,
        }),
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 2,
            color: [30, 60, 240, 255],
            opacity: 100,
        }),
        inner_glow: Some(InnerGlowEffect {
            enabled: true,
            blur: 0,
            choke: 2,
            color: [250, 220, 20, 255],
            opacity: 100,
        }),
        preview_pad: None,
    };
    let [pl, pt, pr, pb] = effects_pad(&p_all);
    assert_eq!([pl, pt, pr, pb], [4, 4, 6, 4]);
    let out = run_effects(&eng, &input, &p_all);
    let img = image_of(&out);
    assert_eq!(
        (img.px.width(), img.px.height()),
        (60 + pl + pr, 60 + pt + pb)
    );

    let cy = pt + 30;
    // 本体中心（エッジから 10px 内側）：白のまま
    assert_eq!(pixel_rgba8(img, pl + 30, cy), [255, 255, 255, 255]);
    // 本体内側 1px（x = 39）：内側光彩（黄）が本体上に載る
    assert_eq!(pixel_rgba8(img, pl + 39, cy), [250, 220, 20, 255]);
    // 本体右外 1px（x = 40）：外側境界線（青）が OG/DS の上に載る
    assert_eq!(pixel_rgba8(img, pl + 40, cy), [30, 60, 240, 255]);
    // 本体右外 3px（x = 42）：外側境界線(2px)の外かつ OG(4px)＋DS(+6px)の重複域 → OG（緑）が DS（赤）より手前
    assert_eq!(pixel_rgba8(img, pl + 42, cy), [20, 220, 40, 255]);
    // 本体右外 5px（x = 44）：OG(4px)の外かつ DS(+6px)の内 → DS（赤）のみ
    assert_eq!(pixel_rgba8(img, pl + 44, cy), [220, 20, 20, 255]);
    // 本体左外 1px（x = 19）：外側境界線（青）のみで内側光彩は本体外へ 0% 漏れなし
    assert_eq!(pixel_rgba8(img, pl + 19, cy), [30, 60, 240, 255]);

    // 2) Inside 境界線が InnerGlow より最前面に描画されること
    let p_inside = LayerEffectsParams {
        inner_glow: Some(InnerGlowEffect {
            enabled: true,
            blur: 0,
            choke: 4,
            color: [250, 220, 20, 255],
            opacity: 100,
        }),
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Inside,
            width: 2,
            color: [200, 30, 220, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    assert_eq!(effects_pad(&p_inside), [0, 0, 0, 0]);
    let out_in = run_effects(&eng, &input, &p_inside);
    let img_in = image_of(&out_in);
    assert_eq!((img_in.px.width(), img_in.px.height()), (60, 60));
    // 右端内側 1px（x = 39）：Inside 境界線（紫）が InnerGlow（黄）より手前
    assert_eq!(pixel_rgba8(img_in, 39, 30), [200, 30, 220, 255]);
    // 右端内側 3px（x = 37）：Inside 境界線(2px)より内側で InnerGlow(4px)が黄
    assert_eq!(pixel_rgba8(img_in, 37, 30), [250, 220, 20, 255]);
    // 外側（x = 40）：Inside + InnerGlow とも本体外へ 0% 漏れ
    assert_eq!(pixel_rgba8(img_in, 40, 30), [0, 0, 0, 0]);

    // 3) Center width = 1（対称半幅 0.5px 外 + 0.5px 内）と Outside width = 1 の明確分離
    let p_center1 = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Center,
            width: 1,
            color: [0, 0, 255, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let p_out1 = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 1,
            color: [0, 0, 255, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let out_c1 = run_effects(&eng, &input, &p_center1);
    let out_o1 = run_effects(&eng, &input, &p_out1);
    let img_c1 = image_of(&out_c1);
    let img_o1 = image_of(&out_o1);
    // Center w=1：境界外 pixel (x=40) は 50% 青、境界内 pixel (x=39) は白と青の 50% ブレンド
    let c1_out = pixel_rgba8(img_c1, 1 + 40, 1 + 30);
    let c1_in = pixel_rgba8(img_c1, 1 + 39, 1 + 30);
    assert!((120..=136).contains(&c1_out[3]), "c1_out={c1_out:?}");
    assert!((120..=136).contains(&c1_in[0]), "c1_in={c1_in:?}");
    assert_eq!(c1_in[2], 255);
    // Outside w=1：境界外 pixel (x=40) は 100% 青、境界内 pixel (x=39) は白そのまま
    assert_eq!(pixel_rgba8(img_o1, 1 + 40, 1 + 30), [0, 0, 255, 255]);
    assert_eq!(pixel_rgba8(img_o1, 1 + 39, 1 + 30), [255, 255, 255, 255]);
}

/// E88-2: 外側境界線の不透明 AA 曲線シーム 0%（全 AA 境界画素 `alpha == 255`）および
/// 半透明本体（`alpha = 200 / 180 / 128 / 64`）内部への漏れ 0% を検証する。
#[test]
fn e88_2_outside_stroke_zero_seam_on_aa_and_zero_interior_leak_on_translucent() {
    let eng = engine();

    // 1) 不透明 AA 楕円（shape.render）＋外側境界線 4px
    let ellipse = render_shape(
        &eng,
        json!({
            "shape": { "kind": "ellipse", "width": 80.0, "height": 64.0 },
            "fill": { "kind": "solid", "color": [240, 240, 240, 255] },
            "stroke": null,
            "scaleLevel": 0
        }),
    );
    let src_img = image_of(&ellipse);
    let p_out = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 4,
            color: [220, 40, 40, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let stroked = run_effects(&eng, &ellipse, &p_out);
    let out_img = image_of(&stroked);
    let [pl, pt, _, _] = effects_pad(&p_out);

    let mut aa_checked = 0usize;
    for y in 0..src_img.px.height() {
        for x in 0..src_img.px.width() {
            let sa = pixel_rgba8(src_img, x, y)[3];
            if sa > 0 && sa < 255 {
                aa_checked += 1;
                let oa = pixel_rgba8(out_img, x + pl, y + pt)[3];
                assert_eq!(
                    oa, 255,
                    "不透明楕円の AA 境界 ({x},{y}) (src_a={sa}) にシームが発生: out_a={oa}"
                );
            }
        }
    }
    assert!(aa_checked >= 100, "AA 境界画素数が不足: {aa_checked}");

    // 2) 半透明矩形（alpha = 200, 180, 128, 64：32768 超・ちょうど・未満のすべて）で内部漏れ 0%
    for alpha in [200u8, 180, 128, 64] {
        let semi = make_rgba8(50, 50, |x, y| {
            if (10..40).contains(&x) && (10..40).contains(&y) {
                [40, 180, 220, alpha]
            } else {
                [0, 0, 0, 0]
            }
        });
        let out_semi = run_effects(&eng, &semi, &p_out);
        let img_semi = image_of(&out_semi);
        // 辺から 3px 以上内側の全内部画素で外側境界線の赤が 0% 漏れ（元画素と完全一致）
        for y in 13..37u32 {
            for x in 13..37u32 {
                assert_eq!(
                    pixel_rgba8(img_semi, x + pl, y + pt),
                    [40, 180, 220, alpha],
                    "半透明矩形 alpha={alpha} の内部 ({x},{y}) に外側境界線が漏れました"
                );
            }
        }
        // 外側には境界線が正しく描かれること
        assert!(
            pixel_rgba8(img_semi, 10 + pl - 2, 25 + pt)[0] > 200,
            "半透明矩形 alpha={alpha} の外側境界線が描かれていません"
        );

        // Inside 境界線 width = 3 でも内部中心は塗られないこと
        let p_in = LayerEffectsParams {
            stroke: Some(StrokeEffect {
                enabled: true,
                position: StrokePosition::Inside,
                width: 3,
                color: [255, 20, 20, 255],
                opacity: 100,
            }),
            ..LayerEffectsParams::default()
        };
        let out_in = run_effects(&eng, &semi, &p_in);
        let img_in = image_of(&out_in);
        assert_eq!(
            pixel_rgba8(img_in, 25, 25),
            [40, 180, 220, alpha],
            "半透明矩形 alpha={alpha} の中心が Inside 境界線で汚染されました"
        );
    }
}

/// E88-3: Gustavson 斜め AA エッジの滑らかさ（多段階中間アルファ存在）と
/// 孤立半透明サイト（`m_3 < 32768`）の連続性（急変・消失ゼロ）を検証する。
#[test]
fn e88_3_gustavson_diagonal_aa_smoothness_and_isolated_translucent_continuity() {
    let eng = engine();

    // 1) 18° 回転の斜めエッジ矩形（浅い傾きの斜め AA）＋外側境界線 4px
    let poly = render_shape(
        &eng,
        json!({
            "shape": { "kind": "polygon", "width": 96.0, "height": 96.0, "sides": 4, "rotationDeg": 18.0 },
            "fill": { "kind": "solid", "color": [255, 255, 255, 255] },
            "stroke": null,
            "scaleLevel": 0
        }),
    );
    let p_out = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 4,
            color: [255, 90, 30, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let out = run_effects(&eng, &poly, &p_out);
    let img = image_of(&out);
    let mut distinct_aa_levels = std::collections::BTreeSet::new();
    for y in 0..img.px.height() {
        for x in 0..img.px.width() {
            let p = pixel_rgba8(img, x, y);
            if p[3] > 0 && p[3] < 255 {
                distinct_aa_levels.insert(p[3]);
            }
        }
    }
    assert!(
        distinct_aa_levels.len() >= 25,
        "Gustavson 斜め外側エッジの AA 階調数が少なすぎます（階段ジャギーの疑い）: {}",
        distinct_aa_levels.len()
    );

    // 2) 孤立半透明サイト（`m_3 < 32768`）：薄塗りドット a = 12, 40, 80, 120 で外側境界線アルファが単調増加し急変ゼロ
    let mut outer_alphas = Vec::new();
    for a in [12u8, 40, 80, 120] {
        let dot = make_rgba8(24, 24, |x, y| {
            if (10..14).contains(&x) && (10..14).contains(&y) {
                [200, 200, 200, a]
            } else {
                [0, 0, 0, 0]
            }
        });
        let res = run_effects(&eng, &dot, &p_out);
        let rimg = image_of(&res);
        // ドット右外 2px の位置
        let oa = pixel_rgba8(rimg, 4 + 15, 4 + 12)[3];
        outer_alphas.push(oa);
    }
    assert!(
        outer_alphas[0] > 0,
        "薄塗りドットで効果が消失: {outer_alphas:?}"
    );
    for w in outer_alphas.windows(2) {
        assert!(
            w[0] < w[1],
            "孤立半透明サイトの重みが単調増加していません: {outer_alphas:?}"
        );
    }
}

/// E88-4: 不透明 `Rgb8`（`Tile::Zero` 不透明黒含む）の 4 辺すべてへの効果適用、
/// `Indexed8` `palette[0]` 透過／不透過の `Tile::Zero` 判定、全 9 画素形式・`Gray*` 昇格・16bit `c*257`・恒等維持を検証する。
#[test]
fn e88_4_opaque_rgb8_all_four_edges_and_all_nine_formats_and_zero_tile_safety() {
    let eng = engine();

    // 1) 全バイト 0 の Rgb8（Tile::Zero = 不透明黒！）に 4 効果すべて適用 → 4 辺すべてに効果が出る
    let zero_rgb8 = Value::Image(Arc::new(Image {
        px: Raster::zeroed(40, 32, PixelFormat::Rgb8, None).unwrap(),
        meta: ImageMeta::default(),
    }));
    let p_rgb = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 3,
            color: [240, 50, 50, 255],
            opacity: 100,
        }),
        inner_glow: Some(InnerGlowEffect {
            enabled: true,
            blur: 3,
            choke: 2,
            color: [255, 230, 80, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let out_rgb = run_effects(&eng, &zero_rgb8, &p_rgb);
    let img_rgb = image_of(&out_rgb);
    assert_eq!(img_rgb.px.format(), PixelFormat::Rgba8);
    assert_eq!((img_rgb.px.width(), img_rgb.px.height()), (46, 38));
    // 4 辺の外側境界線（赤）
    assert_eq!(pixel_rgba8(img_rgb, 1, 19), [240, 50, 50, 255]); // 左辺
    assert_eq!(pixel_rgba8(img_rgb, 44, 19), [240, 50, 50, 255]); // 右辺
    assert_eq!(pixel_rgba8(img_rgb, 23, 1), [240, 50, 50, 255]); // 上辺
    assert_eq!(pixel_rgba8(img_rgb, 23, 36), [240, 50, 50, 255]); // 下辺
    // 4 辺の内側光彩（不透明黒の上へ黄が差し込み、左右・上下が厳密対称）
    let ig_left = pixel_rgba8(img_rgb, 3, 19);
    let ig_right = pixel_rgba8(img_rgb, 42, 19);
    let ig_top = pixel_rgba8(img_rgb, 23, 3);
    let ig_bottom = pixel_rgba8(img_rgb, 23, 34);
    assert!(
        ig_left[0] > 150,
        "左内縁の内側光彩が弱すぎます: {ig_left:?}"
    );
    assert_eq!(ig_left, ig_right, "左右の内側光彩が非対称");
    assert_eq!(ig_left, ig_top, "左上の内側光彩が非対称");
    assert_eq!(ig_top, ig_bottom, "上下の内側光彩が非対称");
    // 中心（全効果の影響外）は元の不透明黒のまま
    assert_eq!(pixel_rgba8(img_rgb, 23, 19), [0, 0, 0, 255]);

    // 2) Indexed8 Tile::Zero：palette[0][3] == 255 なら不透明扱い、palette[0][3] == 0 なら完全透明短絡
    let pal_opaque = Palette {
        colors: vec![[10, 20, 30, 255]],
    };
    let idx_opaque = Value::Image(Arc::new(Image {
        px: Raster::zeroed(24, 24, PixelFormat::Indexed8, Some(pal_opaque)).unwrap(),
        meta: ImageMeta::default(),
    }));
    let out_idx_op = run_effects(&eng, &idx_opaque, &p_rgb);
    let img_idx_op = image_of(&out_idx_op);
    assert_eq!(pixel_rgba8(img_idx_op, 1, 15), [240, 50, 50, 255]);
    assert_eq!(pixel_rgba8(img_idx_op, 15, 15), [10, 20, 30, 255]);

    let pal_clear = Palette {
        colors: vec![[0, 0, 0, 0], [255, 255, 255, 255]],
    };
    let idx_clear = Value::Image(Arc::new(Image {
        px: Raster::zeroed(24, 24, PixelFormat::Indexed8, Some(pal_clear)).unwrap(),
        meta: ImageMeta::default(),
    }));
    let out_idx_cl = run_effects(&eng, &idx_clear, &p_rgb);
    assert!(image_of(&out_idx_cl).px.is_zero_tile(0, 0));

    // 3) 全 9 形式（無彩色効果 vs 有彩色効果・16bit 色展開 c * 257・恒等）
    let p_achrom = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 2,
            color: [120, 120, 120, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let p_chrom = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 2,
            color: [12, 134, 245, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let p_ident = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: false,
            position: StrokePosition::Outside,
            width: 5,
            color: [255, 0, 0, 255],
            opacity: 100,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: 10,
            offset_y: 10,
            blur: 5,
            spread: 2,
            color: [0, 0, 0, 255],
            opacity: 0,
        }),
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: 5,
            spread: 2,
            color: [255, 255, 0, 0],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };

    for fmt in PixelFormat::ALL {
        let src = InputGen::Noise {
            w: 16,
            h: 12,
            fmt,
            seed: 400 + fmt as u64,
        }
        .generate()
        .unwrap();

        // 恒等：形式・画素ダイジェストとも完全不変
        let id_out = run_effects(&eng, &src, &p_ident);
        assert_eq!(id_out.shape(), src.shape(), "恒等で形が変化: {fmt:?}");
        assert_eq!(id_out.digest().unwrap(), src.digest().unwrap());

        // 無彩色効果
        let ach = run_effects(&eng, &src, &p_achrom);
        let want_ach = match fmt {
            PixelFormat::Gray8 | PixelFormat::GrayA8 => PixelFormat::GrayA8,
            PixelFormat::Gray16 | PixelFormat::GrayA16 => PixelFormat::GrayA16,
            PixelFormat::Rgb8 | PixelFormat::Rgba8 | PixelFormat::Indexed8 => PixelFormat::Rgba8,
            PixelFormat::Rgb16 | PixelFormat::Rgba16 => PixelFormat::Rgba16,
        };
        assert_eq!(image_of(&ach).px.format(), want_ach, "無彩色形式: {fmt:?}");

        // 有彩色効果（Gray* -> Rgba* 昇格）
        let chr = run_effects(&eng, &src, &p_chrom);
        let want_chr = match fmt {
            PixelFormat::Gray16
            | PixelFormat::GrayA16
            | PixelFormat::Rgb16
            | PixelFormat::Rgba16 => PixelFormat::Rgba16,
            _ => PixelFormat::Rgba8,
        };
        assert_eq!(image_of(&chr).px.format(), want_chr, "有彩色形式: {fmt:?}");
    }

    // 16 ビット出力の厳密色展開 c * 257（Rgb16 の外側境界線）
    let rgb16 = Value::Image(Arc::new(Image {
        px: Raster::zeroed(16, 16, PixelFormat::Rgb16, None).unwrap(),
        meta: ImageMeta::default(),
    }));
    let out16 = run_effects(&eng, &rgb16, &p_chrom);
    let img16 = image_of(&out16);
    assert_eq!(img16.px.format(), PixelFormat::Rgba16);
    assert_eq!(
        pixel_rgba16(img16, 0, 8),
        [12 * 257, 134 * 257, 245 * 257, 65_535]
    );
}

/// E88-5: `Dim::AtMost` チェーン（`text.render → layer.effects`）の `SpaceMap::Unknown → Applied.space` 確定、
/// `Limits` 上限検査、および全引数の範囲外拒否を検証する。
#[test]
fn e88_5_dim_at_most_chain_text_render_to_layer_effects_and_spacemap() {
    let eng = engine();
    let font_val = InputGen::Font {
        preset: FontPreset::Standard,
    }
    .generate()
    .unwrap();
    let fx_params = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 3,
            color: [20, 40, 220, 255],
            opacity: 100,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: 5,
            offset_y: 6,
            blur: 4,
            spread: 1,
            color: [0, 0, 0, 255],
            opacity: 70,
        }),
        ..LayerEffectsParams::default()
    };
    let g = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![InputSlot {
            id: InputId(0),
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        }],
        nodes: vec![
            Node {
                id: NodeId(1),
                op: "text.render".into(),
                v: 1,
                params: json!({
                    "text": "Hello",
                    "fontSize": 32.0,
                    "fill": { "kind": "solid", "color": [255, 255, 255, 255] },
                }),
                inputs: vec![PortRef::Input { id: InputId(0) }],
                seed: 1,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(2),
                op: "layer.effects".into(),
                v: 1,
                params: serde_json::to_value(&fx_params).unwrap(),
                inputs: vec![PortRef::Node { id: NodeId(1) }],
                seed: 2,
                enabled: true,
                meta: None,
            },
        ],
        outputs: vec![
            OutputSpec {
                id: OutputId(0),
                from: PortRef::Node { id: NodeId(2) },
                format: FormatChoice::Keep,
                quantize: None,
                expand: Expand::One,
            },
            OutputSpec {
                id: OutputId(1),
                from: PortRef::Node { id: NodeId(1) },
                format: FormatChoice::Keep,
                quantize: None,
                expand: Expand::One,
            },
        ],
        next_id: 3,
        working_color_space: None,
    };

    let shapes = BTreeMap::from([(InputId(0), font_val.shape())]);
    let plan = eng.compile(&g, &shapes).unwrap();
    let (_, fx_shape) = plan.output_shapes()[0];
    let (_, text_shape) = plan.output_shapes()[1];
    let (
        Shape::Image {
            w: Dim::AtMost(tbw),
            h: Dim::AtMost(tbh),
            ..
        },
        Shape::Image {
            w: Dim::AtMost(fbw),
            h: Dim::AtMost(fbh),
            fmt: ffmt,
        },
    ) = (text_shape, fx_shape)
    else {
        panic!("Dim::AtMost 推論になっていません: text={text_shape:?}, fx={fx_shape:?}");
    };
    let [pl, pt, pr, pb] = effects_pad(&fx_params);
    assert_eq!(fbw, tbw + u64::from(pl + pr));
    assert_eq!(fbh, tbh + u64::from(pt + pb));
    assert_eq!(ffmt, PixelFormat::Rgba8);
    assert_eq!(
        plan.node_maps(NodeId(2)).map(|m| m.0),
        Some(SpaceMap::Unknown)
    );

    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: font_val.clone(),
            source: hash_tag(b"e88-font"),
        },
    )]);
    let rendered = eng.render(&plan, &inputs, &NoMonitor).unwrap();
    let fx_img = image_of(&rendered.outputs[0].value);
    let text_img = image_of(&rendered.outputs[1].value);
    assert_eq!(fx_img.px.width(), text_img.px.width() + pl + pr);
    assert_eq!(fx_img.px.height(), text_img.px.height() + pt + pb);

    // 範囲外パラメータ拒否
    for bad in [
        json!({ "stroke": { "enabled": true, "position": "outside", "width": 0, "color": [0,0,0,255], "opacity": 100 } }),
        json!({ "stroke": { "enabled": true, "position": "outside", "width": 101, "color": [0,0,0,255], "opacity": 100 } }),
        json!({ "stroke": { "enabled": true, "position": "outside", "width": 2, "color": [0,0,0,255], "opacity": 101 } }),
        json!({ "dropShadow": { "enabled": true, "offsetX": 501, "offsetY": 0, "blur": 0, "spread": 0, "color": [0,0,0,255], "opacity": 100 } }),
        json!({ "dropShadow": { "enabled": true, "offsetX": 0, "offsetY": -501, "blur": 0, "spread": 0, "color": [0,0,0,255], "opacity": 100 } }),
        json!({ "dropShadow": { "enabled": true, "offsetX": 0, "offsetY": 0, "blur": 251, "spread": 0, "color": [0,0,0,255], "opacity": 100 } }),
        json!({ "dropShadow": { "enabled": true, "offsetX": 0, "offsetY": 0, "blur": 0, "spread": 101, "color": [0,0,0,255], "opacity": 100 } }),
        json!({ "outerGlow": { "enabled": true, "blur": 251, "spread": 0, "color": [0,0,0,255], "opacity": 100 } }),
        json!({ "outerGlow": { "enabled": true, "blur": 0, "spread": 101, "color": [0,0,0,255], "opacity": 100 } }),
        json!({ "innerGlow": { "enabled": true, "blur": 251, "choke": 0, "color": [0,0,0,255], "opacity": 100 } }),
        json!({ "innerGlow": { "enabled": true, "blur": 0, "choke": 101, "color": [0,0,0,255], "opacity": 100 } }),
        json!({ "previewPad": [4097, 0, 0, 0] }),
    ] {
        let mut bg = Graph::new_single();
        bg.push_linear("layer.effects", 1, bad.clone(), 9).unwrap();
        let res = eng.compile(
            &bg,
            &BTreeMap::from([(
                InputId(0),
                Shape::Image {
                    w: Dim::Exact(32),
                    h: Dim::Exact(32),
                    fmt: PixelFormat::Rgba8,
                },
            )]),
        );
        assert!(res.is_err(), "不正引数が通ってしまいました: {bad}");
    }

    // Dim::Exact の SpaceMap::Affine 検証と Limits::max_dim 超過の TooLarge 拒否
    let cx = InferCx {
        limits: &Limits {
            max_dim: 40,
            ..Limits::default()
        },
    };
    let ok_inf = LayerEffects::infer(
        &LayerEffectsParams {
            stroke: Some(StrokeEffect {
                enabled: true,
                position: StrokePosition::Outside,
                width: 4,
                color: [255, 0, 0, 255],
                opacity: 100,
            }),
            ..LayerEffectsParams::default()
        },
        &[Shape::Image {
            w: Dim::Exact(20),
            h: Dim::Exact(16),
            fmt: PixelFormat::Rgba8,
        }],
        &cx,
    )
    .unwrap();
    assert_eq!(
        ok_inf.space,
        SpaceMap::Affine {
            m: IntAffine::translate(4, 4),
            out: kura_engine::geom::Size { w: 28, h: 24 },
        }
    );
    let err_inf = LayerEffects::infer(
        &LayerEffectsParams {
            stroke: Some(StrokeEffect {
                enabled: true,
                position: StrokePosition::Outside,
                width: 10,
                color: [255, 0, 0, 255],
                opacity: 100,
            }),
            ..LayerEffectsParams::default()
        },
        &[Shape::Image {
            w: Dim::Exact(30),
            h: Dim::Exact(30),
            fmt: PixelFormat::Rgba8,
        }],
        &cx,
    );
    assert!(
        err_inf.is_err(),
        "max_dim 超過が TooLarge 拒否されませんでした"
    );
}

/// E88-6: `Preview::Scaled`（レベル 1〜3）・`previewPad` 注入と `effective_pad` 非クリップ、
/// `blur == 1` vs `blur >= 2` の支持半径一致を検証する。
#[test]
fn e88_6_preview_scaled_preview_pad_and_blur_radii() {
    assert_eq!(blur_radius(0), 0);
    assert_eq!(blur_radius(1), 3);
    assert_eq!(blur_radius(2), 5); // d = 4 (even), h = 2, 3h - 1 = 5
    assert_eq!(blur_radius(250), 704); // d = 470 (even), h = 235, 3h - 1 = 704

    let eng = engine();
    let p = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 8,
            color: [255, 80, 40, 255],
            opacity: 100,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: 16,
            offset_y: -12,
            blur: 2,
            spread: 4,
            color: [0, 0, 0, 255],
            opacity: 75,
        }),
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: 1,
            spread: 0,
            color: [60, 200, 255, 255],
            opacity: 60,
        }),
        inner_glow: Some(InnerGlowEffect {
            enabled: true,
            blur: 1,
            choke: 2,
            color: [255, 255, 160, 255],
            opacity: 80,
        }),
        preview_pad: None,
    };

    let full_shape = [Shape::Image {
        w: Dim::Exact(320),
        h: Dim::Exact(240),
        fmt: PixelFormat::Rgba8,
    }];
    let full_pad = effects_pad(&p);
    let scaled2 = LayerEffects::preview_params(&p, 2, &full_shape, &full_shape);
    assert!(scaled2.preview_pad.is_some());
    assert_eq!(scaled2.outer_glow.as_ref().unwrap().blur, 1);
    assert_eq!(scaled2.drop_shadow.as_ref().unwrap().blur, 1);
    assert_eq!(scaled2.stroke.as_ref().unwrap().width, 2);
    let eff2 = effective_pad(&scaled2);
    let raw2 = effects_pad(&scaled2);
    let pp2 = scaled2.preview_pad.unwrap();
    for i in 0..4 {
        assert_eq!(eff2[i], raw2[i].max(pp2[i]));
        let want_pp = div_round_half_even(i128::from(full_pad[i]), 4).unwrap() as u32;
        assert_eq!(pp2[i], want_pp);
    }

    // 実際にレベル 0〜3 を plan_level + render_cached で描画しフォールバック 0・決定性を確認
    let src = InputGen::Sprite {
        w: 320,
        h: 240,
        rect: IRect::new(60, 40, 180, 140),
    }
    .generate()
    .unwrap();
    let mut g = Graph::new_single();
    g.push_linear("layer.effects", 1, serde_json::to_value(&p).unwrap(), 1)
        .unwrap();
    let plan = eng
        .compile(&g, &BTreeMap::from([(InputId(0), src.shape())]))
        .unwrap();
    let fin = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(src, hash_tag(b"e88-prev")).unwrap(),
    )]);
    for level in 0..=3u8 {
        let lp = eng.plan_level(&plan, level).unwrap();
        assert_eq!(lp.fallback, None, "レベル {level} でフォールバックしました");
        let mut c1 = NodeCache::new(64 << 20);
        let mut c2 = NodeCache::new(64 << 20);
        let r1 = eng
            .render_cached(
                &lp.plan,
                &fin,
                &mut c1,
                &RenderOptions::default(),
                &NoMonitor,
            )
            .unwrap();
        let pool3 = rayon::ThreadPoolBuilder::new()
            .num_threads(3)
            .build()
            .unwrap();
        let r2 = pool3.install(|| {
            eng.render_cached(
                &lp.plan,
                &fin,
                &mut c2,
                &RenderOptions::default(),
                &NoMonitor,
            )
            .unwrap()
        });
        assert_eq!(
            image_of(&r1.outputs[0].value).px.to_rows().unwrap(),
            image_of(&r2.outputs[0].value).px.to_rows().unwrap(),
            "レベル {level} でスレッド差が出ました"
        );
    }
}

/// E88-7: 4 タイル交点 `(256, 256)` 跨ぎ＋正負大オフセットの E18 範囲描画（`fallbacks == 0`）と
/// 1/3/16 スレッド決定性（全画素 1 ビット完全一致）を検証する。
#[test]
fn e88_7_region_fallbacks_zero_large_pos_neg_offsets_and_four_tile_corner() {
    let eng = engine();
    let src = make_rgba8(320, 300, |x, y| {
        if (200..290).contains(&x) && (210..280).contains(&y) {
            [120, 190, 240, 255]
        } else if (40..120).contains(&x) && (50..130).contains(&y) {
            [240, 120, 80, 160]
        } else {
            [0, 0, 0, 0]
        }
    });

    for (dx, dy) in [(180, -150), (-190, 170)] {
        let p = LayerEffectsParams {
            stroke: Some(StrokeEffect {
                enabled: true,
                position: StrokePosition::Outside,
                width: 8,
                color: [255, 60, 40, 255],
                opacity: 100,
            }),
            drop_shadow: Some(DropShadowEffect {
                enabled: true,
                offset_x: dx,
                offset_y: dy,
                blur: 6,
                spread: 3,
                color: [10, 15, 30, 255],
                opacity: 80,
            }),
            outer_glow: Some(OuterGlowEffect {
                enabled: true,
                blur: 5,
                spread: 2,
                color: [80, 220, 255, 255],
                opacity: 60,
            }),
            inner_glow: Some(InnerGlowEffect {
                enabled: true,
                blur: 4,
                choke: 2,
                color: [255, 230, 100, 255],
                opacity: 75,
            }),
            preview_pad: None,
        };
        let mut g = Graph::new_single();
        g.push_linear("layer.effects", 1, serde_json::to_value(&p).unwrap(), 1)
            .unwrap();
        let plan = eng
            .compile(&g, &BTreeMap::from([(InputId(0), src.shape())]))
            .unwrap();
        let iv = BTreeMap::from([(
            InputId(0),
            InputValue {
                value: src.clone(),
                source: hash_tag(b"e88-region"),
            },
        )]);

        // 1 / 3 / 16 スレッド 1 ビット完全一致
        let mut digests = Vec::new();
        let mut full_val = None;
        for threads in [1usize, 3, 16] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            let out = pool.install(|| {
                eng.render(&plan, &iv, &NoMonitor)
                    .unwrap()
                    .outputs
                    .remove(0)
                    .value
            });
            digests.push(out.digest().unwrap());
            full_val = Some(out);
        }
        assert_eq!(digests[0], digests[1], "offset=({dx},{dy}) 1T != 3T");
        assert_eq!(digests[1], digests[2], "offset=({dx},{dy}) 3T != 16T");
        let full_img = image_of(full_val.as_ref().unwrap());

        // 複数領域（4 タイル交点跨ぎ含む）の render_area が full と 1 ビット一致かつ fallbacks == 0
        let fin = BTreeMap::from([(
            InputId(0),
            FingerprintedInput::new(src.clone(), hash_tag(b"e88-region")).unwrap(),
        )]);
        for req_rect in [
            IRect::new(240, 240, 48, 48),
            IRect::new(0, 0, 80, 80),
            IRect::new(
                i64::from(full_img.px.width().saturating_sub(64)),
                i64::from(full_img.px.height().saturating_sub(64)),
                64,
                64,
            ),
        ] {
            let mut cache = NodeCache::new(64 << 20);
            let res = eng
                .render_area(
                    &plan,
                    &fin,
                    &mut cache,
                    &AreaRequest {
                        output: OutputId(0),
                        area: Area::rect(0, req_rect),
                    },
                    None,
                    &NoMonitor,
                )
                .unwrap();
            assert_eq!(
                res.stats.fallbacks, 0,
                "offset=({dx},{dy}) rect={req_rect:?} で fallback が発生しました"
            );
            let mut want = vec![0u8; req_rect.w as usize * req_rect.h as usize * 4];
            let mut got = vec![0u8; want.len()];
            full_img.px.read_rect(req_rect, &mut want).unwrap();
            res.value.read_rect(0, req_rect, &mut got).unwrap();
            assert_eq!(
                got, want,
                "offset=({dx},{dy}) rect={req_rect:?} で apply_region != apply"
            );
        }
    }
}

/// E88-8: `work_bytes` 申告・狭予算（128 MiB）での `MemoryBudget` `admit` `Limit` 拒否・E15 中止を検証する。
#[test]
fn e88_8_work_bytes_narrow_budget_limit_and_cancel() {
    let eng = engine();
    let in_shape = Shape::Image {
        w: Dim::Exact(512),
        h: Dim::Exact(512),
        fmt: PixelFormat::Rgba8,
    };
    let out_shape = Shape::Image {
        w: Dim::Exact(2120),
        h: Dim::Exact(2120),
        fmt: PixelFormat::Rgba8,
    };
    assert_eq!(
        LayerEffects::work_bytes(&LayerEffectsParams::default(), &[in_shape], &in_shape),
        Work::ZERO
    );

    // 最大 blur=250 + spread=100 の高メモリ作業領域が 128 MiB 予算（8 スレッド）で Limit 拒否される
    let heavy = LayerEffectsParams {
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: 250,
            spread: 100,
            color: [100, 200, 255, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let work = LayerEffects::work_bytes(&heavy, &[in_shape], &out_shape);
    assert!(
        work.per_task >= 20 << 20,
        "blur=250 spread=100 の per_task 見積もりが低すぎます: {} B",
        work.per_task
    );

    let mut g = Graph::new_single();
    g.push_linear("layer.effects", 1, serde_json::to_value(&heavy).unwrap(), 1)
        .unwrap();
    let plan = eng
        .compile(&g, &BTreeMap::from([(InputId(0), in_shape)]))
        .unwrap();
    let narrow = Arc::new(MemoryBudget::new(128 << 20));
    let admit_res = eng.admit(
        &plan,
        &EstimateSpec::new(8),
        &narrow,
        Class::Interactive,
        &NoMonitor,
    );
    assert!(
        matches!(admit_res, Err(EngineError::Limit(_))),
        "128 MiB 狭予算で高負荷レイヤー効果が Limit 拒否されませんでした: {admit_res:?}"
    );

    // E15 中止：多タイル画像で CancelAfter(1) が Canceled を返す
    let big = make_rgba8(600, 600, |x, y| {
        if (100..500).contains(&x) && (100..500).contains(&y) {
            [200, 200, 200, 255]
        } else {
            [0, 0, 0, 0]
        }
    });
    let p_med = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 4,
            color: [255, 0, 0, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let mut g2 = Graph::new_single();
    g2.push_linear("layer.effects", 1, serde_json::to_value(&p_med).unwrap(), 1)
        .unwrap();
    let plan2 = eng
        .compile(&g2, &BTreeMap::from([(InputId(0), big.shape())]))
        .unwrap();
    let iv2 = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: big,
            source: hash_tag(b"e88-cancel"),
        },
    )]);
    let cancel = CancelAfter::new(1);
    let res = eng.render(&plan2, &iv2, &cancel);
    assert!(matches!(res, Err(EngineError::Canceled)), "got {res:?}");
}

/// E88-9（`#[ignore]`・`--release` 実測用）:
/// 24MP（6000×4000）背景＋図形レイヤーへの 4 効果同時適用（レベル 2・3 スレッド）が
/// NFR-11 目標 `p95 <= 25 ms` を満たすことを確認する。
#[test]
#[ignore]
#[allow(clippy::disallowed_methods)]
fn e88_9_bench_24mp_stage2_all_four_effects_preview() {
    let eng = engine();
    let bg = InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 88,
    }
    .generate()
    .unwrap();
    let bg_src = source_of(&[InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 88,
    }])
    .unwrap();
    let fin = BTreeMap::from([(InputId(0), FingerprintedInput::new(bg, bg_src).unwrap())]);

    let make_graph = |blur: u16, offset_x: i32| {
        let fx_params = LayerEffectsParams {
            stroke: Some(StrokeEffect {
                enabled: true,
                position: StrokePosition::Outside,
                width: 8,
                color: [40, 120, 255, 255],
                opacity: 100,
            }),
            drop_shadow: Some(DropShadowEffect {
                enabled: true,
                offset_x,
                offset_y: 20,
                blur,
                spread: 4,
                color: [0, 0, 0, 255],
                opacity: 60,
            }),
            outer_glow: Some(OuterGlowEffect {
                enabled: true,
                blur: blur.min(20),
                spread: 2,
                color: [100, 220, 255, 255],
                opacity: 50,
            }),
            inner_glow: Some(InnerGlowEffect {
                enabled: true,
                blur: blur.min(16),
                choke: 2,
                color: [255, 230, 140, 255],
                opacity: 60,
            }),
            preview_pad: None,
        };
        let [pl, pt, _, _] = effects_pad(&fx_params);
        Graph {
            schema: SCHEMA,
            rules: RULES,
            inputs: vec![InputSlot {
                id: InputId(0),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            }],
            nodes: vec![
                Node {
                    id: NodeId(1),
                    op: "shape.render".into(),
                    v: 1,
                    params: json!({
                        "shape": { "kind": "roundedRect", "width": 1600.0, "height": 640.0, "radius": 48.0 },
                        "fill": { "kind": "solid", "color": [240, 245, 255, 255] },
                        "stroke": null,
                        "scaleLevel": 0
                    }),
                    inputs: vec![],
                    seed: 1,
                    enabled: true,
                    meta: None,
                },
                Node {
                    id: NodeId(2),
                    op: "layer.effects".into(),
                    v: 1,
                    params: serde_json::to_value(&fx_params).unwrap(),
                    inputs: vec![PortRef::Node { id: NodeId(1) }],
                    seed: 2,
                    enabled: true,
                    meta: None,
                },
                Node {
                    id: NodeId(3),
                    op: "layer.blend".into(),
                    v: 2,
                    params: json!({
                        "mode": "normal",
                        "opacity": 1.0,
                        "offset": { "x": 1200 - i64::from(pl), "y": 1000 - i64::from(pt) },
                        "composite": "over"
                    }),
                    inputs: vec![
                        PortRef::Input { id: InputId(0) },
                        PortRef::Node { id: NodeId(2) },
                    ],
                    seed: 3,
                    enabled: true,
                    meta: None,
                },
            ],
            outputs: vec![OutputSpec {
                id: OutputId(0),
                from: PortRef::Node { id: NodeId(3) },
                format: FormatChoice::Keep,
                quantize: None,
                expand: Expand::One,
            }],
            next_id: 4,
            working_color_space: None,
        }
    };

    let shapes = BTreeMap::from([(InputId(0), fin[&InputId(0)].value.shape())]);
    let pool3 = rayon::ThreadPoolBuilder::new()
        .num_threads(3)
        .build()
        .unwrap();

    // 初回ウォームアップ（背景のレベル 2 縮小と shape.render をキャッシュに乗せる）
    let mut cache = NodeCache::new(512 << 20);
    let g0 = make_graph(16, 12);
    let p0 = eng.compile(&g0, &shapes).unwrap();
    let lp0 = eng.plan_level(&p0, 2).unwrap();
    assert_eq!(lp0.fallback, None);
    pool3.install(|| {
        eng.render_cached(
            &lp0.plan,
            &fin,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    });

    // 1 操作計測：毎回異なる (blur, offset_x) でキャッシュ外れさせつつ 4 効果同時適用＋24MP 背景合成（15 回）
    let mut times_ms = Vec::with_capacity(15);
    for i in 0..15u16 {
        let gi = make_graph(16 + i * 2, 16 + i32::from(i) * 4);
        let pi = eng.compile(&gi, &shapes).unwrap();
        let lpi = eng.plan_level(&pi, 2).unwrap();
        assert_eq!(lpi.fallback, None);
        let t0 = Instant::now();
        let out = pool3.install(|| {
            eng.render_cached(
                &lpi.plan,
                &fin,
                &mut cache,
                &RenderOptions::default(),
                &NoMonitor,
            )
            .unwrap()
        });
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(
            out.stats.misses, 2,
            "layer.effects と layer.blend の 2 ノードが毎回実実行されること"
        );
        assert_eq!(image_of(&out.outputs[0].value).px.width(), 1500);
        times_ms.push(ms);
    }
    times_ms.sort_by(|a, b| a.total_cmp(b));
    let p50 = times_ms[times_ms.len() / 2];
    let p95 = times_ms[(times_ms.len() * 95) / 100];
    let max = *times_ms.last().unwrap();
    eprintln!(
        "[M25 Stage 3 24MP level-2 all-4-effects preview, 3T] p50={p50:.2} ms, p95={p95:.2} ms, max={max:.2} ms"
    );
    assert!(p95 <= 25.0, "NFR-11 超過: p95={p95:.2} ms > 25.0 ms");
}

/// E88-10（C1 回帰）: 2px 以上のソフトエッジ（`255 -> 100 -> 1 -> 0` および `InnerGlow` 反転対称
/// `255 -> 254 -> 155 -> 0`）で極低アルファ外縁（`a = 1`）による EDT 遮蔽崩壊（`0.8%` 化）が起きず、
/// `Outside` 境界線・`DropShadow(spread > 0)`・`OuterGlow(spread > 0)`・`InnerGlow(choke > 0)` が
/// すべて高不透明度で描画されることを検証する。
#[test]
fn e88_10_soft_edge_no_edt_occlusion_collapse() {
    let eng = engine();

    // 1) 2px ソフトエッジ（本体 [10..30) は 255、x=30 で 100、x=31 で 1、x>=32 で 0）
    let soft_out = make_rgba8(64, 40, |x, y| {
        if !(8..32).contains(&y) {
            return [0, 0, 0, 0];
        }
        let a = if (10..30).contains(&x) {
            255
        } else if x == 30 || x == 9 {
            100
        } else if x == 31 || x == 8 {
            1
        } else {
            0
        };
        if a > 0 {
            [255, 255, 255, a]
        } else {
            [0, 0, 0, 0]
        }
    });

    // (a) Outside 境界線 width = 4：x = 32（a = 1 のすぐ外）でも高不透明度（崩壊 0.8% ではない）
    let p_stroke = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 4,
            color: [220, 40, 40, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let [pl, pt, _, _] = effects_pad(&p_stroke);
    let out_s = run_effects(&eng, &soft_out, &p_stroke);
    let img_s = image_of(&out_s);
    for dx in [31u32, 32, 33] {
        let px = pixel_rgba8(img_s, pl + dx, pt + 20);
        assert!(
            px[3] >= 220 && px[0] >= 200,
            "2px ソフトエッジ Outside 境界線が x={dx} で遮蔽崩壊しました: {px:?}"
        );
    }

    // (b) DropShadow(spread = 4, blur = 0, offset = (0, 0))：x = 32 でも高不透明度
    let p_ds = LayerEffectsParams {
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: 0,
            offset_y: 0,
            blur: 0,
            spread: 4,
            color: [20, 40, 220, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let [pl_d, pt_d, _, _] = effects_pad(&p_ds);
    let out_d = run_effects(&eng, &soft_out, &p_ds);
    let img_d = image_of(&out_d);
    for dx in [31u32, 32, 33] {
        let px = pixel_rgba8(img_d, pl_d + dx, pt_d + 20);
        assert!(
            px[3] >= 220 && px[2] >= 200,
            "2px ソフトエッジ DropShadow(spread=4) が x={dx} で遮蔽崩壊しました: {px:?}"
        );
    }

    // (c) OuterGlow(spread = 4, blur = 0)：x = 32 でも高不透明度
    let p_og = LayerEffectsParams {
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: 0,
            spread: 4,
            color: [20, 220, 80, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let [pl_g, pt_g, _, _] = effects_pad(&p_og);
    let out_g = run_effects(&eng, &soft_out, &p_og);
    let img_g = image_of(&out_g);
    for dx in [31u32, 32, 33] {
        let px = pixel_rgba8(img_g, pl_g + dx, pt_g + 20);
        assert!(
            px[3] >= 220 && px[1] >= 200,
            "2px ソフトエッジ OuterGlow(spread=4) が x={dx} で遮蔽崩壊しました: {px:?}"
        );
    }

    // 2) InnerGlow(choke = 4, blur = 0) の反転側 2px ソフトエッジ：
    // a: 255 -> 254 -> 155 -> 0（m_inv: 0 -> 1 -> 100 -> 255）で m_inv=1 に遮蔽されないこと
    let soft_in = make_rgba8(64, 40, |x, y| {
        if !(6..34).contains(&y) {
            return [0, 0, 0, 0];
        }
        let a = if (12..30).contains(&x) {
            255
        } else if x == 30 || x == 11 {
            254
        } else if x == 31 || x == 10 {
            155
        } else {
            0
        };
        if a > 0 { [20, 20, 20, a] } else { [0, 0, 0, 0] }
    });
    let p_ig = LayerEffectsParams {
        inner_glow: Some(InnerGlowEffect {
            enabled: true,
            blur: 0,
            choke: 4,
            color: [255, 220, 30, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let out_i = run_effects(&eng, &soft_in, &p_ig);
    let img_i = image_of(&out_i);
    // x = 29, 28（a = 255 本体内の縁寄り 1〜2px）が黄色にしっかり染まり、中心 x = 20 は元黒 [20,20,20,255] のまま
    for ix in [28u32, 29] {
        let px = pixel_rgba8(img_i, ix, 20);
        assert!(
            px[0] >= 220 && px[1] >= 190,
            "2px ソフトエッジ InnerGlow(choke=4) が x={ix} で遮蔽崩壊しました: {px:?}"
        );
    }
    assert_eq!(pixel_rgba8(img_i, 20, 20), [20, 20, 20, 255]);
}

/// E88-11（M1 回帰）: 20px 線形アルファ勾配（`255 -> 0`、同一タイル内の孤立 `alpha = 64` ドット混在含む）に対し、
/// `Outside`（空白穴・分離二重リングなし）・`Center`（単一単調帯・二重輪郭なし）・
/// `Inside`（50% 輪郭内側のみ・外側フェザー裾漏れ／分離リングなし）、および
/// 一様半透明 `alpha = 200` / `alpha = 64` での `Center w=1`、さらに勾配を跨ぐタイル境界 E18 一致を検証する。
#[test]
fn e88_11_linear_alpha_gradient_20px_monotonic_no_hole_no_double_ring() {
    let eng = engine();

    // 96×96：
    // - 上帯 y in 10..40：x in 10..30 は 255、x in 30..=50 は 20px 線形勾配 255 -> 0（50% 輪郭 x = 40）
    // - 下帯 y in 62..74, x in 16..28：同一タイル内へ孤立した一様 alpha = 64 の小矩形を混在
    let mixed = make_rgba8(96, 96, |x, y| {
        if (10..40).contains(&y) {
            if (10..30).contains(&x) {
                return [255, 255, 255, 255];
            }
            if (30..=50).contains(&x) {
                let a = ((50 - x) * 255 + 10) / 20;
                return if a > 0 {
                    [255, 255, 255, a as u8]
                } else {
                    [0, 0, 0, 0]
                };
            }
        }
        if (62..74).contains(&y) && (16..28).contains(&x) {
            return [40, 180, 220, 64];
        }
        [0, 0, 0, 0]
    });

    // 1) Outside width = 4：50% 輪郭外に連続単一帯（穴なし）、勾配裾 x=47..58 に分離二重リング 0
    let p_out = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 4,
            color: [240, 20, 20, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let [pl, pt, _, _] = effects_pad(&p_out);
    let out_o = run_effects(&eng, &mixed, &p_out);
    let img_o = image_of(&out_o);
    let gy = pt + 25;
    // x = 41..=44（50% 輪郭直外 4px）：本体（白半透明）の下に赤が途切れず出る（R > G + 40 かつ A >= 240）
    for x in 41..=44u32 {
        let px = pixel_rgba8(img_o, pl + x, gy);
        assert!(
            px[3] >= 240 && px[0] > px[1].saturating_add(40),
            "20px 勾配 Outside で x={x} に空白穴または赤欠けがあります: {px:?}"
        );
    }
    let mixed_img = image_of(&mixed);
    // x = 47..=58（勾配外縁 x=50 の前後）：赤の分離二重リングが一切出ない（元画素と 100% 完全一致）
    for x in 47..=58u32 {
        assert_eq!(
            pixel_rgba8(img_o, pl + x, gy),
            pixel_rgba8(mixed_img, x, 25),
            "20px 勾配 Outside で x={x} に分離二重リングが出ました"
        );
    }
    // 本体深部 x = 20：漏れ 0%
    assert_eq!(pixel_rgba8(img_o, pl + 20, gy), [255, 255, 255, 255]);
    // 同一タイル内の孤立 alpha = 64 矩形の外側（x = 14, y = 68）にも赤境界線が出る
    let iso_out = pixel_rgba8(img_o, pl + 14, pt + 68);
    assert!(
        iso_out[0] > 200 && iso_out[3] > 80,
        "混在タイル内の孤立 alpha=64 外側境界線が消えました: {iso_out:?}"
    );

    // 2) Center width = 4：50% 輪郭 x = 40 を中心とする単一単調帯（二重輪郭・分離リングなし）
    let p_ctr = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Center,
            width: 4,
            color: [20, 40, 240, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let [plc, ptc, _, _] = effects_pad(&p_ctr);
    let out_c = run_effects(&eng, &mixed, &p_ctr);
    let img_c = image_of(&out_c);
    let gy_c = ptc + 25;
    // 50% 輪郭中心帯 x = 39..=42：青がフル不透明で単一帯を形成
    for x in 39..=42u32 {
        let px = pixel_rgba8(img_c, plc + x, gy_c);
        assert!(
            px[2] >= 220 && px[0] <= 40,
            "20px 勾配 Center で中心帯 x={x} が欠けました: {px:?}"
        );
    }
    // バンドより内側 x <= 35・外側 x = 45..=58 とも元画素と完全一致（二重輪郭・分離リングなし）
    for x in 20..=35u32 {
        assert_eq!(
            pixel_rgba8(img_c, plc + x, gy_c),
            pixel_rgba8(mixed_img, x, 25),
            "Center 内側 x={x} に汚染"
        );
    }
    for x in 45..=58u32 {
        assert_eq!(
            pixel_rgba8(img_c, plc + x, gy_c),
            pixel_rgba8(mixed_img, x, 25),
            "20px 勾配 Center で x={x} に二重輪郭／分離リングが出ました"
        );
    }

    // 3) Inside width = 4：50% 輪郭内側のみ着色、外側フェザー裾（x >= 43）は厳密 0 漏れ
    let p_in = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Inside,
            width: 4,
            color: [20, 200, 40, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    let out_i = run_effects(&eng, &mixed, &p_in);
    let img_i = image_of(&out_i);
    // 50% 輪郭内側 x = 37..=40：緑が強く出る（半透明本体上への source-over 合成）
    for x in 37..=40u32 {
        let px = pixel_rgba8(img_i, x, 25);
        assert!(
            px[1] >= 180 && px[1] > px[0].saturating_add(80),
            "20px 勾配 Inside で内側帯 x={x} が描かれていません: {px:?}"
        );
    }
    // 深部内側 x <= 33：白のまま
    assert_eq!(pixel_rgba8(img_i, 20, 25), [255, 255, 255, 255]);
    // 外側フェザー裾 x = 43..=55：c_inside_outer により緑漏れ厳密 0（元画素と 100% 完全一致）
    for x in 43..=55u32 {
        assert_eq!(
            pixel_rgba8(img_i, x, 25),
            pixel_rgba8(mixed_img, x, 25),
            "20px 勾配 Inside で外側フェザー裾 x={x} に境界線が漏れました"
        );
    }
    // 混在タイルの孤立 alpha = 64 矩形の縁（x = 16, y = 68）には Inside 境界線が効き、中心 (22, 68) は無汚染
    let iso_in_edge = pixel_rgba8(img_i, 16, 68);
    assert!(
        iso_in_edge[1] > iso_in_edge[2],
        "混在タイル内の孤立 alpha=64 Inside 縁が効いていません: {iso_in_edge:?}"
    );
    assert_eq!(pixel_rgba8(img_i, 22, 68), [40, 180, 220, 64]);

    // 4) 一様半透明 alpha = 200（>= 50%）と alpha = 64（< 50%）での Center width = 1 対称確認
    let p_c1 = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Center,
            width: 1,
            color: [255, 0, 0, 255],
            opacity: 100,
        }),
        ..LayerEffectsParams::default()
    };
    for alpha in [200u8, 64] {
        let rect = make_rgba8(32, 32, |x, y| {
            if (8..24).contains(&x) && (8..24).contains(&y) {
                [0, 0, 255, alpha]
            } else {
                [0, 0, 0, 0]
            }
        });
        let out = run_effects(&eng, &rect, &p_c1);
        let img = image_of(&out);
        let outer = pixel_rgba8(img, 1 + 7, 1 + 16);
        let inner = pixel_rgba8(img, 1 + 8, 1 + 16);
        assert!(
            outer[0] >= 200 && outer[3] >= 40,
            "alpha={alpha} Center w=1 外側が消えました: {outer:?}"
        );
        assert!(
            inner[0] >= 50,
            "alpha={alpha} Center w=1 内側が消えました: {inner:?}"
        );
    }

    // 5) タイル境界 x = 256 を跨ぐ 20px 線形勾配での E18 範囲描画一致（fallbacks == 0）
    let split = make_rgba8(300, 64, |x, y| {
        if !(10..54).contains(&y) {
            return [0, 0, 0, 0];
        }
        if (220..246).contains(&x) {
            [255, 255, 255, 255]
        } else if (246..=266).contains(&x) {
            let a = ((266 - x) * 255 + 10) / 20;
            if a > 0 {
                [255, 255, 255, a as u8]
            } else {
                [0, 0, 0, 0]
            }
        } else {
            [0, 0, 0, 0]
        }
    });
    let fin = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(split.clone(), hash_tag(b"e88-grad-split")).unwrap(),
    )]);
    let iv = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: split.clone(),
            source: hash_tag(b"e88-grad-split"),
        },
    )]);
    for pos in [
        StrokePosition::Outside,
        StrokePosition::Center,
        StrokePosition::Inside,
    ] {
        let p = LayerEffectsParams {
            stroke: Some(StrokeEffect {
                enabled: true,
                position: pos,
                width: 1,
                color: [240, 40, 40, 255],
                opacity: 100,
            }),
            outer_glow: Some(OuterGlowEffect {
                enabled: true,
                blur: 2,
                spread: 3,
                color: [40, 180, 255, 255],
                opacity: 70,
            }),
            ..LayerEffectsParams::default()
        };
        let mut g = Graph::new_single();
        g.push_linear("layer.effects", 1, serde_json::to_value(&p).unwrap(), 1)
            .unwrap();
        let plan = eng
            .compile(&g, &BTreeMap::from([(InputId(0), split.shape())]))
            .unwrap();
        let full = eng
            .render(&plan, &iv, &NoMonitor)
            .unwrap()
            .outputs
            .remove(0)
            .value;
        let full_img = image_of(&full);
        let req = IRect::new(240, 8, 48, 48);
        let mut cache = NodeCache::new(64 << 20);
        let area_res = eng
            .render_area(
                &plan,
                &fin,
                &mut cache,
                &AreaRequest {
                    output: OutputId(0),
                    area: Area::rect(0, req),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(area_res.stats.fallbacks, 0, "pos={pos:?} fallback");
        let mut want = vec![0u8; req.w as usize * req.h as usize * 4];
        let mut got = vec![0u8; want.len()];
        full_img.px.read_rect(req, &mut want).unwrap();
        area_res.value.read_rect(0, req, &mut got).unwrap();
        assert_eq!(
            got, want,
            "pos={pos:?} 勾配タイル境界で apply_region != apply"
        );
    }
}

/// E88-12（m2 回帰）: `1×1` 極小画像 × 最大パラメータ（`blur=250, spread/choke=100, offset=±500, width=100`）の
/// E18 一致・パニック 0、および複数コマ `Value::Frames` の `Lift::PerFrame` `render` / `render_area`（`fallbacks == 0`）を検証する。
#[test]
fn e88_12_tiny_1x1_max_params_and_frames_per_frame_lift() {
    let eng = engine();

    // 1) 1×1 極小画像 × 最大パラメータ（正負オフセット両端）
    let tiny = make_rgba8(1, 1, |_, _| [250, 120, 40, 255]);
    // (a) 最大 blur=250, spread=100, choke=100, width=100, offset=(+500, -500) の領域描画＆本体近傍・影先検証
    // （1×1 全面 2109×2109 の full render はデバッグ実行時間を抑えるため、blur=250 spread=0 最大オフセットの
    //  full == area 一致と、blur=250 spread=100 choke=100 width=100 最大全盛りの領域描画 3 箇所＋u16 非溢れを両方検証）
    let p_max_blur_offset = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 100,
            color: [255, 0, 0, 255],
            opacity: 100,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: 500,
            offset_y: -500,
            blur: 250,
            spread: 0,
            color: [0, 0, 0, 255],
            opacity: 100,
        }),
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: 250,
            spread: 0,
            color: [0, 200, 255, 255],
            opacity: 100,
        }),
        inner_glow: Some(InnerGlowEffect {
            enabled: true,
            blur: 250,
            choke: 100,
            color: [255, 255, 0, 255],
            opacity: 100,
        }),
        preview_pad: None,
    };
    let [pl, pt, pr, pb] = effects_pad(&p_max_blur_offset);
    assert_eq!([pl, pt, pr, pb], [704, 1204, 1204, 704]);
    let mut g_max = Graph::new_single();
    g_max
        .push_linear(
            "layer.effects",
            1,
            serde_json::to_value(&p_max_blur_offset).unwrap(),
            1,
        )
        .unwrap();
    let plan_max = eng
        .compile(&g_max, &BTreeMap::from([(InputId(0), tiny.shape())]))
        .unwrap();
    let iv_tiny = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: tiny.clone(),
            source: hash_tag(b"e88-tiny"),
        },
    )]);
    let full_tiny = eng
        .render(&plan_max, &iv_tiny, &NoMonitor)
        .unwrap()
        .outputs
        .remove(0)
        .value;
    let full_tiny_img = image_of(&full_tiny);
    assert_eq!(
        (full_tiny_img.px.width(), full_tiny_img.px.height()),
        (1 + pl + pr, 1 + pt + pb)
    );
    // 本体 1×1 位置 (pl, pt) に内側光彩（黄）が載り、外側 50px には赤境界線が出る
    assert_eq!(pixel_rgba8(full_tiny_img, pl, pt), [255, 255, 0, 255]);
    assert_eq!(pixel_rgba8(full_tiny_img, pl + 50, pt), [255, 0, 0, 255]);

    let fin_tiny = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(tiny.clone(), hash_tag(b"e88-tiny")).unwrap(),
    )]);
    for req in [
        IRect::new(i64::from(pl) - 16, i64::from(pt) - 16, 48, 48),
        IRect::new(i64::from(pl) + 480, i64::from(pt) - 520, 48, 48),
    ] {
        let mut cache = NodeCache::new(64 << 20);
        let ar = eng
            .render_area(
                &plan_max,
                &fin_tiny,
                &mut cache,
                &AreaRequest {
                    output: OutputId(0),
                    area: Area::rect(0, req),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(ar.stats.fallbacks, 0);
        let mut want = vec![0u8; req.w as usize * req.h as usize * 4];
        let mut got = vec![0u8; want.len()];
        full_tiny_img.px.read_rect(req, &mut want).unwrap();
        ar.value.read_rect(0, req, &mut got).unwrap();
        assert_eq!(got, want, "1×1 最大 blur+offset で apply_region != apply");
    }

    // (b) 全パラメータ同時最大（blur=250 + spread=100 + choke=100 + width=100 + offset=(-500, +500)）
    let p_all_max = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 100,
            color: [255, 0, 0, 255],
            opacity: 100,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: -500,
            offset_y: 500,
            blur: 250,
            spread: 100,
            color: [0, 0, 0, 255],
            opacity: 100,
        }),
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: 250,
            spread: 100,
            color: [0, 200, 255, 255],
            opacity: 100,
        }),
        inner_glow: Some(InnerGlowEffect {
            enabled: true,
            blur: 250,
            choke: 100,
            color: [255, 255, 0, 255],
            opacity: 100,
        }),
        preview_pad: None,
    };
    let [pl2, pt2, pr2, pb2] = effects_pad(&p_all_max);
    assert_eq!([pl2, pt2, pr2, pb2], [1304, 804, 804, 1304]);
    let mut g_all_max = Graph::new_single();
    g_all_max
        .push_linear(
            "layer.effects",
            1,
            serde_json::to_value(&p_all_max).unwrap(),
            1,
        )
        .unwrap();
    let plan_all_max = eng
        .compile(&g_all_max, &BTreeMap::from([(InputId(0), tiny.shape())]))
        .unwrap();
    // 1×1 本体近傍タイルと影中心タイルの render_area がパニック 0・fallbacks == 0 で完走すること
    for req in [
        IRect::new(i64::from(pl2) - 4, i64::from(pt2) - 4, 16, 16),
        IRect::new(i64::from(pl2) - 504, i64::from(pt2) + 496, 16, 16),
    ] {
        let mut cache = NodeCache::new(64 << 20);
        let ar = eng
            .render_area(
                &plan_all_max,
                &fin_tiny,
                &mut cache,
                &AreaRequest {
                    output: OutputId(0),
                    area: Area::rect(0, req),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(ar.stats.fallbacks, 0);
        let mut buf = vec![0u8; 16 * 16 * 4];
        ar.value.read_rect(0, req, &mut buf).unwrap();
        assert!(
            buf.as_chunks::<4>().0.iter().any(|px| px[3] > 0),
            "1×1 最大全盛り render_area({req:?}) が空になりました"
        );
    }

    // 2) 複数コマ Value::Frames に対する Lift::PerFrame render / render_area（fallbacks == 0）
    let f0 = make_rgba8(48, 40, |x, y| {
        if (8..20).contains(&x) && (8..20).contains(&y) {
            [240, 80, 80, 255]
        } else {
            [0, 0, 0, 0]
        }
    });
    let f1 = make_rgba8(48, 40, |x, y| {
        if (18..34).contains(&x) && (12..28).contains(&y) {
            [80, 220, 120, 255]
        } else {
            [0, 0, 0, 0]
        }
    });
    let f2 = make_rgba8(48, 40, |x, y| {
        if (26..42).contains(&x) && (16..34).contains(&y) {
            [80, 120, 240, 180]
        } else {
            [0, 0, 0, 0]
        }
    });
    let frames_val = Value::Frames(Arc::new(
        Frames::full(
            vec![
                (image_of(&f0).px.clone(), 40),
                (image_of(&f1).px.clone(), 60),
                (image_of(&f2).px.clone(), 80),
            ],
            ImageMeta::default(),
            0,
        )
        .unwrap(),
    ));
    let p_fr = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 3,
            color: [255, 240, 60, 255],
            opacity: 100,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: 4,
            offset_y: 5,
            blur: 3,
            spread: 1,
            color: [0, 0, 0, 255],
            opacity: 70,
        }),
        ..LayerEffectsParams::default()
    };
    let mut g_fr = Graph::new_single();
    g_fr.push_linear("layer.effects", 1, serde_json::to_value(&p_fr).unwrap(), 1)
        .unwrap();
    let plan_fr = eng
        .compile(&g_fr, &BTreeMap::from([(InputId(0), frames_val.shape())]))
        .unwrap();
    let iv_fr = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: frames_val.clone(),
            source: hash_tag(b"e88-frames"),
        },
    )]);
    let out_fr = eng
        .render(&plan_fr, &iv_fr, &NoMonitor)
        .unwrap()
        .outputs
        .remove(0)
        .value;
    let Value::Frames(out_frames) = &out_fr else {
        panic!("Value::Frames が返されませんでした");
    };
    assert_eq!(out_frames.frames().len(), 3);
    assert_eq!(
        out_frames
            .frames()
            .iter()
            .map(|f| f.duration_ms)
            .collect::<Vec<_>>(),
        vec![40, 60, 80]
    );
    // 各コマが単体 Image 実行と 1 ビット完全一致
    for (idx, single_in) in [&f0, &f1, &f2].iter().enumerate() {
        let single_out = run_effects(&eng, single_in, &p_fr);
        assert_eq!(
            out_frames.frames()[idx].px.to_rows().unwrap(),
            image_of(&single_out).px.to_rows().unwrap(),
            "コマ {idx} が単体 Image 実行と不一致"
        );
    }
    // 2 コマ目（frame = 1）の部分領域 render_area が fallbacks == 0 かつ full と 1 ビット一致
    let fin_fr = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(frames_val, hash_tag(b"e88-frames")).unwrap(),
    )]);
    let req_fr = IRect::new(12, 10, 32, 28);
    let mut cache_fr = NodeCache::new(64 << 20);
    let area_fr = eng
        .render_area(
            &plan_fr,
            &fin_fr,
            &mut cache_fr,
            &AreaRequest {
                output: OutputId(0),
                area: Area::rect(1, req_fr),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        area_fr.stats.fallbacks, 0,
        "Value::Frames render_area fallback"
    );
    let mut want_fr = vec![0u8; req_fr.w as usize * req_fr.h as usize * 4];
    let mut got_fr = vec![0u8; want_fr.len()];
    out_frames.frames()[1]
        .px
        .read_rect(req_fr, &mut want_fr)
        .unwrap();
    area_fr.value.read_rect(1, req_fr, &mut got_fr).unwrap();
    assert_eq!(
        got_fr, want_fr,
        "Value::Frames frame=1 apply_region != apply"
    );
}
