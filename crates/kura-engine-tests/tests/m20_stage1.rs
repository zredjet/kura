//! M20 段 1（E63）受け入れ・性質テスト（docs/editing.md §20.1）：
//!
//! - 疎なゼロタイル（`Tile::Zero`）：24MP ゼロ画像のキャッシュ計上 0 B、Straight Alpha `α == 0, RGB != 0` の保持、
//!   CoW 実体化と再圧縮、`holes` 境界での `is_zero_tile` / `shares_tile` / `delta::refine` の安全性。
//! - `image.blank` v1：0 入力生成、8 形式、`Indexed8`・0 サイズ・上限超過の拒否、`enabled = false` 拒否（`compile`・
//!   `EditSession`）、`Plan::space_chain` / `time_chain` の 0 入力境界安全性。
//! - `PortSpec.optional`：末尾連続のみの登録表検証、任意マスク省略／接続、`Gray8`/`Gray16` 以外拒否。
//! - `layer.blend` v1：出力形式昇格表（不透明 `base` 維持）、独立 `u128` 参照式とのビット完全一致、不透明黒 `Tile::Zero`
//!   の非短絡、任意オフセット（最大 4 タイル重なり）での `base` タイル `Arc` ゼロコピー共有短絡、メタデータ引き継ぎ。
//! - 多入力ノードの `!node.enabled` パススルー：`top`/`mask` ブランチを繋いだ `layer.blend(enabled = false)` を
//!   `render` / `render_cached` / `render_area` / `estimate` の全経路で正しく描き、`render_area` で未使用枝をスキップすること。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId,
    OutputId, OutputSpec, PortRef, RULES, SCHEMA,
};
use kura_engine::geom::{IPoint, IRect};
use kura_engine::imaging::pixels;
use kura_engine::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamSchema, PortSpec, Registry, Signature,
};
use kura_engine::ops::layer::blend::out_format;
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::delta::{OutputChange, refine};
use kura_engine::render::estimate::EstimateSpec;
use kura_engine::render::region::{Area, Tiles};
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits};
use kura_engine::shape::{Shape, ValueKind};
use kura_engine::testgen::InputGen;
use kura_engine::value::{
    Grid, Image, ImageMeta, Palette, PixelFormat, Raster, RasterBuilder, TILE, Value,
};
use kura_engine::{Digest, EngineError, IssueCode, Issues, Limits, NoMonitor};
use kura_test_support::testing::{multi_node_graph, render_multi_with};
use serde_json::json;

fn engine() -> Engine {
    Engine::new().unwrap()
}

fn img(px: Raster) -> Value {
    Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }))
}

fn unwrap_img(v: &Value) -> &Image {
    match v {
        Value::Image(i) => i,
        _ => panic!("画像ではありません"),
    }
}

/// §20.1 の凍結整数式を `u128` で独立に書いた参照実装。
fn ref_round_div(n: u128, d: u128) -> u128 {
    (2 * n + d) / (2 * d)
}

fn ref_blend_normal(b: [u32; 4], t: [u32; 4], opacity: f64, mask: u32, is_16: bool) -> [u32; 4] {
    let m_max: u128 = if is_16 { 65_535 } else { 255 };
    let o: u128 = ((opacity * 65_535.0 + 0.5).floor() as u128).min(65_535);
    let m: u128 = u128::from(mask);
    let a_s = ref_round_div(u128::from(t[3]) * o * m, 65_535u128 * 65_535u128);
    if a_s == 0 {
        return b;
    }
    if a_s == m_max {
        return [t[0], t[1], t[2], m_max as u32];
    }
    let a_b = u128::from(b[3]);
    if a_b == m_max {
        return [
            ref_round_div(
                u128::from(t[0]) * a_s + u128::from(b[0]) * (m_max - a_s),
                m_max,
            ) as u32,
            ref_round_div(
                u128::from(t[1]) * a_s + u128::from(b[1]) * (m_max - a_s),
                m_max,
            ) as u32,
            ref_round_div(
                u128::from(t[2]) * a_s + u128::from(b[2]) * (m_max - a_s),
                m_max,
            ) as u32,
            m_max as u32,
        ];
    }
    if a_b == 0 {
        return [t[0], t[1], t[2], a_s as u32];
    }
    let w_s = a_s * m_max;
    let w_b = a_b * (m_max - a_s);
    let w_out = w_s + w_b;
    let a_out = ref_round_div(w_out, m_max) as u32;
    if a_out == 0 {
        return [0, 0, 0, 0];
    }
    [
        ref_round_div(u128::from(t[0]) * w_s + u128::from(b[0]) * w_b, w_out) as u32,
        ref_round_div(u128::from(t[1]) * w_s + u128::from(b[1]) * w_b, w_out) as u32,
        ref_round_div(u128::from(t[2]) * w_s + u128::from(b[2]) * w_b, w_out) as u32,
        a_out,
    ]
}

fn ref_blend_raster(
    base: &Raster,
    top: &Raster,
    mask: Option<&Raster>,
    opacity: f64,
    offset: IPoint,
) -> Raster {
    let out_fmt = out_format(base.format(), top.format());
    let out_is_16 = pixels::is_16(out_fmt);
    let base_pal = base.palette().map(|p| p.colors.as_slice());
    let top_pal = top.palette().map(|p| p.colors.as_slice());
    let (w, h) = (base.width(), base.height());
    let bpp = out_fmt.bytes_per_pixel();
    let mut rows = vec![0u8; w as usize * h as usize * bpp];
    for y in 0..h {
        for x in 0..w {
            let mut b =
                pixels::read_rgba(base.format(), base_pal, base.pixel(x, y).unwrap()).unwrap();
            if out_is_16 && !pixels::is_16(base.format()) {
                b = b.map(pixels::up8);
            }
            let sx = i64::from(x) - offset.x;
            let sy = i64::from(y) - offset.y;
            let out_c = if sx >= 0
                && sy >= 0
                && sx < i64::from(top.width())
                && sy < i64::from(top.height())
            {
                let mut t = pixels::read_rgba(
                    top.format(),
                    top_pal,
                    top.pixel(sx as u32, sy as u32).unwrap(),
                )
                .unwrap();
                if out_is_16 && !pixels::is_16(top.format()) {
                    t = t.map(pixels::up8);
                }
                let m = match mask {
                    None => 65_535u32,
                    Some(mr) if x < mr.width() && y < mr.height() => {
                        let px = mr.pixel(x, y).unwrap();
                        match mr.format() {
                            PixelFormat::Gray8 => u32::from(px[0]) * 257,
                            PixelFormat::Gray16 => u32::from(u16::from_le_bytes([px[0], px[1]])),
                            _ => unreachable!(),
                        }
                    }
                    Some(_) => 0,
                };
                ref_blend_normal(b, t, opacity, m, out_is_16)
            } else {
                b
            };
            let off = (y as usize * w as usize + x as usize) * bpp;
            pixels::write_rgba(out_fmt, out_c, &mut rows[off..off + bpp]).unwrap();
        }
    }
    Raster::from_rows(w, h, out_fmt, None, &rows).unwrap()
}

/// E63-1：24MP の透明 `image.blank` が全タイル `Tile::Zero` になり `NodeCache` 計上が 0 B であること、
/// Straight Alpha（`α == 0, RGB != 0`）は `Tile::Data` のまま RGB を保持すること。
#[test]
fn sparse_zero_tiles_24mp_zero_bytes_and_straight_alpha_preserved() {
    let engine = engine();
    let g = multi_node_graph(
        "image.blank",
        1,
        json!({ "width": 6000, "height": 4000, "format": "rgba8", "color": [0, 0, 0, 0] }),
        0,
    )
    .unwrap();
    let out = render_multi_with(&engine, &g, &[], Digest::default(), &NoMonitor).unwrap();
    let px = &unwrap_img(&out).px;
    assert_eq!(
        (px.width(), px.height(), px.format()),
        (6000, 4000, PixelFormat::Rgba8)
    );
    for ty in 0..px.tiles_y() {
        for tx in 0..px.tiles_x() {
            assert!(px.is_zero_tile(tx, ty), "({tx}, {ty}) が Tile::Zero でない");
        }
    }
    // NodeCache 計上（Value::chunks）が 0 バイト
    let mut cache = NodeCache::new(1 << 30);
    assert_eq!(cache.register_external(&out), 0);

    // 1 タイルだけ CoW 書き込みすると 1 タイル分だけ計上され、他は Tile::Zero のまま共有される
    let mut modified = px.clone();
    modified.try_tile_mut(1, 2).unwrap()[0] = 42;
    assert!(!modified.is_zero_tile(1, 2));
    assert!(modified.is_zero_tile(0, 0));
    assert!(modified.shares_tile(px, 0, 0));
    assert!(!modified.shares_tile(px, 1, 2));
    let mod_val = img(modified.clone());
    let mut c2 = NodeCache::new(1 << 30);
    assert_eq!(c2.register_external(&mod_val), 256 * 256 * 4);

    // 0 に戻して compact_tile / update_tiles すると再び Tile::Zero（0 B）へ戻る
    modified.tile_mut(1, 2)[0] = 0;
    assert_eq!(modified, *px, "未圧縮でも全ゼロなら PartialEq で一致");
    modified.compact_tile(1, 2);
    assert!(modified.is_zero_tile(1, 2));
    let mut c3 = NodeCache::new(1 << 30);
    assert_eq!(c3.register_external(&img(modified.clone())), 0);

    // update_tiles でも非ゼロ化 → 全ゼロ化で自動的に Tile::Zero へ戻る
    modified
        .update_tiles(
            &NoMonitor,
            |r| r.x == 0 && r.y == 0,
            |_, buf| {
                buf[3] = 9;
                Ok(())
            },
        )
        .unwrap();
    assert!(!modified.is_zero_tile(0, 0));
    modified
        .update_tiles(
            &NoMonitor,
            |r| r.x == 0 && r.y == 0,
            |_, buf| {
                buf[3] = 0;
                Ok(())
            },
        )
        .unwrap();
    assert!(modified.is_zero_tile(0, 0));

    // Straight Alpha：α == 0 でも RGB != 0 なら Tile::Zero に潰さず RGB をそのまま保持
    let g_sa = multi_node_graph(
        "image.blank",
        1,
        json!({ "width": 300, "height": 260, "format": "rgba8", "color": [12, 34, 56, 0] }),
        0,
    )
    .unwrap();
    let sa = render_multi_with(&engine, &g_sa, &[], Digest::default(), &NoMonitor).unwrap();
    let sa_px = &unwrap_img(&sa).px;
    assert!(!sa_px.is_zero_tile(0, 0));
    assert_eq!(sa_px.pixel(0, 0), Some(&[12u8, 34, 56, 0][..]));
    assert_eq!(sa_px.pixel(299, 259), Some(&[12u8, 34, 56, 0][..]));
    let mut c4 = NodeCache::new(1 << 30);
    assert_eq!(c4.register_external(&sa), 300 * 260 * 4);
}

/// E63-2：疎タイルと `holes` の境界：`is_zero_tile` が hole を読むと記録し、`shares_tile` と `delta::refine` が
/// hole を共有と誤認しないこと。`RasterBuilder` でもゼロタイルが正しく組めダイジェストが一致すること。
#[test]
fn sparse_tiles_respect_holes_and_builder_matches_from_rows() {
    let zero = Raster::zeroed(520, 300, PixelFormat::Rgba8, None).unwrap();
    let mut hole = Tiles::none(520, 300, TILE);
    hole.insert(1, 0);
    let holed = zero.invalidate(&hole);

    // is_zero_tile は hole に対して false を返し、holes_read を立てる
    assert!(holed.is_zero_tile(0, 0));
    assert!(!holed.holes_read());
    assert!(!holed.is_zero_tile(1, 0));
    assert!(holed.holes_read());

    // shares_tile はどちらかが hole なら Tile::Zero 同士でも false
    assert!(zero.shares_tile(&holed, 0, 0));
    assert!(!zero.shares_tile(&holed, 1, 0));
    assert!(!holed.shares_tile(&zero, 1, 0));

    // delta::refine は前回 hole だったタイル（両側ゼロでも）を必ず変更として報告する
    let OutputChange::Tiles(map) = refine(&img(holed.clone()), &img(zero.clone()), &Area::All)
    else {
        panic!("タイルの報告でない");
    };
    assert_eq!(map[&0].iter().collect::<Vec<_>>(), vec![(1, 0)]);
    // 逆向き（前回有効 → 今回 hole）も共有と誤認しない
    let OutputChange::Tiles(map2) = refine(&img(zero.clone()), &img(holed), &Area::All) else {
        panic!("タイルの報告でない");
    };
    assert_eq!(map2[&0].iter().collect::<Vec<_>>(), vec![(1, 0)]);

    // RasterBuilder：ゼロタイルと非ゼロタイルが混在する画像で from_rows とダイジェスト完全一致
    let (w, h) = (520u32, 300u32);
    let mut rows = vec![0u8; w as usize * h as usize * 4];
    rows[(10 * w as usize + 300) * 4..((10 * w as usize + 300) * 4 + 4)]
        .copy_from_slice(&[7, 8, 9, 255]);
    let from_rows = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &rows).unwrap();
    let mut builder = RasterBuilder::new(w, h, PixelFormat::Rgba8, None).unwrap();
    for y in 0..h as usize {
        builder
            .push_row(&rows[y * w as usize * 4..(y + 1) * w as usize * 4])
            .unwrap();
    }
    let built = builder.finish().unwrap();
    assert!(built.is_zero_tile(0, 0));
    assert!(!built.is_zero_tile(1, 0));
    assert!(built.is_zero_tile(0, 1));
    assert_eq!(
        img(from_rows).digest().unwrap(),
        img(built).digest().unwrap()
    );
}

/// E63-3：`image.blank` の検証（`Indexed8`・0 サイズ・上限・無効色・`enabled = false` 拒否・`space_chain` 境界）。
#[test]
fn image_blank_validation_disabled_rejection_and_space_chain() {
    let engine = engine();
    // Indexed8 は parse/infer で拒否
    let g_idx = multi_node_graph(
        "image.blank",
        1,
        json!({ "width": 8, "height": 8, "format": "indexed8", "color": [0, 0, 0, 0] }),
        0,
    )
    .unwrap();
    assert!(engine.compile(&g_idx, &BTreeMap::new()).is_err());

    // グレーに非グレー色・不透明形式に半透明色は拒否
    for bad in [
        json!({ "width": 8, "height": 8, "format": "gray8", "color": [10, 20, 30, 255] }),
        json!({ "width": 8, "height": 8, "format": "rgb8", "color": [10, 20, 30, 128] }),
        json!({ "width": 0, "height": 8, "format": "rgba8", "color": [0, 0, 0, 0] }),
    ] {
        let g = multi_node_graph("image.blank", 1, bad, 0).unwrap();
        assert!(engine.compile(&g, &BTreeMap::new()).is_err());
    }

    // 上限超過は TooLarge
    let narrow = Engine::with_limits(Limits {
        max_dim: 64,
        ..Limits::default()
    })
    .unwrap();
    let g_big = multi_node_graph(
        "image.blank",
        1,
        json!({ "width": 65, "height": 10, "format": "rgba8", "color": [0, 0, 0, 0] }),
        0,
    )
    .unwrap();
    let issues = narrow.compile(&g_big, &BTreeMap::new()).err().unwrap();
    assert_eq!(issues.0[0].code, IssueCode::TooLarge);

    // enabled = false は compile でも EditSession でも BadInput で拒否
    let mut g_dis = multi_node_graph(
        "image.blank",
        1,
        json!({ "width": 8, "height": 8, "format": "rgba8", "color": [0, 0, 0, 0] }),
        0,
    )
    .unwrap();
    g_dis.nodes[0].enabled = false;
    let issues = engine.compile(&g_dis, &BTreeMap::new()).err().unwrap();
    assert_eq!(issues.0[0].code, IssueCode::BadInput);

    let g_ok = multi_node_graph(
        "image.blank",
        1,
        json!({ "width": 8, "height": 8, "format": "rgba8", "color": [0, 0, 0, 0] }),
        0,
    )
    .unwrap();
    let mut session =
        EditSession::open(&engine, &g_ok, Digest::default(), HistoryLimits::default()).unwrap();
    let err = session.commit(
        &engine,
        Edit::SetEnabled {
            node: NodeId(1),
            enabled: false,
        },
        CommitMode::Step,
    );
    assert!(
        matches!(err, Err(EngineError::Invalid(ref i)) if i.0[0].code == IssueCode::BadInput),
        "{err:?}"
    );

    // Plan::space_chain / time_chain：0 入力起点だけの文書では安全に None（パニックしない）
    let plan0 = engine.compile(&g_ok, &BTreeMap::new()).unwrap();
    assert_eq!(plan0.space_chain(OutputId(0)), None);
    assert_eq!(plan0.time_chain(OutputId(0)), None);

    // ブランチ側に image.blank を置き、メインチェーン（入力 0）を layer.blend の port 0 に繋いだ文書ではメインチェーンの space_chain が取れる
    let mut dag = Graph::new_single();
    dag.nodes.push(Node {
        id: NodeId(1),
        op: "image.blank".into(),
        v: 1,
        params: json!({ "width": 8, "height": 8, "format": "rgba8", "color": [0, 0, 0, 0] }),
        inputs: vec![],
        seed: 0,
        enabled: true,
        meta: None,
    });
    dag.nodes.push(Node {
        id: NodeId(2),
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 0, "y": 0 } }),
        inputs: vec![
            PortRef::Input { id: InputId(0) },
            PortRef::Node { id: NodeId(1) },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    dag.outputs[0].from = PortRef::Node { id: NodeId(2) };
    dag.next_id = 3;
    let base_shape = Shape::Image {
        w: kura_engine::shape::Dim::Exact(16),
        h: kura_engine::shape::Dim::Exact(12),
        fmt: PixelFormat::Rgb8,
    };
    let dag_plan = engine
        .compile(&dag, &BTreeMap::from([(InputId(0), base_shape)]))
        .unwrap();
    let chain = dag_plan.space_chain(OutputId(0)).unwrap();
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0].op, "layer.blend");
}

/// E63-4：任意入力ポート（`PortSpec.optional`）の登録表拒否と `layer.blend` の入力数・マスク形式検査。
#[test]
fn optional_port_constraints_and_blend_input_validation() {
    #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct EmptyParams {}
    impl OpParams for EmptyParams {
        fn schema() -> ParamSchema {
            ParamSchema { params: vec![] }
        }
    }
    const BAD_OPT_INPUTS: &[PortSpec] = &[
        PortSpec::optional("a", &[ValueKind::Image]),
        PortSpec::required("b", &[ValueKind::Image]),
    ];

    struct BadOptionalOrder;
    impl Op for BadOptionalOrder {
        const ID: &'static str = "test.bad_opt";
        const VERSION: u16 = 1;
        type Params = EmptyParams;
        fn signature() -> Signature {
            Signature {
                inputs: BAD_OPT_INPUTS,
                lift: Lift::None,
                numeric: Numeric::Exact,
                meta: MetaAccess::Map,
            }
        }
        fn infer(_: &EmptyParams, _: &[Shape], _: &InferCx<'_>) -> Result<Inferred, Issues> {
            Err(Issues::none())
        }
        fn apply(
            _: &EmptyParams,
            _: &[&Value],
            _: &mut ApplyCx<'_>,
        ) -> Result<Applied, EngineError> {
            Err(EngineError::Internal("unused".into()))
        }
        fn examples() -> Vec<Example<EmptyParams>> {
            vec![]
        }
    }

    struct ZeroInputLifted;
    impl Op for ZeroInputLifted {
        const ID: &'static str = "test.zero_lifted";
        const VERSION: u16 = 1;
        type Params = EmptyParams;
        fn signature() -> Signature {
            Signature {
                inputs: &[],
                lift: Lift::PerFrame,
                numeric: Numeric::Exact,
                meta: MetaAccess::Map,
            }
        }
        fn infer(_: &EmptyParams, _: &[Shape], _: &InferCx<'_>) -> Result<Inferred, Issues> {
            Err(Issues::none())
        }
        fn apply(
            _: &EmptyParams,
            _: &[&Value],
            _: &mut ApplyCx<'_>,
        ) -> Result<Applied, EngineError> {
            Err(EngineError::Internal("unused".into()))
        }
        fn examples() -> Vec<Example<EmptyParams>> {
            vec![]
        }
    }

    let mut reg = Registry::empty();
    assert!(reg.add_current::<BadOptionalOrder>().is_err());
    assert!(reg.add_current::<ZeroInputLifted>().is_err());

    // layer.blend：入力数 0・1・4 と Gray8/Gray16 以外のマスクを拒否
    let engine = engine();
    let img_shape = |fmt| Shape::Image {
        w: kura_engine::shape::Dim::Exact(8),
        h: kura_engine::shape::Dim::Exact(8),
        fmt,
    };
    let params = json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 0, "y": 0 } });
    for bad_count in [0usize, 1, 4] {
        let g = multi_node_graph("layer.blend", 1, params.clone(), bad_count).unwrap();
        let shapes: BTreeMap<InputId, Shape> = (0..bad_count)
            .map(|i| (InputId(i as u16), img_shape(PixelFormat::Gray8)))
            .collect();
        let issues = engine.compile(&g, &shapes).err().unwrap();
        assert_eq!(issues.0[0].code, IssueCode::BadInput, "count={bad_count}");
    }
    for bad_mask in [
        PixelFormat::Rgba8,
        PixelFormat::Rgb8,
        PixelFormat::GrayA8,
        PixelFormat::GrayA16,
        PixelFormat::Rgb16,
        PixelFormat::Rgba16,
        PixelFormat::Indexed8,
    ] {
        let g = multi_node_graph("layer.blend", 1, params.clone(), 3).unwrap();
        let shapes = BTreeMap::from([
            (InputId(0), img_shape(PixelFormat::Rgba8)),
            (InputId(1), img_shape(PixelFormat::Rgba8)),
            (InputId(2), img_shape(bad_mask)),
        ]);
        let issues = engine.compile(&g, &shapes).err().unwrap();
        assert_eq!(issues.0[0].code, IssueCode::BadInput, "mask={bad_mask:?}");
    }
}

/// E63-5：`layer.blend` の出力形式昇格表（不透明 `base` 維持）と独立 `u128` 参照実装とのビット完全一致、
/// および不透明黒 `Tile::Zero` の非短絡確認。
#[test]
fn layer_blend_format_promotion_reference_exact_and_opaque_black_not_skipped() {
    // 出力形式昇格表の代表組み合わせと全 9×9 不変条件
    assert_eq!(
        out_format(PixelFormat::Rgb8, PixelFormat::Rgba8),
        PixelFormat::Rgb8
    );
    assert_eq!(
        out_format(PixelFormat::Rgb16, PixelFormat::Rgba8),
        PixelFormat::Rgb16
    );
    assert_eq!(
        out_format(PixelFormat::Rgb8, PixelFormat::Rgba16),
        PixelFormat::Rgb16
    );
    assert_eq!(
        out_format(PixelFormat::Gray8, PixelFormat::Rgba8),
        PixelFormat::Rgb8
    );
    assert_eq!(
        out_format(PixelFormat::Gray8, PixelFormat::GrayA8),
        PixelFormat::Gray8
    );
    assert_eq!(
        out_format(PixelFormat::Gray8, PixelFormat::GrayA16),
        PixelFormat::Gray16
    );
    assert_eq!(
        out_format(PixelFormat::GrayA8, PixelFormat::Gray16),
        PixelFormat::GrayA16
    );
    assert_eq!(
        out_format(PixelFormat::GrayA8, PixelFormat::Rgb8),
        PixelFormat::Rgba8
    );
    assert_eq!(
        out_format(PixelFormat::Indexed8, PixelFormat::Gray8),
        PixelFormat::Rgba8
    );
    assert_eq!(
        out_format(PixelFormat::Indexed8, PixelFormat::Gray16),
        PixelFormat::Rgba16
    );

    let engine = engine();
    // 境界ケースを含む複数フォーマット・オフセット・マスクで独立参照実装とビット完全一致
    let cases: Vec<(PixelFormat, PixelFormat, Option<PixelFormat>, f64, IPoint)> = vec![
        (
            PixelFormat::Rgba8,
            PixelFormat::Rgba8,
            None,
            1.0,
            IPoint { x: 0, y: 0 },
        ),
        (
            PixelFormat::Rgba8,
            PixelFormat::Rgba8,
            Some(PixelFormat::Gray8),
            0.5,
            IPoint { x: -7, y: 5 },
        ),
        (
            PixelFormat::Rgb8,
            PixelFormat::Rgba8,
            None,
            0.37,
            IPoint { x: 3, y: -2 },
        ),
        (
            PixelFormat::Rgba16,
            PixelFormat::Rgba8,
            Some(PixelFormat::Gray16),
            0.73,
            IPoint { x: 4, y: 6 },
        ),
        (
            PixelFormat::Gray8,
            PixelFormat::GrayA16,
            Some(PixelFormat::Gray8),
            0.5,
            IPoint { x: 1, y: 1 },
        ),
        (
            PixelFormat::Indexed8,
            PixelFormat::Rgba8,
            None,
            0.85,
            IPoint { x: -3, y: -4 },
        ),
        (
            PixelFormat::Rgba8,
            PixelFormat::Indexed8,
            Some(PixelFormat::Gray8),
            0.6,
            IPoint { x: 2, y: 2 },
        ),
    ];
    for (i, (bf, tf, mf, opacity, offset)) in cases.into_iter().enumerate() {
        let base = InputGen::Noise {
            w: 19,
            h: 17,
            fmt: bf,
            seed: 200 + i as u64 * 3,
        }
        .generate()
        .unwrap();
        let top = InputGen::Noise {
            w: 15,
            h: 13,
            fmt: tf,
            seed: 201 + i as u64 * 3,
        }
        .generate()
        .unwrap();
        let mask = mf.map(|f| {
            InputGen::Noise {
                w: 11,
                h: 10,
                fmt: f,
                seed: 202 + i as u64 * 3,
            }
            .generate()
            .unwrap()
        });
        let mut ins = vec![base.clone(), top.clone()];
        if let Some(m) = &mask {
            ins.push(m.clone());
        }
        let g = multi_node_graph(
            "layer.blend",
            1,
            json!({ "mode": "normal", "opacity": opacity, "offset": offset }),
            ins.len(),
        )
        .unwrap();
        let got = render_multi_with(&engine, &g, &ins, Digest::default(), &NoMonitor).unwrap();
        let want = ref_blend_raster(
            &unwrap_img(&base).px,
            &unwrap_img(&top).px,
            mask.as_ref().map(|v| &unwrap_img(v).px),
            opacity,
            offset,
        );
        assert_eq!(
            unwrap_img(&got).px,
            want,
            "case {i}: {bf:?}+{tf:?} mask={mf:?}"
        );
    }

    // 規則 1：base に α == 0 かつ RGB != 0 の画素があり top が α == 0 のとき、base の RGB を保持する
    let base_sa = Raster::filled(4, 4, PixelFormat::Rgba8, None, &[77, 88, 99, 0]).unwrap();
    let top_trans = Raster::zeroed(4, 4, PixelFormat::Rgba8, None).unwrap();
    let g_sa = multi_node_graph(
        "layer.blend",
        1,
        json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 0, "y": 0 } }),
        2,
    )
    .unwrap();
    let out_sa = render_multi_with(
        &engine,
        &g_sa,
        &[img(base_sa.clone()), img(top_trans)],
        Digest::default(),
        &NoMonitor,
    )
    .unwrap();
    assert_eq!(
        unwrap_img(&out_sa).px.pixel(0, 0),
        Some(&[77u8, 88, 99, 0][..])
    );
    assert!(unwrap_img(&out_sa).px.shares_tile(&base_sa, 0, 0));

    // 重要回帰：top が Rgb8 の全黒（Tile::Zero）でも不透明黒なので白下地の上で黒になる（透明短絡しない！）
    let white = Raster::filled(8, 8, PixelFormat::Rgb8, None, &[255, 255, 255]).unwrap();
    let black_rgb8 = Raster::zeroed(8, 8, PixelFormat::Rgb8, None).unwrap();
    assert!(black_rgb8.is_zero_tile(0, 0));
    let out_blk = render_multi_with(
        &engine,
        &g_sa,
        &[img(white.clone()), img(black_rgb8)],
        Digest::default(),
        &NoMonitor,
    )
    .unwrap();
    assert_eq!(unwrap_img(&out_blk).px.pixel(0, 0), Some(&[0u8, 0, 0][..]));

    // 重要回帰：top が Indexed8 の全 0（Tile::Zero）でも palette[0] が不透明赤なら赤く合成される
    let pal_opaque = Palette {
        colors: vec![[200, 10, 20, 255]],
    };
    let idx_opaque = Raster::zeroed(8, 8, PixelFormat::Indexed8, Some(pal_opaque)).unwrap();
    assert!(idx_opaque.is_zero_tile(0, 0));
    let out_idx = render_multi_with(
        &engine,
        &g_sa,
        &[img(white), img(idx_opaque)],
        Digest::default(),
        &NoMonitor,
    )
    .unwrap();
    assert_eq!(
        unwrap_img(&out_idx).px.pixel(0, 0),
        Some(&[200u8, 10, 20][..])
    );
}

/// E63-6：任意オフセット（256 の倍数でない位置で最大 4 タイル重なり）・`opacity == 0`・`mask` ゼロでの
/// `base` タイル `Arc` ゼロコピー共有短絡と、メタデータ引き継ぎの確認。
#[test]
fn layer_blend_tile_zero_copy_short_circuit_and_metadata() {
    let engine = engine();
    let base_px = InputGen::Noise {
        w: 800,
        h: 600,
        fmt: PixelFormat::Rgba8,
        seed: 55,
    }
    .generate()
    .unwrap();
    let mut base_img = unwrap_img(&base_px).clone();
    base_img.meta.dpi = Some((300, 300));
    base_img.meta.pivot = Some(IPoint { x: 10, y: 20 });
    base_img.meta.grid = Some(Grid {
        cell_w: 16,
        cell_h: 16,
        offset_x: 0,
        offset_y: 0,
        gap_x: 0,
        gap_y: 0,
    });
    base_img.meta.icc = Some(Arc::new(vec![1, 2, 3, 4]));
    let base_val = Value::Image(Arc::new(base_img.clone()));

    // top は 800×600 の疎透明画像に、タイル (2, 1) の 1 画素 (600, 300) だけ不透明赤を置いたもの
    let mut top_px = Raster::zeroed(800, 600, PixelFormat::Rgba8, None).unwrap();
    top_px.try_tile_mut(2, 1).unwrap()
        [((300 - 256) * 256 + (600 - 512)) * 4..((300 - 256) * 256 + (600 - 512)) * 4 + 4]
        .copy_from_slice(&[255, 0, 0, 255]);
    assert!(!top_px.is_zero_tile(2, 1));
    assert!(top_px.is_zero_tile(0, 0));

    // 256 の倍数でないオフセット (137, 211)：(600, 300) は base の (737, 511) = タイル (2, 1) に乗る。
    // ただし top タイル (2, 1) は [512..768) × [256..512) なので、offset +(137, 211) で
    // [649..905) × [467..723) に掛かり、base の (2, 1), (3, 1), (2, 2), (3, 2) だけが top(2, 1) に重なる。
    // 残りの全タイル（例：(0, 0), (1, 0), (0, 1), (1, 1), (2, 0), (0, 2), (1, 2)）は重なる最大 4 枚の top タイルが
    // すべて範囲外または Tile::Zero のため O(1) で base タイルをゼロコピー共有する！
    let g = multi_node_graph(
        "layer.blend",
        1,
        json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 137, "y": 211 } }),
        2,
    )
    .unwrap();
    let out = render_multi_with(
        &engine,
        &g,
        &[base_val.clone(), img(top_px.clone())],
        Digest::default(),
        &NoMonitor,
    )
    .unwrap();
    let out_img = unwrap_img(&out);
    assert_eq!(
        out_img.meta, base_img.meta,
        "base のメタデータをそのまま引き継ぐ"
    );
    assert_eq!(out_img.px.pixel(737, 511), Some(&[255u8, 0, 0, 255][..]));
    assert!(!out_img.px.shares_tile(&base_img.px, 2, 1));
    for (tx, ty) in [
        (0, 0),
        (1, 0),
        (2, 0),
        (3, 0),
        (0, 1),
        (1, 1),
        (0, 2),
        (1, 2),
    ] {
        assert!(
            out_img.px.shares_tile(&base_img.px, tx, ty),
            "任意オフセットで重なる top タイルがすべて Tile::Zero なので ({tx}, {ty}) は共有されるべき"
        );
    }

    // opacity == 0.0 は全タイルをゼロコピー共有
    let g0 = multi_node_graph(
        "layer.blend",
        1,
        json!({ "mode": "normal", "opacity": 0.0, "offset": { "x": 0, "y": 0 } }),
        2,
    )
    .unwrap();
    let out0 = render_multi_with(
        &engine,
        &g0,
        &[base_val.clone(), img(top_px.clone())],
        Digest::default(),
        &NoMonitor,
    )
    .unwrap();
    for ty in 0..base_img.px.tiles_y() {
        for tx in 0..base_img.px.tiles_x() {
            assert!(unwrap_img(&out0).px.shares_tile(&base_img.px, tx, ty));
        }
    }

    // mask が全ゼロなら全タイルをゼロコピー共有
    let zero_mask = Raster::zeroed(800, 600, PixelFormat::Gray8, None).unwrap();
    let gm = multi_node_graph(
        "layer.blend",
        1,
        json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 137, "y": 211 } }),
        3,
    )
    .unwrap();
    let outm = render_multi_with(
        &engine,
        &gm,
        &[base_val, img(top_px), img(zero_mask)],
        Digest::default(),
        &NoMonitor,
    )
    .unwrap();
    for ty in 0..base_img.px.tiles_y() {
        for tx in 0..base_img.px.tiles_x() {
            assert!(unwrap_img(&outm).px.shares_tile(&base_img.px, tx, ty));
        }
    }
}

/// E63-7：多入力ノードの `!node.enabled` パススルー：`top` ブランチと `mask` ブランチを持つ `layer.blend(enabled = false)` を
/// `render`・`render_cached`・`render_area`・`estimate` で正しく描き、`render_area` で未使用枝を評価しないこと。
#[test]
fn disabled_layer_blend_skips_side_branches_across_all_executors() {
    let engine = engine();
    let base = InputGen::Noise {
        w: 300,
        h: 260,
        fmt: PixelFormat::Rgb8,
        seed: 77,
    }
    .generate()
    .unwrap();
    let g = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![InputSlot {
            id: InputId(0),
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        }],
        nodes: vec![
            // メインチェーン上流の操作（入力 0 の変換）
            Node {
                id: NodeId(1),
                op: "image.flip".into(),
                v: 1,
                params: json!({ "axis": "horizontal" }),
                inputs: vec![PortRef::Input { id: InputId(0) }],
                seed: 0,
                enabled: true,
                meta: None,
            },
            // top ブランチ（image.blank → image.flip）
            Node {
                id: NodeId(2),
                op: "image.blank".into(),
                v: 1,
                params: json!({ "width": 300, "height": 260, "format": "rgba8", "color": [255, 0, 0, 200] }),
                inputs: vec![],
                seed: 0,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(3),
                op: "image.flip".into(),
                v: 1,
                params: json!({ "axis": "vertical" }),
                inputs: vec![PortRef::Node { id: NodeId(2) }],
                seed: 0,
                enabled: true,
                meta: None,
            },
            // mask ブランチ（image.blank）
            Node {
                id: NodeId(4),
                op: "image.blank".into(),
                v: 1,
                params: json!({ "width": 300, "height": 260, "format": "gray8", "color": [128, 128, 128, 255] }),
                inputs: vec![],
                seed: 0,
                enabled: true,
                meta: None,
            },
            // 無効にした 3 入力 layer.blend（inputs[0] の Node(1) のみ通すべき）
            Node {
                id: NodeId(5),
                op: "layer.blend".into(),
                v: 1,
                params: json!({ "mode": "normal", "opacity": 0.9, "offset": { "x": 10, "y": 10 } }),
                inputs: vec![
                    PortRef::Node { id: NodeId(1) },
                    PortRef::Node { id: NodeId(3) },
                    PortRef::Node { id: NodeId(4) },
                ],
                seed: 0,
                enabled: false,
                meta: None,
            },
        ],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(5) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 6,
        working_color_space: None,
    };

    // 期待値：メインチェーンの Node(1) だけ
    let mut g_want = Graph::new_single();
    g_want
        .push_linear("image.flip", 1, json!({ "axis": "horizontal" }), 0)
        .unwrap();
    let shapes = BTreeMap::from([(InputId(0), base.shape())]);
    let plan = engine.compile(&g, &shapes).unwrap();
    let want_plan = engine.compile(&g_want, &shapes).unwrap();
    let plain_in = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: base.clone(),
            source: Digest::default(),
        },
    )]);
    let fin_in = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(base, Digest::default()).unwrap(),
    )]);
    let want = engine.render(&want_plan, &plain_in, &NoMonitor).unwrap();

    // 1. render
    let r_plain = engine.render(&plan, &plain_in, &NoMonitor).unwrap();
    assert_eq!(r_plain.outputs[0].digest, want.outputs[0].digest);

    // 2. render_cached（冷えた・温まった・verify_hits）
    let mut cache = NodeCache::new(1 << 30);
    let opts = RenderOptions {
        digests: true,
        verify_hits: true,
        ..RenderOptions::default()
    };
    let r_cold = engine
        .render_cached(&plan, &fin_in, &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(r_cold.outputs[0].digest, Some(want.outputs[0].digest));
    let r_warm = engine
        .render_cached(&plan, &fin_in, &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(r_warm.outputs[0].digest, Some(want.outputs[0].digest));

    // 3. render_area（部分矩形・全体）：top/mask ブランチ（Node 2, 3, 4）をスキップしても Internal エラーにならず一致
    let mut area_cache = NodeCache::new(1 << 30);
    let rect = IRect::new(10, 20, 64, 48);
    let r_area = engine
        .render_area(
            &plan,
            &fin_in,
            &mut area_cache,
            &AreaRequest {
                output: OutputId(0),
                area: Area::rect(0, rect),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert!(
        r_area.stats.skipped >= 3,
        "未使用の top・mask ブランチ（3 ノード）がスキップされること: {:?}",
        r_area.stats
    );
    let mut got_buf = vec![0u8; 64 * 48 * 3];
    let mut want_buf = vec![0u8; 64 * 48 * 3];
    r_area.value.read_rect(0, rect, &mut got_buf).unwrap();
    unwrap_img(&want.outputs[0].value)
        .px
        .read_rect(rect, &mut want_buf)
        .unwrap();
    assert_eq!(got_buf, want_buf);

    let r_all = engine
        .render_area(
            &plan,
            &fin_in,
            &mut NodeCache::new(1 << 30),
            &AreaRequest {
                output: OutputId(0),
                area: Area::All,
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert!(r_all.stats.skipped >= 3);
    assert_eq!(
        r_all.value.exact().unwrap().digest().unwrap(),
        want.outputs[0].digest
    );

    // 4. estimate もエラーなく通る
    let est = engine.estimate(&plan, &EstimateSpec::new(3), None).unwrap();
    assert!(est.peak > 0);
}

/// E63-8：全ゼロ `image.blank` が `NodeCache::new(0)` に保存・ヒットせず、`set_capacity(0)` で追い出されること。
#[test]
fn zero_byte_blank_respects_node_cache_zero_capacity_and_eviction() {
    let engine = engine();
    let g = multi_node_graph(
        "image.blank",
        1,
        json!({ "width": 512, "height": 512, "format": "rgba8", "color": [0, 0, 0, 0] }),
        0,
    )
    .unwrap();
    let plan = engine.compile(&g, &BTreeMap::new()).unwrap();
    let opts = RenderOptions {
        digests: true,
        verify_hits: true,
        ..RenderOptions::default()
    };

    // NodeCache::new(0) では保存もヒットもしない
    let mut zero_cap = NodeCache::new(0);
    let r1 = engine
        .render_cached(&plan, &BTreeMap::new(), &mut zero_cap, &opts, &NoMonitor)
        .unwrap();
    assert_eq!((zero_cap.bytes(), zero_cap.len()), (0, 0));
    let r2 = engine
        .render_cached(&plan, &BTreeMap::new(), &mut zero_cap, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(r1.outputs[0].digest, r2.outputs[0].digest);
    assert_eq!((zero_cap.bytes(), zero_cap.len()), (0, 0));
    assert_eq!(zero_cap.stats().hits, 0);

    // capacity > 0 では 0 バイトで保存・ヒットし、set_capacity(0) で全追い出しされ次回はヒットしない
    let mut cache = NodeCache::new(1 << 20);
    engine
        .render_cached(&plan, &BTreeMap::new(), &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!((cache.bytes(), cache.len(), cache.stats().hits), (0, 1, 0));
    engine
        .render_cached(&plan, &BTreeMap::new(), &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!((cache.bytes(), cache.len(), cache.stats().hits), (0, 1, 1));
    cache.set_capacity(0);
    assert_eq!((cache.bytes(), cache.len()), (0, 0));
    engine
        .render_cached(&plan, &BTreeMap::new(), &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!((cache.bytes(), cache.len(), cache.stats().hits), (0, 0, 1));
}
