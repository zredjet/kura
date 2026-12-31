//! M23 段 3 受け入れテスト（E78・E4・E18・E21・E25・E31・E32・E33・docs/editing.md §23.4・§23.5）。
//!
//! 1. **E78-1**：`v: 1` の `"retouch"` 拒否（`UnknownVersion`）、`Op::numeric_for`（`Heal` のみ `Float`・他 5 種 `Exact`）、
//!    `Op::reach`（`DodgeBurn`/`Sponge` は `Same`・他 4 種は `Global`）、`carry_rem`/`skip_first`/`prev_dab`・全形式の厳密検証。
//! 2. **E78-2**：指先・コピースタンプ・覆い焼き／焼き込み・スポンジ・ぼかし／シャープ 5 種の視覚的・数値的性質、
//!    乗算済み安全（透明ゴミ RGB 非滲み・黒フリンジゼロ・アルファ保存・ゼロタイル再圧縮）、全対応形式とトリム済み `Frames`。
//! 3. **E78-3（E21 1 ビット完全一致）**：ストリーミング 5 種（指先・コピースタンプ自己重なり含む・覆い焼き／焼き込み・
//!    スポンジ・ぼかし／シャープ）の 0 ダブ微小区間入り 4 分割チャンク ⇔ 単一ストローク ⇔ `apply_appended` の 1 ビット完全一致。
//! 4. **E78-4（修復ブラシ `Heal`）**：ソース明度追従 Poisson 無縫合、スポット 8 方位透明除外探索＋Laplace フォールバック、
//!    切り抜き端透明隣接 Neumann（黒フリンジ 0）、孤立島（純 Neumann 特異系）直接コピー＆透明不変フォールバック、
//!    16 ビット滑らかさ、`1500×20` 電線通過 vs 大面積 `TooLarge` 事前拒否、`work_bytes == bbox_area * 64`、途中キャンセル。
//! 5. **E78-5（E4・E18・E31・E32・`preview_continue_if`）**：1/3/16 スレッド決定性、レシピ E4 一致、
//!    `param_change` 追記タイト領域 vs 末尾非局所保守拡大＆`render_view` 一致、24MP レベル 2 `downscale_changed` 一致、
//!    `EditSession::preview_continue_if` ストリーミング→取消／確定の結合検証。
//! 6. **NFR-12 予備実測（`#[ignore]`）**：`retouch-chunk-4096-32px`（≤ 25ms）・`retouch-chunk-24mp-64px`（≤ 25ms）・
//!    `heal-spot-24mp-64px`（≤ 40ms）の 3 スレッド `--release` 計測。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kura_engine::digest::Digest;
use kura_engine::doc::{Graph, InputId, NodeId, OutputId, PortRef};
use kura_engine::error::{EngineError, IssueCode};
use kura_engine::geom::{FIXED_COORD_LIMIT, FIXED_SCALE, IPoint, IRect, Size};
use kura_engine::monitor::{Monitor, NoMonitor};
use kura_engine::op::{ApplyCx, Numeric, Op, Work};
use kura_engine::ops::paint::actions::{Actions, PaintParams};
use kura_engine::paint::heal::MAX_HEAL_BBOX_AREA;
use kura_engine::paint::retouch::{
    BlurSharpenKind, DodgeBurnKind, HealMode, RetouchKind, SpongeMode, ToneRange, apply_retouch,
};
use kura_engine::paint::soft_brush::{dab_step, for_each_dab};
use kura_engine::paint::{
    ActionList, BrushShape, FixedPointList, PaintAction, PaintColor, SoftBlendMode, SoftBrush,
    SoftTool,
};
use kura_engine::recipe::{Facts, Recipe};
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::estimate::EstimateSpec;
use kura_engine::render::region::{Area, Reach, Rects};
use kura_engine::render::view::ViewRequest;
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits};
use kura_engine::shape::{Dim, Shape};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Frame, Frames, Image, PixelFormat, Raster, Value};
use serde_json::json;

fn fp(x: i64, y: i64) -> IPoint {
    IPoint {
        x: x * FIXED_SCALE + 128,
        y: y * FIXED_SCALE + 128,
    }
}

fn default_brush(size: u16) -> SoftBrush {
    SoftBrush {
        shape: BrushShape::Circle,
        size,
        hardness: 60,
        spacing: 25,
    }
}

fn retouch_action(
    kind: RetouchKind,
    brush: SoftBrush,
    points: Vec<IPoint>,
    carry_rem: u32,
    skip_first: bool,
    prev_dab: Option<IPoint>,
    frame: u32,
) -> PaintAction {
    PaintAction::Retouch {
        kind,
        brush,
        points: FixedPointList(points),
        carry_rem,
        skip_first,
        prev_dab,
        frame,
    }
}

fn image_from_rows(w: u32, h: u32, fmt: PixelFormat, rows: &[u8]) -> Value {
    let px = Raster::from_rows(w, h, fmt, None, rows).unwrap();
    Value::Image(Arc::new(Image {
        px,
        meta: Default::default(),
    }))
}

fn read_image_bytes(v: &Value) -> Vec<u8> {
    let Value::Image(img) = v else {
        panic!("画像ではありません");
    };
    let mut out = vec![0u8; img.px.width() as usize * img.px.height() as usize * img.px.bpp()];
    img.px
        .read_rect(IRect::new(0, 0, img.px.width(), img.px.height()), &mut out)
        .unwrap();
    out
}

fn render_actions(engine: &Engine, input: Value, actions: Vec<PaintAction>) -> Value {
    let mut g = Graph::new_single();
    g.push_linear(
        Actions::ID,
        Actions::VERSION,
        serde_json::to_value(PaintParams {
            actions: ActionList::from(actions),
        })
        .unwrap(),
        0,
    )
    .unwrap();
    let mut shapes = BTreeMap::new();
    shapes.insert(InputId(0), input.shape());
    let plan = engine.compile(&g, &shapes).unwrap();
    let mut inputs = BTreeMap::new();
    inputs.insert(
        InputId(0),
        InputValue {
            value: input,
            source: Digest([1; 32]),
        },
    );
    engine
        .render(&plan, &inputs, &NoMonitor)
        .unwrap()
        .outputs
        .remove(0)
        .value
}

/// 点列 `pts` を `split_indices` で複数チャンクの `PaintAction::Retouch` に分割する。
fn split_into_chunks(
    kind: RetouchKind,
    brush: SoftBrush,
    pts: &[IPoint],
    split_indices: &[usize],
    frame: u32,
) -> Vec<PaintAction> {
    let step = dab_step(brush);
    let is_smudge = matches!(kind, RetouchKind::Smudge { .. });
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut carry_rem = 0u32;
    let mut last_dab: Option<IPoint> = None;

    for (ci, &end) in split_indices
        .iter()
        .chain(std::iter::once(&(pts.len() - 1)))
        .enumerate()
    {
        let seg = pts[start..=end].to_vec();
        let skip_first = ci > 0;
        let prev_dab = if skip_first && is_smudge {
            last_dab
        } else {
            None
        };
        chunks.push(retouch_action(
            kind,
            brush,
            seg.clone(),
            if skip_first { carry_rem } else { 0 },
            skip_first,
            prev_dab,
            frame,
        ));
        carry_rem = for_each_dab(
            &seg,
            step,
            if skip_first { carry_rem } else { 0 },
            skip_first,
            &NoMonitor,
            |d| {
                last_dab = Some(d);
                Ok(())
            },
        )
        .unwrap();
        start = end;
    }
    chunks
}

/// E78-1：`v: 1` 拒否、`numeric_for`、`reach`、全引数・形式の厳密 `check()` 検証。
#[test]
fn e78_1_v1_rejects_retouch_and_strict_validation_and_numeric_reach() {
    let engine = Engine::new().unwrap();
    let brush = default_brush(8);
    let pts = vec![fp(4, 4), fp(12, 8)];

    // 1. v: 1 文書への retouch 混入は UnknownVersion 拒否
    let mut bad_v1 = Graph::new_single();
    bad_v1
        .push_linear(
            Actions::ID,
            1,
            json!({
                "actions": [{
                    "type": "retouch",
                    "kind": { "tool": "smudge", "strength": 50 },
                    "brush": { "shape": "circle", "size": 8, "hardness": 50, "spacing": 25 },
                    "points": FixedPointList(pts.clone()),
                    "frame": 0
                }]
            }),
            0,
        )
        .unwrap();
    let rgba_shape = Shape::Image {
        w: Dim::Exact(32),
        h: Dim::Exact(32),
        fmt: PixelFormat::Rgba8,
    };
    let Err(issues) = engine.compile(&bad_v1, &BTreeMap::from([(InputId(0), rgba_shape)])) else {
        panic!("v1 の retouch 混入はエラーになるべき");
    };
    assert!(
        issues.0.iter().any(|i| i.code == IssueCode::UnknownVersion),
        "v1 の retouch 混入は UnknownVersion: {issues:?}"
    );

    // 2. Op::numeric_for & Op::reach の厳密分離
    let mk = |kind| retouch_action(kind, brush, pts.clone(), 0, false, None, 0);
    let smudge = mk(RetouchKind::Smudge { strength: 50 });
    let clone = mk(RetouchKind::Clone {
        delta: IPoint { x: 0, y: 0 },
        flow: 50,
        blend: SoftBlendMode::Normal,
    });
    let heal = mk(RetouchKind::Heal {
        mode: HealMode::Spot,
    });
    let dodge = mk(RetouchKind::DodgeBurn {
        kind: DodgeBurnKind::Dodge,
        range: ToneRange::Midtones,
        exposure: 50,
    });
    let sponge = mk(RetouchKind::Sponge {
        mode: SpongeMode::Desaturate,
        flow: 50,
    });
    let blur = mk(RetouchKind::BlurSharpen {
        kind: BlurSharpenKind::Blur,
        strength: 50,
    });

    for exact_act in [&smudge, &clone, &dodge, &sponge, &blur] {
        assert_eq!(
            Actions::numeric_for(&PaintParams {
                actions: ActionList::from(vec![exact_act.clone()]),
            }),
            Numeric::Exact,
            "{exact_act:?} は純整数 Exact"
        );
    }
    assert_eq!(
        Actions::numeric_for(&PaintParams {
            actions: ActionList::from(vec![heal.clone()]),
        }),
        Numeric::Float
    );
    assert_eq!(
        Actions::numeric_for(&PaintParams {
            actions: ActionList::from(vec![smudge.clone(), heal.clone()]),
        }),
        Numeric::Float
    );

    for local_act in [&dodge, &sponge] {
        assert_eq!(
            Actions::reach(
                &PaintParams {
                    actions: ActionList::from(vec![local_act.clone()]),
                },
                &[rgba_shape]
            ),
            Reach::Same,
            "{local_act:?} は Reach::Same"
        );
    }
    for global_act in [&smudge, &clone, &heal, &blur] {
        assert_eq!(
            Actions::reach(
                &PaintParams {
                    actions: ActionList::from(vec![global_act.clone()]),
                },
                &[rgba_shape]
            ),
            Reach::Global,
            "{global_act:?} は Reach::Global"
        );
    }

    // 3. check() の全拒否境界
    let assert_bad = |fmt: PixelFormat, act: PaintAction, label: &str| {
        let mut g = Graph::new_single();
        g.push_linear(
            Actions::ID,
            Actions::VERSION,
            serde_json::to_value(PaintParams {
                actions: ActionList::from(vec![act]),
            })
            .unwrap(),
            0,
        )
        .unwrap();
        let sh = Shape::Image {
            w: Dim::Exact(32),
            h: Dim::Exact(32),
            fmt,
        };
        let Err(issues) = engine.compile(&g, &BTreeMap::from([(InputId(0), sh)])) else {
            panic!("{label}: 拒否されるべき");
        };
        assert!(
            issues.0.iter().any(|i| i.code == IssueCode::OutOfRange),
            "{label}: OutOfRange ではない {issues:?}"
        );
    };

    // Indexed8 は全 6 種拒否
    for (name, act) in [
        ("smudge", smudge.clone()),
        ("clone", clone.clone()),
        ("heal", heal.clone()),
        ("dodge", dodge.clone()),
        ("sponge", sponge.clone()),
        ("blur", blur.clone()),
    ] {
        assert_bad(PixelFormat::Indexed8, act, &format!("Indexed8 {name}"));
    }
    // Sponge は Gray* 4 形式拒否
    for gfmt in [
        PixelFormat::Gray8,
        PixelFormat::Gray16,
        PixelFormat::GrayA8,
        PixelFormat::GrayA16,
    ] {
        assert_bad(gfmt, sponge.clone(), &format!("Sponge on {gfmt:?}"));
    }

    let step = dab_step(brush) as u32;
    // carry_rem / skip_first / prev_dab 厳密規則
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::Smudge { strength: 50 },
            brush,
            pts.clone(),
            1,
            false,
            None,
            0,
        ),
        "!skip_first で carry_rem > 0",
    );
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::Smudge { strength: 50 },
            brush,
            pts.clone(),
            0,
            false,
            Some(fp(4, 4)),
            0,
        ),
        "!skip_first で prev_dab = Some",
    );
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::Smudge { strength: 50 },
            brush,
            pts.clone(),
            0,
            true,
            None,
            0,
        ),
        "Smudge skip_first で prev_dab = None",
    );
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::Smudge { strength: 50 },
            brush,
            pts.clone(),
            step,
            true,
            Some(fp(4, 4)),
            0,
        ),
        "carry_rem >= step",
    );
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::Smudge { strength: 50 },
            brush,
            pts.clone(),
            0,
            true,
            Some(IPoint {
                x: FIXED_COORD_LIMIT + 1,
                y: 0,
            }),
            0,
        ),
        "Smudge prev_dab 範囲外",
    );
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Spot,
            },
            brush,
            pts.clone(),
            0,
            true,
            None,
            0,
        ),
        "Heal skip_first = true 拒否",
    );
    for (name, kind) in [
        (
            "Clone",
            RetouchKind::Clone {
                delta: IPoint { x: 0, y: 0 },
                flow: 50,
                blend: SoftBlendMode::Normal,
            },
        ),
        (
            "DodgeBurn",
            RetouchKind::DodgeBurn {
                kind: DodgeBurnKind::Burn,
                range: ToneRange::Shadows,
                exposure: 50,
            },
        ),
        (
            "Sponge",
            RetouchKind::Sponge {
                mode: SpongeMode::Saturate,
                flow: 50,
            },
        ),
        (
            "BlurSharpen",
            RetouchKind::BlurSharpen {
                kind: BlurSharpenKind::Sharpen,
                strength: 50,
            },
        ),
    ] {
        assert_bad(
            PixelFormat::Rgba8,
            retouch_action(kind, brush, pts.clone(), 0, true, Some(fp(4, 4)), 0),
            &format!("{name} skip_first で prev_dab = Some"),
        );
    }

    // 強度・流量・露光量・空点列・delta 範囲外
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::Smudge { strength: 0 },
            brush,
            pts.clone(),
            0,
            false,
            None,
            0,
        ),
        "Smudge strength=0",
    );
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::Smudge { strength: 101 },
            brush,
            pts.clone(),
            0,
            false,
            None,
            0,
        ),
        "Smudge strength=101",
    );
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::Clone {
                delta: IPoint {
                    x: FIXED_COORD_LIMIT + 1,
                    y: 0,
                },
                flow: 50,
                blend: SoftBlendMode::Normal,
            },
            brush,
            pts.clone(),
            0,
            false,
            None,
            0,
        ),
        "Clone delta 範囲外",
    );
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Source {
                    delta: IPoint {
                        x: 0,
                        y: -FIXED_COORD_LIMIT - 1,
                    },
                },
            },
            brush,
            pts.clone(),
            0,
            false,
            None,
            0,
        ),
        "Heal Source delta 範囲外",
    );
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::DodgeBurn {
                kind: DodgeBurnKind::Dodge,
                range: ToneRange::Highlights,
                exposure: 0,
            },
            brush,
            pts.clone(),
            0,
            false,
            None,
            0,
        ),
        "DodgeBurn exposure=0",
    );
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::Sponge {
                mode: SpongeMode::Desaturate,
                flow: 101,
            },
            brush,
            pts.clone(),
            0,
            false,
            None,
            0,
        ),
        "Sponge flow=101",
    );
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::BlurSharpen {
                kind: BlurSharpenKind::Blur,
                strength: 0,
            },
            brush,
            pts.clone(),
            0,
            false,
            None,
            0,
        ),
        "BlurSharpen strength=0",
    );
    assert_bad(
        PixelFormat::Rgba8,
        retouch_action(
            RetouchKind::Smudge { strength: 50 },
            brush,
            vec![],
            0,
            false,
            None,
            0,
        ),
        "空点列",
    );

    // 直接 apply_retouch 呼出でも不正引数は Err を返すこと
    let mut r = Raster::zeroed(8, 8, PixelFormat::Rgba8, None).unwrap();
    assert!(
        apply_retouch(
            &mut r,
            IPoint { x: 0, y: 0 },
            RetouchKind::Heal {
                mode: HealMode::Spot,
            },
            brush,
            &pts,
            0,
            true,
            None,
            &NoMonitor,
        )
        .is_err()
    );
}

/// E78-2：指先・コピースタンプ・覆い焼き／焼き込み・スポンジ・ぼかし／シャープ 5 種の性質・乗算済み安全・全形式・トリムフレーム。
#[test]
fn e78_2_smudge_clone_dodge_burn_sponge_blur_sharpen_effects_and_formats() {
    let engine = Engine::new().unwrap();

    // 1. 指先（Smudge）：単クリック無書込・色引きずり・透明への黒フリンジゼロ・汚れ透明 RGB 非滲み
    let mut smudge_rows = vec![0u8; 40 * 24 * 4];
    for y in 0..24u32 {
        for x in 0..40u32 {
            let off = ((y * 40 + x) * 4) as usize;
            let px = if x < 16 {
                [250, 20, 20, 255] // 左：純赤
            } else {
                [0, 255, 0, 0] // 右：汚れ緑の完全透明（RGB が滲んではならない！）
            };
            smudge_rows[off..off + 4].copy_from_slice(&px);
        }
    }
    let smudge_img = image_from_rows(40, 24, PixelFormat::Rgba8, &smudge_rows);
    let b8 = SoftBrush {
        shape: BrushShape::Circle,
        size: 8,
        hardness: 100,
        spacing: 25,
    };
    // 単クリック（ダブ 0 のみ）は無書込で 1 ビット完全一致
    let single_click = render_actions(
        &engine,
        smudge_img.clone(),
        vec![retouch_action(
            RetouchKind::Smudge { strength: 90 },
            b8,
            vec![fp(10, 12)],
            0,
            false,
            None,
            0,
        )],
    );
    assert_eq!(read_image_bytes(&single_click), smudge_rows);

    // 左の赤から右の汚れ透明へドラッグ：赤が伸び、緑チャンネルが一切汚れないこと
    let smudged = render_actions(
        &engine,
        smudge_img,
        vec![retouch_action(
            RetouchKind::Smudge { strength: 90 },
            b8,
            vec![fp(12, 12), fp(26, 12)],
            0,
            false,
            None,
            0,
        )],
    );
    let sb = read_image_bytes(&smudged);
    let mut saw_dragged = false;
    for x in 17..26usize {
        let off = (12 * 40 + x) * 4;
        let px = &sb[off..off + 4];
        if px[3] > 0 {
            saw_dragged = true;
            assert_eq!(px[0], 250, "引きずられた赤 R が黒ずまない: {px:?}");
            assert_eq!(px[1], 20, "汚れ透明の緑 255 が滲まない: {px:?}");
            assert_eq!(px[2], 20, "引きずられた青 B が一致: {px:?}");
        }
    }
    assert!(saw_dragged, "赤が透明領域側へ引きずられていること");

    // 透明から不透明へ 100% 指先で消去し、全ゼロタイルが Tile::Zero へ再圧縮されること
    let mut half_zero = vec![0u8; 32 * 32 * 4];
    for y in 0..32u32 {
        for x in 16..32u32 {
            let off = ((y * 32 + x) * 4) as usize;
            half_zero[off..off + 4].copy_from_slice(&[200, 100, 50, 255]);
        }
    }
    let cleared = render_actions(
        &engine,
        image_from_rows(32, 32, PixelFormat::Rgba8, &half_zero),
        vec![retouch_action(
            RetouchKind::Smudge { strength: 100 },
            SoftBrush {
                shape: BrushShape::Square,
                size: 40,
                hardness: 100,
                spacing: 25,
            },
            vec![fp(0, 16), fp(24, 16)],
            0,
            false,
            None,
            0,
        )],
    );
    let Value::Image(cl_img) = &cleared else {
        panic!();
    };
    assert!(
        cl_img.px.is_zero_tile(0, 0),
        "全透明化したタイルは Tile::Zero へ再圧縮されること"
    );

    // 2. コピースタンプ（Clone）：ソース外無描画・正確コピー・全 15 合成モード
    let mut clone_rows = vec![0u8; 40 * 24 * 4];
    for y in 0..24u32 {
        for x in 0..40u32 {
            let off = ((y * 40 + x) * 4) as usize;
            let px = if x < 16 {
                [200, 40, 180, 255]
            } else {
                [30, 80, 120, 255]
            };
            clone_rows[off..off + 4].copy_from_slice(&px);
        }
    }
    let clone_base = image_from_rows(40, 24, PixelFormat::Rgba8, &clone_rows);
    // ソースが画像外 → 1 ビット無変更
    let out_of_bounds = render_actions(
        &engine,
        clone_base.clone(),
        vec![retouch_action(
            RetouchKind::Clone {
                delta: IPoint {
                    x: -100 * FIXED_SCALE,
                    y: 0,
                },
                flow: 100,
                blend: SoftBlendMode::Normal,
            },
            b8,
            vec![fp(28, 12)],
            0,
            false,
            None,
            0,
        )],
    );
    assert_eq!(read_image_bytes(&out_of_bounds), clone_rows);

    // 左の [200, 40, 180, 255] を右へコピー
    let cloned = render_actions(
        &engine,
        clone_base.clone(),
        vec![retouch_action(
            RetouchKind::Clone {
                delta: IPoint {
                    x: -20 * FIXED_SCALE,
                    y: 0,
                },
                flow: 100,
                blend: SoftBlendMode::Normal,
            },
            b8,
            vec![fp(28, 12)],
            0,
            false,
            None,
            0,
        )],
    );
    let cb = read_image_bytes(&cloned);
    let off = (12 * 40 + 28) * 4;
    assert_eq!(&cb[off..off + 4], &[200, 40, 180, 255]);

    // 全 15 合成モードがエラーなく動く
    for blend in [
        SoftBlendMode::Normal,
        SoftBlendMode::Darken,
        SoftBlendMode::Multiply,
        SoftBlendMode::ColorBurn,
        SoftBlendMode::LinearBurn,
        SoftBlendMode::Lighten,
        SoftBlendMode::Screen,
        SoftBlendMode::ColorDodge,
        SoftBlendMode::LinearDodge,
        SoftBlendMode::Overlay,
        SoftBlendMode::HardLight,
        SoftBlendMode::Difference,
        SoftBlendMode::Exclusion,
        SoftBlendMode::Subtract,
        SoftBlendMode::Divide,
    ] {
        let _ = render_actions(
            &engine,
            clone_base.clone(),
            vec![retouch_action(
                RetouchKind::Clone {
                    delta: IPoint {
                        x: -20 * FIXED_SCALE,
                        y: 0,
                    },
                    flow: 70,
                    blend,
                },
                b8,
                vec![fp(28, 12)],
                0,
                false,
                None,
                0,
            )],
        );
    }

    // 3. 覆い焼き・焼き込み（DodgeBurn）：3 帯域選択性・アルファ保存・透明不変
    let mut tone_rows = vec![0u8; 30 * 10 * 4];
    for y in 0..10u32 {
        for x in 0..30u32 {
            let off = ((y * 30 + x) * 4) as usize;
            let px = if x < 10 {
                [40, 40, 40, 180] // 暗部（半透明 α=180）
            } else if x < 20 {
                [128, 128, 128, 255] // 中間調
            } else if x < 26 {
                [215, 215, 215, 255] // 明部
            } else {
                [100, 50, 200, 0] // 透明
            };
            tone_rows[off..off + 4].copy_from_slice(&px);
        }
    }
    let tone_img = image_from_rows(30, 10, PixelFormat::Rgba8, &tone_rows);
    let b_wide = SoftBrush {
        shape: BrushShape::Square,
        size: 10,
        hardness: 100,
        spacing: 50,
    };
    let dodged_shadow = render_actions(
        &engine,
        tone_img.clone(),
        vec![retouch_action(
            RetouchKind::DodgeBurn {
                kind: DodgeBurnKind::Dodge,
                range: ToneRange::Shadows,
                exposure: 80,
            },
            b_wide,
            vec![fp(5, 5), fp(15, 5), fp(23, 5), fp(28, 5)],
            0,
            false,
            None,
            0,
        )],
    );
    let ds = read_image_bytes(&dodged_shadow);
    let px_at = |buf: &[u8], x: usize| -> [u8; 4] {
        let o = (5 * 30 + x) * 4;
        [buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]
    };
    let d_dark = px_at(&ds, 5);
    let d_high = px_at(&ds, 23);
    assert!(
        d_dark[0] > 40,
        "Shadows 覆い焼きで暗部が明るくなる: {d_dark:?}"
    );
    assert_eq!(d_dark[3], 180, "アルファ保存");
    assert!(
        (d_dark[0] - 40) > (d_high[0] - 215),
        "Shadows 帯域は暗部増加 ({}) > 明部増加 ({})",
        d_dark[0] - 40,
        d_high[0] - 215
    );
    assert_eq!(px_at(&ds, 28), [100, 50, 200, 0], "透明画素は完全不変");

    let burned_hi = render_actions(
        &engine,
        tone_img,
        vec![retouch_action(
            RetouchKind::DodgeBurn {
                kind: DodgeBurnKind::Burn,
                range: ToneRange::Highlights,
                exposure: 80,
            },
            b_wide,
            vec![fp(5, 5), fp(23, 5)],
            0,
            false,
            None,
            0,
        )],
    );
    let bh = read_image_bytes(&burned_hi);
    assert!(
        px_at(&bh, 23)[0] < 215,
        "Highlights 焼き込みで明部が暗くなる"
    );
    assert!(
        (215 - px_at(&bh, 23)[0]) > (40 - px_at(&bh, 5)[0]),
        "Highlights 帯域は明部減少 > 暗部減少"
    );

    // 4. スポンジ（Sponge）：彩度下げ／彩度上げ・無彩色不変・アルファ保存
    let mut sp_rows = vec![0u8; 24 * 12 * 4];
    for y in 0..12u32 {
        for x in 0..24u32 {
            let off = ((y * 24 + x) * 4) as usize;
            let px = if x < 12 {
                [220, 60, 40, 200] // 彩度あり（半透明）
            } else {
                [128, 128, 128, 255] // 無彩色グレー
            };
            sp_rows[off..off + 4].copy_from_slice(&px);
        }
    }
    let sp_img = image_from_rows(24, 12, PixelFormat::Rgba8, &sp_rows);
    let desat = read_image_bytes(&render_actions(
        &engine,
        sp_img.clone(),
        vec![retouch_action(
            RetouchKind::Sponge {
                mode: SpongeMode::Desaturate,
                flow: 100,
            },
            b_wide,
            vec![fp(6, 6), fp(18, 6)],
            0,
            false,
            None,
            0,
        )],
    ));
    let sat = read_image_bytes(&render_actions(
        &engine,
        sp_img,
        vec![retouch_action(
            RetouchKind::Sponge {
                mode: SpongeMode::Saturate,
                flow: 100,
            },
            b_wide,
            vec![fp(6, 6), fp(18, 6)],
            0,
            false,
            None,
            0,
        )],
    ));
    let sp_px = |buf: &[u8], x: usize| -> [u8; 4] {
        let o = (6 * 24 + x) * 4;
        [buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]
    };
    let d_col = sp_px(&desat, 6);
    let s_col = sp_px(&sat, 6);
    assert!(
        d_col[0] < 220 && d_col[1] > 60 && d_col[2] > 40,
        "彩度下げ: {d_col:?}"
    );
    assert_eq!(d_col[3], 200, "スポンジはアルファ保存");
    assert!(
        s_col[0] > 220 && s_col[1] < 60 && s_col[2] < 40,
        "彩度上げ: {s_col:?}"
    );
    assert_eq!(
        sp_px(&desat, 18),
        [128, 128, 128, 255],
        "無彩色は彩度下げで不変"
    );
    assert_eq!(
        sp_px(&sat, 18),
        [128, 128, 128, 255],
        "無彩色は彩度上げで不変"
    );

    // 5. ぼかし・シャープ（BlurSharpen）：エッジ分散の減少／増加・透明隣接黒フリンジゼロ・アルファ保存
    let mut edge_rows = vec![0u8; 32 * 16 * 4];
    for y in 0..16u32 {
        for x in 0..32u32 {
            let off = ((y * 32 + x) * 4) as usize;
            let px = if x < 10 {
                [240, 220, 40, 255] // 明るい黄色
            } else if x < 20 {
                [40, 60, 200, 255] // 青（ステップ境界 x=10）
            } else {
                [0, 0, 0, 0] // 透明（x=20 の隣に透明黒）
            };
            edge_rows[off..off + 4].copy_from_slice(&px);
        }
    }
    let edge_img = image_from_rows(32, 16, PixelFormat::Rgba8, &edge_rows);
    let blurred = read_image_bytes(&render_actions(
        &engine,
        edge_img.clone(),
        vec![retouch_action(
            RetouchKind::BlurSharpen {
                kind: BlurSharpenKind::Blur,
                strength: 100,
            },
            b_wide,
            vec![fp(10, 8), fp(19, 8)],
            0,
            false,
            None,
            0,
        )],
    ));
    let sharpened = read_image_bytes(&render_actions(
        &engine,
        edge_img,
        vec![retouch_action(
            RetouchKind::BlurSharpen {
                kind: BlurSharpenKind::Sharpen,
                strength: 100,
            },
            b_wide,
            vec![fp(10, 8)],
            0,
            false,
            None,
            0,
        )],
    ));
    let e_px = |buf: &[u8], x: usize| -> [u8; 4] {
        let o = (8 * 32 + x) * 4;
        [buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]
    };
    // 境界 x=9 vs x=10 の差：ぼかしで縮み、シャープで拡大（あるいはクランプ維持）
    let blur_diff = e_px(&blurred, 9)[0].abs_diff(e_px(&blurred, 10)[0]);
    let sharp_diff = e_px(&sharpened, 9)[0].abs_diff(e_px(&sharpened, 10)[0]);
    assert!(blur_diff < 200, "ぼかしで境界差が縮小: {blur_diff}");
    assert!(
        sharp_diff >= 200,
        "シャープで境界差が拡大／維持: {sharp_diff}"
    );
    // 透明隣接（x=19 は青 [40, 60, 200, 255]、x=20 は透明黒）：黒フリンジゼロ
    assert_eq!(
        e_px(&blurred, 19),
        [40, 60, 200, 255],
        "均一青＋透明隣接のぼかしで黒フリンジが一切出ないこと"
    );
    assert_eq!(e_px(&blurred, 20), [0, 0, 0, 0], "透明画素不変");

    // 6. 全 8 非 Indexed 形式の網羅スモーク（Sponge は RGB 4 形式のみ）
    for fmt in [
        PixelFormat::Rgba8,
        PixelFormat::Rgb8,
        PixelFormat::GrayA8,
        PixelFormat::Gray8,
        PixelFormat::Rgba16,
        PixelFormat::Rgb16,
        PixelFormat::GrayA16,
        PixelFormat::Gray16,
    ] {
        let img = InputGen::Noise {
            w: 24,
            h: 20,
            fmt,
            seed: 301,
        }
        .generate()
        .unwrap();
        let mut acts = vec![
            retouch_action(
                RetouchKind::Smudge { strength: 60 },
                b8,
                vec![fp(5, 5), fp(15, 10)],
                0,
                false,
                None,
                0,
            ),
            retouch_action(
                RetouchKind::Clone {
                    delta: IPoint {
                        x: -4 * FIXED_SCALE,
                        y: -2 * FIXED_SCALE,
                    },
                    flow: 75,
                    blend: SoftBlendMode::Overlay,
                },
                b8,
                vec![fp(10, 10), fp(18, 12)],
                0,
                false,
                None,
                0,
            ),
            retouch_action(
                RetouchKind::DodgeBurn {
                    kind: DodgeBurnKind::Dodge,
                    range: ToneRange::Midtones,
                    exposure: 50,
                },
                b8,
                vec![fp(8, 8)],
                0,
                false,
                None,
                0,
            ),
            retouch_action(
                RetouchKind::BlurSharpen {
                    kind: BlurSharpenKind::Blur,
                    strength: 50,
                },
                b8,
                vec![fp(12, 10)],
                0,
                false,
                None,
                0,
            ),
            retouch_action(
                RetouchKind::Heal {
                    mode: HealMode::Spot,
                },
                SoftBrush {
                    shape: BrushShape::Circle,
                    size: 4,
                    hardness: 70,
                    spacing: 25,
                },
                vec![fp(12, 10)],
                0,
                false,
                None,
                0,
            ),
        ];
        if !matches!(
            fmt,
            PixelFormat::Gray8 | PixelFormat::Gray16 | PixelFormat::GrayA8 | PixelFormat::GrayA16
        ) {
            acts.push(retouch_action(
                RetouchKind::Sponge {
                    mode: SpongeMode::Saturate,
                    flow: 50,
                },
                b8,
                vec![fp(10, 10)],
                0,
                false,
                None,
                0,
            ));
        }
        let _ = render_actions(&engine, img, acts);
    }

    // 7. トリム済み Value::Frames（frame.offset != (0, 0)）のキャンバス座標整合（delta 非シフト）
    let mut fr_buf = vec![0u8; 16 * 12 * 4];
    for y in 0..12u32 {
        for x in 0..16u32 {
            let off = ((y * 16 + x) * 4) as usize;
            let c = if x < 6 {
                [240, 20, 20, 255]
            } else {
                [20, 40, 220, 255]
            };
            fr_buf[off..off + 4].copy_from_slice(&c);
        }
    }
    let trimmed_px = Raster::from_rows(16, 12, PixelFormat::Rgba8, None, &fr_buf).unwrap();
    let frames = Value::Frames(Arc::new(
        Frames::new(
            vec![
                Frame {
                    px: Raster::zeroed(4, 4, PixelFormat::Rgba8, None).unwrap(),
                    offset: IPoint { x: 0, y: 0 },
                    duration_ms: 100,
                },
                Frame {
                    px: trimmed_px,
                    offset: IPoint { x: 20, y: 10 },
                    duration_ms: 100,
                },
            ],
            Size { w: 48, h: 32 },
            Default::default(),
            0,
        )
        .unwrap(),
    ));
    // キャンバス (30, 16) = ローカル (10, 6) へ delta = (-8, 0) → ローカル (2, 6) の赤をコピー
    let out_fr = render_actions(
        &engine,
        frames,
        vec![retouch_action(
            RetouchKind::Clone {
                delta: IPoint {
                    x: -8 * FIXED_SCALE,
                    y: 0,
                },
                flow: 100,
                blend: SoftBlendMode::Normal,
            },
            SoftBrush {
                shape: BrushShape::Circle,
                size: 4,
                hardness: 100,
                spacing: 25,
            },
            vec![fp(30, 16)],
            0,
            false,
            None,
            1,
        )],
    );
    let Value::Frames(fr_out) = out_fr else {
        panic!();
    };
    assert_eq!(
        fr_out.frames()[1].px.pixel(10, 6).unwrap(),
        &[240, 20, 20, 255],
        "トリム済みフレームのオフセット逆写像＋delta 非シフトが正確であること"
    );
}

/// E78-3（E21 1 ビット完全一致）：ストリーミング 5 種すべてのチャンク分割（0 ダブ微小区間・自己重なり・タイル跨ぎ含む）
/// ⇔ 単一ストローク ⇔ `apply_appended` の 1 ビット完全一致。
#[test]
fn e78_3_streaming_chunk_split_matches_single_stroke_bit_for_bit() {
    let engine = Engine::new().unwrap();
    let brush = SoftBrush {
        shape: BrushShape::Circle,
        size: 12,
        hardness: 55,
        spacing: 25,
    };
    // タイル境界 x=256 を跨ぎ、自己重なり往復を含み、途中に step (768) 未満の 0 ダブ微小区間 [2..=3] を含む点列
    let pts = vec![
        IPoint {
            x: 248 * FIXED_SCALE + 64,
            y: 16 * FIXED_SCALE + 192,
        },
        IPoint {
            x: 258 * FIXED_SCALE + 128,
            y: 22 * FIXED_SCALE + 32,
        },
        // 0 ダブ微小区間（距離 ~100 < step=768）
        IPoint {
            x: 258 * FIXED_SCALE + 200,
            y: 22 * FIXED_SCALE + 96,
        },
        IPoint {
            x: 258 * FIXED_SCALE + 230,
            y: 22 * FIXED_SCALE + 120,
        },
        // 大きく進んでから自己重なり折り返し
        IPoint {
            x: 268 * FIXED_SCALE + 16,
            y: 26 * FIXED_SCALE + 200,
        },
        IPoint {
            x: 254 * FIXED_SCALE + 100,
            y: 19 * FIXED_SCALE + 100,
        },
    ];
    // チャンク境界：0..=1, 1..=2, 2..=3（0 ダブ発火区間）, 3..=5
    let splits = &[1usize, 2, 3];

    let kinds = [
        ("smudge", RetouchKind::Smudge { strength: 75 }),
        (
            "clone",
            RetouchKind::Clone {
                delta: IPoint {
                    x: -20 * FIXED_SCALE + 96,
                    y: -4 * FIXED_SCALE + 40,
                },
                flow: 65,
                blend: SoftBlendMode::Multiply,
            },
        ),
        (
            "dodge",
            RetouchKind::DodgeBurn {
                kind: DodgeBurnKind::Dodge,
                range: ToneRange::Midtones,
                exposure: 70,
            },
        ),
        (
            "burn",
            RetouchKind::DodgeBurn {
                kind: DodgeBurnKind::Burn,
                range: ToneRange::Shadows,
                exposure: 65,
            },
        ),
        (
            "sponge-desat",
            RetouchKind::Sponge {
                mode: SpongeMode::Desaturate,
                flow: 80,
            },
        ),
        (
            "sponge-sat",
            RetouchKind::Sponge {
                mode: SpongeMode::Saturate,
                flow: 70,
            },
        ),
        (
            "blur",
            RetouchKind::BlurSharpen {
                kind: BlurSharpenKind::Blur,
                strength: 80,
            },
        ),
        (
            "sharpen",
            RetouchKind::BlurSharpen {
                kind: BlurSharpenKind::Sharpen,
                strength: 75,
            },
        ),
    ];

    for fmt in [PixelFormat::Rgba8, PixelFormat::Rgba16] {
        let input = InputGen::Noise {
            w: 280,
            h: 40,
            fmt,
            seed: 412,
        }
        .generate()
        .unwrap();

        for (label, kind) in kinds {
            let single = retouch_action(kind, brush, pts.clone(), 0, false, None, 0);
            let chunks = split_into_chunks(kind, brush, &pts, splits, 0);
            assert_eq!(chunks.len(), 4);

            // 1. 単一ストローク vs 4 チャンク一括
            let out_single = render_actions(&engine, input.clone(), vec![single]);
            let out_chunked = render_actions(&engine, input.clone(), chunks.clone());
            assert_eq!(
                out_single.digest().unwrap(),
                out_chunked.digest().unwrap(),
                "{fmt:?} {label}: チャンク分割と単一ストロークが 1 ビット完全一致すること"
            );

            // 2. 1 チャンクずつ apply_appended で逐次適用しても 1 ビット完全一致（E21）
            let limits = kura_engine::Limits::default();
            let mut cx = ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
            let mut prev_params = PaintParams {
                actions: ActionList::from(vec![]),
            };
            let mut prev_val = input.clone();
            let mut acc_actions = Vec::new();
            for chunk in chunks {
                acc_actions.push(chunk);
                let next_params = PaintParams {
                    actions: ActionList::from(acc_actions.clone()),
                };
                prev_val = Actions::apply_appended(&prev_params, &prev_val, &next_params, &mut cx)
                    .expect("追記と判定されること")
                    .unwrap()
                    .value;
                prev_params = next_params;
            }
            assert_eq!(
                prev_val.digest().unwrap(),
                out_single.digest().unwrap(),
                "{fmt:?} {label}: 逐次 apply_appended も 1 ビット完全一致すること"
            );
        }
    }
}

/// E78-4（修復ブラシ `Heal`）：明度追従 Poisson 無縫合、スポット 8 方位透明除外＋Laplace、
/// 透明隣接 Neumann 黒フリンジゼロ、孤立島フォールバック、16 ビット滑らかさ、面積上限＆`work_bytes`＆キャンセル。
#[test]
fn e78_4_heal_poisson_seamless_spot_source_neumann_island_and_limits() {
    let engine = Engine::new().unwrap();

    // 1. ソース修復の無縫合明度追従：左（暗い勾配 70..100）へ右（+80 明るい 150..180＋中央に暗点テクスチャ）を移植
    let (w, h) = (96u32, 64u32);
    let mut seam_rows = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            let mut v = if x < 48 {
                70 + (x / 2) as u8
            } else {
                150 + ((x - 48) / 2) as u8
            };
            // 右側ソース中心 (72, 32) に明確な 4x4 暗点テクスチャ（-40）を配置
            if (70..=74).contains(&x) && (30..=34).contains(&y) {
                v = v.saturating_sub(40);
            }
            seam_rows[off..off + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    let seam_img = image_from_rows(w, h, PixelFormat::Rgba8, &seam_rows);
    let healed_src = render_actions(
        &engine,
        seam_img,
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Source {
                    delta: IPoint {
                        x: 48 * FIXED_SCALE,
                        y: 0,
                    },
                },
            },
            SoftBrush {
                shape: BrushShape::Circle,
                size: 28,
                hardness: 100,
                spacing: 25,
            },
            vec![fp(24, 32)],
            0,
            false,
            None,
            0,
        )],
    );
    let hb = read_image_bytes(&healed_src);
    let h_val = |x: u32, y: u32| hb[((y * w + x) * 4) as usize];
    // 境界付近 (24, 21)：ベース明度 82 に極めて近く、ソース明度 162 ではない（Poisson 明度追従！）
    assert!(
        h_val(24, 21).abs_diff(82) <= 3,
        "修復領域の明度が左ベース (82) に無縫合追従すること: got={}",
        h_val(24, 21)
    );
    // 中心 (24, 32) にはソースの -40 テクスチャ勾配が移植されて周囲より暗い（82 - 40 ≈ 42）
    assert!(
        h_val(24, 32) + 25 < h_val(24, 21),
        "ソースのテクスチャ（暗点）が保存されること: center={} ring={}",
        h_val(24, 32),
        h_val(24, 21)
    );

    // 1b. 四角ブラシ（rect 全画素が Active で外周 Dirichlet が rect 外にあるケース）でも
    //     粗格子が Dirichlet 境界を正確に継承して一様明度 80 へ収束すること
    let mut sq_rows = vec![0u8; (96 * 96 * 4) as usize];
    for y in 0..96u32 {
        for x in 0..96u32 {
            let off = ((y * 96 + x) * 4) as usize;
            let v = if (34..=62).contains(&x) && (34..=62).contains(&y) {
                230u8 // 中央に明るい 29×29 矩形の傷
            } else {
                80u8 // 周囲は一様 80
            };
            sq_rows[off..off + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    let sq_healed = read_image_bytes(&render_actions(
        &engine,
        image_from_rows(96, 96, PixelFormat::Rgba8, &sq_rows),
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Source {
                    delta: IPoint {
                        x: -32 * FIXED_SCALE,
                        y: -32 * FIXED_SCALE,
                    },
                },
            },
            SoftBrush {
                shape: BrushShape::Square,
                size: 32,
                hardness: 100,
                spacing: 25,
            },
            vec![fp(48, 48)],
            0,
            false,
            None,
            0,
        )],
    ));
    let sq_center = sq_healed[(48 * 96 + 48) * 4];
    assert!(
        sq_center.abs_diff(80) <= 1,
        "四角ブラシ全 Active 外接矩形（33×33）でも非一様ノード V-cycle により 80 へ収束すること: got={sq_center}"
    );

    // 1c. 256×256 級の大きい四角ブラシ（257×257 → 7 段階層）でも発散せず 80 へ収束すること
    let (lw, lh) = (320u32, 320u32);
    let mut big_sq = vec![0u8; (lw * lh * 4) as usize];
    for y in 0..lh {
        for x in 0..lw {
            let off = ((y * lw + x) * 4) as usize;
            let v = if (64..=256).contains(&x) && (64..=256).contains(&y) {
                230u8
            } else {
                80u8
            };
            big_sq[off..off + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    let big_healed = read_image_bytes(&render_actions(
        &engine,
        image_from_rows(lw, lh, PixelFormat::Rgba8, &big_sq),
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Source {
                    delta: IPoint {
                        x: -260 * FIXED_SCALE,
                        y: -260 * FIXED_SCALE,
                    },
                },
            },
            SoftBrush {
                shape: BrushShape::Square,
                size: 256,
                hardness: 100,
                spacing: 25,
            },
            vec![fp(160, 160)],
            0,
            false,
            None,
            0,
        )],
    ));
    let big_center = big_healed[(160 * lw as usize + 160) * 4];
    assert!(
        big_center.abs_diff(80) <= 1,
        "256×256 四角ブラシ（7 段階層）でも発散せず 80 へ収束すること: got={big_center}"
    );

    // 2. スポット 8 方位探索：透明を含む候補を除外し、不透明かつ境界 SSD 最小の候補を選んで傷を消す
    let (sw, sh) = (80u32, 80u32);
    let mut spot_rows = vec![0u8; (sw * sh * 4) as usize];
    for y in 0..sh {
        for x in 0..sw {
            let off = ((y * sw + x) * 4) as usize;
            let px = if y < 22 {
                [0, 0, 0, 0] // 上側は透明（除外されるべき）
            } else if x < 24 {
                [240, 20, 20, 255] // 左側は赤（境界 SSD 大）
            } else if (37..=42).contains(&x) && (37..=42).contains(&y) {
                [250, 250, 250, 255] // 中央に白い傷
            } else {
                [30, 60, 120, 255] // 一様な濃青（下・右が一致）
            };
            spot_rows[off..off + 4].copy_from_slice(&px);
        }
    }
    let spot_healed = read_image_bytes(&render_actions(
        &engine,
        image_from_rows(sw, sh, PixelFormat::Rgba8, &spot_rows),
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Spot,
            },
            SoftBrush {
                shape: BrushShape::Circle,
                size: 12,
                hardness: 100,
                spacing: 25,
            },
            vec![fp(40, 40)],
            0,
            false,
            None,
            0,
        )],
    ));
    let c_off = ((40 * sw + 40) * 4) as usize;
    let c_px = &spot_healed[c_off..c_off + 4];
    assert!(
        c_px[0].abs_diff(30) <= 2 && c_px[1].abs_diff(60) <= 2 && c_px[2].abs_diff(120) <= 2,
        "スポット修復が中央の白い傷を濃青で綺麗に消去すること: {c_px:?}"
    );
    assert_eq!(c_px[3], 255);

    // 3. スポット Laplace フォールバック（全 8 方位が画像外にはみ出す大 Ω）
    let mut lap_rows = vec![0u8; 40 * 40 * 4];
    for y in 0..40u32 {
        for x in 0..40u32 {
            let off = ((y * 40 + x) * 4) as usize;
            let px = if (16..=24).contains(&x) && (16..=24).contains(&y) {
                [255, 0, 0, 255] // 中央の赤い傷
            } else {
                [100, 140, 180, 255]
            };
            lap_rows[off..off + 4].copy_from_slice(&px);
        }
    }
    let lap_out = read_image_bytes(&render_actions(
        &engine,
        image_from_rows(40, 40, PixelFormat::Rgba8, &lap_rows),
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Spot,
            },
            SoftBrush {
                shape: BrushShape::Circle,
                size: 24,
                hardness: 100,
                spacing: 25,
            },
            vec![fp(20, 20)],
            0,
            false,
            None,
            0,
        )],
    ));
    let loff = (20 * 40 + 20) * 4;
    let lpx = &lap_out[loff..loff + 4];
    assert!(
        lpx[0].abs_diff(100) <= 3 && lpx[1].abs_diff(140) <= 3 && lpx[2].abs_diff(180) <= 3,
        "全候補不可時の Laplace 調和補間で赤い傷が周囲色へなじむこと: {lpx:?}"
    );

    // 4. 切り抜き端の透明隣接 Neumann 境界（黒フリンジ完全防止）
    let mut cut_rows = vec![0u8; 64 * 64 * 4];
    for y in 0..64u32 {
        for x in 0..64u32 {
            let off = ((y * 64 + x) * 4) as usize;
            let px = if x < 32 {
                [0, 0, 0, 0] // 左半分は透明黒（Dirichlet 0 にしてはならない！）
            } else if (32..=36).contains(&x) && (30..=34).contains(&y) {
                [40, 40, 40, 255] // 切り抜き端ちょうどにある暗い傷
            } else {
                [250, 230, 40, 255] // 右半分は一様な明るい黄色
            };
            cut_rows[off..off + 4].copy_from_slice(&px);
        }
    }
    let cut_out = read_image_bytes(&render_actions(
        &engine,
        image_from_rows(64, 64, PixelFormat::Rgba8, &cut_rows),
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Spot,
            },
            SoftBrush {
                shape: BrushShape::Circle,
                size: 12,
                hardness: 100,
                spacing: 25,
            },
            vec![fp(34, 32)],
            0,
            false,
            None,
            0,
        )],
    ));
    // 切り抜き端 x=32 の不透明画素が黒ずまず明るい黄色のまま！
    let edge_px = &cut_out[(32 * 64 + 32) * 4..(32 * 64 + 32) * 4 + 4];
    assert!(
        edge_px[0] >= 245 && edge_px[1] >= 225 && edge_px[2] <= 45 && edge_px[3] == 255,
        "透明隣接 Neumann 境界で黒フリンジが出ないこと: {edge_px:?}"
    );
    // 左隣の透明画素は完全不変
    assert_eq!(
        &cut_out[(32 * 64 + 31) * 4..(32 * 64 + 31) * 4 + 4],
        &[0, 0, 0, 0]
    );

    // 5. 孤立島フォールバック（Dirichlet 境界ゼロの純 Neumann 連結成分）
    let mut isl_rows = vec![0u8; 64 * 40 * 4];
    for y in 0..40u32 {
        for x in 0..64u32 {
            let off = ((y * 64 + x) * 4) as usize;
            let px = if (10..20).contains(&x) && (15..25).contains(&y) {
                [230, 30, 30, 255] // 10x10 孤立赤島（全周透明）
            } else if (40..56).contains(&x) && (12..28).contains(&y) {
                [30, 220, 60, 255] // 右側に緑パッチ（ソース候補）
            } else {
                [0, 0, 0, 0]
            };
            isl_rows[off..off + 4].copy_from_slice(&px);
        }
    }
    let isl_img = image_from_rows(64, 40, PixelFormat::Rgba8, &isl_rows);
    // 島全体を覆うブラシで Source（緑パッチ）を適用すると直接コピーされる（NaN / 黒化ゼロ）
    let isl_copy = read_image_bytes(&render_actions(
        &engine,
        isl_img.clone(),
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Source {
                    delta: IPoint {
                        x: 32 * FIXED_SCALE,
                        y: 0,
                    },
                },
            },
            SoftBrush {
                shape: BrushShape::Square,
                size: 16,
                hardness: 100,
                spacing: 25,
            },
            vec![fp(15, 20)],
            0,
            false,
            None,
            0,
        )],
    ));
    assert_eq!(
        &isl_copy[(20 * 64 + 15) * 4..(20 * 64 + 15) * 4 + 4],
        &[30, 220, 60, 255],
        "孤立島は g の直接コピーへフォールバックすること"
    );
    // ソース先が透明のときは無変更のまま
    let isl_unchanged = read_image_bytes(&render_actions(
        &engine,
        isl_img,
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Source {
                    delta: IPoint {
                        x: 0,
                        y: -14 * FIXED_SCALE,
                    },
                },
            },
            SoftBrush {
                shape: BrushShape::Square,
                size: 16,
                hardness: 100,
                spacing: 25,
            },
            vec![fp(15, 20)],
            0,
            false,
            None,
            0,
        )],
    ));
    assert_eq!(
        &isl_unchanged[(20 * 64 + 15) * 4..(20 * 64 + 15) * 4 + 4],
        &[230, 30, 30, 255],
        "孤立島かつ g 透明時は元画素を維持すること"
    );

    // 5b. C1 回帰 ①：64×64 16-bit 切り抜きで上辺の奇数座標のみ Dirichlet (65535)・他 3 辺すべて透明 Neumann
    //     （粗格子の単純間引きで Dirichlet が消えて純 Neumann 特異系へ爆散しないこと）
    let (cw, ch) = (96usize, 96usize);
    let mut odd_dir_rows = vec![0u8; cw * ch * 8];
    for y in 0..ch {
        for x in 0..cw {
            let off = (y * cw + x) * 8;
            let px: [u16; 4] = if (16..80).contains(&x) && (16..80).contains(&y) {
                [10_000, 10_000, 10_000, 65_535]
            } else if y == 15 && (16..80).contains(&x) && (x & 1) == 1 {
                [65_535, 65_535, 65_535, 65_535]
            } else {
                [0, 0, 0, 0]
            };
            for (k, v) in px.iter().enumerate() {
                odd_dir_rows[off + k * 2..off + k * 2 + 2].copy_from_slice(&v.to_le_bytes());
            }
        }
    }
    let odd_healed = read_image_bytes(&render_actions(
        &engine,
        image_from_rows(cw as u32, ch as u32, PixelFormat::Rgba16, &odd_dir_rows),
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Spot,
            },
            SoftBrush {
                shape: BrushShape::Square,
                size: 64,
                hardness: 100,
                spacing: 25,
            },
            vec![IPoint {
                x: 48 * FIXED_SCALE,
                y: 48 * FIXED_SCALE,
            }],
            0,
            false,
            None,
            0,
        )],
    ));
    let mut odd_min = u16::MAX;
    let mut odd_max = 0u16;
    for y in 16..80 {
        for x in 16..80 {
            let off = (y * cw + x) * 8;
            let r = u16::from_le_bytes([odd_healed[off], odd_healed[off + 1]]);
            let a = u16::from_le_bytes([odd_healed[off + 6], odd_healed[off + 7]]);
            assert_eq!(a, 65_535, "不透明画素のアルファが維持されること");
            odd_min = odd_min.min(r);
            odd_max = odd_max.max(r);
        }
    }
    assert!(
        odd_min >= 50_000 && (60_000..=65_535).contains(&odd_max),
        "奇数座標のみ Dirichlet の 64×64 16-bit 切り抜きで発散・黒潰れなく 65535 へ収束すること: min={odd_min}, max={odd_max}"
    );

    // 5c. C1 回帰 ②：64×64 切り抜きで上辺 14px 狭不透明ネック（値 200）のみ Dirichlet・他すべて透明 Neumann
    //     （段 4 ストライド 16 でネックを跨ぎスキップして白飛びオーバーシュートしないこと）
    let mut neck_rows = vec![0u8; cw * ch * 4];
    for y in 0..ch {
        for x in 0..cw {
            let off = (y * cw + x) * 4;
            let px = if (16..80).contains(&x) && (16..80).contains(&y) {
                [40, 40, 40, 255]
            } else if y == 15 && (17..=30).contains(&x) {
                [200, 200, 200, 255]
            } else {
                [0, 0, 0, 0]
            };
            neck_rows[off..off + 4].copy_from_slice(&px);
        }
    }
    let neck_healed = read_image_bytes(&render_actions(
        &engine,
        image_from_rows(cw as u32, ch as u32, PixelFormat::Rgba8, &neck_rows),
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Spot,
            },
            SoftBrush {
                shape: BrushShape::Square,
                size: 64,
                hardness: 100,
                spacing: 25,
            },
            vec![IPoint {
                x: 48 * FIXED_SCALE,
                y: 48 * FIXED_SCALE,
            }],
            0,
            false,
            None,
            0,
        )],
    ));
    let mut neck_min = u8::MAX;
    let mut neck_max = 0u8;
    for y in 16..80 {
        for x in 16..80 {
            let off = (y * cw + x) * 4;
            let r = neck_healed[off];
            assert_eq!(neck_healed[off + 3], 255);
            neck_min = neck_min.min(r);
            neck_max = neck_max.max(r);
        }
    }
    assert!(
        neck_min >= 180 && neck_max <= 202,
        "14px 狭不透明ネック切り抜きで白飛び・黒潰れなく 200 へ滑らか収束すること: min={neck_min}, max={neck_max}"
    );

    // 5d. M1 回帰：画像外ストローク（bbox_area == 0）＆トリム済みオフセットフレームでの修復が正常動作すること
    let oob_src = image_from_rows(cw as u32, ch as u32, PixelFormat::Rgba8, &neck_rows);
    let oob_out = render_actions(
        &engine,
        oob_src.clone(),
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Spot,
            },
            SoftBrush {
                shape: BrushShape::Circle,
                size: 16,
                hardness: 80,
                spacing: 25,
            },
            vec![fp(-100, -100), fp(-80, -80)],
            0,
            false,
            None,
            0,
        )],
    );
    assert_eq!(
        read_image_bytes(&oob_out),
        read_image_bytes(&oob_src),
        "画像外ストロークは無変更のまま 0 バイト確保で完了すること"
    );
    // トリム済み Frames（非ゼロ offset）でも点列コピーなしでローカル座標修復が等価に効くこと
    let trim_off = IPoint { x: 10, y: 12 };
    let mut trim_rows = vec![0u8; 32 * 32 * 4];
    for y in 0..32usize {
        for x in 0..32usize {
            let off = (y * 32 + x) * 4;
            let v = if (13..=18).contains(&x) && (13..=18).contains(&y) {
                230u8
            } else {
                80u8
            };
            trim_rows[off..off + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    let trim_px = Raster::from_rows(32, 32, PixelFormat::Rgba8, None, &trim_rows).unwrap();
    let trim_frames = Value::Frames(Arc::new(
        Frames::new(
            vec![Frame {
                px: trim_px,
                offset: trim_off,
                duration_ms: 100,
            }],
            Size { w: 64, h: 64 },
            Default::default(),
            0,
        )
        .unwrap(),
    ));
    let trim_out = render_actions(
        &engine,
        trim_frames,
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Source {
                    delta: IPoint {
                        x: -10 * FIXED_SCALE,
                        y: -10 * FIXED_SCALE,
                    },
                },
            },
            SoftBrush {
                shape: BrushShape::Circle,
                size: 12,
                hardness: 100,
                spacing: 25,
            },
            vec![fp(10 + 16, 12 + 16)],
            0,
            false,
            None,
            0,
        )],
    );
    let Value::Frames(out_frames) = trim_out else {
        panic!("Frames ではありません");
    };
    let trim_center = out_frames.frames()[0].px.pixel(16, 16).unwrap()[0];
    assert!(
        trim_center.abs_diff(80) <= 2,
        "トリム済み Frames の非ゼロ offset でも修復が正確に収束すること: got={trim_center}"
    );

    // 6. 16 ビット滑らかさ（Rgba16 で 8 ビット量子化されない中間値が出る）
    let mut rows16 = vec![0u8; 48 * 48 * 8];
    for y in 0..48u32 {
        for x in 0..48u32 {
            let off = ((y * 48 + x) * 8) as usize;
            let v: u16 = if (22..=25).contains(&x) && (22..=25).contains(&y) {
                60_000
            } else {
                20_000 + (x as u16) * 20
            };
            rows16[off..off + 2].copy_from_slice(&v.to_le_bytes());
            rows16[off + 2..off + 4].copy_from_slice(&v.to_le_bytes());
            rows16[off + 4..off + 6].copy_from_slice(&v.to_le_bytes());
            rows16[off + 6..off + 8].copy_from_slice(&65_535u16.to_le_bytes());
        }
    }
    let out16 = read_image_bytes(&render_actions(
        &engine,
        image_from_rows(48, 48, PixelFormat::Rgba16, &rows16),
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Spot,
            },
            SoftBrush {
                shape: BrushShape::Circle,
                size: 10,
                hardness: 100,
                spacing: 25,
            },
            vec![fp(24, 24)],
            0,
            false,
            None,
            0,
        )],
    ));
    let c16_off = (24 * 48 + 24) * 8;
    let c16 = u16::from_le_bytes([out16[c16_off], out16[c16_off + 1]]);
    assert!(
        c16.abs_diff(20_000 + 24 * 20) <= 40,
        "16 ビット修復で滑らかに勾配へ馴染むこと: got={c16}"
    );

    // 7. 外接面積上限（1500x20 電線通過 vs 6000x4000 TooLarge 拒否、work_bytes = bbox_area * 64、画像外無操作）
    let wire_shape = Shape::Image {
        w: Dim::Exact(1600),
        h: Dim::Exact(100),
        fmt: PixelFormat::Rgba8,
    };
    let wire_act = retouch_action(
        RetouchKind::Heal {
            mode: HealMode::Spot,
        },
        SoftBrush {
            shape: BrushShape::Circle,
            size: 10,
            hardness: 80,
            spacing: 25,
        },
        vec![fp(20, 40), fp(1520, 60)],
        0,
        false,
        None,
        0,
    );
    let wire_params = PaintParams {
        actions: ActionList::from(vec![wire_act.clone()]),
    };
    let mut g_wire = Graph::new_single();
    g_wire
        .push_linear(
            Actions::ID,
            Actions::VERSION,
            serde_json::to_value(&wire_params).unwrap(),
            0,
        )
        .unwrap();
    let plan_wire = engine
        .compile(&g_wire, &BTreeMap::from([(InputId(0), wire_shape)]))
        .unwrap();
    let area = kura_engine::paint::heal::heal_bbox_area(
        &[fp(20, 40), fp(1520, 60)],
        SoftBrush {
            shape: BrushShape::Circle,
            size: 10,
            hardness: 80,
            spacing: 25,
        },
        1600,
        100,
    );
    assert!(area > 30_000 && area < MAX_HEAL_BBOX_AREA);
    assert_eq!(
        <Actions as Op>::work_bytes(&wire_params, &[wire_shape], &wire_shape),
        Work::shared(area * 64)
    );
    let est = engine
        .estimate(&plan_wire, &EstimateSpec::default(), None)
        .unwrap();
    assert!(est.peak >= 1600 * 100 * 4 * 2 + area * 64);

    // (0,0) -> (6000,4000) は MAX_HEAL_BBOX_AREA 超過で compile 時に TooLarge 拒否
    let huge_shape = Shape::Image {
        w: Dim::Exact(6000),
        h: Dim::Exact(4000),
        fmt: PixelFormat::Rgba8,
    };
    let mut g_huge = Graph::new_single();
    g_huge
        .push_linear(
            Actions::ID,
            Actions::VERSION,
            serde_json::to_value(PaintParams {
                actions: ActionList::from(vec![retouch_action(
                    RetouchKind::Heal {
                        mode: HealMode::Spot,
                    },
                    default_brush(16),
                    vec![fp(0, 0), fp(6000, 4000)],
                    0,
                    false,
                    None,
                    0,
                )]),
            })
            .unwrap(),
            0,
        )
        .unwrap();
    let Err(issues) = engine.compile(&g_huge, &BTreeMap::from([(InputId(0), huge_shape)])) else {
        panic!("MAX_HEAL_BBOX_AREA 超過は TooLarge で拒否されるべき");
    };
    assert!(
        issues.0.iter().any(|i| i.code == IssueCode::TooLarge),
        "TooLarge ではない: {issues:?}"
    );

    // 画像外の修復ストロークは no-op
    let small = InputGen::Noise {
        w: 16,
        h: 16,
        fmt: PixelFormat::Rgba8,
        seed: 55,
    }
    .generate()
    .unwrap();
    let outside_out = render_actions(
        &engine,
        small.clone(),
        vec![retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Spot,
            },
            default_brush(8),
            vec![fp(500, 500)],
            0,
            false,
            None,
            0,
        )],
    );
    assert_eq!(outside_out.digest().unwrap(), small.digest().unwrap());

    // 8. 途中キャンセル検査
    struct CancelAfter(AtomicUsize, AtomicBool);
    impl Monitor for CancelAfter {
        fn canceled(&self) -> bool {
            if self.0.fetch_add(1, Ordering::Relaxed) >= 2 {
                self.1.store(true, Ordering::Relaxed);
            }
            self.1.load(Ordering::Relaxed)
        }
    }
    let big = InputGen::Noise {
        w: 256,
        h: 256,
        fmt: PixelFormat::Rgba8,
        seed: 77,
    }
    .generate()
    .unwrap();
    let mut g_can = Graph::new_single();
    g_can
        .push_linear(
            Actions::ID,
            Actions::VERSION,
            serde_json::to_value(PaintParams {
                actions: ActionList::from(vec![retouch_action(
                    RetouchKind::Heal {
                        mode: HealMode::Spot,
                    },
                    SoftBrush {
                        shape: BrushShape::Circle,
                        size: 80,
                        hardness: 80,
                        spacing: 25,
                    },
                    vec![fp(128, 128)],
                    0,
                    false,
                    None,
                    0,
                )]),
            })
            .unwrap(),
            0,
        )
        .unwrap();
    let plan_can = engine
        .compile(&g_can, &BTreeMap::from([(InputId(0), big.shape())]))
        .unwrap();
    let cancel_mon = CancelAfter(AtomicUsize::new(0), AtomicBool::new(false));
    let res = engine.render(
        &plan_can,
        &BTreeMap::from([(
            InputId(0),
            InputValue {
                value: big,
                source: Digest([8; 32]),
            },
        )]),
        &cancel_mon,
    );
    assert!(matches!(res, Err(EngineError::Canceled)));
}

/// E78-5：E18（1/3/16 スレッド決定性）・E4（レシピ一致）・E31（`param_change` 保守拡大＋`render_view`）・
/// E32（レベル 2 `downscale_changed`）・`EditSession::preview_continue_if` ストリーミング結合。
#[test]
fn e78_5_multithread_recipe_e4_param_change_e31_and_preview_level2_e32() {
    let engine = Engine::new().unwrap();
    let brush = default_brush(10);

    // 1. E18：1 / 3 / 16 スレッドで全 6 種の結果が 1 ビット完全一致
    let input = InputGen::Noise {
        w: 64,
        h: 48,
        fmt: PixelFormat::Rgba8,
        seed: 601,
    }
    .generate()
    .unwrap();
    let all6 = vec![
        retouch_action(
            RetouchKind::Smudge { strength: 70 },
            brush,
            vec![fp(10, 10), fp(22, 16)],
            0,
            false,
            None,
            0,
        ),
        retouch_action(
            RetouchKind::Clone {
                delta: IPoint {
                    x: -10 * FIXED_SCALE,
                    y: -6 * FIXED_SCALE,
                },
                flow: 80,
                blend: SoftBlendMode::Overlay,
            },
            brush,
            vec![fp(26, 20), fp(36, 24)],
            0,
            false,
            None,
            0,
        ),
        retouch_action(
            RetouchKind::DodgeBurn {
                kind: DodgeBurnKind::Dodge,
                range: ToneRange::Shadows,
                exposure: 60,
            },
            brush,
            vec![fp(16, 30), fp(28, 34)],
            0,
            false,
            None,
            0,
        ),
        retouch_action(
            RetouchKind::Sponge {
                mode: SpongeMode::Desaturate,
                flow: 65,
            },
            brush,
            vec![fp(40, 14), fp(50, 22)],
            0,
            false,
            None,
            0,
        ),
        retouch_action(
            RetouchKind::BlurSharpen {
                kind: BlurSharpenKind::Blur,
                strength: 70,
            },
            brush,
            vec![fp(30, 32), fp(44, 36)],
            0,
            false,
            None,
            0,
        ),
        retouch_action(
            RetouchKind::Heal {
                mode: HealMode::Spot,
            },
            SoftBrush {
                shape: BrushShape::Circle,
                size: 10,
                hardness: 80,
                spacing: 25,
            },
            vec![fp(32, 24)],
            0,
            false,
            None,
            0,
        ),
    ];
    let mut g = Graph::new_single();
    g.push_linear(
        Actions::ID,
        Actions::VERSION,
        serde_json::to_value(PaintParams {
            actions: ActionList::from(all6.clone()),
        })
        .unwrap(),
        0,
    )
    .unwrap();
    let plan = engine
        .compile(&g, &BTreeMap::from([(InputId(0), input.shape())]))
        .unwrap();
    let mut digests = Vec::new();
    for threads in [1usize, 3, 16] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        let d = pool.install(|| {
            engine
                .render(
                    &plan,
                    &BTreeMap::from([(
                        InputId(0),
                        InputValue {
                            value: input.clone(),
                            source: Digest([2; 32]),
                        },
                    )]),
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

    // 2. E4：レシピ化→インスタンス化→描画が直接描画と 1 ビット完全一致
    let recipe = Recipe::from_doc(
        "修正レシピ".into(),
        String::new(),
        &g,
        &|_| true,
        false,
        vec![],
    )
    .unwrap();
    let inst = engine
        .instantiate(
            &Graph::new_single(),
            &recipe,
            &BTreeMap::from([(InputId(0), input.shape())]),
            &Facts::default(),
        )
        .unwrap();
    let inst_plan = engine
        .compile(&inst.graph, &BTreeMap::from([(InputId(0), input.shape())]))
        .unwrap();
    let inst_digest = engine
        .render(
            &inst_plan,
            &BTreeMap::from([(
                InputId(0),
                InputValue {
                    value: input.clone(),
                    source: Digest([2; 32]),
                },
            )]),
            &NoMonitor,
        )
        .unwrap()
        .outputs[0]
        .value
        .digest()
        .unwrap();
    assert_eq!(inst_digest, digests[0], "E4 レシピ再適用 1 ビット一致");

    // 3. E31：param_change の追記タイト領域 vs 末尾非局所保守拡大＆render_view 一致
    let shape64 = input.shape();
    let a_head = PaintAction::SoftStroke {
        tool: SoftTool::Brush,
        color: Some(PaintColor::Rgba([255, 0, 0, 255])),
        blend: SoftBlendMode::Normal,
        brush,
        flow: 100,
        opacity: 100,
        frame: 0,
        points: FixedPointList(vec![fp(8, 8)]),
    };
    let a_head_alt = PaintAction::SoftStroke {
        tool: SoftTool::Brush,
        color: Some(PaintColor::Rgba([0, 255, 0, 255])),
        blend: SoftBlendMode::Normal,
        brush,
        flow: 100,
        opacity: 100,
        frame: 0,
        points: FixedPointList(vec![fp(8, 8)]),
    };
    let tail_clone = retouch_action(
        RetouchKind::Clone {
            delta: IPoint {
                x: -40 * FIXED_SCALE,
                y: -28 * FIXED_SCALE,
            },
            flow: 100,
            blend: SoftBlendMode::Normal,
        },
        brush,
        vec![fp(48, 36)],
        0,
        false,
        None,
        0,
    );
    // 末尾に追記（tail == 0）：タイト矩形のみ（whole_frame にならない！）
    let p_app_old = PaintParams {
        actions: ActionList::from(vec![a_head.clone()]),
    };
    let p_app_new = PaintParams {
        actions: ActionList::from(vec![a_head.clone(), tail_clone.clone()]),
    };
    let append_area = Actions::param_change(&p_app_old, &p_app_new, &[shape64]);
    assert!(
        !matches!(append_area, Area::All) && append_area != Area::whole_frame(0),
        "追記（tail == 0）はタイト矩形になること: {append_area:?}"
    );
    // 先頭を変更し末尾に非局所（Clone）が残る場合：保守的に whole_frame(0) へ拡大！
    let p_old = PaintParams {
        actions: ActionList::from(vec![a_head.clone(), tail_clone.clone()]),
    };
    let p_new = PaintParams {
        actions: ActionList::from(vec![a_head_alt.clone(), tail_clone]),
    };
    assert_eq!(
        Actions::param_change(&p_old, &p_new, &[shape64]),
        Area::whole_frame(0),
        "末尾に非局所 Clone が残る場合は whole_frame(0) へ保守拡大すること"
    );
    // 末尾が局所（DodgeBurn）のみならタイト矩形のまま（whole_frame(0) に広げない）
    let tail_dodge = retouch_action(
        RetouchKind::DodgeBurn {
            kind: DodgeBurnKind::Dodge,
            range: ToneRange::Midtones,
            exposure: 50,
        },
        brush,
        vec![fp(48, 36)],
        0,
        false,
        None,
        0,
    );
    let local_tail_area = Actions::param_change(
        &PaintParams {
            actions: ActionList::from(vec![a_head.clone(), tail_dodge.clone()]),
        },
        &PaintParams {
            actions: ActionList::from(vec![a_head_alt.clone(), tail_dodge]),
        },
        &[shape64],
    );
    assert_ne!(
        local_tail_area,
        Area::whole_frame(0),
        "末尾が局所 DodgeBurn のみなら whole_frame へ広げないこと"
    );

    // render_view と完全描画の 1 ビット一致確認（先頭変更＋末尾 Clone で遠方コピー先も漏らさず再描画されること！）
    let make_g = |p: &PaintParams| {
        let mut gg = Graph::new_single();
        gg.push_linear(
            Actions::ID,
            Actions::VERSION,
            serde_json::to_value(p).unwrap(),
            0,
        )
        .unwrap();
        gg
    };
    let plan_old = engine
        .compile(&make_g(&p_old), &BTreeMap::from([(InputId(0), shape64)]))
        .unwrap();
    let plan_new = engine
        .compile(&make_g(&p_new), &BTreeMap::from([(InputId(0), shape64)]))
        .unwrap();
    let mut cache = NodeCache::new(64 << 20);
    let ins_map = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: input.clone(),
            source: Digest([3; 32]),
        },
    )]);
    let ins_fp = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(input.clone(), Digest([3; 32])).unwrap(),
    )]);
    let mut all_rects = Rects::new();
    all_rects.push(IRect::new(0, 0, 64, 48));
    let view_req = ViewRequest {
        output: OutputId(0),
        area: Area::frame(0, all_rects),
        focus: Some(NodeId(1)),
    };
    let v1 = engine
        .render_view(&plan_old, &ins_fp, &mut cache, &view_req, None, &NoMonitor)
        .unwrap();
    let v2 = engine
        .render_view(
            &plan_new,
            &ins_fp,
            &mut cache,
            &view_req,
            Some(&v1.view),
            &NoMonitor,
        )
        .unwrap();
    let full2 = engine.render(&plan_new, &ins_map, &NoMonitor).unwrap();
    assert_eq!(
        v2.view.value().exact().unwrap().digest().unwrap(),
        full2.outputs[0].value.digest().unwrap(),
        "E31 render_view が末尾 Clone 越しでも完全描画と 1 ビット一致すること"
    );

    // 4. E32（レベル 2 downscale_changed ＆ EditSession::preview_continue_if 連続追記結合）
    let big_img = InputGen::Noise {
        w: 600,
        h: 400,
        fmt: PixelFormat::Rgba8,
        seed: 707,
    }
    .generate()
    .unwrap();
    let big_shape = big_img.shape();
    let mut session = EditSession::open(
        &engine,
        &Graph::new_single(),
        Digest([5; 32]),
        HistoryLimits::default(),
    )
    .unwrap();
    let stroke_pts = vec![fp(100, 100), fp(180, 140), fp(260, 180)];
    let chunks = split_into_chunks(
        RetouchKind::Smudge { strength: 80 },
        default_brush(16),
        &stroke_pts,
        &[1],
        0,
    );

    // チャンク 1：AddNode を preview_continue_if で仮挿入
    let (r1, created_id) = session
        .preview_continue_if(
            &engine,
            Edit::AddNode {
                at: 0,
                op: Actions::ID.into(),
                v: Actions::VERSION,
                params: serde_json::to_value(PaintParams {
                    actions: ActionList::from(vec![chunks[0].clone()]),
                })
                .unwrap(),
                seed: Some(42),
                extra_inputs: Vec::new(),
            },
            |snap| Ok::<NodeId, EngineError>(snap.nodes().next().unwrap().id),
        )
        .unwrap();
    let plan1 = engine
        .compile_snapshot(
            session.snapshot(r1).unwrap(),
            &BTreeMap::from([(InputId(0), big_shape)]),
            None,
        )
        .unwrap();
    let lv1 = engine.plan_level(&plan1, 2).unwrap();
    assert!(lv1.fallback.is_none());

    // チャンク 2：AppendItems を preview_continue_if で仮追記 → レベル 2 差分描画が、レベル 2 の全体の描画と 1 ビット一致
    let (r2, ()) = session
        .preview_continue_if(
            &engine,
            Edit::AppendItems {
                node: created_id,
                field: "actions".into(),
                items: vec![serde_json::to_value(&chunks[1]).unwrap()],
            },
            |_| Ok::<(), EngineError>(()),
        )
        .unwrap();
    let plan2 = engine
        .compile_snapshot(
            session.snapshot(r2).unwrap(),
            &BTreeMap::from([(InputId(0), big_shape)]),
            Some(&plan1),
        )
        .unwrap();
    let lv2 = engine.plan_level(&plan2, 2).unwrap();
    assert!(lv2.fallback.is_none());

    let mut lv_cache = NodeCache::new(64 << 20);
    let big_ins = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(big_img.clone(), Digest([9; 32])).unwrap(),
    )]);
    let _ = engine
        .render_cached(
            &lv1.plan,
            &big_ins,
            &mut lv_cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    let inc_lv2 = engine
        .render_cached(
            &lv2.plan,
            &big_ins,
            &mut lv_cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    let mut fresh_cache = NodeCache::new(64 << 20);
    let full_lv2 = engine
        .render_cached(
            &lv2.plan,
            &big_ins,
            &mut fresh_cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        inc_lv2.outputs[0].value.digest().unwrap(),
        full_lv2.outputs[0].value.digest().unwrap(),
        "E32 レベル 2 downscale_changed 差分描画が、レベル 2 の全体の描画と 1 ビット一致すること"
    );

    // 取消 0 汚染 → 再度 2 チャンク追加して commit_preview(Step) 1 操作確定＆created 引き継ぎ
    assert!(session.cancel_preview().is_some());
    assert!(session.head().to_graph().nodes.is_empty());

    let (_, nid) = session
        .preview_continue_if(
            &engine,
            Edit::AddNode {
                at: 0,
                op: Actions::ID.into(),
                v: Actions::VERSION,
                params: serde_json::to_value(PaintParams {
                    actions: ActionList::from(vec![chunks[0].clone()]),
                })
                .unwrap(),
                seed: Some(42),
                extra_inputs: Vec::new(),
            },
            |snap| Ok::<NodeId, EngineError>(snap.nodes().next().unwrap().id),
        )
        .unwrap();
    let _ = session
        .preview_continue(
            &engine,
            Edit::AppendItems {
                node: nid,
                field: "actions".into(),
                items: vec![serde_json::to_value(&chunks[1]).unwrap()],
            },
        )
        .unwrap();
    let committed = session.commit_preview(CommitMode::Step).unwrap();
    assert_eq!(committed.created, Some(nid));
    assert_eq!(session.history_len(), 2);
    assert!(session.undo().is_some());
    assert!(session.head().to_graph().nodes.is_empty());
    let _ = PortRef::Node { id: nid };
}

/// NFR-12 予備実測（3 スレッド `--release`）：
/// - `retouch-chunk-4096-32px`（4096²・32px・16 点チャンク、目標 ≤ 25 ms）
/// - `retouch-chunk-24mp-64px`（24MP 6000×4000 レベル 2・64px・16 点チャンク、目標 ≤ 25 ms）
/// - `heal-spot-24mp-64px`（24MP 6000×4000・直径 64px スポット／ソース修復、目標 ≤ 40 ms）
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
#[allow(clippy::disallowed_methods)]
fn bench_retouch_nfr12() {
    use std::time::Instant;

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(3)
        .build()
        .unwrap();

    // 1. retouch-chunk-4096-32px（16 点、32px、4096² RGBA8）
    let base_4k =
        Raster::filled(4096, 4096, PixelFormat::Rgba8, None, &[100, 120, 140, 255]).unwrap();
    let pts_16 = |cx: i64, cy: i64, step_px: i64| -> Vec<IPoint> {
        (0..16)
            .map(|i| fp(cx + i * step_px, cy + (i % 3) * 2))
            .collect()
    };
    let b32 = default_brush(32);
    let b64 = default_brush(64);
    let stream_kinds = [
        ("smudge", RetouchKind::Smudge { strength: 70 }),
        (
            "clone",
            RetouchKind::Clone {
                delta: IPoint {
                    x: -200 * FIXED_SCALE,
                    y: -100 * FIXED_SCALE,
                },
                flow: 80,
                blend: SoftBlendMode::Normal,
            },
        ),
        (
            "dodge",
            RetouchKind::DodgeBurn {
                kind: DodgeBurnKind::Dodge,
                range: ToneRange::Midtones,
                exposure: 50,
            },
        ),
        (
            "sponge",
            RetouchKind::Sponge {
                mode: SpongeMode::Desaturate,
                flow: 50,
            },
        ),
        (
            "blur",
            RetouchKind::BlurSharpen {
                kind: BlurSharpenKind::Blur,
                strength: 60,
            },
        ),
    ];

    for (name, kind) in stream_kinds {
        let p16 = pts_16(1000, 1000, 6);
        let mut times = Vec::new();
        for iter in 0..12 {
            let mut r = base_4k.clone();
            let t0 = Instant::now();
            pool.install(|| {
                apply_retouch(
                    &mut r,
                    IPoint { x: 0, y: 0 },
                    kind,
                    b32,
                    &p16,
                    0,
                    false,
                    None,
                    &NoMonitor,
                )
                .unwrap();
            });
            if iter >= 2 {
                times.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
        }
        times.sort_by(|a, b| a.total_cmp(b));
        eprintln!(
            "retouch-chunk-4096-32px ({name:6}): p50={:.2} ms, p95={:.2} ms",
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }

    // 2. retouch-chunk-24mp-64px + downscale_changed (6000x4000 -> level 2)
    let base_24m =
        Raster::filled(6000, 4000, PixelFormat::Rgba8, None, &[90, 130, 170, 255]).unwrap();
    let prev_lv2 = kura_engine::render::preview::downscale(&base_24m, 2, &NoMonitor, None).unwrap();
    for (name, kind) in stream_kinds {
        let p16 = pts_16(2000, 1500, 8);
        let mut times = Vec::new();
        for iter in 0..12 {
            let mut next = base_24m.clone();
            let t0 = Instant::now();
            pool.install(|| {
                apply_retouch(
                    &mut next,
                    IPoint { x: 0, y: 0 },
                    kind,
                    b64,
                    &p16,
                    0,
                    false,
                    None,
                    &NoMonitor,
                )
                .unwrap();
                let _ = kura_engine::render::preview::downscale_changed(
                    &base_24m, &prev_lv2, &next, 2, &NoMonitor,
                )
                .unwrap();
            });
            if iter >= 2 {
                times.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
        }
        times.sort_by(|a, b| a.total_cmp(b));
        eprintln!(
            "retouch-chunk-24mp-64px+lv2 ({name:6}): p50={:.2} ms, p95={:.2} ms",
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }

    // 3. heal-spot-24mp-64px + heal-source-24mp-64px (+ level 2 downscale_changed)
    for (label, mode) in [
        ("spot", HealMode::Spot),
        (
            "source",
            HealMode::Source {
                delta: IPoint {
                    x: -200 * FIXED_SCALE,
                    y: -150 * FIXED_SCALE,
                },
            },
        ),
    ] {
        let pts_heal = vec![fp(3000, 2000), fp(3040, 2010)];
        let mut times = Vec::new();
        for iter in 0..12 {
            let mut next = base_24m.clone();
            let t0 = Instant::now();
            pool.install(|| {
                apply_retouch(
                    &mut next,
                    IPoint { x: 0, y: 0 },
                    RetouchKind::Heal { mode },
                    b64,
                    &pts_heal,
                    0,
                    false,
                    None,
                    &NoMonitor,
                )
                .unwrap();
                let _ = kura_engine::render::preview::downscale_changed(
                    &base_24m, &prev_lv2, &next, 2, &NoMonitor,
                )
                .unwrap();
            });
            if iter >= 2 {
                times.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
        }
        times.sort_by(|a, b| a.total_cmp(b));
        eprintln!(
            "heal-24mp-64px+lv2 ({label:6}): p50={:.2} ms, p95={:.2} ms",
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }
}
