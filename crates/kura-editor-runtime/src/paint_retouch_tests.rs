//! M23 段 4 受け入れテスト（E79：`kura-core` ストリーミング描画・背景 `root_paint_node`・
//! `LayerKind::Image` 非破壊描画・中間 `Superseded` タイル非欠落・PSD 往復・`unreferenced == 0`・狭予算 `Limit`）。
//!
//! 1. 4 ターゲット（平坦文書 `BackboneTail`・調整＋通過グループ直下のレイヤー背景 `Background`［`consumers >= 2`］・
//!    オフセット付き画素レイヤー `Layer(Pixel)`・オフセット＋リサイズ付き画像レイヤー `Layer(Image)`）での
//!    `Step::PaintStream` → `CancelPreview`（0 汚染）→ `Step::PaintStream` → `CommitPreview(Step)`（`drawn_nodes == 0` 確定・
//!    1 回の Undo/Redo・統合 Undo/Redo・E21 1 ビット一致）および `root_input` 厳密分離・`root_has_alpha` 判定・描画後再リサイズ整合。
//! 2. 中間チャンク `Superseded` 後の後続チャンクにおける `ChangedTiles` 和集合の非欠落検証（背景＆レイヤー）。
//! 3. ロック（自身・祖先）／非表示（自身・祖先）／調整・グループ／下流幾何（背景初回・既存双方・レイヤー）／
//!    拡大縮小済み分離グループ内・途中不正チャンクに対する安全拒否と 0 汚染保証。
//! 4. 背景 `root_paint_node`＋描画済み `LayerKind::Image` に対する `MoveLayer(Root, 0)`・`AddPixelLayer(Root, Some(0))`・
//!    `DuplicateLayer`（0 B 固定素材共有）・`export_psd` 背景 1 枚書き出し＆`psd-kura-dec/1` 往復 1 ビット一致・
//!    展開済み PSD 背景描画・`MergeDown`（背景結合＆レイヤー結合）・`FlattenLayers`・保存・下書き破棄での `unreferenced == 0`。
//! 5. 狭 `MemoryBudget` 下での `Heal`（`PaintStream` / `Paint`）`Limit` 安全拒否と `CancelPreview` / `Undo` による無傷復旧。

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use kura_engine::Limits;
use kura_engine::NoMonitor;
use kura_engine::codec::psd::PsdTreeNode;
use kura_engine::codec::{CodecSet, psd};
use kura_engine::doc::{InputId, NodeId, PortRef};
use kura_engine::geom::{FIXED_SCALE, FixedRect, IPoint};
use kura_engine::ops::mask::shape::{FillRule, ShapeKind};
use kura_engine::paint::{
    BrushShape, FixedPointList, HealMode, PaintAction, PaintColor, RetouchKind, SoftBlendMode,
    SoftBrush, SoftTool,
};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use rusqlite::params;
use serde_json::json;

use super::audio::handles::HandleMode;
use super::*;
use kura_core::edit::{ENGINE_WORK_DIR, EditHandler, EngineFactory, RuntimeConfig};
use kura_core::jobs::{EventSink, JobKind};
use kura_core::library::Library;
use kura_core_test_support::FakeEngineFactory;
use kura_core_test_support::{assert_consistent, assert_done};

const WAIT: Duration = Duration::from_secs(60);

struct BudgetFactory(u64);

impl EngineFactory for BudgetFactory {
    fn runtime_config(&self) -> RuntimeConfig {
        RuntimeConfig {
            budget: Some(self.0),
            ..RuntimeConfig::default()
        }
    }

    fn codecs(&self, _work_dir: &Path) -> CodecSet {
        CodecSet::pinned()
    }
}

struct PaintEnv {
    _dir: tempfile::TempDir,
    lib: Arc<Library>,
    jobs: JobManager,
    engine: Arc<EngineServices>,
}

impl PaintEnv {
    fn new() -> Self {
        Self::with_factory(Arc::new(FakeEngineFactory::default()))
    }

    fn with_budget(budget_bytes: u64) -> Self {
        Self::with_factory(Arc::new(BudgetFactory(budget_bytes)))
    }

    fn with_factory(factory: Arc<dyn EngineFactory>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let engine = Arc::new(EngineServices::new(
            factory,
            lib.layout().staging_dir().join(ENGINE_WORK_DIR),
        ));
        let sink: EventSink = Arc::new(|_| {});
        let jobs = JobManager::new(
            lib.clone(),
            vec![(JobKind::Edit, Arc::new(EditHandler::new(engine.clone())))],
            sink,
        )
        .unwrap();
        jobs.start().unwrap();
        Self {
            _dir: dir,
            lib,
            jobs,
            engine,
        }
    }

    fn env(&self) -> EditorEnv<'_> {
        EditorEnv {
            storage: self.lib.editor_storage(),
            jobs: &self.jobs,
            engine: &self.engine,
        }
    }

    fn open(&self, item_id: i64) -> Opened {
        open(
            &self.env(),
            &OpenRequest {
                item_id,
                viewport: Viewport::whole(),
                from_draft: false,
                flatten_layers: false,
            },
        )
        .unwrap()
    }

    fn step(&self, session: &str, steps: Vec<Step>) -> StepOutcome {
        step(&self.env(), session, steps, &Viewport::whole()).unwrap()
    }

    fn ok_step(&self, session: &str, steps: Vec<Step>) -> StepOutcome {
        let out = self.step(session, steps);
        assert_eq!(
            out.rejected, None,
            "予期せず編集操作が拒否されました: {:?}",
            out.rejected
        );
        out
    }

    fn sample_rgba(&self, session: &str, x: i64, y: i64) -> [u8; 4] {
        sample(&self.env(), session, 0, x, y)
            .unwrap()
            .expect("画素が範囲外です")
            .rgba
    }

    fn render_full_rgba(&self, session: &str, w: i64, h: i64) -> Vec<[u8; 4]> {
        let mut out = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                out.push(self.sample_rgba(session, x, y));
            }
        }
        out
    }

    fn wait_done(&self, job: JobId) {
        assert!(
            self.jobs.wait_idle(WAIT),
            "ジョブ {job} が時間内に終わりませんでした"
        );
        let rec = self.jobs.get(job).unwrap();
        assert_done(&rec);
    }
}

fn encode_png(value: &Value) -> Vec<u8> {
    CodecSet::pinned()
        .encode_bytes(value, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0
}

fn add_item(lib: &Library, ext: &str, mime: &str, bytes: &[u8], w: i64, h: i64) -> i64 {
    let hash = *blake3::hash(bytes).as_bytes();
    let path = lib.layout().content_path(&hash, ext);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    let size = bytes.len() as i64;
    let ext_owned = ext.to_string();
    let mime_owned = mime.to_string();
    lib.db()
        .write(move |tx| {
            kura_core::library::ledger::register(tx, &hash, &ext_owned, size as u64, 1)?;
            tx.execute(
                "INSERT INTO items (hash, ext, kind, mime, size_bytes, width, height, title, original_name, original_path,
                                    source_site, imported_at, updated_at, thumb_state, proxy_state, analysis_state)
                 VALUES (?1, ?2, 'image', ?3, ?4, ?5, ?6, '絵', '絵', '/src/絵', 'local', 1, 1,
                         'ready', 'not_needed', 'ready')",
                params![&hash[..], ext_owned, mime_owned, size, w, h],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
}

fn add_png_item(lib: &Library, bytes: &[u8], w: i64, h: i64) -> i64 {
    add_item(lib, "png", "image/png", bytes, w, h)
}

fn gradient_rgba8_png(w: u32, h: u32) -> Vec<u8> {
    let mut rows = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 255) / w.max(1)) as u8;
            let g = ((y * 255) / h.max(1)) as u8;
            let b = (((x + y) * 127) / (w + h).max(1)) as u8;
            rows.extend_from_slice(&[r, g, b, 255]);
        }
    }
    let px = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &rows).unwrap();
    encode_png(&Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    })))
}

fn solid_rgba8_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut rows = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        rows.extend_from_slice(&rgba);
    }
    let px = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &rows).unwrap();
    encode_png(&Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    })))
}

fn solid_rgb8_png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut rows = Vec::with_capacity((w * h * 3) as usize);
    for _ in 0..(w * h) {
        rows.extend_from_slice(&rgb);
    }
    let px = Raster::from_rows(w, h, PixelFormat::Rgb8, None, &rows).unwrap();
    encode_png(&Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    })))
}

fn fp(x: i64, y: i64) -> IPoint {
    IPoint {
        x: x * FIXED_SCALE + 128,
        y: y * FIXED_SCALE + 128,
    }
}

fn soft_brush_action(pts: &[IPoint], rgba: [u8; 4], size: u16) -> Json {
    serde_json::to_value(PaintAction::SoftStroke {
        tool: SoftTool::Brush,
        color: Some(PaintColor::Rgba(rgba)),
        blend: SoftBlendMode::Normal,
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size,
            hardness: 80,
            spacing: 25,
        },
        flow: 100,
        opacity: 100,
        frame: 0,
        points: FixedPointList(pts.to_vec()),
    })
    .unwrap()
}

fn soft_eraser_action(pts: &[IPoint], size: u16) -> Json {
    serde_json::to_value(PaintAction::SoftStroke {
        tool: SoftTool::Eraser,
        color: None,
        blend: SoftBlendMode::Normal,
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size,
            hardness: 100,
            spacing: 25,
        },
        flow: 100,
        opacity: 100,
        frame: 0,
        points: FixedPointList(pts.to_vec()),
    })
    .unwrap()
}

fn smudge_action(
    pts: &[IPoint],
    size: u16,
    carry_rem: u32,
    skip_first: bool,
    prev_dab: Option<IPoint>,
) -> Json {
    serde_json::to_value(PaintAction::Retouch {
        kind: RetouchKind::Smudge { strength: 65 },
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size,
            hardness: 100,
            spacing: 25,
        },
        points: FixedPointList(pts.to_vec()),
        carry_rem,
        skip_first,
        prev_dab,
        frame: 0,
    })
    .unwrap()
}

fn clone_action(pts: &[IPoint], delta: IPoint, size: u16) -> Json {
    serde_json::to_value(PaintAction::Retouch {
        kind: RetouchKind::Clone {
            delta,
            flow: 100,
            blend: SoftBlendMode::Normal,
        },
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size,
            hardness: 100,
            spacing: 25,
        },
        points: FixedPointList(pts.to_vec()),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
        frame: 0,
    })
    .unwrap()
}

fn shown_image(view: &ViewOutcome) -> &ImageViewInfo {
    match view {
        ViewOutcome::Shown(ViewInfo::Image(info)) => info,
        other => panic!("画像表示が期待されます: {other:?}"),
    }
}

fn layer_tree(out: &StepOutcome) -> &LayerTree {
    shown_image(&out.view)
        .layers
        .as_ref()
        .expect("layers があるはず")
}

fn find_layer(tree: &LayerTree, id: NodeId) -> &LayerSummary {
    tree.layers
        .iter()
        .find(|l| l.id == id)
        .unwrap_or_else(|| panic!("レイヤー {} が見つかりません", id.0))
}

fn head_graph(env: &EditorEnv<'_>, session: &str) -> Graph {
    let ed = editor_of(env, session).unwrap();
    let guard = ed.lock_state();
    guard.as_ref().unwrap().session.head().to_graph()
}

fn head_backbone_len(env: &EditorEnv<'_>, session: &str) -> usize {
    let ed = editor_of(env, session).unwrap();
    let guard = ed.lock_state();
    guard
        .as_ref()
        .unwrap()
        .session
        .head()
        .backbone_chain()
        .unwrap()
        .len()
}

fn current_graph(env: &EditorEnv<'_>, session: &str) -> Graph {
    let ed = editor_of(env, session).unwrap();
    let guard = ed.lock_state();
    guard.as_ref().unwrap().session.current().to_graph()
}

/// 1. 4 ターゲット（平坦メインチェーン・調整＋通過グループ直下の背景・画素レイヤー・画像レイヤー）の
///    `PaintStream` → `CancelPreview`（0 汚染）→ `PaintStream` → `CommitPreview(Step)`（`drawn_nodes == 0` 確定・
///    1 回の Undo/Redo・統合 Undo/Redo・E21 一致）、`root_input` 厳密分離・`root_has_alpha`・画像レイヤー描画後再リサイズ整合。
#[test]
fn e79_1_paint_stream_lifecycle_four_targets_and_e21_parity() {
    let env = PaintEnv::new();
    let bg_rgba_id = add_png_item(&env.lib, &gradient_rgba8_png(64, 64), 64, 64);
    let bg_rgb_id = add_png_item(&env.lib, &solid_rgb8_png(48, 48, [40, 80, 120]), 48, 48);
    let stamp_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(32, 32, [20, 60, 220, 255]),
        32,
        32,
    );

    // ===== (a) 平坦文書（PaintTarget::BackboneTail）=====
    let p_brush = soft_brush_action(&[fp(10, 10), fp(22, 10)], [240, 40, 30, 255], 8);
    // size=8, spacing=25 -> step = 8 * 25 * 256 / 100 = 512 (2.0 px)
    // 点 (10.5, 20.5) -> (14.5, 20.5) -> (18.5, 20.5) の 2 チャンク分割（E21 完全一致）
    let smudge_full = smudge_action(&[fp(10, 20), fp(14, 20), fp(18, 20)], 8, 0, false, None);
    let smudge_c1 = smudge_action(&[fp(10, 20), fp(14, 20)], 8, 0, false, None);
    let smudge_c2 = smudge_action(&[fp(14, 20), fp(18, 20)], 8, 0, true, Some(fp(14, 20)));

    let open_flat = env.open(bg_rgba_id);
    let s_flat = &open_flat.session;
    let init_pixels = env.render_full_rgba(s_flat, 64, 64);

    // ストリーム → CancelPreview で 0 汚染取消
    let st1 = env.ok_step(
        s_flat,
        vec![Step::PaintStream {
            actions: vec![p_brush.clone()],
            target: PaintTarget::BackboneTail,
        }],
    );
    assert!(st1.status.provisional);
    assert!(!st1.status.dirty);
    let st2 = env.ok_step(
        s_flat,
        vec![Step::PaintStream {
            actions: vec![smudge_c1.clone()],
            target: PaintTarget::BackboneTail,
        }],
    );
    assert!(st2.status.provisional);
    let canceled = env.ok_step(s_flat, vec![Step::CancelPreview]);
    assert!(!canceled.status.provisional);
    assert!(!canceled.status.dirty);
    assert!(!canceled.status.can_undo);
    assert!(head_graph(&env.env(), s_flat).nodes.is_empty());
    assert_eq!(env.render_full_rgba(s_flat, 64, 64), init_pixels);

    // 3 チャンクストリーム → CommitPreview(Step) は drawn_nodes == 0（0 ms 確定）＋ 1 回の Undo/Redo
    env.ok_step(
        s_flat,
        vec![Step::PaintStream {
            actions: vec![p_brush.clone()],
            target: PaintTarget::BackboneTail,
        }],
    );
    env.ok_step(
        s_flat,
        vec![Step::PaintStream {
            actions: vec![smudge_c1.clone()],
            target: PaintTarget::BackboneTail,
        }],
    );
    env.ok_step(
        s_flat,
        vec![Step::PaintStream {
            actions: vec![smudge_c2.clone()],
            target: PaintTarget::BackboneTail,
        }],
    );
    let committed = env.ok_step(
        s_flat,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    assert!(!committed.status.provisional);
    assert!(committed.status.dirty);
    assert!(committed.status.can_undo);
    let commit_info = shown_image(&committed.view);
    assert_eq!(
        commit_info.drawn_nodes, 0,
        "CommitPreview 確定は描画済み仮キャッシュを再利用して drawn_nodes == 0 になるべき"
    );
    assert!(
        matches!(&commit_info.changed, ChangedTiles::Tiles(ts) if ts.is_empty()),
        "CommitPreview 確定で余計なタイル再配信が出ないこと: {:?}",
        commit_info.changed
    );
    let streamed_flat_pixels = env.render_full_rgba(s_flat, 64, 64);
    assert_ne!(streamed_flat_pixels, init_pixels);

    // 統合 Undo / Redo 1 操作で戻る・やり直せる
    let u1 = env.ok_step(s_flat, vec![Step::UnifiedUndo]);
    assert!(!u1.status.dirty);
    assert_eq!(env.render_full_rgba(s_flat, 64, 64), init_pixels);
    let r1 = env.ok_step(s_flat, vec![Step::UnifiedRedo]);
    assert!(r1.status.dirty);
    assert_eq!(env.render_full_rgba(s_flat, 64, 64), streamed_flat_pixels);
    close(&env.engine, s_flat);
    discard_draft(&env.env(), bg_rgba_id).unwrap();

    // 単発 Step::Paint（単一ストローク）と 1 ビット完全一致（E21）
    let open_ref = env.open(bg_rgba_id);
    let s_ref = &open_ref.session;
    env.ok_step(
        s_ref,
        vec![Step::Paint {
            actions: vec![p_brush.clone(), smudge_full.clone()],
            target: PaintTarget::BackboneTail,
        }],
    );
    assert_eq!(
        env.render_full_rgba(s_ref, 64, 64),
        streamed_flat_pixels,
        "BackboneTail 3 チャンク PaintStream と単発 Step::Paint が 1 ビット完全一致すること"
    );

    // 平坦文書＋マスク付き調整（メインチェーン末尾に layer.blend）での BackboneTail vs Background の経路分離確認
    let _ = selection_op(
        &env.env(),
        s_ref,
        SelectionOp::Shape {
            kind: ShapeKind::Rect,
            rect: FixedRect {
                x: 0,
                y: 0,
                w: 32 * (FIXED_SCALE as u64),
                h: 32 * (FIXED_SCALE as u64),
            },
            path: Vec::new(),
            fill_rule: FillRule::Nonzero,
            antialias: false,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
        &ImageViewport::whole(),
    )
    .unwrap();
    let adj_res = env.ok_step(
        s_ref,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            at: None,
        }],
    );
    let adj_blend = adj_res.created[0];
    let tail_res = env.ok_step(
        s_ref,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(40, 40)], [0, 255, 0, 255], 4)],
            target: PaintTarget::BackboneTail,
        }],
    );
    let tail_node = tail_res.created[0];
    let g_sep = head_graph(&env.env(), s_ref);
    assert_eq!(
        g_sep.outputs[0].from,
        PortRef::Node { id: tail_node },
        "BackboneTail はマスク付き調整より後ろのメインチェーン末尾へ投入されること"
    );
    assert_ne!(tail_node, adj_blend);
    close(&env.engine, s_ref);
    discard_draft(&env.env(), bg_rgba_id).unwrap();

    // ===== (b) レイヤー背景（PaintTarget::Background、上層に通過グループ＋調整レイヤーで consumers >= 2）=====
    let open_bg = env.open(bg_rgba_id);
    let s_bg = &open_bg.session;
    // Root[0] に通過グループ、その中に調整レイヤー（adjust.exposure +1.0 EV）を配置
    // -> 通過グループのベース入力と子調整レイヤーの入力 0 の双方が背景出力を読む（consumers >= 2）
    let grp_id = env
        .ok_step(
            s_bg,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through: true,
                name: Some("通過群".into()),
            }],
        )
        .created[0];
    let adj_in_grp = env
        .ok_step(
            s_bg,
            vec![Step::AddAdjustmentLayer {
                target: ChainTarget::Group(grp_id),
                at: None,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 1.0 }),
                name: Some("露出".into()),
                attach_selection: false,
            }],
        )
        .created[0];
    let before_bg = env.ok_step(s_bg, Vec::new());
    let before_tree = layer_tree(&before_bg);
    assert_eq!(
        before_tree.root_input,
        PortRef::Input { id: InputId(0) },
        "描画前の root_input は真のルート Input(0)"
    );
    assert_eq!(before_tree.root_paint_node, None);
    assert!(before_tree.root_has_alpha);
    assert_eq!(before_tree.root_format.as_deref(), Some("rgba8"));
    assert_eq!(
        find_layer(before_tree, adj_in_grp).format.as_deref(),
        Some("rgba8")
    );
    let bg_init_pixels = env.render_full_rgba(s_bg, 64, 64);

    // 仮ストリーム → CancelPreview で 0 汚染取消（root_paint_node が None へ戻る）
    let bg_c1 = env.ok_step(
        s_bg,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(
                &[fp(12, 12), fp(20, 12)],
                [100, 30, 20, 255],
                8,
            )],
            target: PaintTarget::Background,
        }],
    );
    assert!(bg_c1.status.provisional);
    let prov_tree = layer_tree(&bg_c1);
    assert_eq!(
        prov_tree.root_input,
        PortRef::Input { id: InputId(0) },
        "root_paint_node 挿入中も root_input は真のルート Input(0) のまま不変"
    );
    let prov_root_paint = prov_tree
        .root_paint_node
        .expect("仮描画中に root_paint_node が立つこと");
    assert!(
        prov_tree.layers.iter().all(|l| l.id != prov_root_paint),
        "root_paint_node は独立レイヤー行として出現しないこと"
    );
    let bg_cancel = env.ok_step(s_bg, vec![Step::CancelPreview]);
    assert!(!bg_cancel.status.provisional);
    assert_eq!(layer_tree(&bg_cancel).root_paint_node, None);
    assert_eq!(env.render_full_rgba(s_bg, 64, 64), bg_init_pixels);

    // 2 チャンクストリーム → CommitPreview(Step)（drawn_nodes == 0、consumers[P] >= 2 維持、調整越しの効果確認）
    let bg_stroke1 = soft_brush_action(&[fp(12, 12), fp(20, 12)], [100, 30, 20, 255], 8);
    let bg_stroke2 = smudge_action(&[fp(20, 12), fp(26, 12)], 8, 0, false, None);
    env.ok_step(
        s_bg,
        vec![Step::PaintStream {
            actions: vec![bg_stroke1.clone()],
            target: PaintTarget::Background,
        }],
    );
    env.ok_step(
        s_bg,
        vec![Step::PaintStream {
            actions: vec![bg_stroke2.clone()],
            target: PaintTarget::Background,
        }],
    );
    let bg_commit = env.ok_step(
        s_bg,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    assert_eq!(shown_image(&bg_commit.view).drawn_nodes, 0);
    let committed_tree = layer_tree(&bg_commit);
    assert_eq!(committed_tree.root_input, PortRef::Input { id: InputId(0) });
    let root_p = committed_tree
        .root_paint_node
        .expect("確定後も root_paint_node を吸収して保持すること");
    assert!(committed_tree.layers.iter().all(|l| l.id != root_p));
    assert_eq!(committed_tree.layers.len(), 2, "通過群＋子調整の 2 行のみ");
    assert_eq!(find_layer(committed_tree, adj_in_grp).parent, Some(grp_id));

    // グラフ内で root_paint_node が通過群＋子調整から複数参照（consumers >= 2）されていることを直接確認
    let g_bg = head_graph(&env.env(), s_bg);
    let p_consumers = g_bg
        .nodes
        .iter()
        .flat_map(|n| n.inputs.iter())
        .filter(|&&p| p == PortRef::Node { id: root_p })
        .count();
    assert!(
        p_consumers >= 2,
        "通過グループ＋調整レイヤー直下の root_paint_node は consumers >= 2 になること: {p_consumers}"
    );
    // 背景に描いた暗赤 [100, 30, 20] が上層の +1.0 EV 露出調整を通って明るくなっていること
    let brightened = env.sample_rgba(s_bg, 12, 12);
    assert!(
        brightened[0] > 125 && brightened[0] > brightened[1] && brightened[0] > brightened[2],
        "背景描画が上層の調整レイヤーを通って合成されていること: {brightened:?}"
    );

    // 1 回の Undo で root_paint_node 挿入前の状態へ完全復帰・Redo で再適用
    let bg_undo = env.ok_step(s_bg, vec![Step::Undo]);
    assert_eq!(layer_tree(&bg_undo).root_paint_node, None);
    assert_eq!(env.render_full_rgba(s_bg, 64, 64), bg_init_pixels);
    let bg_redo = env.ok_step(s_bg, vec![Step::Redo]);
    assert_eq!(layer_tree(&bg_redo).root_paint_node, Some(root_p));
    assert_eq!(env.sample_rgba(s_bg, 12, 12), brightened);
    close(&env.engine, s_bg);
    discard_draft(&env.env(), bg_rgba_id).unwrap();

    // 不透明 RGB8 背景：root_has_alpha == false、柔らかいブラシは通るが柔らかい消しゴムは拒否
    let open_rgb = env.open(bg_rgb_id);
    let s_rgb = &open_rgb.session;
    let rgb_v = env.ok_step(s_rgb, Vec::new());
    assert!(!layer_tree(&rgb_v).root_has_alpha);
    assert_eq!(layer_tree(&rgb_v).root_format.as_deref(), Some("rgb8"));
    env.ok_step(
        s_rgb,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(10, 10)], [255, 0, 0, 255], 6)],
            target: PaintTarget::Background,
        }],
    );
    assert_eq!(env.sample_rgba(s_rgb, 10, 10), [255, 0, 0, 255]);
    let erase_rgb = env.step(
        s_rgb,
        vec![Step::Paint {
            actions: vec![soft_eraser_action(&[fp(10, 10)], 6)],
            target: PaintTarget::Background,
        }],
    );
    assert!(
        erase_rgb.rejected.is_some(),
        "不透明 RGB8 背景への柔らかい消しゴムは拒否されること"
    );
    close(&env.engine, s_rgb);
    discard_draft(&env.env(), bg_rgb_id).unwrap();

    // ===== (c) オフセット付き画素レイヤー（PaintTarget::Layer(px)）のストリーム =====
    let open_px = env.open(bg_rgba_id);
    let s_px = &open_px.session;
    let px_id = env
        .ok_step(
            s_px,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("画素".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s_px,
        vec![Step::SetLayerTransform {
            layer: px_id,
            offset: Some(IPoint { x: 8, y: 6 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let px_init = env.render_full_rgba(s_px, 64, 64);
    let red_dot = soft_brush_action(&[fp(16, 14)], [230, 20, 20, 255], 6);
    let clone_delta = IPoint {
        x: -10 * FIXED_SCALE,
        y: -4 * FIXED_SCALE,
    };
    let clone_act = clone_action(&[fp(26, 18)], clone_delta, 6);

    // ストリーム → CancelPreview 0 汚染
    env.ok_step(
        s_px,
        vec![Step::PaintStream {
            actions: vec![red_dot.clone()],
            target: PaintTarget::Layer(px_id),
        }],
    );
    env.ok_step(s_px, vec![Step::CancelPreview]);
    assert_eq!(env.render_full_rgba(s_px, 64, 64), px_init);

    // 2 チャンクストリーム → CommitPreview(Step)（drawn_nodes == 0、delta 非シフト、1 回の Undo）
    env.ok_step(
        s_px,
        vec![Step::PaintStream {
            actions: vec![red_dot.clone()],
            target: PaintTarget::Layer(px_id),
        }],
    );
    env.ok_step(
        s_px,
        vec![Step::PaintStream {
            actions: vec![clone_act.clone()],
            target: PaintTarget::Layer(px_id),
        }],
    );
    let px_commit = env.ok_step(
        s_px,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    assert_eq!(shown_image(&px_commit.view).drawn_nodes, 0);
    assert_eq!(env.sample_rgba(s_px, 16, 14), [230, 20, 20, 255]);
    assert_eq!(
        env.sample_rgba(s_px, 26, 18),
        [230, 20, 20, 255],
        "オフセット付き画素レイヤーでも delta 非シフトでソース (16,14) が (26,18) へ複製されること"
    );
    let px_streamed = env.render_full_rgba(s_px, 64, 64);
    env.ok_step(s_px, vec![Step::Undo]);
    assert_eq!(env.render_full_rgba(s_px, 64, 64), px_init);
    env.ok_step(s_px, vec![Step::Redo]);
    assert_eq!(env.render_full_rgba(s_px, 64, 64), px_streamed);
    close(&env.engine, s_px);
    discard_draft(&env.env(), bg_rgba_id).unwrap();

    // ===== (d) オフセット＋リサイズ付き画像レイヤー（PaintTarget::Layer(img)）の非破壊描画＋再リサイズ =====
    let open_img = env.open(bg_rgba_id);
    let s_img = &open_img.session;
    let img_id = env
        .ok_step(
            s_img,
            vec![Step::AddImageLayer {
                item_id: stamp_id,
                target: ChainTarget::Root,
                at: None,
                name: Some("写真素材".into()),
                offset: Some(IPoint { x: 10, y: 12 }),
            }],
        )
        .created[0];
    let rz1_out = env.ok_step(
        s_img,
        vec![Step::SetLayerTransform {
            layer: img_id,
            offset: Some(IPoint { x: 10, y: 12 }),
            delta: None,
            resize: Some(LayerResizeSpec {
                width: 40,
                height: 40,
                interpolation: LayerInterpolation::Nearest,
            }),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let l_before = find_layer(layer_tree(&rz1_out), img_id);
    assert_eq!(l_before.format.as_deref(), Some("rgba8"));
    let rz1_id = l_before.resize_node.expect("rz1 があるはず");
    let fixed_in = l_before.fixed_input.expect("fixed_input があるはず");
    assert_eq!(l_before.paint_node, None);
    let img_init = env.render_full_rgba(s_img, 64, 64);

    // ストリーム → CancelPreview 0 汚染
    env.ok_step(
        s_img,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(20, 22)], [250, 220, 0, 255], 6)],
            target: PaintTarget::Layer(img_id),
        }],
    );
    let img_cancel = env.ok_step(s_img, vec![Step::CancelPreview]);
    assert_eq!(find_layer(layer_tree(&img_cancel), img_id).paint_node, None);
    assert_eq!(env.render_full_rgba(s_img, 64, 64), img_init);

    // 2 チャンクストリーム（黄点＋コピースタンプ）→ CommitPreview(Step)
    env.ok_step(
        s_img,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(20, 22)], [250, 220, 0, 255], 6)],
            target: PaintTarget::Layer(img_id),
        }],
    );
    env.ok_step(
        s_img,
        vec![Step::PaintStream {
            actions: vec![clone_action(
                &[fp(32, 22)],
                IPoint {
                    x: -12 * FIXED_SCALE,
                    y: 0,
                },
                6,
            )],
            target: PaintTarget::Layer(img_id),
        }],
    );
    let img_commit = env.ok_step(
        s_img,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    assert_eq!(shown_image(&img_commit.view).drawn_nodes, 0);
    let l_after = find_layer(layer_tree(&img_commit), img_id);
    assert_eq!(l_after.kind, LayerKind::Image);
    assert_eq!(l_after.fixed_input, Some(fixed_in));
    let p1_id = l_after
        .paint_node
        .expect("画像レイヤーのブランチ末尾に paint_node が立つこと");
    let g_img = head_graph(&env.env(), s_img);
    let p1_node = g_img.nodes.iter().find(|n| n.id == p1_id).unwrap();
    assert_eq!(
        p1_node.inputs,
        vec![PortRef::Node { id: rz1_id }],
        "paint.actions は image.resize の下流に接続されること"
    );
    assert_eq!(env.sample_rgba(s_img, 20, 22), [250, 220, 0, 255]);
    assert_eq!(env.sample_rgba(s_img, 32, 22), [250, 220, 0, 255]);

    // 画像レイヤー描画後の再リサイズ（40×40 → 20×20）：p1_id 下流に新規 image.resize(rz2) が追加されること
    let rz2_out = env.ok_step(
        s_img,
        vec![Step::SetLayerTransform {
            layer: img_id,
            offset: Some(IPoint { x: 10, y: 12 }),
            delta: None,
            resize: Some(LayerResizeSpec {
                width: 20,
                height: 20,
                interpolation: LayerInterpolation::Nearest,
            }),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let l_rz2 = find_layer(layer_tree(&rz2_out), img_id);
    let rz2_id = l_rz2
        .resize_node
        .expect("描画後再リサイズで新規 resize_node が立つこと");
    assert_ne!(rz2_id, rz1_id);
    assert_eq!(l_rz2.paint_node, None);
    let g_rz2 = head_graph(&env.env(), s_img);
    let rz2_node = g_rz2.nodes.iter().find(|n| n.id == rz2_id).unwrap();
    assert_eq!(
        rz2_node.inputs,
        vec![PortRef::Node { id: p1_id }],
        "新規 image.resize は既存 paint.actions の下流へ投入されること"
    );
    // ローカル (10, 10) @ 40×40 → (5, 5) @ 20×20 → キャンバス (15, 17) に黄が縮小移動していること
    assert_eq!(env.sample_rgba(s_img, 15, 17), [250, 220, 0, 255]);

    // 再リサイズ後にさらに描画すると rz2 の下流へ新規 paint.actions(p2) が追加されること
    let p2_out = env.ok_step(
        s_img,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(18, 20)], [0, 240, 80, 255], 4)],
            target: PaintTarget::Layer(img_id),
        }],
    );
    let p2_id = find_layer(layer_tree(&p2_out), img_id)
        .paint_node
        .expect("rz2 下流に p2 が立つこと");
    assert_ne!(p2_id, p1_id);
    let g_p2 = head_graph(&env.env(), s_img);
    assert_eq!(
        g_p2.nodes.iter().find(|n| n.id == p2_id).unwrap().inputs,
        vec![PortRef::Node { id: rz2_id }]
    );
    assert_eq!(env.sample_rgba(s_img, 18, 20), [0, 240, 80, 255]);

    close(&env.engine, s_img);
    discard_draft(&env.env(), bg_rgba_id).unwrap();
    assert_consistent(&env.lib);
}

/// 2. 中間チャンクが `Superseded` になっても `st.view` が未更新のため、後続チャンクの `ChangedTiles` が
///    両チャンクの変更タイル和集合を 1 タイルも欠落せずに返すこと（背景・画素レイヤー双方）。
#[test]
fn e79_2_superseded_intermediate_chunk_preserves_union_of_changed_tiles() {
    let env = PaintEnv::new();
    // 768×256（横 3 タイル：(0,0), (1,0), (2,0)）
    let wide_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(768, 256, [30, 40, 50, 255]),
        768,
        256,
    );
    let opened = env.open(wide_id);
    let s = &opened.session;
    let editor = editor_of(&env.env(), s).unwrap();

    // (a) Background：チャンク 1（タイル (0,0)）が Superseded → チャンク 2（タイル (2,0)）完了時に {(0,0), (2,0)} 和集合
    {
        let stale = editor.latest.issue(editor.cancel.clone());
        let newer = editor.latest.issue(editor.cancel.clone());
        editor.latest.supersede(newer.generation());
        let mut guard = editor.lock_state();
        let st = guard.as_mut().unwrap();
        let prev_view_rev = st.view_rev;

        let (_, rej1) = editor
            .apply_steps(
                &env.env(),
                st,
                vec![Step::PaintStream {
                    actions: vec![soft_brush_action(&[fp(32, 32)], [255, 0, 0, 255], 12)],
                    target: PaintTarget::Background,
                }],
                &ImageViewport::whole(),
            )
            .unwrap();
        assert_eq!(rej1, None);
        let r1 = editor.render(st, &Viewport::whole(), &stale).unwrap();
        assert_eq!(r1, ViewOutcome::Superseded);
        assert_eq!(
            st.view_rev, prev_view_rev,
            "Superseded 時は公開済み st.view を進めないこと"
        );

        let (_, rej2) = editor
            .apply_steps(
                &env.env(),
                st,
                vec![Step::PaintStream {
                    actions: vec![soft_brush_action(&[fp(600, 32)], [0, 255, 0, 255], 12)],
                    target: PaintTarget::Background,
                }],
                &ImageViewport::whole(),
            )
            .unwrap();
        assert_eq!(rej2, None);
        let r2 = editor.render(st, &Viewport::whole(), &newer).unwrap();
        let info = shown_image(&r2);
        let ChangedTiles::Tiles(frames) = &info.changed else {
            panic!("タイル差分が返るはず: {:?}", info.changed);
        };
        let frame0 = frames
            .iter()
            .find(|(f, _)| *f == 0)
            .map(|(_, ts)| ts.as_slice())
            .unwrap_or(&[]);
        assert!(
            frame0.contains(&[0, 0]) && frame0.contains(&[2, 0]),
            "Superseded チャンク 1 の [0,0] とチャンク 2 の [2,0] が両方含まれること: {frame0:?}"
        );
        assert!(
            !frame0.contains(&[1, 0]),
            "無変更の中央タイル [1,0] は含まれないこと: {frame0:?}"
        );
    }
    assert_eq!(env.sample_rgba(s, 32, 32), [255, 0, 0, 255]);
    assert_eq!(env.sample_rgba(s, 600, 32), [0, 255, 0, 255]);
    env.ok_step(
        s,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );

    // (b) 画素レイヤーでも同じく Superseded 越しに和集合が欠落しないこと
    let px_id = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("横長画素".into()),
            }],
        )
        .created[0];
    {
        let stale = editor.latest.issue(editor.cancel.clone());
        let newer = editor.latest.issue(editor.cancel.clone());
        editor.latest.supersede(newer.generation());
        let mut guard = editor.lock_state();
        let st = guard.as_mut().unwrap();

        editor
            .apply_steps(
                &env.env(),
                st,
                vec![Step::PaintStream {
                    actions: vec![soft_brush_action(&[fp(64, 128)], [0, 0, 255, 255], 12)],
                    target: PaintTarget::Layer(px_id),
                }],
                &ImageViewport::whole(),
            )
            .unwrap();
        assert_eq!(
            editor.render(st, &Viewport::whole(), &stale).unwrap(),
            ViewOutcome::Superseded
        );

        editor
            .apply_steps(
                &env.env(),
                st,
                vec![Step::PaintStream {
                    actions: vec![soft_brush_action(&[fp(640, 128)], [255, 255, 0, 255], 12)],
                    target: PaintTarget::Layer(px_id),
                }],
                &ImageViewport::whole(),
            )
            .unwrap();
        let r2 = editor.render(st, &Viewport::whole(), &newer).unwrap();
        let info = shown_image(&r2);
        let ChangedTiles::Tiles(frames) = &info.changed else {
            panic!("タイル差分が返るはず: {:?}", info.changed);
        };
        let frame0 = frames
            .iter()
            .find(|(f, _)| *f == 0)
            .map(|(_, ts)| ts.as_slice())
            .unwrap_or(&[]);
        assert!(
            frame0.contains(&[0, 0]) && frame0.contains(&[2, 0]),
            "レイヤー描画でも Superseded 越しに [0,0] と [2,0] が欠落しないこと: {frame0:?}"
        );
        assert!(!frame0.contains(&[1, 0]));
    }
    assert_eq!(env.sample_rgba(s, 64, 128), [0, 0, 255, 255]);
    assert_eq!(env.sample_rgba(s, 640, 128), [255, 255, 0, 255]);

    close(&env.engine, s);
    discard_draft(&env.env(), wide_id).unwrap();
    assert_consistent(&env.lib);
}

/// 3. ロック／祖先ロック／非表示／祖先非表示／調整・グループ／下流幾何（背景初回・既存・レイヤー）／
///    拡大縮小済み分離グループ内／途中不正チャンクの安全拒否と 0 汚染保証。
#[test]
fn e79_3_paint_rejections_locked_hidden_kind_geometry_and_resized_group() {
    let env = PaintEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 64, [20, 20, 20, 255]),
        64,
        64,
    );
    let img_item = add_png_item(
        &env.lib,
        &solid_rgba8_png(32, 32, [0, 100, 200, 255]),
        32,
        32,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;

    let iso_grp = env
        .ok_step(
            s,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through: false,
                name: Some("分離群".into()),
            }],
        )
        .created[0];
    let child_img = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: img_item,
                target: ChainTarget::Group(iso_grp),
                at: None,
                name: Some("子画像".into()),
                offset: None,
            }],
        )
        .created[0];
    let pt_grp = env
        .ok_step(
            s,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through: true,
                name: Some("通過群".into()),
            }],
        )
        .created[0];
    let adj_id = env
        .ok_step(
            s,
            vec![Step::AddAdjustmentLayer {
                target: ChainTarget::Root,
                at: None,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.2 }),
                name: Some("調整".into()),
                attach_selection: false,
            }],
        )
        .created[0];

    let dot = soft_brush_action(&[fp(12, 12)], [255, 0, 0, 255], 4);

    // 調整・分離グループ・通過グループは Paint / PaintStream 双方拒否
    for non_paintable in [adj_id, iso_grp, pt_grp] {
        for step_req in [
            Step::Paint {
                actions: vec![dot.clone()],
                target: PaintTarget::Layer(non_paintable),
            },
            Step::PaintStream {
                actions: vec![dot.clone()],
                target: PaintTarget::Layer(non_paintable),
            },
        ] {
            let r = env.step(s, vec![step_req]);
            assert!(
                r.rejected.is_some(),
                "非描画レイヤー {} が拒否されること",
                non_paintable.0
            );
        }
    }

    // 自身のロック・非表示
    env.ok_step(
        s,
        vec![Step::SetLayerMeta {
            layer: child_img,
            name: None,
            locked: Some(true),
        }],
    );
    assert!(
        env.step(
            s,
            vec![Step::PaintStream {
                actions: vec![dot.clone()],
                target: PaintTarget::Layer(child_img),
            }]
        )
        .rejected
        .is_some()
    );
    env.ok_step(
        s,
        vec![Step::SetLayerMeta {
            layer: child_img,
            name: None,
            locked: Some(false),
        }],
    );
    env.ok_step(
        s,
        vec![Step::SetLayerVisible {
            layer: child_img,
            visible: false,
        }],
    );
    assert!(
        env.step(
            s,
            vec![Step::Paint {
                actions: vec![dot.clone()],
                target: PaintTarget::Layer(child_img),
            }]
        )
        .rejected
        .is_some()
    );
    env.ok_step(
        s,
        vec![Step::SetLayerVisible {
            layer: child_img,
            visible: true,
        }],
    );

    // 祖先グループのロック・非表示
    env.ok_step(
        s,
        vec![Step::SetLayerMeta {
            layer: iso_grp,
            name: None,
            locked: Some(true),
        }],
    );
    assert!(
        env.step(
            s,
            vec![Step::Paint {
                actions: vec![dot.clone()],
                target: PaintTarget::Layer(child_img),
            }]
        )
        .rejected
        .is_some()
    );
    env.ok_step(
        s,
        vec![Step::SetLayerMeta {
            layer: iso_grp,
            name: None,
            locked: Some(false),
        }],
    );
    env.ok_step(
        s,
        vec![Step::SetLayerVisible {
            layer: iso_grp,
            visible: false,
        }],
    );
    assert!(
        env.step(
            s,
            vec![Step::PaintStream {
                actions: vec![dot.clone()],
                target: PaintTarget::Layer(child_img),
            }]
        )
        .rejected
        .is_some()
    );
    env.ok_step(
        s,
        vec![Step::SetLayerVisible {
            layer: iso_grp,
            visible: true,
        }],
    );

    // 祖先分離グループを拡大縮小すると内側子への描画は拒否される
    env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: iso_grp,
            offset: None,
            delta: None,
            resize: Some(LayerResizeSpec {
                width: 48,
                height: 48,
                interpolation: LayerInterpolation::Nearest,
            }),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert!(
        env.step(
            s,
            vec![Step::Paint {
                actions: vec![dot.clone()],
                target: PaintTarget::Layer(child_img),
            }]
        )
        .rejected
        .is_some()
    );
    env.ok_step(s, vec![Step::Undo]);

    // 途中チャンク不正（Heal で skip_first: true）はチャンク 1 の仮状態を壊さず拒否され、CancelPreview で完全復帰
    env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![dot.clone()],
            target: PaintTarget::Layer(child_img),
        }],
    );
    let rev_after_c1 = current_graph(&env.env(), s);
    let bad_heal = serde_json::to_value(PaintAction::Retouch {
        kind: RetouchKind::Heal {
            mode: HealMode::Spot,
        },
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size: 8,
            hardness: 100,
            spacing: 25,
        },
        points: FixedPointList(vec![fp(16, 16)]),
        carry_rem: 0,
        skip_first: true,
        prev_dab: None,
        frame: 0,
    })
    .unwrap();
    let bad_res = env.step(
        s,
        vec![Step::PaintStream {
            actions: vec![bad_heal],
            target: PaintTarget::Layer(child_img),
        }],
    );
    assert!(bad_res.rejected.is_some());
    assert!(bad_res.status.provisional);
    assert_eq!(current_graph(&env.env(), s), rev_after_c1);
    env.ok_step(s, vec![Step::CancelPreview]);

    // 下流幾何（image.crop）：root_paint_node 未作成時・既存時の双方で Background / Layer とも拒否
    let spine_len1 = head_backbone_len(&env.env(), s);
    let crop_node = env
        .ok_step(
            s,
            vec![Step::Commit {
                edit: Edit::AddNode {
                    at: spine_len1,
                    op: "image.crop".into(),
                    v: 1,
                    params: json!({ "rect": { "x": 0, "y": 0, "w": 32, "h": 32 } }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            }],
        )
        .created[0];
    assert!(
        env.step(
            s,
            vec![Step::Paint {
                actions: vec![dot.clone()],
                target: PaintTarget::Background,
            }]
        )
        .rejected
        .is_some(),
        "下流 image.crop ありでは初回 Background 描画も拒否"
    );
    assert!(
        env.step(
            s,
            vec![Step::Paint {
                actions: vec![dot.clone()],
                target: PaintTarget::Layer(child_img),
            }]
        )
        .rejected
        .is_some(),
        "下流 image.crop ありでは Layer 描画も拒否"
    );
    // crop を外して背景へ描画したあと、再度 crop を追加すると既存 root_paint_node への追記も拒否されること
    env.ok_step(
        s,
        vec![Step::Commit {
            edit: Edit::RemoveNode { node: crop_node },
            mode: CommitMode::Step,
        }],
    );
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![dot.clone()],
            target: PaintTarget::Background,
        }],
    );
    let spine_len2 = head_backbone_len(&env.env(), s);
    env.ok_step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: spine_len2,
                op: "image.crop".into(),
                v: 1,
                params: json!({ "rect": { "x": 0, "y": 0, "w": 32, "h": 32 } }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(
        env.step(
            s,
            vec![Step::PaintStream {
                actions: vec![dot],
                target: PaintTarget::Background,
            }]
        )
        .rejected
        .is_some(),
        "下流 image.crop ありでは既存 root_paint_node への追記も拒否"
    );

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 4. 背景 `root_paint_node`＋描画済み `LayerKind::Image` に対する後続レイヤー操作
///    （`MoveLayer(Root, 0)`・`AddPixelLayer(Root, Some(0))`・`DuplicateLayer`・
///    `export_psd` 背景 1 枚書き出し＆往復 1 ビット一致・展開済み PSD 背景描画・
///    `MergeDown`・`FlattenLayers`・保存・下書き破棄の `unreferenced == 0`）。
#[test]
fn e79_4_root_paint_node_and_image_paint_post_ops_psd_roundtrip_and_strict_gc() {
    let env = PaintEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(48, 48, [30, 50, 70, 255]),
        48,
        48,
    );
    let img_item = add_png_item(
        &env.lib,
        &solid_rgba8_png(24, 24, [0, 120, 220, 255]),
        24,
        24,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;

    // 背景に描画（root_paint_node 作成）
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![soft_brush_action(
                &[fp(6, 6), fp(12, 6)],
                [240, 40, 40, 255],
                6,
            )],
            target: PaintTarget::Background,
        }],
    );
    let root_p = layer_tree(&env.ok_step(s, Vec::new()))
        .root_paint_node
        .expect("root_paint_node があるはず");

    // 画像レイヤーを追加・オフセット・描画
    let img_l = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: img_item,
                target: ChainTarget::Root,
                at: None,
                name: Some("加筆画像".into()),
                offset: Some(IPoint { x: 16, y: 16 }),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(24, 24)], [255, 220, 0, 255], 6)],
            target: PaintTarget::Layer(img_l),
        }],
    );

    // 画素レイヤーを追加して Root index 0 へ移動・さらに Root index 0 へ新規画素レイヤー追加
    // → どちらも root_paint_node より下流に留まること
    let px_top = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("移動画素".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(38, 10)], [40, 230, 60, 255], 6)],
            target: PaintTarget::Layer(px_top),
        }],
    );
    let after_move = env.ok_step(
        s,
        vec![Step::MoveLayer {
            layer: px_top,
            target: ChainTarget::Root,
            at: 0,
        }],
    );
    assert_eq!(layer_tree(&after_move).root_paint_node, Some(root_p));
    let g_moved = head_graph(&env.env(), s);
    let px_node = g_moved.nodes.iter().find(|n| n.id == px_top).unwrap();
    assert_eq!(
        px_node.inputs[0],
        PortRef::Node { id: root_p },
        "MoveLayer(Root, 0) は root_paint_node の下流に収まること"
    );

    let px_at0 = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: Some(0),
                name: Some("先頭追加".into()),
            }],
        )
        .created[0];
    let g_at0 = head_graph(&env.env(), s);
    assert_eq!(
        g_at0.nodes.iter().find(|n| n.id == px_at0).unwrap().inputs[0],
        PortRef::Node { id: root_p },
        "AddPixelLayer(Root, Some(0)) も root_paint_node の下流に収まること"
    );

    // 描画済み画像レイヤーの複製：固定素材 InputId を 0 B 共有し、複製側にも独立 paint_node を持つ
    let dup_out = env.ok_step(s, vec![Step::DuplicateLayer { layer: img_l }]);
    let dup_img = dup_out.created[0];
    let dup_tree = layer_tree(&dup_out);
    let orig_sum = find_layer(dup_tree, img_l);
    let dup_sum = find_layer(dup_tree, dup_img);
    assert_eq!(dup_sum.kind, LayerKind::Image);
    assert_eq!(
        dup_sum.fixed_input, orig_sum.fixed_input,
        "複製された描画済み画像レイヤーは固定素材を 0 B 共有すること"
    );
    assert!(dup_sum.paint_node.is_some());
    assert_ne!(dup_sum.paint_node, orig_sum.paint_node);
    // 複製を少しずらして可視確認
    env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: dup_img,
            offset: Some(IPoint { x: 20, y: 20 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );

    // ===== export_psd 背景 1 枚書き出し＆psd-kura-dec/1 往復 1 ビット一致 =====
    let ref_pixels = env.render_full_rgba(s, 48, 48);
    let out_psd = env._dir.path().join("m23_root_and_img_paint.psd");
    let exported = export_psd(&env.env(), s, &out_psd).unwrap();
    // 背景 1 枚 + レイヤー 4 枚（px_at0, px_top, img_l, dup_img）= 5 枚（root_paint_node の二重出力なし）
    assert_eq!(
        exported.layer_count, 5,
        "背景は 1 枚だけ出力され root_paint_node が二重化しないこと"
    );
    let psd_bytes = std::fs::read(&out_psd).unwrap();
    let inspected = psd::inspect_layers(&mut Cursor::new(&psd_bytes), &Limits::default())
        .unwrap()
        .expect("PSD レイヤー構造を読めること");
    assert!(inspected.warnings.is_empty(), "{:?}", inspected.warnings);
    assert_eq!(inspected.nodes.len(), 5);
    assert!(
        matches!(&inspected.nodes[0], PsdTreeNode::Layer(l) if l.name == "背景"),
        "先頭レイヤーが背景 1 枚であること: {:?}",
        inspected.nodes[0]
    );

    // 書き出した PSD をライブラリへ取り込んで展開し、元と 1 ビット完全一致＋展開済み PSD での背景描画も検証
    let re_psd_id = add_item(
        &env.lib,
        "psd",
        "image/vnd.adobe.photoshop",
        &psd_bytes,
        48,
        48,
    );

    // ===== MergeDown（Root[0] を描画済み背景へ結合＋dup_img を img_l へ結合）＋ FlattenLayers ＋ 保存＆GC =====
    // まず px_at0（Root[0]）を描画済み背景（root_paint_node 込み）へ結合
    let after_merge_bg = env.ok_step(s, vec![Step::MergeDown { layer: px_at0 }]);
    assert_eq!(
        layer_tree(&after_merge_bg).root_paint_node,
        None,
        "背景へ結合すると root_paint_node は一時固定 PNG 背景へ焼き込まれること"
    );
    assert_eq!(
        env.render_full_rgba(s, 48, 48),
        ref_pixels,
        "背景結合前後で 1 ビット完全一致すること"
    );

    // dup_img を直下の描画済み img_l へ結合
    env.ok_step(s, vec![Step::MergeDown { layer: dup_img }]);
    assert_eq!(
        env.render_full_rgba(s, 48, 48),
        ref_pixels,
        "描画済み画像レイヤー同士の結合前後で 1 ビット完全一致すること"
    );

    // FlattenLayers → Undo → Redo → Overwrite 保存 → クローズ → unreferenced == 0
    env.ok_step(s, vec![Step::FlattenLayers]);
    assert_eq!(env.render_full_rgba(s, 48, 48), ref_pixels);
    env.ok_step(s, vec![Step::Undo]);
    assert_eq!(env.render_full_rgba(s, 48, 48), ref_pixels);
    env.ok_step(s, vec![Step::Redo]);
    let saved = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    env.wait_done(saved.job);
    env.ok_step(s, Vec::new());
    close(&env.engine, s);
    assert_consistent(&env.lib);

    // 展開済み PSD（root_input = Node(canvas_blank)）で 1 ビット一致＆PaintTarget::Background 動作確認
    let re_open = env.open(re_psd_id);
    let s_re = &re_open.session;
    assert!(re_open.layers_unfolded);
    assert_eq!(
        env.render_full_rgba(s_re, 48, 48),
        ref_pixels,
        "書き出した PSD を展開して描いた結果が元と 1 ビット完全一致すること"
    );
    let re_tree0 = layer_tree(&env.ok_step(s_re, Vec::new())).clone();
    assert!(
        matches!(re_tree0.root_input, PortRef::Node { .. }),
        "展開済み PSD の root_input は 0 入力 canvas_blank ノード"
    );
    assert!(re_tree0.root_has_alpha);
    let bg_on_psd = env.ok_step(
        s_re,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(4, 42)], [200, 0, 200, 255], 4)],
            target: PaintTarget::Background,
        }],
    );
    let re_tree1 = layer_tree(&bg_on_psd);
    assert_eq!(
        re_tree1.root_input, re_tree0.root_input,
        "展開済み PSD へ背景描画しても root_input（canvas_blank）は不変"
    );
    assert!(re_tree1.root_paint_node.is_some());
    close(&env.engine, s_re);
    discard_draft(&env.env(), re_psd_id).unwrap();
    assert_consistent(&env.lib);
}

/// 5. 狭 `MemoryBudget`（16 MiB）下で大きい修復ブラシ（`work_bytes ≈ 26 MiB > 16 MiB`）を
///    `PaintStream` / `Paint` で送ったとき、パニックせず `ViewOutcome::Failed(TooLarge | Busy)` で
///    安全拒否され、`CancelPreview` / `Undo` 後に正常編集へ復旧できること。
#[test]
fn e79_5_tight_memory_budget_limit_refusal_without_session_corruption() {
    let env = PaintEnv::with_budget(16 << 20);
    // 1024×1024 RGBA8（約 4 MiB）：開く＆通常小ブラシは 16 MiB 内に収まる
    let big_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(1024, 1024, [80, 100, 120, 255]),
        1024,
        1024,
    );
    let opened = env.open(big_id);
    let s = &opened.session;
    shown_image(&opened.outcome.view);

    // 640×640 付近の bbox を作る Heal（MAX_HEAL_BBOX_AREA = 1_048_576 以内だが work_bytes = bbox_area * 64 ≈ 26 MiB > 16 MiB）
    let big_heal = serde_json::to_value(PaintAction::Retouch {
        kind: RetouchKind::Heal {
            mode: HealMode::Source {
                delta: IPoint {
                    x: -16 * FIXED_SCALE,
                    y: 0,
                },
            },
        },
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size: 64,
            hardness: 100,
            spacing: 25,
        },
        points: FixedPointList(vec![fp(100, 100), fp(700, 700)]),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
        frame: 0,
    })
    .unwrap();

    // (a) PaintStream 経路で狭予算拒否 → CancelPreview で無傷復旧
    let stream_fail = env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![big_heal.clone()],
            target: PaintTarget::Background,
        }],
    );
    match &stream_fail.view {
        ViewOutcome::Failed(p) => assert!(
            matches!(p.code, ProblemCode::TooLarge | ProblemCode::Busy),
            "狭予算では TooLarge または Busy が返ること: {p:?}"
        ),
        other => panic!("狭予算の巨大修復ブラシが通ってしまいました: {other:?}"),
    }
    let recovered = env.ok_step(s, vec![Step::CancelPreview]);
    assert!(!recovered.status.provisional);
    shown_image(&recovered.view);

    // (b) 単発 Paint 経路でも同じく狭予算拒否 → Undo で無傷復旧し、その後の通常描画が正常に動く
    let commit_fail = env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![big_heal],
            target: PaintTarget::Background,
        }],
    );
    match &commit_fail.view {
        ViewOutcome::Failed(p) => assert!(
            matches!(p.code, ProblemCode::TooLarge | ProblemCode::Busy),
            "狭予算では TooLarge または Busy が返ること: {p:?}"
        ),
        other => panic!("狭予算の巨大修復ブラシが通ってしまいました: {other:?}"),
    }
    let after_undo = env.ok_step(s, vec![Step::Undo]);
    shown_image(&after_undo.view);

    let small_ok = env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(32, 32)], [255, 80, 40, 255], 8)],
            target: PaintTarget::Background,
        }],
    );
    shown_image(&small_ok.view);
    assert_eq!(env.sample_rgba(s, 32, 32), [255, 80, 40, 255]);

    close(&env.engine, s);
    discard_draft(&env.env(), big_id).unwrap();
    assert_consistent(&env.lib);
}

/// 6. 回帰 [M1]：`OpsPanel` 等で `root_paint_node` を無効化（`SetEnabled(false)`）しても、
///    偽 `Adjustment (standalone)` 行へ分裂せず、`MergeDown` が壊れず、背景描画は明示エラー拒否され、
///    `export_psd` は無効化反映（背景描画なし）で一致し、再有効化で再び背景追記できること。
#[test]
fn e79_6_disabled_root_paint_node_preserves_layer_tree_merge_down_rejects_paint_and_export_psd() {
    let env = PaintEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(48, 48, [30, 50, 70, 255]),
        48,
        48,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;

    let bg_paint_out = env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(10, 10)], [240, 30, 30, 255], 6)],
            target: PaintTarget::Background,
        }],
    );
    let root_p = bg_paint_out.created[0];
    assert_eq!(layer_tree(&bg_paint_out).root_paint_node, Some(root_p));
    assert_eq!(env.sample_rgba(s, 10, 10), [240, 30, 30, 255]);

    let px_id = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("上層画素".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(30, 30)], [30, 220, 40, 255], 6)],
            target: PaintTarget::Layer(px_id),
        }],
    );

    // root_paint_node を無効化
    let disabled = env.ok_step(
        s,
        vec![Step::Commit {
            edit: Edit::SetEnabled {
                node: root_p,
                enabled: false,
            },
            mode: CommitMode::Step,
        }],
    );
    let d_tree = layer_tree(&disabled);
    assert_eq!(
        d_tree.root_paint_node,
        Some(root_p),
        "無効化しても root_paint_node のまま背景へ吸収されること"
    );
    assert_eq!(
        d_tree.layers.len(),
        1,
        "ダミーの standalone 調整行がレイヤー一覧に出現しないこと: {:?}",
        d_tree.layers
    );
    assert_eq!(d_tree.layers[0].id, px_id);
    assert_eq!(d_tree.layers[0].index_in_chain, 0);
    // 無効化中は背景の赤ストロークが見えず元の背景色になる
    assert_eq!(env.sample_rgba(s, 10, 10), [30, 50, 70, 255]);
    assert_eq!(env.sample_rgba(s, 30, 30), [30, 220, 40, 255]);
    let disabled_pixels = env.render_full_rgba(s, 48, 48);

    // 無効化中の背景描画（Paint / PaintStream 双方）は不可視追記も重複挿入もせず明示エラー拒否
    let before_disabled_g = head_graph(&env.env(), s);
    for req in [
        Step::Paint {
            actions: vec![soft_brush_action(&[fp(18, 18)], [255, 255, 0, 255], 4)],
            target: PaintTarget::Background,
        },
        Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(18, 18)], [255, 255, 0, 255], 4)],
            target: PaintTarget::Background,
        },
    ] {
        let rej = env.step(s, vec![req]);
        let r = rej
            .rejected
            .expect("無効化中の背景描画は明示拒否されるべき");
        assert!(
            r.problem.message.contains("無効"),
            "無効化理由を示す日本語メッセージであること: {}",
            r.problem.message
        );
        assert_eq!(head_graph(&env.env(), s), before_disabled_g);
    }

    // 無効化状態のまま export_psd → 背景 1 枚（赤なし）＋上層画素 1 枚＝2 枚（再展開は s 終了後に検証）
    let out_psd = env._dir.path().join("disabled_root_paint.psd");
    let exported = export_psd(&env.env(), s, &out_psd).unwrap();
    assert_eq!(exported.layer_count, 2);
    let psd_bytes = std::fs::read(&out_psd).unwrap();
    let re_psd_id = add_item(
        &env.lib,
        "psd",
        "image/vnd.adobe.photoshop",
        &psd_bytes,
        48,
        48,
    );

    // 無効化状態のまま MergeDown(px_id → 背景) が壊れず成功し 1 ビット一致、Undo で元へ戻る
    let merged = env.ok_step(s, vec![Step::MergeDown { layer: px_id }]);
    assert_eq!(layer_tree(&merged).root_paint_node, None);
    assert!(layer_tree(&merged).layers.is_empty());
    assert_eq!(env.render_full_rgba(s, 48, 48), disabled_pixels);
    let undone_merge = env.ok_step(s, vec![Step::Undo]);
    assert_eq!(layer_tree(&undone_merge).root_paint_node, Some(root_p));
    assert_eq!(layer_tree(&undone_merge).layers.len(), 1);

    // 再有効化すると赤ストロークが戻り、既存 root_paint_node への追記も再開できる
    env.ok_step(
        s,
        vec![Step::Commit {
            edit: Edit::SetEnabled {
                node: root_p,
                enabled: true,
            },
            mode: CommitMode::Step,
        }],
    );
    assert_eq!(env.sample_rgba(s, 10, 10), [240, 30, 30, 255]);
    let appended = env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(18, 10)], [0, 200, 255, 255], 4)],
            target: PaintTarget::Background,
        }],
    );
    assert!(appended.created.is_empty(), "既存 root_paint_node へ追記");
    assert_eq!(layer_tree(&appended).root_paint_node, Some(root_p));
    assert_eq!(env.sample_rgba(s, 18, 10), [0, 200, 255, 255]);

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();

    // 書き出した PSD を展開して開き、無効化中のキャンバス（背景描画なし）と 1 ビット完全一致を確認
    let re_open = env.open(re_psd_id);
    assert_eq!(
        env.render_full_rgba(&re_open.session, 48, 48),
        disabled_pixels,
        "無効化中の export_psd が背景描画なしとして 1 ビット一致すること"
    );
    close(&env.engine, &re_open.session);
    discard_draft(&env.env(), re_psd_id).unwrap();
    assert_consistent(&env.lib);
}

/// 7. 回帰 [M2]：履歴 0 件時および直前が選択範囲操作（`TimelineEntry::Selection`）のときに
///    `PaintStream` 途中で `UnifiedUndo` / `UnifiedRedo` を受けても仮状態が 100% 破棄され、
///    後続の別ストリームへ一切混入しないこと。
#[test]
fn e79_7_unified_undo_redo_cancels_active_paint_stream_without_leakage() {
    let env = PaintEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(48, 48, [20, 30, 40, 255]),
        48,
        48,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;
    let init_pixels = env.render_full_rgba(s, 48, 48);

    // (a) 履歴 0 件（can_undo == false）の状態で PaintStream → UnifiedUndo → 仮状態完全破棄
    let p1 = env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(10, 10)], [255, 0, 0, 255], 6)],
            target: PaintTarget::Background,
        }],
    );
    assert!(p1.status.provisional);
    assert!(!p1.status.can_undo);
    let after_uu0 = env.ok_step(s, vec![Step::UnifiedUndo]);
    assert!(
        !after_uu0.status.provisional,
        "履歴 0 件でも UnifiedUndo で仮状態が必ず解除されること"
    );
    assert_eq!(env.render_full_rgba(s, 48, 48), init_pixels);

    // 後続の別ストリーム確定に放棄した赤ストロークが混入しないこと
    env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(30, 30)], [0, 240, 60, 255], 6)],
            target: PaintTarget::Background,
        }],
    );
    env.ok_step(
        s,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    assert_eq!(env.sample_rgba(s, 10, 10), [20, 30, 40, 255]);
    assert_eq!(env.sample_rgba(s, 30, 30), [0, 240, 60, 255]);
    env.ok_step(s, vec![Step::UnifiedUndo]);
    assert_eq!(env.render_full_rgba(s, 48, 48), init_pixels);

    // (b) 直前が TimelineEntry::Selection の状態で PaintStream → UnifiedUndo / UnifiedRedo
    let _ = selection_op(
        &env.env(),
        s,
        SelectionOp::Shape {
            kind: ShapeKind::Rect,
            rect: FixedRect {
                x: 0,
                y: 0,
                w: 16 * (FIXED_SCALE as u64),
                h: 16 * (FIXED_SCALE as u64),
            },
            path: Vec::new(),
            fill_rule: FillRule::Nonzero,
            antialias: false,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
        &ImageViewport::whole(),
    )
    .unwrap();
    let p_blue = env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(12, 36)], [0, 80, 255, 255], 6)],
            target: PaintTarget::Background,
        }],
    );
    assert!(p_blue.status.provisional);
    let uu_sel = env.ok_step(s, vec![Step::UnifiedUndo]);
    assert!(!uu_sel.status.provisional);
    assert!(
        !uu_sel.selection.as_ref().is_some_and(|sel| sel.active),
        "選択エントリが取り消されていること"
    );
    assert_eq!(
        env.sample_rgba(s, 12, 36),
        [20, 30, 40, 255],
        "青の仮ストロークが破棄されていること"
    );

    // UnifiedRedo 途中の仮ストロークも破棄されること
    let p_yellow = env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(36, 12)], [255, 230, 0, 255], 6)],
            target: PaintTarget::Background,
        }],
    );
    assert!(p_yellow.status.provisional);
    let ur_sel = env.ok_step(s, vec![Step::UnifiedRedo]);
    assert!(!ur_sel.status.provisional);
    assert!(
        ur_sel.selection.as_ref().is_some_and(|sel| sel.active),
        "選択エントリがやり直されていること"
    );
    assert_eq!(env.sample_rgba(s, 36, 12), [20, 30, 40, 255]);

    // 最後に新規ストリームを確定しても青・黄どちらも混入していないこと
    env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(24, 24)], [230, 0, 230, 255], 6)],
            target: PaintTarget::Background,
        }],
    );
    env.ok_step(
        s,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    assert_eq!(env.sample_rgba(s, 12, 36), [20, 30, 40, 255]);
    assert_eq!(env.sample_rgba(s, 36, 12), [20, 30, 40, 255]);
    assert_eq!(env.sample_rgba(s, 24, 24), [230, 0, 230, 255]);

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 8. 回帰 [M3 ＋ Minor 1]：無関係な未確定プレビュー（スライダー `SetParams` や別ターゲットの
///    中断ストリーム）が残っていても `PaintStream` → `CommitPreview` が旧仮値を呑み込まないこと、
///    および `Background` 初回 `PaintStream` → `CommitPreview` が `StepOutcome.created` を一貫返却すること。
#[test]
fn e79_8_active_paint_stream_isolates_unrelated_previews_and_background_commit_returns_created() {
    let env = PaintEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(48, 48, [60, 60, 60, 255]),
        48,
        48,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;

    // 調整レイヤー（ev: 0.0）を追加し、スライダー未確定プレビュー（ev: 2.0）を残したままにする
    let adj_id = env
        .ok_step(
            s,
            vec![Step::AddAdjustmentLayer {
                target: ChainTarget::Root,
                at: None,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.0 }),
                name: Some("露出".into()),
                attach_selection: false,
            }],
        )
        .created[0];
    let op_id = find_layer(layer_tree(&env.ok_step(s, Vec::new())), adj_id)
        .op_node
        .expect("op_node があるはず");
    let slider_prev = env.ok_step(
        s,
        vec![Step::Preview {
            edit: Edit::SetParams {
                node: op_id,
                params: json!({ "ev": 2.0 }),
            },
        }],
    );
    assert!(slider_prev.status.provisional);
    assert!(
        env.sample_rgba(s, 40, 40)[0] > 100,
        "スライダー仮プレビューで明るくなっている前提"
    );

    // CancelPreview を挟まずに Background 初回 PaintStream（2 チャンク）→ CommitPreview(Step)
    env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(10, 10)], [220, 20, 20, 255], 6)],
            target: PaintTarget::Background,
        }],
    );
    env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(20, 10)], [20, 220, 20, 255], 6)],
            target: PaintTarget::Background,
        }],
    );
    let bg_commit = env.ok_step(
        s,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    let root_p = layer_tree(&bg_commit)
        .root_paint_node
        .expect("root_paint_node が作成されていること");
    assert_eq!(
        bg_commit.created,
        vec![root_p],
        "Background 初回 PaintStream の CommitPreview でも StepOutcome.created に作成 ID が返ること"
    );
    // スライダー仮値（ev: 2.0）は呑み込まれず ev: 0.0 のまま、2 チャンクのストロークだけが確定していること
    let g_after_bg = head_graph(&env.env(), s);
    let op_ev = g_after_bg
        .nodes
        .iter()
        .find(|n| n.id == op_id)
        .unwrap()
        .params["ev"]
        .as_f64()
        .unwrap();
    assert!(
        (op_ev - 0.0).abs() < 1e-12,
        "未確定スライダー仮値が呑み込まれていないこと: ev={op_ev}"
    );
    assert_eq!(env.sample_rgba(s, 40, 40), [60, 60, 60, 255]);
    assert_eq!(env.sample_rgba(s, 10, 10), [220, 20, 20, 255]);
    assert_eq!(env.sample_rgba(s, 20, 10), [20, 220, 20, 255]);

    // 既存 root_paint_node への追記ストリーム確定では created は空（Step::Paint 追記と一致）
    env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(30, 10)], [20, 20, 220, 255], 4)],
            target: PaintTarget::Background,
        }],
    );
    let bg_append_commit = env.ok_step(
        s,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    assert!(
        bg_append_commit.created.is_empty(),
        "既存 root_paint_node 追記確定では created が空であること"
    );

    // 別ターゲット（px1 の中断ストリームが残った状態で px2 へ PaintStream → CommitPreview）
    let px1 = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("P1".into()),
            }],
        )
        .created[0];
    let px2 = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("P2".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(8, 36)], [255, 100, 0, 255], 6)],
            target: PaintTarget::Layer(px1),
        }],
    );
    // CancelPreview せずに px2 へ 2 チャンクストリーム → CommitPreview
    env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(28, 36)], [0, 180, 255, 255], 6)],
            target: PaintTarget::Layer(px2),
        }],
    );
    env.ok_step(
        s,
        vec![Step::PaintStream {
            actions: vec![soft_brush_action(&[fp(36, 36)], [255, 0, 180, 255], 6)],
            target: PaintTarget::Layer(px2),
        }],
    );
    let px2_commit = env.ok_step(
        s,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    let t_px = layer_tree(&px2_commit);
    assert_eq!(
        find_layer(t_px, px1).paint_node,
        None,
        "別ターゲット px1 の中断ストリームが呑み込まれていないこと"
    );
    let px2_paint = find_layer(t_px, px2)
        .paint_node
        .expect("px2 の paint_node が作成されていること");
    assert_eq!(px2_commit.created, vec![px2_paint]);
    assert_eq!(env.sample_rgba(s, 8, 36), [60, 60, 60, 255]);
    assert_eq!(env.sample_rgba(s, 28, 36), [0, 180, 255, 255]);
    assert_eq!(env.sample_rgba(s, 36, 36), [255, 0, 180, 255]);

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 9. 境界回帰：0 レイヤー平坦写真へ `BackboneTail` で描画した直後に初レイヤーを追加したときの
///    `root_paint_node` 自動吸収、および `Root.items[0]` が `ClippedBase` / マスク付き調整時の初回 `Background` 描画整合。
#[test]
fn e79_9_flat_paint_auto_absorbs_on_first_layer_and_clipped_base_masked_adj_background_paint() {
    let env = PaintEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(48, 48, [40, 40, 40, 255]),
        48,
        48,
    );

    // (a) 0 レイヤー平坦写真へ BackboneTail で描画 → 初レイヤー追加で自動吸収されレイヤー下へ収まる
    let o1 = env.open(bg_id);
    let s1 = &o1.session;
    let p_flat = env
        .ok_step(
            s1,
            vec![Step::Paint {
                actions: vec![soft_brush_action(&[fp(10, 10)], [240, 40, 40, 255], 6)],
                target: PaintTarget::BackboneTail,
            }],
        )
        .created[0];
    let v1 = env.ok_step(s1, Vec::new());
    let t1 = layer_tree(&v1);
    assert_eq!(t1.root_input, PortRef::Input { id: InputId(0) });
    assert_eq!(t1.root_paint_node, Some(p_flat));
    assert!(t1.layers.is_empty());

    let l1_out = env.ok_step(
        s1,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("初レイヤー".into()),
        }],
    );
    let l1 = l1_out.created[0];
    let t1_after = layer_tree(&l1_out);
    assert_eq!(t1_after.root_input, PortRef::Input { id: InputId(0) });
    assert_eq!(t1_after.root_paint_node, Some(p_flat));
    assert_eq!(t1_after.layers.len(), 1);
    assert_eq!(t1_after.layers[0].id, l1);
    let g1 = head_graph(&env.env(), s1);
    assert_eq!(
        g1.nodes.iter().find(|n| n.id == l1).unwrap().inputs[0],
        PortRef::Node { id: p_flat },
        "初レイヤーが既存の平坦背景描画の下流へ接続されること"
    );
    assert_eq!(env.sample_rgba(s1, 10, 10), [240, 40, 40, 255]);
    close(&env.engine, s1);
    discard_draft(&env.env(), bg_id).unwrap();

    // (b) Root.items[0] が ClippedBase（基底画素＋クリップ子）の状態で初回 Background 描画
    let o2 = env.open(bg_id);
    let s2 = &o2.session;
    let base_px = env
        .ok_step(
            s2,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("基底".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s2,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(24, 24)], [250, 220, 0, 255], 12)],
            target: PaintTarget::Layer(base_px),
        }],
    );
    let clip_child = env
        .ok_step(
            s2,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Clip(base_px),
                at: None,
                name: Some("クリップ子".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s2,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(24, 24)], [0, 230, 250, 255], 6)],
            target: PaintTarget::Layer(clip_child),
        }],
    );
    let bg_under_clip = env.ok_step(
        s2,
        vec![Step::Paint {
            actions: vec![soft_brush_action(&[fp(6, 6)], [230, 30, 30, 255], 6)],
            target: PaintTarget::Background,
        }],
    );
    let t2 = layer_tree(&bg_under_clip);
    assert_eq!(t2.root_input, PortRef::Input { id: InputId(0) });
    assert!(t2.root_paint_node.is_some());
    assert!(find_layer(t2, base_px).clipped_base);
    assert_eq!(find_layer(t2, clip_child).parent, Some(base_px));
    assert_eq!(env.sample_rgba(s2, 6, 6), [230, 30, 30, 255]);
    assert_eq!(env.sample_rgba(s2, 24, 24), [0, 230, 250, 255]);
    close(&env.engine, s2);
    discard_draft(&env.env(), bg_id).unwrap();

    // (c) Root.items[0] がマスク付き調整レイヤー（mask.shape が Input(0) を参照）の状態で初回 Background 描画
    let o3 = env.open(bg_id);
    let s3 = &o3.session;
    let _ = selection_op(
        &env.env(),
        s3,
        SelectionOp::Shape {
            kind: ShapeKind::Rect,
            rect: FixedRect {
                x: 0,
                y: 0,
                w: 24 * (FIXED_SCALE as u64),
                h: 24 * (FIXED_SCALE as u64),
            },
            path: Vec::new(),
            fill_rule: FillRule::Nonzero,
            antialias: false,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
        &ImageViewport::whole(),
    )
    .unwrap();
    let masked_adj = env
        .ok_step(
            s3,
            vec![Step::AddAdjustmentLayer {
                target: ChainTarget::Root,
                at: None,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 1.0 }),
                name: Some("マスク付き露出".into()),
                attach_selection: true,
            }],
        )
        .created[0];
    let bg_under_mask_adj = env.ok_step(
        s3,
        vec![Step::Paint {
            actions: vec![
                soft_brush_action(&[fp(12, 12)], [100, 30, 20, 255], 6),
                soft_brush_action(&[fp(38, 38)], [100, 30, 20, 255], 6),
            ],
            target: PaintTarget::Background,
        }],
    );
    let t3 = layer_tree(&bg_under_mask_adj);
    assert_eq!(t3.root_input, PortRef::Input { id: InputId(0) });
    assert!(t3.root_paint_node.is_some());
    assert_eq!(t3.layers.len(), 1);
    assert!(find_layer(t3, masked_adj).has_mask);
    // マスク内 (12, 12) は +1.0 EV で明るくなり、マスク外 (38, 38) は背景の暗赤のまま
    let inside = env.sample_rgba(s3, 12, 12);
    assert!(
        inside[0] > 125 && inside[0] > inside[1],
        "マスク内は調整越しに明るくなること: {inside:?}"
    );
    assert_eq!(
        env.sample_rgba(s3, 38, 38),
        [100, 30, 20, 255],
        "マスク外は調整されず背景描画そのままの色であること"
    );

    close(&env.engine, s3);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}
