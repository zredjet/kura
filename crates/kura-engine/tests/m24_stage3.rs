//! M24 段 3（E83）：`OpState`・`apply_appended_with_inputs`・`appended_base` `SpaceMap::Reset` 拡張と
//! ゆがみ `image.liquify` v1 の受け入れテスト（docs/editing.md §24.4・§17 E83）。
//!
//! - E83-1: `NodeCache` の `OpState` 厳密バイト計上・CoW 重複排除・容量超過時 `OpState` 脱落フォールバック・
//!   `select_focus_pins` 合算・`capacity = 0`／退避復帰・非キャッシュ `Engine::render` での即解放
//! - E83-2: `SpaceMap::Reset`＋`MetadataDropped`＋Adobe RGB ICC 下での `0 → 1 → 2 → 3` 追記（`stats.appended >= 1`・
//!   `verify_hits: true`・`ColorSpaceAssumed` 非重複・形式昇格フォールバック・CoW タイル共有）
//! - E83-3: 全 6 モード動作・重ね塗り累積ボケゼロ・`reconstruct` 1 ビット復元＆全ゼロタイル `None` 再圧縮
//! - E83-4: チャンク分割（0 ダブ微小チャンク・`push` `prevDab`・`carryRem`）⇔ 単一ストローク E21 1 ビット一致・
//!   `parse_appended`/`infer_appended` 一致・厳密検証拒否・DoS `TooLarge`・キャンセル E24/E25
//! - E83-5: `Preview::Scaled` で `strokes` `Arc` 共有 $O(1)$・小ブラシ `size = 1..=7` のレベル 2 維持・
//!   レベル 2 ストリーミング追記・`param_change` 局所化
//! - E83-6: 全 9 形式 × 1/3/16 スレッド決定性 E1・`Frames` 持ち上げ（`Lift::PerFrame`）・`work_bytes`・
//!   E33 ランダム `EditSession`（`AppendItems` 含む）
//! - `#[ignore]` 24MP（6000×4000）レベル 2・3 スレッド `--release` ストリーミング 1 チャンク実測（NFR-11 `p95 ≤ 25 ms`）

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kura_engine::Limits;
use kura_engine::digest::Digest;
use kura_engine::doc::{Graph, InputId, NodeId, OutputId, PortRef};
use kura_engine::error::{EngineError, IssueCode};
use kura_engine::geom::{IPoint, IRect};
use kura_engine::imaging::color::{ColorSpace, standard_icc};
use kura_engine::imaging::warp::WarpFilter;
use kura_engine::mapping::SpaceMap;
use kura_engine::monitor::{Monitor, NoMonitor};
use kura_engine::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams, OpState,
    ParamSchema, PortSpec, Registry, Signature, Work,
};
use kura_engine::ops::image::liquify::{
    Liquify, LiquifyEdge, LiquifyParams, LiquifyStroke, LiquifyStrokeList, LiquifyTool,
    SparseDispField, liquify_dab_step, liquify_output_format,
};
use kura_engine::paint::FixedPointList;
use kura_engine::paint::soft_brush::for_each_dab;
use kura_engine::render::cache::{
    Fingerprint, FingerprintedInput, NodeCache, Origin, RenderOptions,
};
use kura_engine::render::preview::MAX_LEVEL;
use kura_engine::render::region::Area;
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits};
use kura_engine::shape::{Dim, Shape, ValueKind};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Grid, Image, ImageMeta, PixelFormat, Raster, Slice, TILE, Value};
use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};

fn engine() -> Engine {
    Engine::new().unwrap()
}

fn fpt(x: i64, y: i64) -> IPoint {
    IPoint {
        x: x * 256 + 128,
        y: y * 256 + 128,
    }
}

fn make_stroke(
    tool: LiquifyTool,
    size: u16,
    hardness: u8,
    strength: u8,
    spacing: u16,
    pts: &[(i64, i64)],
) -> LiquifyStroke {
    LiquifyStroke {
        tool,
        size,
        hardness,
        strength,
        spacing,
        points: FixedPointList(pts.iter().map(|&(x, y)| fpt(x, y)).collect()),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
    }
}

fn single_liquify_graph(params: J) -> Graph {
    let mut g = Graph::new_single();
    g.push_linear("image.liquify", 1, params, 0).unwrap();
    g
}

fn plain_inputs(v: &Value) -> BTreeMap<InputId, InputValue> {
    BTreeMap::from([(
        InputId(0),
        InputValue {
            value: v.clone(),
            source: Digest([7u8; 32]),
        },
    )])
}

fn cached_inputs(v: &Value) -> BTreeMap<InputId, FingerprintedInput> {
    BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(v.clone(), Digest([7u8; 32])).unwrap(),
    )])
}

fn shapes_of(v: &Value) -> BTreeMap<InputId, Shape> {
    BTreeMap::from([(InputId(0), v.shape())])
}

fn below(rng: &mut ChaCha8Rng, n: u64) -> u64 {
    rng.next_u64() % n
}

fn raster_digest(px: &Raster) -> Digest {
    Value::Image(Arc::new(Image {
        px: px.clone(),
        meta: ImageMeta::default(),
    }))
    .digest()
    .unwrap()
}

/// テスト用の合成 `OpState`（任意のチャンク `Arc` 列と固有バイト数を申告）。
struct SyntheticState {
    tiles: Vec<Arc<Vec<u8>>>,
    own: u64,
}

impl OpState for SyntheticState {
    fn chunks(&self) -> Vec<(usize, u64)> {
        self.tiles
            .iter()
            .map(|a| (Arc::as_ptr(a) as usize, a.len() as u64))
            .collect()
    }

    fn own_bytes(&self) -> u64 {
        self.own
    }
}

/// E83-1：`NodeCache` の `OpState` 厳密バイト計上・CoW 重複排除・容量超過時 `OpState` 脱落フォールバック・
/// `select_focus_pins`・`capacity = 0`／退避復帰・非キャッシュ `Engine::render` での即解放。
#[test]
fn e83_1_node_cache_op_state_accounting_cow_fallback_and_render_drop() {
    // 1. 合成 OpState での厳密計上・CoW 共有（重複計上ゼロ）・解放
    let img_v = InputGen::Noise {
        w: 64,
        h: 64,
        fmt: PixelFormat::Rgba8,
        seed: 11,
    }
    .generate()
    .unwrap();
    let val_bytes = 64u64 * 64 * 4; // 16_384 B

    let t1 = Arc::new(vec![1u8; 8_192]);
    let t2 = Arc::new(vec![2u8; 8_192]);
    let t3 = Arc::new(vec![3u8; 8_192]);
    let st1: Arc<dyn OpState> = Arc::new(SyntheticState {
        tiles: vec![Arc::clone(&t1), Arc::clone(&t2)],
        own: 64,
    });
    // st2 は t1 を CoW 共有し、t3 だけを新規保持
    let st2: Arc<dyn OpState> = Arc::new(SyntheticState {
        tiles: vec![Arc::clone(&t1), Arc::clone(&t3)],
        own: 64,
    });
    let base_fp = Fingerprint::of_value(&img_v).unwrap();
    let fp1 = Fingerprint::derive("e83-1", base_fp, &[1]);
    let fp2 = Fingerprint::derive("e83-1", base_fp, &[2]);

    let mut cache = NodeCache::new(1 << 20);
    assert!(cache.insert_raw_with_state(fp1, img_v.clone(), Some(st1), Origin::Exact));
    assert!(cache.has_state(&fp1));
    assert_eq!(cache.bytes(), val_bytes + 8_192 * 2 + 64);

    // 同じ Value（同じタイル Arc）と t1 共有の st2 を追加：増えるのは t3(8_192) + own(64) のみ
    assert!(cache.insert_raw_with_state(fp2, img_v.clone(), Some(st2), Origin::Exact));
    assert!(cache.has_state(&fp2));
    assert_eq!(cache.bytes(), val_bytes + 8_192 * 3 + 128);

    // set_capacity(0) で全追い出し → bytes() == 0
    cache.set_capacity(0);
    assert_eq!(cache.bytes(), 0);
    assert!(cache.is_empty());

    // 2. Value + OpState > capacity かつ Value <= capacity → OpState のみ落として Value 単独格納
    let tight_cap = val_bytes + 4_096; // Value(16_384) は収まるが +OpState(16_448) は超える
    let mut tight = NodeCache::new(tight_cap);
    let st_big: Arc<dyn OpState> = Arc::new(SyntheticState {
        tiles: vec![Arc::clone(&t1), Arc::clone(&t2)],
        own: 64,
    });
    assert!(tight.insert_raw_with_state(fp1, img_v.clone(), Some(st_big), Origin::Exact));
    assert!(tight.contains(&fp1), "Value 単独ならキャッシュに残る");
    assert!(!tight.has_state(&fp1), "容量超過時は OpState のみ脱落する");
    assert_eq!(tight.bytes(), val_bytes);
    assert!(tight.bytes() <= tight_cap);

    // 3. external 登録済みの下で external + Value + OpState > cap かつ external + Value <= cap → OpState 脱落
    let ext_v = InputGen::Noise {
        w: 64,
        h: 64,
        fmt: PixelFormat::Rgba8,
        seed: 12,
    }
    .generate()
    .unwrap();
    let cap_with_ext = val_bytes * 2 + 4_096;
    let mut ext_cache = NodeCache::new(cap_with_ext);
    ext_cache.register_external(&ext_v);
    let st_big2: Arc<dyn OpState> = Arc::new(SyntheticState {
        tiles: vec![Arc::clone(&t1), Arc::clone(&t2)],
        own: 64,
    });
    assert!(ext_cache.insert_raw_with_state(fp1, img_v.clone(), Some(st_big2), Origin::Exact));
    assert!(ext_cache.contains(&fp1));
    assert!(!ext_cache.has_state(&fp1));
    assert_eq!(ext_cache.bytes(), val_bytes * 2);
    ext_cache.clear();
    assert_eq!(ext_cache.bytes(), 0);

    // 4. 実 image.liquify でのタイト容量 OpState 脱落 → 後続追記が apply へ安全フォールバック＆復旧
    let eng = engine();
    let src = InputGen::Noise {
        w: 128,
        h: 128,
        fmt: PixelFormat::Rgba8,
        seed: 24301,
    }
    .generate()
    .unwrap();
    let src_bytes = 128u64 * 128 * 4; // 65_536 B（SparseDispField 1 タイルは 524_288 B）
    let s1 = make_stroke(LiquifyTool::Push, 24, 50, 80, 15, &[(20, 20), (60, 40)]);
    let s2 = make_stroke(LiquifyTool::Bloat, 24, 50, 80, 15, &[(80, 80)]);

    let g1 = single_liquify_graph(json!({ "strokes": [s1] }));
    let g2 = single_liquify_graph(json!({ "strokes": [s1, s2] }));
    let p1 = eng.compile(&g1, &shapes_of(&src)).unwrap();
    let p2 = eng.compile(&g2, &shapes_of(&src)).unwrap();

    // Value(65_536) は入るが SparseDispField 1 タイル(524_288) 同梱だと超える上限
    let mut c_tight = NodeCache::new(src_bytes + 65_536);
    let opts = RenderOptions {
        digests: true,
        focus: Some(NodeId(1)),
        verify_hits: true,
    };
    let r1 = eng
        .render_cached(&p1, &cached_inputs(&src), &mut c_tight, &opts, &NoMonitor)
        .unwrap();
    assert!(c_tight.contains(&r1.outputs[0].fingerprint));
    assert!(
        !c_tight.has_state(&r1.outputs[0].fingerprint),
        "Value + SparseDispField > cap なら OpState のみ落ち Value 単独で残る"
    );
    assert!(c_tight.bytes() <= c_tight.capacity());

    // 2 本目の追記：prev_state == None のため apply へ安全フォールバックし、render と 1 ビット一致
    let r2 = eng
        .render_cached(&p2, &cached_inputs(&src), &mut c_tight, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(r2.stats.appended, 0);
    let ref2 = eng.render(&p2, &plain_inputs(&src), &NoMonitor).unwrap();
    assert_eq!(r2.outputs[0].digest, Some(ref2.outputs[0].digest));

    // capacity = 0 のキャッシュでも正常に完走し bytes == 0
    let mut c_zero = NodeCache::new(0);
    let rz = eng
        .render_cached(&p2, &cached_inputs(&src), &mut c_zero, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(rz.outputs[0].digest, Some(ref2.outputs[0].digest));
    assert_eq!(c_zero.bytes(), 0);
    assert!(c_zero.is_empty());

    // 5. select_focus_pins が Value + OpState を合算計上する（大キャッシュで pin 確認）
    let mut c_big = NodeCache::new(8 << 20);
    let rb = eng
        .render_cached(&p1, &cached_inputs(&src), &mut c_big, &opts, &NoMonitor)
        .unwrap();
    assert!(c_big.has_state(&rb.outputs[0].fingerprint));
    let expected_tile_bytes = u64::from(TILE) * u64::from(TILE) * 8;
    assert!(
        c_big.pinned_bytes() >= src_bytes + expected_tile_bytes,
        "pinned_bytes={} は Value({src_bytes}) + SparseDispField 1 タイル({expected_tile_bytes}) 以上",
        c_big.pinned_bytes()
    );

    // 6. 非キャッシュ Engine::render では Applied.state が次ノード実行前に即座に解放される
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DropProbeParams {}
    impl OpParams for DropProbeParams {
        fn schema() -> ParamSchema {
            ParamSchema { params: Vec::new() }
        }
    }
    static STATE_ALIVE: AtomicUsize = AtomicUsize::new(0);
    static SAW_DROPPED_ON_SECOND: AtomicBool = AtomicBool::new(false);
    struct DropState;
    impl Drop for DropState {
        fn drop(&mut self) {
            STATE_ALIVE.fetch_sub(1, Ordering::SeqCst);
        }
    }
    impl OpState for DropState {
        fn chunks(&self) -> Vec<(usize, u64)> {
            Vec::new()
        }
    }
    struct DropProbeOp;
    impl Op for DropProbeOp {
        const ID: &'static str = "test.drop_state";
        const VERSION: u16 = 1;
        type Params = DropProbeParams;
        fn signature() -> Signature {
            Signature {
                inputs: &[PortSpec {
                    name: "image",
                    accepts: &[ValueKind::Image],
                    optional: false,
                }],
                lift: Lift::None,
                numeric: Numeric::Exact,
                meta: MetaAccess::Map,
            }
        }
        fn infer(
            _: &DropProbeParams,
            inputs: &[Shape],
            _: &InferCx<'_>,
        ) -> Result<Inferred, kura_engine::error::Issues> {
            Ok(Inferred {
                shape: inputs[0],
                space: SpaceMap::Identity,
                time: kura_engine::mapping::TimeMap::Identity,
                cost: 1,
            })
        }
        fn apply(
            _: &DropProbeParams,
            inputs: &[&Value],
            _: &mut ApplyCx<'_>,
        ) -> Result<Applied, EngineError> {
            if STATE_ALIVE.load(Ordering::SeqCst) == 0 {
                SAW_DROPPED_ON_SECOND.store(true, Ordering::SeqCst);
            }
            STATE_ALIVE.fetch_add(1, Ordering::SeqCst);
            Ok(Applied {
                value: inputs[0].clone(),
                space: None,
                time: None,
                state: Some(Arc::new(DropState)),
            })
        }
        fn examples() -> Vec<Example<DropProbeParams>> {
            Vec::new()
        }
    }
    STATE_ALIVE.store(0, Ordering::SeqCst);
    SAW_DROPPED_ON_SECOND.store(false, Ordering::SeqCst);
    let mut reg = Registry::empty();
    reg.add_current::<DropProbeOp>().unwrap();
    let probe_eng = Engine::with_registry(reg, Limits::default());
    let mut gp = Graph::new_single();
    gp.push_linear("test.drop_state", 1, json!({}), 0).unwrap();
    gp.push_linear("test.drop_state", 1, json!({}), 0).unwrap();
    let plan_p = probe_eng.compile(&gp, &shapes_of(&src)).unwrap();
    let _ = probe_eng
        .render(&plan_p, &plain_inputs(&src), &NoMonitor)
        .unwrap();
    assert_eq!(
        STATE_ALIVE.load(Ordering::SeqCst),
        0,
        "render 完了時に OpState は 0 個"
    );
    assert!(
        SAW_DROPPED_ON_SECOND.load(Ordering::SeqCst),
        "2 ノード目の実行前に 1 ノード目の OpState が解放されている"
    );
}

/// E83-2：`SpaceMap::Reset`＋`MetadataDropped`＋Adobe RGB ICC 下での `0 → 1 → 2 → 3` 追記
/// （`stats.appended >= 1`・`verify_hits: true`・`ColorSpaceAssumed` 非重複・形式昇格フォールバック・CoW タイル共有）。
#[test]
fn e83_2_space_reset_adobe_rgb_incremental_and_cow_sharing() {
    let eng = engine();
    let Value::Image(base_img) = InputGen::Noise {
        w: 520,
        h: 300,
        fmt: PixelFormat::Rgba8,
        seed: 24302,
    }
    .generate()
    .unwrap() else {
        panic!("expected image");
    };
    let meta = ImageMeta {
        grid: Some(Grid {
            cell_w: 16,
            cell_h: 16,
            offset_x: 0,
            offset_y: 0,
            gap_x: 0,
            gap_y: 0,
        }),
        pivot: Some(IPoint { x: 100, y: 80 }),
        slices: vec![Slice {
            name: "s0".into(),
            rect: IRect::new(10, 10, 40, 40),
            center: None,
            pivot: None,
        }],
        icc: Some(standard_icc(ColorSpace::AdobeRgb)),
        ..ImageMeta::default()
    };
    let src = Value::Image(Arc::new(Image {
        px: base_img.px.clone(),
        meta,
    }));

    // EditSession で 0 → 1 → 2 → 3 ストロークを AppendItems で追記
    let mut g0 = Graph::new_single();
    let nid = g0.push_linear("image.liquify", 1, json!({}), 0).unwrap();
    let mut session =
        EditSession::open(&eng, &g0, Digest::default(), HistoryLimits::default()).unwrap();
    let mut cache = NodeCache::new(64 << 20);
    let opts = RenderOptions {
        digests: true,
        focus: Some(nid),
        verify_hits: true,
    };
    let in_shapes = shapes_of(&src);
    let cin = cached_inputs(&src);
    let pin = plain_inputs(&src);

    // ステップ 0：空ストローク（Identity・メタデータ維持・警告ゼロ）
    let plan0 = eng
        .compile_snapshot(session.current(), &in_shapes, None)
        .unwrap();
    assert_eq!(plan0.node_maps(nid).unwrap().0, SpaceMap::Identity);
    let r0 = eng
        .render_cached(&plan0, &cin, &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert!(r0.warnings.is_empty());
    let Value::Image(img0) = &r0.outputs[0].value else {
        panic!("image");
    };
    assert!(img0.meta.grid.is_some());
    assert!(img0.meta.pivot.is_some());
    assert_eq!(img0.meta.slices.len(), 1);

    // ステップ 1：0 → 1（左タイル tx=0 のみ接触。apply へ一本化フォールバック）
    let s1 = make_stroke(LiquifyTool::Push, 32, 50, 80, 15, &[(40, 40), (80, 50)]);
    session
        .commit(
            &eng,
            Edit::AppendItems {
                node: nid,
                field: "strokes".into(),
                items: vec![serde_json::to_value(&s1).unwrap()],
            },
            CommitMode::Step,
        )
        .unwrap();
    let plan1 = eng
        .compile_snapshot(session.current(), &in_shapes, Some(&plan0))
        .unwrap();
    assert_eq!(plan1.node_maps(nid).unwrap().0, SpaceMap::Reset);
    let r1 = eng
        .render_cached(&plan1, &cin, &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(r1.stats.appended, 0, "0→1 は apply フォールバック");
    let ref1 = eng.render(&plan1, &pin, &NoMonitor).unwrap();
    assert_eq!(r1.outputs[0].digest, Some(ref1.outputs[0].digest));
    assert_eq!(r1.warnings, ref1.warnings);
    assert_eq!(
        r1.warnings
            .iter()
            .filter(|w| w.code == IssueCode::ColorSpaceAssumed)
            .count(),
        1
    );
    assert!(
        r1.warnings
            .iter()
            .any(|w| w.code == IssueCode::MetadataDropped)
    );
    let Value::Image(img1) = &r1.outputs[0].value else {
        panic!("image");
    };
    assert!(img1.meta.grid.is_none());
    assert!(img1.meta.pivot.is_none());
    assert!(img1.meta.slices.is_empty());
    let bytes_after_1 = cache.bytes();

    // ステップ 2：1 → 2（右タイル tx=1 のみ接触。apply_appended_with_inputs 発動＋CoW 共有）
    let s2 = make_stroke(LiquifyTool::Bloat, 32, 40, 80, 15, &[(340, 80), (360, 90)]);
    session
        .commit(
            &eng,
            Edit::AppendItems {
                node: nid,
                field: "strokes".into(),
                items: vec![serde_json::to_value(&s2).unwrap()],
            },
            CommitMode::Step,
        )
        .unwrap();
    let plan2 = eng
        .compile_snapshot(session.current(), &in_shapes, Some(&plan1))
        .unwrap();
    let r2 = eng
        .render_cached(&plan2, &cin, &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(
        r2.stats.appended, 1,
        "SpaceMap::Reset でも 1→2 で差分適用が発動"
    );
    assert!(r2.stats.verified >= 1, "verify_hits 照合が通る");
    let ref2 = eng.render(&plan2, &pin, &NoMonitor).unwrap();
    assert_eq!(r2.outputs[0].digest, Some(ref2.outputs[0].digest));
    assert_eq!(r2.warnings, ref2.warnings);
    assert_eq!(
        r2.warnings
            .iter()
            .filter(|w| w.code == IssueCode::ColorSpaceAssumed)
            .count(),
        1,
        "ColorSpaceAssumed は 1 回のみで重複しない"
    );

    // CoW 重複排除検証：増分は (出力 1 タイル 256 KiB + 変位場 1 タイル 512 KiB + own_bytes) 以内
    let bytes_after_2 = cache.bytes();
    let delta = bytes_after_2.saturating_sub(bytes_after_1);
    let one_out_tile = u64::from(TILE) * u64::from(TILE) * 4;
    let one_disp_tile = u64::from(TILE) * u64::from(TILE) * 8;
    assert!(
        delta <= one_out_tile + one_disp_tile + 1024,
        "CoW タイル共有により 1 タイル追記の増分 {delta} は 1 出力タイル＋1 変位場タイル以内"
    );

    // ステップ 3：2 → 3（再度追記。stats.appended == 1・ColorSpaceAssumed 1 回維持）
    let s3 = make_stroke(LiquifyTool::TwirlCw, 28, 60, 75, 20, &[(350, 85)]);
    session
        .commit(
            &eng,
            Edit::AppendItems {
                node: nid,
                field: "strokes".into(),
                items: vec![serde_json::to_value(&s3).unwrap()],
            },
            CommitMode::Step,
        )
        .unwrap();
    let plan3 = eng
        .compile_snapshot(session.current(), &in_shapes, Some(&plan2))
        .unwrap();
    let r3 = eng
        .render_cached(&plan3, &cin, &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(r3.stats.appended, 1);
    let ref3 = eng.render(&plan3, &pin, &NoMonitor).unwrap();
    assert_eq!(r3.outputs[0].digest, Some(ref3.outputs[0].digest));
    assert_eq!(r3.warnings, ref3.warnings);
    assert_eq!(
        r3.warnings
            .iter()
            .filter(|w| w.code == IssueCode::ColorSpaceAssumed)
            .count(),
        1
    );

    // Rgb8 + edge: transparent の 0 → 1（Rgb8→Rgba8 形式昇格）→ 2（追記差分）
    let rgb = InputGen::Noise {
        w: 64,
        h: 48,
        fmt: PixelFormat::Rgb8,
        seed: 24303,
    }
    .generate()
    .unwrap();
    let mut gr = Graph::new_single();
    let rnid = gr
        .push_linear("image.liquify", 1, json!({ "edge": "transparent" }), 0)
        .unwrap();
    let mut rsess =
        EditSession::open(&eng, &gr, Digest::default(), HistoryLimits::default()).unwrap();
    let mut rcache = NodeCache::new(16 << 20);
    let ropts = RenderOptions {
        digests: true,
        focus: Some(rnid),
        verify_hits: true,
    };
    let rp0 = eng
        .compile_snapshot(rsess.current(), &shapes_of(&rgb), None)
        .unwrap();
    let rr0 = eng
        .render_cached(&rp0, &cached_inputs(&rgb), &mut rcache, &ropts, &NoMonitor)
        .unwrap();
    assert_eq!(rr0.outputs[0].value.shape(), rgb.shape());
    rsess
        .commit(
            &eng,
            Edit::AppendItems {
                node: rnid,
                field: "strokes".into(),
                items: vec![
                    serde_json::to_value(make_stroke(
                        LiquifyTool::Push,
                        20,
                        50,
                        80,
                        15,
                        &[(4, 4), (20, 12)],
                    ))
                    .unwrap(),
                ],
            },
            CommitMode::Step,
        )
        .unwrap();
    let rp1 = eng
        .compile_snapshot(rsess.current(), &shapes_of(&rgb), Some(&rp0))
        .unwrap();
    let rr1 = eng
        .render_cached(&rp1, &cached_inputs(&rgb), &mut rcache, &ropts, &NoMonitor)
        .unwrap();
    assert_eq!(
        rr1.stats.appended, 0,
        "Rgb8→Rgba8 初回遷移は apply フォールバック"
    );
    assert_eq!(
        rr1.outputs[0].value.shape(),
        Shape::Image {
            w: Dim::Exact(64),
            h: Dim::Exact(48),
            fmt: PixelFormat::Rgba8,
        }
    );
    rsess
        .commit(
            &eng,
            Edit::AppendItems {
                node: rnid,
                field: "strokes".into(),
                items: vec![
                    serde_json::to_value(make_stroke(
                        LiquifyTool::Pinch,
                        18,
                        50,
                        80,
                        15,
                        &[(40, 24)],
                    ))
                    .unwrap(),
                ],
            },
            CommitMode::Step,
        )
        .unwrap();
    let rp2 = eng
        .compile_snapshot(rsess.current(), &shapes_of(&rgb), Some(&rp1))
        .unwrap();
    let rr2 = eng
        .render_cached(&rp2, &cached_inputs(&rgb), &mut rcache, &ropts, &NoMonitor)
        .unwrap();
    assert_eq!(
        rr2.stats.appended, 1,
        "昇格済みの 2 本目は apply_appended_with_inputs 発動"
    );
    let rref2 = eng.render(&rp2, &plain_inputs(&rgb), &NoMonitor).unwrap();
    assert_eq!(rr2.outputs[0].digest, Some(rref2.outputs[0].digest));
}

/// E83-3：全 6 モード動作・重ね塗り累積ボケゼロ・`reconstruct` 1 ビット完全復元＆`None` タイル再圧縮。
#[test]
fn e83_3_all_six_tools_no_cumulative_blur_and_reconstruct_recompression() {
    let eng = engine();
    let src = InputGen::Checker {
        w: 64,
        h: 64,
        fmt: PixelFormat::Rgba8,
        cell: 4,
    }
    .generate()
    .unwrap();
    let src_digest = src.digest().unwrap();

    // 各変形 5 モードが異なる非自明な変化を生む
    let mut digests = Vec::new();
    for (tool, pts) in [
        (LiquifyTool::Push, &[(16i64, 32i64), (48, 32)][..]),
        (LiquifyTool::Bloat, &[(32, 32)][..]),
        (LiquifyTool::Pinch, &[(32, 32)][..]),
        (LiquifyTool::TwirlCw, &[(32, 32)][..]),
        (LiquifyTool::TwirlCcw, &[(32, 32)][..]),
    ] {
        let g = single_liquify_graph(json!({
            "strokes": [make_stroke(tool, 32, 40, 90, 15, pts)],
        }));
        let plan = eng.compile(&g, &shapes_of(&src)).unwrap();
        let out = eng.render(&plan, &plain_inputs(&src), &NoMonitor).unwrap();
        let d = out.outputs[0].digest;
        assert_ne!(d, src_digest, "{tool:?} は画素を変化させる");
        assert!(
            !digests.contains(&d),
            "{tool:?} は他モードと異なる出力を生む"
        );
        digests.push(d);
    }

    // 重ね塗り後の reconstruct：十分回数の reconstruct で変位場が全ゼロ→None へ再圧縮され、
    // 元画像と 1 ビット完全一致（累積ボケゼロ）で復元される
    let mut strokes = vec![
        make_stroke(LiquifyTool::Push, 28, 50, 90, 15, &[(20, 32), (44, 32)]),
        make_stroke(LiquifyTool::TwirlCw, 28, 50, 90, 15, &[(32, 32)]),
        make_stroke(LiquifyTool::Bloat, 28, 50, 90, 15, &[(32, 32)]),
    ];
    for _ in 0..30 {
        strokes.push(make_stroke(
            LiquifyTool::Reconstruct,
            64,
            100,
            100,
            15,
            &[(32, 32)],
        ));
    }
    let p = LiquifyParams {
        strokes: LiquifyStrokeList::from(strokes),
        filter: WarpFilter::Lanczos3,
        edge: LiquifyEdge::Clamp,
        scale_level: 0,
    };
    let limits = Limits::default();
    let mut cx = ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
    let applied = Liquify::apply(&p, &[&src], &mut cx).unwrap();
    assert_eq!(
        applied.value.digest().unwrap(),
        src_digest,
        "reconstruct 完了後は元画像と 1 ビット完全一致（累積ボケゼロ）"
    );
    let field = applied
        .state
        .as_deref()
        .and_then(|s| s.downcast_ref::<SparseDispField>())
        .expect("SparseDispField が返る");
    assert_eq!(
        field.allocated_tiles(),
        0,
        "全変位が < 1e-4 で 0 になったタイルは None へ再圧縮される"
    );
    assert!(
        field.chunks().is_empty(),
        "再圧縮後の OpState::chunks は空（0 B）"
    );

    // EditSession::AppendItems -> render_cached(verify_hits: true)（apply_appended_with_inputs）経由でも
    // reconstruct が Some -> None へ再圧縮し、元画像と 1 ビット完全一致＆キャッシュ容量削減を確認
    let mut gr = Graph::new_single();
    let rnid = gr.push_linear("image.liquify", 1, json!({}), 0).unwrap();
    let mut rsess =
        EditSession::open(&eng, &gr, Digest::default(), HistoryLimits::default()).unwrap();
    let mut rcache = NodeCache::new(16 << 20);
    let ropts = RenderOptions {
        digests: true,
        focus: Some(rnid),
        verify_hits: true,
    };
    let p_init = eng
        .compile_snapshot(rsess.current(), &shapes_of(&src), None)
        .unwrap();
    rsess
        .commit(
            &eng,
            Edit::AppendItems {
                node: rnid,
                field: "strokes".into(),
                items: vec![
                    serde_json::to_value(make_stroke(
                        LiquifyTool::Push,
                        28,
                        50,
                        90,
                        15,
                        &[(20, 32), (44, 32)],
                    ))
                    .unwrap(),
                ],
            },
            CommitMode::Step,
        )
        .unwrap();
    let mut prev_p = eng
        .compile_snapshot(rsess.current(), &shapes_of(&src), Some(&p_init))
        .unwrap();
    let r_deformed = eng
        .render_cached(
            &prev_p,
            &cached_inputs(&src),
            &mut rcache,
            &ropts,
            &NoMonitor,
        )
        .unwrap();
    assert_ne!(r_deformed.outputs[0].digest, Some(src_digest));
    let pinned_before = rcache.pinned_bytes();
    let rec_items: Vec<J> = (0..30)
        .map(|_| {
            serde_json::to_value(make_stroke(
                LiquifyTool::Reconstruct,
                64,
                100,
                100,
                15,
                &[(32, 32)],
            ))
            .unwrap()
        })
        .collect();
    rsess
        .commit(
            &eng,
            Edit::AppendItems {
                node: rnid,
                field: "strokes".into(),
                items: rec_items,
            },
            CommitMode::Step,
        )
        .unwrap();
    let p_rec = eng
        .compile_snapshot(rsess.current(), &shapes_of(&src), Some(&prev_p))
        .unwrap();
    let r_rec = eng
        .render_cached(
            &p_rec,
            &cached_inputs(&src),
            &mut rcache,
            &ropts,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        r_rec.stats.appended, 1,
        "reconstruct 追記も差分適用経路を通る"
    );
    assert_eq!(
        r_rec.outputs[0].digest,
        Some(src_digest),
        "差分適用経由の reconstruct 完了後も元画像と 1 ビット完全一致"
    );
    assert!(
        rcache.pinned_bytes() < pinned_before,
        "Some -> None 再圧縮により固定キャッシュ占有が減る ({} < {})",
        rcache.pinned_bytes(),
        pinned_before
    );
    let _ = &mut prev_p;

    // 同一タイル内の非接触画素（半透明・alpha=0 隠し RGB 含む）が 1 ビット不変で保たれる
    let custom_raster =
        Raster::from_tile_fn(64, 64, PixelFormat::Rgba8, None, &NoMonitor, |t, out| {
            for oy in 0..t.h as usize {
                for ox in 0..t.w as usize {
                    let gx = t.x as usize + ox;
                    let gy = t.y as usize + oy;
                    let i = (oy * t.w as usize + ox) * 4;
                    out[i] = ((gx * 4) & 255) as u8;
                    out[i + 1] = ((gy * 4) & 255) as u8;
                    out[i + 2] = 173;
                    out[i + 3] = if gx > 50 { 0 } else { 3 };
                }
            }
            Ok(())
        })
        .unwrap();
    let custom_val = Value::Image(Arc::new(Image {
        px: custom_raster,
        meta: ImageMeta::default(),
    }));
    let corner_stroke = LiquifyParams {
        strokes: LiquifyStrokeList::from(vec![make_stroke(
            LiquifyTool::Bloat,
            12,
            50,
            80,
            15,
            &[(10, 10)],
        )]),
        filter: WarpFilter::Lanczos3,
        edge: LiquifyEdge::Clamp,
        scale_level: 0,
    };
    let mut cx2 = ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
    let out_custom = Liquify::apply(&corner_stroke, &[&custom_val], &mut cx2).unwrap();
    let Value::Image(out_img) = out_custom.value else {
        panic!("image");
    };
    assert_eq!(out_img.px.pixel(60, 60), Some(&[240, 240, 173, 0][..]));
    assert_eq!(out_img.px.pixel(40, 60), Some(&[160, 240, 173, 3][..]));
}

/// E83-4：チャンク分割（0 ダブ微小チャンク・`push` `prevDab`・`carryRem`）⇔ 単一ストローク E21 1 ビット一致・
/// `parse_appended`/`infer_appended` 一致・厳密検証拒否・DoS `TooLarge`・キャンセル E24/E25。
#[test]
fn e83_4_chunk_splitting_e21_appended_parse_infer_validation_and_cancel() {
    let eng = engine();
    let src = InputGen::Noise {
        w: 80,
        h: 64,
        fmt: PixelFormat::Rgba8,
        seed: 24304,
    }
    .generate()
    .unwrap();

    // 5 頂点折れ線（中間にダブ間隔未満の極短辺を含め、0 ダブ微小チャンクを必ず発生させる）
    let poly = vec![
        IPoint {
            x: 10 * 256 + 64,
            y: 12 * 256 + 128,
        },
        IPoint {
            x: 24 * 256 + 192,
            y: 16 * 256 + 32,
        },
        IPoint {
            x: 25 * 256 + 64,
            y: 16 * 256 + 160,
        },
        IPoint {
            x: 26 * 256,
            y: 17 * 256,
        },
        IPoint {
            x: 58 * 256 + 128,
            y: 42 * 256 + 192,
        },
    ];
    let size = 24u16;
    let spacing = 20u16;
    let step = liquify_dab_step(size, spacing);

    let base_push = make_stroke(LiquifyTool::Push, 40, 50, 90, 15, &[(10, 10), (60, 45)]);

    for tool in [
        LiquifyTool::Push,
        LiquifyTool::Bloat,
        LiquifyTool::Pinch,
        LiquifyTool::TwirlCw,
        LiquifyTool::TwirlCcw,
        LiquifyTool::Reconstruct,
    ] {
        let whole_stroke = LiquifyStroke {
            tool,
            size,
            hardness: 45,
            strength: 85,
            spacing,
            points: FixedPointList(poly.clone()),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        };
        let mut chunks = Vec::new();
        let mut carry: u32 = 0;
        let mut last_dab: Option<IPoint> = None;
        let mut zero_dab_chunks = 0usize;
        for (idx, seg) in poly.windows(2).enumerate() {
            let skip_first = idx > 0;
            let seg_pts = vec![seg[0], seg[1]];
            let chunk_prev_dab = if skip_first && tool == LiquifyTool::Push {
                last_dab
            } else {
                None
            };
            chunks.push(LiquifyStroke {
                tool,
                size,
                hardness: 45,
                strength: 85,
                spacing,
                points: FixedPointList(seg_pts.clone()),
                carry_rem: u64::from(carry),
                skip_first,
                prev_dab: chunk_prev_dab,
            });
            let mut emitted = 0usize;
            carry = for_each_dab(&seg_pts, step, carry, skip_first, &NoMonitor, |d| {
                emitted += 1;
                last_dab = Some(d);
                Ok(())
            })
            .unwrap();
            if emitted == 0 {
                zero_dab_chunks += 1;
            }
        }
        assert!(
            zero_dab_chunks >= 1,
            "テスト設計不備：0 ダブ微小チャンクを最低 1 つ含むこと"
        );

        let mut whole_list = Vec::new();
        let mut chunk_list = Vec::new();
        if tool == LiquifyTool::Reconstruct {
            whole_list.push(base_push.clone());
            chunk_list.push(base_push.clone());
        }
        whole_list.push(whole_stroke);
        chunk_list.extend(chunks);

        let g_whole = single_liquify_graph(json!({ "strokes": whole_list }));
        let g_chunk = single_liquify_graph(json!({ "strokes": chunk_list }));
        let d_whole = eng
            .render(
                &eng.compile(&g_whole, &shapes_of(&src)).unwrap(),
                &plain_inputs(&src),
                &NoMonitor,
            )
            .unwrap()
            .outputs[0]
            .digest;
        let d_chunk = eng
            .render(
                &eng.compile(&g_chunk, &shapes_of(&src)).unwrap(),
                &plain_inputs(&src),
                &NoMonitor,
            )
            .unwrap()
            .outputs[0]
            .digest;
        assert_eq!(
            d_whole, d_chunk,
            "{tool:?}：単一ストロークとチャンク分割が 1 ビット一致"
        );

        // EditSession AppendItems + render_cached(verify_hits: true) でも 1 ビット一致
        let mut gs = Graph::new_single();
        let nid = gs.push_linear("image.liquify", 1, json!({}), 0).unwrap();
        let mut sess =
            EditSession::open(&eng, &gs, Digest::default(), HistoryLimits::default()).unwrap();
        let mut cache = NodeCache::new(32 << 20);
        let opts = RenderOptions {
            digests: true,
            focus: Some(nid),
            verify_hits: true,
        };
        let mut prev_plan = eng
            .compile_snapshot(sess.current(), &shapes_of(&src), None)
            .unwrap();
        let mut last_digest = None;
        for st in &chunk_list {
            sess.commit(
                &eng,
                Edit::AppendItems {
                    node: nid,
                    field: "strokes".into(),
                    items: vec![serde_json::to_value(st).unwrap()],
                },
                CommitMode::Step,
            )
            .unwrap();
            let plan = eng
                .compile_snapshot(sess.current(), &shapes_of(&src), Some(&prev_plan))
                .unwrap();
            let r = eng
                .render_cached(&plan, &cached_inputs(&src), &mut cache, &opts, &NoMonitor)
                .unwrap();
            last_digest = r.outputs[0].digest;
            prev_plan = plan;
        }
        assert_eq!(
            last_digest,
            Some(d_whole),
            "{tool:?}：ストリーミング追記も 1 ビット一致"
        );
    }

    // parse_appended == parse・infer_appended == infer
    let op = eng
        .registry()
        .current()
        .into_iter()
        .find(|o| o.id() == Liquify::ID)
        .unwrap();
    let limits = Limits::default();
    let icx = InferCx { limits: &limits };
    for ex in op.examples().unwrap() {
        let all = ex.params["strokes"].as_array().unwrap().clone();
        let shape = ex.inputs[0].generate().unwrap().shape();
        for k in 0..=all.len() {
            let mut prefix_json = ex.params.clone();
            prefix_json["strokes"] = J::Array(all[..k].to_vec());
            let prev = op.parse(&prefix_json).unwrap();
            let items: Vec<&J> = all[k..].iter().collect();
            let got = op
                .parse_appended(prev.as_ref(), "strokes", &items)
                .expect("差分で読める")
                .unwrap();
            let want = op.parse(&ex.params).unwrap();
            assert_eq!(
                op.params_json(got.as_ref()).unwrap(),
                op.params_json(want.as_ref()).unwrap(),
                "{} {k}",
                ex.name
            );
            assert!(op.parse_appended(prev.as_ref(), "edge", &items).is_none());

            let prev_inf = op.infer(prev.as_ref(), &[shape], &icx).unwrap();
            let got_inf = op
                .infer_appended(prev.as_ref(), &prev_inf, want.as_ref(), &[shape], &icx)
                .expect("差分で推論できる");
            let want_inf = op.infer(want.as_ref(), &[shape], &icx);
            assert_eq!(got_inf, want_inf, "{} {k}", ex.name);
        }
    }

    // 厳密検証拒否パターン
    let valid_pts = format!("{},{}", 10 * 256, 10 * 256);
    let bad_strokes: Vec<J> = vec![
        json!({ "tool": "push", "size": 0, "hardness": 50, "strength": 50, "points": valid_pts }),
        json!({ "tool": "push", "size": 513, "hardness": 50, "strength": 50, "points": valid_pts }),
        json!({ "tool": "push", "size": 16, "hardness": 101, "strength": 50, "points": valid_pts }),
        json!({ "tool": "push", "size": 16, "hardness": 50, "strength": 0, "points": valid_pts }),
        json!({ "tool": "push", "size": 16, "hardness": 50, "strength": 101, "points": valid_pts }),
        json!({ "tool": "push", "size": 16, "hardness": 50, "strength": 50, "spacing": 0, "points": valid_pts }),
        json!({ "tool": "push", "size": 16, "hardness": 50, "strength": 50, "spacing": 501, "points": valid_pts }),
        json!({ "tool": "push", "size": 16, "hardness": 50, "strength": 50, "points": "" }),
        json!({ "tool": "push", "size": 16, "hardness": 50, "strength": 50, "points": valid_pts, "carryRem": 1, "skipFirst": false }),
        json!({ "tool": "push", "size": 16, "hardness": 50, "strength": 50, "points": valid_pts, "skipFirst": false, "prevDab": { "x": 0, "y": 0 } }),
        json!({ "tool": "bloat", "size": 16, "hardness": 50, "strength": 50, "spacing": 15, "points": valid_pts, "carryRem": liquify_dab_step(16, 15), "skipFirst": true }),
        json!({ "tool": "push", "size": 16, "hardness": 50, "strength": 50, "points": valid_pts, "carryRem": 0, "skipFirst": true }),
        json!({ "tool": "bloat", "size": 16, "hardness": 50, "strength": 50, "points": valid_pts, "carryRem": 0, "skipFirst": true, "prevDab": { "x": 0, "y": 0 } }),
        json!({ "tool": "push", "size": 16, "hardness": 50, "strength": 50, "points": valid_pts, "carryRem": 0, "skipFirst": true, "prevDab": { "x": (1i64 << 39) + 1, "y": 0 } }),
        json!({ "tool": "bloat", "size": 16, "hardness": 50, "strength": 50, "points": valid_pts, "extra": 1 }),
    ];
    for (i, bad) in bad_strokes.iter().enumerate() {
        let g = single_liquify_graph(json!({ "strokes": [bad] }));
        assert!(
            eng.compile(&g, &shapes_of(&src)).is_err(),
            "不正ストローク {i} は compile で拒否される"
        );
    }
    let g_bad_lvl = single_liquify_graph(json!({ "scaleLevel": 4 }));
    let err_lvl = eng.compile(&g_bad_lvl, &shapes_of(&src)).err().unwrap();
    assert!(err_lvl.0.iter().any(|x| x.code == IssueCode::OutOfRange));

    // 極遠座標による CPU DoS は描く前に TooLarge で拒否
    let far_stroke = LiquifyStroke {
        tool: LiquifyTool::Push,
        size: 512,
        hardness: 50,
        strength: 80,
        spacing: 1,
        points: FixedPointList(vec![
            IPoint {
                x: -(1i64 << 38),
                y: 0,
            },
            IPoint {
                x: 1i64 << 38,
                y: 0,
            },
        ]),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
    };
    let g_far = single_liquify_graph(json!({ "strokes": [far_stroke] }));
    let err_far = eng.compile(&g_far, &shapes_of(&src)).err().unwrap();
    assert!(err_far.0.iter().any(|x| x.code == IssueCode::TooLarge));

    // E24/E25 キャンセル検査（事前中止・途中ダブ中止）
    struct ImmediateCancel;
    impl Monitor for ImmediateCancel {
        fn canceled(&self) -> bool {
            true
        }
    }
    let g_ok = single_liquify_graph(json!({
        "strokes": [make_stroke(LiquifyTool::Bloat, 20, 50, 80, 15, &[(10, 10), (50, 40)])]
    }));
    let p_ok = eng.compile(&g_ok, &shapes_of(&src)).unwrap();
    assert!(matches!(
        eng.render(&p_ok, &plain_inputs(&src), &ImmediateCancel),
        Err(EngineError::Canceled)
    ));

    struct CancelAfterCalls(AtomicUsize);
    impl Monitor for CancelAfterCalls {
        fn canceled(&self) -> bool {
            self.0.fetch_add(1, Ordering::Relaxed) >= 4
        }
    }
    let long_stroke = make_stroke(LiquifyTool::Bloat, 2, 50, 80, 1, &[(0, 0), (5000, 0)]);
    let g_long = single_liquify_graph(json!({ "strokes": [long_stroke] }));
    let p_long = eng.compile(&g_long, &shapes_of(&src)).unwrap();
    assert!(matches!(
        eng.render(
            &p_long,
            &plain_inputs(&src),
            &CancelAfterCalls(AtomicUsize::new(0))
        ),
        Err(EngineError::Canceled)
    ));
}

/// E83-5：`Preview::Scaled` で `strokes` `Arc` 共有 $O(1)$・小ブラシ `size = 1..=7` のレベル 2 維持・
/// レベル 2 ストリーミング追記・`param_change` 局所化。
#[test]
fn e83_5_preview_scaled_arc_sharing_small_brushes_and_param_change() {
    let eng = engine();
    let src = InputGen::Noise {
        w: 320,
        h: 240,
        fmt: PixelFormat::Rgba8,
        seed: 24305,
    }
    .generate()
    .unwrap();

    // 1. preview_params が strokes の各要素 Arc ポインタを書き換えずに O(1) 共有する
    let full_params = LiquifyParams {
        strokes: LiquifyStrokeList::from(vec![
            make_stroke(LiquifyTool::Push, 40, 50, 80, 15, &[(20, 20), (120, 80)]),
            make_stroke(LiquifyTool::TwirlCw, 30, 60, 70, 20, &[(200, 140)]),
        ]),
        filter: WarpFilter::Lanczos3,
        edge: LiquifyEdge::Clamp,
        scale_level: 0,
    };
    let s_shape = src.shape();
    let scaled = Liquify::preview_params(&full_params, 2, &[s_shape], &[s_shape]);
    assert_eq!(scaled.scale_level, 2);
    assert_eq!(scaled.filter, WarpFilter::Bilinear);
    assert_eq!(scaled.strokes.len(), full_params.strokes.len());
    for i in 0..full_params.strokes.len() {
        assert!(
            std::ptr::eq(
                full_params.strokes.get(i).unwrap(),
                scaled.strokes.get(i).unwrap()
            ),
            "preview_params はストローク {i} の Arc 実体を書き換えず O(1) 共有する"
        );
    }

    // 2. 小ブラシ size = 1..=7 + skipFirst + 最大合法 carryRem でもレベル 1..=3 がレベル 0 へ落ちない
    for size in 1u16..=7 {
        let step = liquify_dab_step(size, 15);
        let s0 = make_stroke(LiquifyTool::Push, size, 50, 80, 15, &[(40, 40), (60, 40)]);
        let s1 = LiquifyStroke {
            tool: LiquifyTool::Push,
            size,
            hardness: 50,
            strength: 80,
            spacing: 15,
            points: FixedPointList(vec![fpt(60, 40), fpt(90, 60)]),
            carry_rem: step - 1,
            skip_first: true,
            prev_dab: Some(fpt(60, 40)),
        };
        let g = single_liquify_graph(json!({ "strokes": [s0, s1] }));
        let plan = eng.compile(&g, &shapes_of(&src)).unwrap();
        for level in 1..=MAX_LEVEL {
            let lp = eng.plan_level(&plan, level).unwrap();
            assert!(
                lp.fallback.is_none(),
                "size={size} level={level} でレベル 0 フォールバックしてはならない: {:?}",
                lp.fallback
            );
            assert_eq!(lp.plan.level(), level);
            let mut cache = NodeCache::new(16 << 20);
            let r = eng
                .render_cached(
                    &lp.plan,
                    &cached_inputs(&src),
                    &mut cache,
                    &RenderOptions::default(),
                    &NoMonitor,
                )
                .unwrap();
            assert_eq!(
                r.outputs[0].value.shape(),
                Shape::Image {
                    w: Dim::Exact(320u64.div_ceil(1 << level)),
                    h: Dim::Exact(240u64.div_ceil(1 << level)),
                    fmt: PixelFormat::Rgba8,
                }
            );
        }
    }

    // 3. レベル 2 でのストリーミング追記（AppendItems → compile_snapshot → plan_level(2) → render_cached）
    let mut g = Graph::new_single();
    let nid = g.push_linear("image.liquify", 1, json!({}), 0).unwrap();
    let mut sess =
        EditSession::open(&eng, &g, Digest::default(), HistoryLimits::default()).unwrap();
    let mut cache = NodeCache::new(32 << 20);
    let opts = RenderOptions {
        digests: false,
        focus: Some(nid),
        verify_hits: true,
    };
    sess.commit(
        &eng,
        Edit::AppendItems {
            node: nid,
            field: "strokes".into(),
            items: vec![
                serde_json::to_value(make_stroke(
                    LiquifyTool::Push,
                    32,
                    50,
                    80,
                    15,
                    &[(40, 40), (100, 60)],
                ))
                .unwrap(),
            ],
        },
        CommitMode::Step,
    )
    .unwrap();
    let p0 = eng
        .compile_snapshot(sess.current(), &shapes_of(&src), None)
        .unwrap();
    let lp0 = eng.plan_level(&p0, 2).unwrap();
    assert!(lp0.fallback.is_none());
    let _ = eng
        .render_cached(
            &lp0.plan,
            &cached_inputs(&src),
            &mut cache,
            &opts,
            &NoMonitor,
        )
        .unwrap();

    sess.commit(
        &eng,
        Edit::AppendItems {
            node: nid,
            field: "strokes".into(),
            items: vec![
                serde_json::to_value(make_stroke(
                    LiquifyTool::Bloat,
                    32,
                    50,
                    80,
                    15,
                    &[(200, 140)],
                ))
                .unwrap(),
            ],
        },
        CommitMode::Step,
    )
    .unwrap();
    let p1 = eng
        .compile_snapshot(sess.current(), &shapes_of(&src), Some(&p0))
        .unwrap();
    let lp1 = eng.plan_level(&p1, 2).unwrap();
    assert!(lp1.fallback.is_none());
    let r1 = eng
        .render_cached(
            &lp1.plan,
            &cached_inputs(&src),
            &mut cache,
            &opts,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        r1.stats.appended, 1,
        "レベル 2 ストリーミングでも apply_appended_with_inputs が発動"
    );

    // 4. param_change の局所化とフォールバック規則
    let empty = LiquifyParams::default();
    let one = LiquifyParams {
        strokes: LiquifyStrokeList::from(vec![make_stroke(
            LiquifyTool::Bloat,
            24,
            50,
            80,
            15,
            &[(40, 40)],
        )]),
        ..LiquifyParams::default()
    };
    let mut two_strokes = one.strokes.clone();
    two_strokes.push(make_stroke(
        LiquifyTool::Pinch,
        20,
        50,
        80,
        15,
        &[(260, 180)],
    ));
    let two = LiquifyParams {
        strokes: two_strokes,
        ..LiquifyParams::default()
    };
    assert_eq!(
        Liquify::param_change(&empty, &empty, &[s_shape]),
        Area::Empty
    );
    assert_eq!(Liquify::param_change(&empty, &one, &[s_shape]), Area::All);
    let mut filter_changed = one.clone();
    filter_changed.filter = WarpFilter::Bilinear;
    assert_eq!(
        Liquify::param_change(&one, &filter_changed, &[s_shape]),
        Area::All
    );
    let delta = Liquify::param_change(&one, &two, &[s_shape]);
    let rects = delta.frame_rects(0).expect("追記は局所矩形");
    let slice = rects.rects();
    assert_eq!(slice.len(), 1);
    let r = slice[0];
    assert!(
        r.x >= 200 && r.y >= 120,
        "新規ストローク付近だけを指す: {r:?}"
    );
    let limits = Limits::default();
    let mut cx_a = ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
    let mut cx_b = ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
    let Value::Image(ia) = Liquify::apply(&one, &[&src], &mut cx_a).unwrap().value else {
        panic!("img");
    };
    let Value::Image(ib) = Liquify::apply(&two, &[&src], &mut cx_b).unwrap().value else {
        panic!("img");
    };
    for y in 0..240u32 {
        for x in 0..320u32 {
            if ia.px.pixel(x, y) != ib.px.pixel(x, y) {
                assert!(
                    i64::from(x) >= r.x
                        && i64::from(x) < r.right()
                        && i64::from(y) >= r.y
                        && i64::from(y) < r.bottom(),
                    "変更画素 ({x}, {y}) が param_change 矩形 {r:?} の外"
                );
            }
        }
    }
}

/// E83-6：全 9 形式 × 1/3/16 スレッド決定性 E1・`Frames` 持ち上げ（`Lift::PerFrame`）・`work_bytes`・
/// E33 ランダム `EditSession` シーケンス（`AppendItems` 含む）。
#[test]
fn e83_6_all_9_formats_threads_frames_lift_work_bytes_and_random_session() {
    let eng = engine();
    let formats = [
        PixelFormat::Rgb8,
        PixelFormat::Rgba8,
        PixelFormat::Rgb16,
        PixelFormat::Rgba16,
        PixelFormat::Gray8,
        PixelFormat::GrayA8,
        PixelFormat::Gray16,
        PixelFormat::GrayA16,
        PixelFormat::Indexed8,
    ];
    let strokes_json = json!([
        make_stroke(LiquifyTool::Push, 20, 50, 80, 15, &[(4, 4), (24, 18)]),
        make_stroke(LiquifyTool::TwirlCw, 16, 40, 85, 20, &[(20, 14)]),
    ]);

    for &fmt in &formats {
        let src = InputGen::Noise {
            w: 36,
            h: 28,
            fmt,
            seed: 24306,
        }
        .generate()
        .unwrap();
        for (edge, edge_str) in [
            (LiquifyEdge::Clamp, "clamp"),
            (LiquifyEdge::Transparent, "transparent"),
        ] {
            let expected_fmt = liquify_output_format(fmt, edge);
            for filter_str in ["nearest", "bilinear", "lanczos3"] {
                let g = single_liquify_graph(json!({
                    "strokes": strokes_json,
                    "filter": filter_str,
                    "edge": edge_str,
                }));
                let plan = eng.compile(&g, &shapes_of(&src)).unwrap();
                assert_eq!(
                    plan.output_shapes()[0].1,
                    Shape::Image {
                        w: Dim::Exact(36),
                        h: Dim::Exact(28),
                        fmt: expected_fmt,
                    },
                    "{fmt:?} {edge_str} {filter_str}"
                );
                let mut digests = Vec::new();
                for threads in [1usize, 3, 16] {
                    let pool = rayon::ThreadPoolBuilder::new()
                        .num_threads(threads)
                        .build()
                        .unwrap();
                    let d = pool.install(|| {
                        eng.render(&plan, &plain_inputs(&src), &NoMonitor)
                            .unwrap()
                            .outputs[0]
                            .digest
                    });
                    digests.push(d);
                }
                assert_eq!(
                    digests[0], digests[1],
                    "E1 決定性 (1 vs 3 threads): {fmt:?} {edge_str} {filter_str}"
                );
                assert_eq!(
                    digests[0], digests[2],
                    "E1 決定性 (1 vs 16 threads): {fmt:?} {edge_str} {filter_str}"
                );
            }
        }
    }

    // Frames 持ち上げ（Lift::PerFrame）
    let frames = InputGen::NoiseFrames {
        w: 32,
        h: 24,
        fmt: PixelFormat::Rgba8,
        count: 3,
        seed: 24307,
    }
    .generate()
    .unwrap();
    let gf = single_liquify_graph(json!({ "strokes": strokes_json }));
    let pf = eng.compile(&gf, &shapes_of(&frames)).unwrap();
    let out_f = eng.render(&pf, &plain_inputs(&frames), &NoMonitor).unwrap();
    let Value::Frames(fr_in) = &frames else {
        panic!("frames");
    };
    let Value::Frames(fr_out) = &out_f.outputs[0].value else {
        panic!("frames out");
    };
    assert_eq!(fr_out.frames().len(), 3);
    for (fin, fout) in fr_in.frames().iter().zip(fr_out.frames().iter()) {
        let single_in = Value::Image(Arc::new(Image {
            px: fin.px.clone(),
            meta: fr_in.meta.clone(),
        }));
        let ps = eng.compile(&gf, &shapes_of(&single_in)).unwrap();
        let single_out = eng
            .render(&ps, &plain_inputs(&single_in), &NoMonitor)
            .unwrap();
        let Value::Image(simg) = &single_out.outputs[0].value else {
            panic!("img");
        };
        assert_eq!(
            raster_digest(&fout.px),
            raster_digest(&simg.px),
            "Lift::PerFrame は各フレーム単独適用と 1 ビット一致"
        );
    }

    // work_bytes 検証（空は 0、非空は > 0、24MP でも飽和せず正常値）
    let shape_24mp = Shape::Image {
        w: Dim::Exact(6000),
        h: Dim::Exact(4000),
        fmt: PixelFormat::Rgba8,
    };
    assert_eq!(
        Liquify::work_bytes(&LiquifyParams::default(), &[shape_24mp], &shape_24mp),
        Work::ZERO
    );
    let wb = Liquify::work_bytes(
        &LiquifyParams {
            strokes: LiquifyStrokeList::from(vec![make_stroke(
                LiquifyTool::Push,
                64,
                50,
                80,
                15,
                &[(100, 100), (200, 150)],
            )]),
            ..LiquifyParams::default()
        },
        &[shape_24mp],
        &shape_24mp,
    );
    assert!(wb.shared >= 512 * 1024);
    assert!(wb.per_task > 0);

    // E33：ランダム EditSession シーケンス（AppendItems / SetParams / SetEnabled / Undo / Redo）
    let mut rng = kura_engine::determinism::rng(0x2430_0006);
    let rsrc = InputGen::Noise {
        w: 64,
        h: 48,
        fmt: PixelFormat::Rgba8,
        seed: 24308,
    }
    .generate()
    .unwrap();
    let mut gr = Graph::new_single();
    let nid = gr.push_linear("image.liquify", 1, json!({}), 0).unwrap();
    let mut sess =
        EditSession::open(&eng, &gr, Digest::default(), HistoryLimits::default()).unwrap();
    let mut cache = NodeCache::new(32 << 20);
    let opts = RenderOptions {
        digests: true,
        focus: Some(nid),
        verify_hits: true,
    };
    let mut prev_plan = eng
        .compile_snapshot(sess.current(), &shapes_of(&rsrc), None)
        .unwrap();
    let tools = [
        LiquifyTool::Push,
        LiquifyTool::Bloat,
        LiquifyTool::Pinch,
        LiquifyTool::TwirlCw,
        LiquifyTool::TwirlCcw,
        LiquifyTool::Reconstruct,
    ];
    for step in 0..24 {
        let action = below(&mut rng, 10);
        match action {
            0..=5 => {
                let tool = tools[below(&mut rng, tools.len() as u64) as usize];
                let x0 = 2 + below(&mut rng, 58) as i64;
                let y0 = 2 + below(&mut rng, 42) as i64;
                let x1 = 2 + below(&mut rng, 58) as i64;
                let y1 = 2 + below(&mut rng, 42) as i64;
                let st = make_stroke(tool, 16, 50, 80, 20, &[(x0, y0), (x1, y1)]);
                sess.commit(
                    &eng,
                    Edit::AppendItems {
                        node: nid,
                        field: "strokes".into(),
                        items: vec![serde_json::to_value(&st).unwrap()],
                    },
                    CommitMode::Step,
                )
                .unwrap();
            }
            6 => {
                let _ = sess.undo();
            }
            7 => {
                let _ = sess.redo();
            }
            8 => {
                let cur_enabled = sess.current().to_graph().nodes[0].enabled;
                sess.commit(
                    &eng,
                    Edit::SetEnabled {
                        node: nid,
                        enabled: !cur_enabled,
                    },
                    CommitMode::Step,
                )
                .unwrap();
            }
            _ => {
                let mut cur = sess.current().to_graph().nodes[0].params.clone();
                let next_edge = if cur["edge"] == "transparent" {
                    "clamp"
                } else {
                    "transparent"
                };
                cur["edge"] = json!(next_edge);
                sess.commit(
                    &eng,
                    Edit::SetParams {
                        node: nid,
                        params: cur,
                    },
                    CommitMode::Step,
                )
                .unwrap();
            }
        }
        let snap = sess.current().clone();
        let plan_inc = eng
            .compile_snapshot(&snap, &shapes_of(&rsrc), Some(&prev_plan))
            .unwrap();
        let plan_full = eng.compile(&snap.to_graph(), &shapes_of(&rsrc)).unwrap();
        let rc = eng
            .render_cached(
                &plan_inc,
                &cached_inputs(&rsrc),
                &mut cache,
                &opts,
                &NoMonitor,
            )
            .unwrap();
        let rf = eng
            .render(&plan_full, &plain_inputs(&rsrc), &NoMonitor)
            .unwrap();
        assert_eq!(
            rc.outputs[0].digest,
            Some(rf.outputs[0].digest),
            "E33 step {step}: render_cached vs render 不一致"
        );
        assert_eq!(rc.warnings, rf.warnings, "E33 step {step}: warnings 不一致");
        prev_plan = plan_inc;
    }
    let _ = (OutputId(0), PortRef::Input { id: InputId(0) });
}

/// 24MP（6000×4000）レベル 2・3 スレッド `--release` で `image.liquify` ストリーミング 1 チャンク
/// （64px・16 点 `AppendItems`）のレイテンシを実測し、NFR-11（`p95 ≤ 25 ms`）および `stats.appended == 1` を検証する。
#[test]
#[ignore]
#[allow(clippy::disallowed_methods)]
fn bench_m24_stage3_24mp_level2_nfr11() {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(3)
        .build()
        .unwrap();
    pool.install(|| {
        let eng = engine();
        let src = InputGen::Noise {
            w: 6000,
            h: 4000,
            fmt: PixelFormat::Rgba8,
            seed: 24399,
        }
        .generate()
        .unwrap();
        let shapes = shapes_of(&src);
        let cin = cached_inputs(&src);

        let mut g = Graph::new_single();
        let nid = g.push_linear("image.liquify", 1, json!({}), 0).unwrap();
        let mut sess =
            EditSession::open(&eng, &g, Digest::default(), HistoryLimits::default()).unwrap();
        let mut cache = NodeCache::new(512 << 20);
        let opts = RenderOptions {
            digests: false,
            focus: Some(nid),
            verify_hits: false,
        };

        // 初期ストローク 1 本で Downscale と SparseDispField をキャッシュに乗せる
        let size = 64u16;
        let spacing = 15u16;
        let step = liquify_dab_step(size, spacing);
        let start_pt = fpt(1200, 1200);
        let p_init = vec![start_pt, fpt(1240, 1210)];
        let mut last_dab = start_pt;
        let mut carry = for_each_dab(&p_init, step, 0, false, &NoMonitor, |d| {
            last_dab = d;
            Ok(())
        })
        .unwrap();
        sess.commit(
            &eng,
            Edit::AppendItems {
                node: nid,
                field: "strokes".into(),
                items: vec![serde_json::to_value(&LiquifyStroke {
                    tool: LiquifyTool::Push,
                    size,
                    hardness: 50,
                    strength: 80,
                    spacing,
                    points: FixedPointList(p_init.clone()),
                    carry_rem: 0,
                    skip_first: false,
                    prev_dab: None,
                })
                .unwrap()],
            },
            CommitMode::Step,
        )
        .unwrap();
        let mut prev_plan = eng
            .compile_snapshot(sess.current(), &shapes, None)
            .unwrap();
        let lp0 = eng.plan_level(&prev_plan, 2).unwrap();
        assert!(lp0.fallback.is_none());
        let _ = eng
            .render_cached(&lp0.plan, &cin, &mut cache, &opts, &NoMonitor)
            .unwrap();

        // 30 チャンク連続ストリーミング（各チャンク 16 点、1 チャンク移動距離 ~90 px 等倍 = ~22.5 px レベル 2）
        let mut cur_x = 1240i64;
        let mut cur_y = 1210i64;
        let mut samples_ms = Vec::with_capacity(30);
        for chunk_idx in 0..30usize {
            let mut pts = Vec::with_capacity(16);
            pts.push(fpt(cur_x, cur_y));
            for k in 1..16i64 {
                cur_x += 6;
                cur_y += if (chunk_idx + k as usize).is_multiple_of(2) {
                    2
                } else {
                    -1
                };
                pts.push(fpt(cur_x, cur_y));
            }
            let stroke = LiquifyStroke {
                tool: LiquifyTool::Push,
                size,
                hardness: 50,
                strength: 80,
                spacing,
                points: FixedPointList(pts.clone()),
                carry_rem: u64::from(carry),
                skip_first: true,
                prev_dab: Some(last_dab),
            };
            carry = for_each_dab(&pts, step, carry, true, &NoMonitor, |d| {
                last_dab = d;
                Ok(())
            })
            .unwrap();

            let item = serde_json::to_value(&stroke).unwrap();
            let t0 = std::time::Instant::now();
            sess.commit(
                &eng,
                Edit::AppendItems {
                    node: nid,
                    field: "strokes".into(),
                    items: vec![item],
                },
                CommitMode::Step,
            )
            .unwrap();
            let plan = eng
                .compile_snapshot(sess.current(), &shapes, Some(&prev_plan))
                .unwrap();
            let lp = eng.plan_level(&plan, 2).unwrap();
            assert!(lp.fallback.is_none());
            let r = eng
                .render_cached(&lp.plan, &cin, &mut cache, &opts, &NoMonitor)
                .unwrap();
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(r.stats.appended, 1, "chunk {chunk_idx} で差分適用が発動");
            samples_ms.push(elapsed_ms);
            prev_plan = plan;
        }

        let mut sorted = samples_ms.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let median = sorted[sorted.len() / 2];
        let p95 = sorted[((sorted.len() as f64 * 0.95).ceil() as usize)
            .saturating_sub(1)
            .min(sorted.len() - 1)];
        let max_ms = *sorted.last().unwrap();
        eprintln!(
            "[M24 Stage 3 24MP L2 3T] 30 chunks (64px Push, 16 pts/chunk): median={median:.2} ms, p95={p95:.2} ms, max={max_ms:.2} ms, cache_bytes={}",
            cache.bytes()
        );
        assert!(
            p95 <= 25.0,
            "NFR-11 超過: p95={p95:.2} ms > 25.0 ms (median={median:.2} ms, max={max_ms:.2} ms)"
        );
    });
}
