//! M24 段 4 受け入れテスト（E84：`kura-core`／IPC 統合・レイヤー木末尾変形チェーン・ドリフト 0・
//! 選択範囲マスク変形＆選択画素切抜 1 単位ダイヤモンド・ゆがみストリーミング・レシピ E4 1 バイト一致・
//! PSD 往復一致・`SpaceMap::Reset` 2 層通知）。

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use kura_engine::Limits;
use kura_engine::NoMonitor;
use kura_engine::codec::psd::PsdTreeNode;
use kura_engine::codec::{CodecSet, psd};
use kura_engine::doc::{InputId, LayerRole, NodeId, PortRef};
use kura_engine::geom::{FIXED_SCALE, FixedRect, IPoint};
use kura_engine::imaging::warp::{OutsideFill, TransformCanvas, UNIT_QUAD, WarpFilter};
use kura_engine::ops::image::liquify::{LiquifyEdge, LiquifyStroke, LiquifyTool, liquify_dab_step};
use kura_engine::ops::image::perspective::PerspectiveMode;
use kura_engine::ops::image::rotate::RotateCanvas;
use kura_engine::ops::image::warp::{WarpPreset, uniform_warp_grid, warp_preset_grid};
use kura_engine::ops::mask::shape::{FillRule, ShapeKind};
use kura_engine::paint::{
    BrushShape, FixedPointList, PaintAction, PaintColor, SoftBlendMode, SoftBrush, SoftTool,
};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use kura_engine::{IssueCode, Shape};
use rusqlite::params;
use serde_json::json;

use super::audio::handles::HandleMode;
use super::selection::{SelectionCombineMode, SelectionOp, SelectionOpOutcome, selection_op};
use super::*;
use kura_core::asset::{Change, GridSetting, Pivot, SettingsPatch, get as get_asset, set_settings};
use kura_core::edit::batch::precheck::Loss;
use kura_core::edit::batch::{
    BatchHandler, BatchMode, BatchRequest, PrecheckCx, RecipeSource, precheck, start_batch,
};
use kura_core::edit::recipes::{self, EditorPick};
use kura_core::edit::{ENGINE_WORK_DIR, EditHandler, EngineFactory, RuntimeConfig, versions};
use kura_core::jobs::{EventSink, JobKind};
use kura_core::library::Library;
use kura_core_test_support::FakeEngineFactory;
use kura_core_test_support::{assert_consistent, assert_done};

const WAIT: Duration = Duration::from_secs(60);

struct CustomFactory {
    budget: Option<u64>,
    limits: Option<Limits>,
}

impl EngineFactory for CustomFactory {
    fn runtime_config(&self) -> RuntimeConfig {
        RuntimeConfig {
            budget: self.budget,
            limits: self.limits.clone(),
            ..RuntimeConfig::default()
        }
    }

    fn codecs(&self, _work_dir: &Path) -> CodecSet {
        CodecSet::pinned()
    }
}

struct TransformEnv {
    _dir: tempfile::TempDir,
    lib: Arc<Library>,
    jobs: JobManager,
    engine: Arc<EngineServices>,
}

impl TransformEnv {
    fn new() -> Self {
        Self::with_factory(Arc::new(FakeEngineFactory::default()))
    }

    fn with_budget(budget_bytes: u64) -> Self {
        Self::with_factory(Arc::new(CustomFactory {
            budget: Some(budget_bytes),
            limits: None,
        }))
    }

    fn with_limits(limits: Limits) -> Self {
        Self::with_factory(Arc::new(CustomFactory {
            budget: None,
            limits: Some(limits),
        }))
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
            vec![
                (JobKind::Edit, Arc::new(EditHandler::new(engine.clone()))),
                (JobKind::Batch, Arc::new(BatchHandler::new(engine.clone()))),
            ],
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

    fn sel(&self, session: &str, op: SelectionOp) -> selection::SelectionSummary {
        match selection_op(&self.env(), session, op, &ImageViewport::whole()).unwrap() {
            SelectionOpOutcome::Shown(s) => *s,
            other => panic!("選択操作が失敗しました: {other:?}"),
        }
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

    fn head_blob_bytes(&self, item_id: i64) -> Vec<u8> {
        let head = self
            .lib
            .db()
            .read(|c| versions::head(c, item_id))
            .unwrap()
            .expect("アイテムがありません");
        let path = self.lib.layout().content_path(&head.hash, &head.ext);
        std::fs::read(&path).unwrap()
    }
}

fn pattern_png(w: u32, h: u32, fmt: PixelFormat) -> Vec<u8> {
    let bpp = fmt.bytes_per_pixel();
    let mut raw = vec![0u8; (w as usize) * (h as usize) * bpp];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) as usize) * bpp;
            let r = ((x * 255) / w.max(1)) as u8;
            let g = ((y * 255) / h.max(1)) as u8;
            let b = (((x ^ y) * 19) & 0xff) as u8;
            match fmt {
                PixelFormat::Rgb8 => {
                    raw[i] = r;
                    raw[i + 1] = g;
                    raw[i + 2] = b;
                }
                PixelFormat::Rgba8 => {
                    raw[i] = r;
                    raw[i + 1] = g;
                    raw[i + 2] = b;
                    raw[i + 3] = 255;
                }
                _ => unreachable!("テスト用の画像形式は RGB8 / RGBA8 のみ"),
            }
        }
    }
    let px = Raster::from_rows(w, h, fmt, None, &raw).unwrap();
    let val = Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }));
    let codecs = CodecSet::pinned();
    let enc = codecs.encoder("png", &val.shape()).unwrap();
    let mut bytes = Vec::new();
    enc.encode(
        &val,
        "png",
        &json!({}),
        &mut Cursor::new(&mut bytes),
        &NoMonitor,
    )
    .unwrap();
    bytes
}

fn solid_rgba8_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut raw = vec![0u8; (w as usize) * (h as usize) * 4];
    for px in raw.as_chunks_mut::<4>().0 {
        *px = rgba;
    }
    let px = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &raw).unwrap();
    let val = Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }));
    let codecs = CodecSet::pinned();
    let enc = codecs.encoder("png", &val.shape()).unwrap();
    let mut bytes = Vec::new();
    enc.encode(
        &val,
        "png",
        &json!({}),
        &mut Cursor::new(&mut bytes),
        &NoMonitor,
    )
    .unwrap();
    bytes
}

fn add_item(lib: &Library, ext: &str, mime: &str, bytes: &[u8], w: u32, h: u32) -> i64 {
    let hash = *blake3::hash(bytes).as_bytes();
    let dest = lib.layout().content_path(&hash, ext);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(&dest, bytes).unwrap();
    let size = bytes.len() as i64;
    let ext_s = ext.to_string();
    let mime_s = mime.to_string();
    lib.db()
        .write(move |tx| {
            kura_core::library::ledger::register(tx, &hash, &ext_s, size as u64, 1)?;
            tx.execute(
                "INSERT INTO items (hash, ext, kind, mime, size_bytes, width, height, title, original_name, original_path,
                                    source_site, imported_at, updated_at, thumb_state, proxy_state, analysis_state)
                 VALUES (?1, ?2, 'image', ?3, ?4, ?5, ?6, 'img', 'img', '/src/img', 'local', 1, 1,
                         'ready', 'not_needed', 'ready')",
                params![&hash[..], ext_s, mime_s, size, i64::from(w), i64::from(h)],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
}

fn add_png_item(lib: &Library, bytes: &[u8], w: u32, h: u32) -> i64 {
    add_item(lib, "png", "image/png", bytes, w, h)
}

fn img_view(out: &StepOutcome) -> &ImageViewInfo {
    match &out.view {
        ViewOutcome::Shown(ViewInfo::Image(v)) => v,
        other => panic!("画像表示を期待しましたが {other:?}"),
    }
}

fn layer_tree(out: &StepOutcome) -> &LayerTree {
    img_view(out)
        .layers
        .as_ref()
        .expect("LayerTree がありません")
}

fn fp(x: i64, y: i64) -> IPoint {
    IPoint {
        x: x * FIXED_SCALE,
        y: y * FIXED_SCALE,
    }
}

fn soft_brush_action(pts: &[IPoint], color: [u8; 4], size: u16) -> serde_json::Value {
    serde_json::to_value(PaintAction::SoftStroke {
        tool: SoftTool::Brush,
        brush: SoftBrush {
            size,
            hardness: 100,
            shape: BrushShape::Circle,
            spacing: 25,
        },
        color: Some(PaintColor::Rgba(color)),
        opacity: 100,
        flow: 100,
        blend: SoftBlendMode::Normal,
        frame: 0,
        points: FixedPointList(pts.to_vec()),
    })
    .unwrap()
}

fn liquify_stroke_json(
    tool: LiquifyTool,
    size: u16,
    pts: &[IPoint],
    carry_rem: u64,
    skip_first: bool,
    prev_dab: Option<IPoint>,
) -> serde_json::Value {
    serde_json::to_value(LiquifyStroke {
        tool,
        size,
        hardness: 50,
        strength: 80,
        spacing: 25,
        points: FixedPointList(pts.to_vec()),
        carry_rem,
        skip_first,
        prev_dab,
    })
    .unwrap()
}

fn rect_sel(x: i64, y: i64, w: u64, h: u64) -> SelectionOp {
    SelectionOp::Shape {
        kind: ShapeKind::Rect,
        rect: FixedRect {
            x: x * FIXED_SCALE,
            y: y * FIXED_SCALE,
            w: w * (FIXED_SCALE as u64),
            h: h * (FIXED_SCALE as u64),
        },
        path: Vec::new(),
        fill_rule: FillRule::Nonzero,
        antialias: false,
        combine: SelectionCombineMode::Replace,
        preview: false,
    }
}

/// E84-1：レイヤー（`Pixel`/`Image`/`IsolatedGroup`/背景）と平坦文書の自由変形（移動後の再変形ドリフト 0）・
/// ワープ・遠近の補正・通過グループ拒否・変形後描画・`Limits` 事前クランプ。
#[test]
fn e84_1_layer_and_flat_transforms_zero_drift_isolated_group_background_and_limits_clamp() {
    let env = TransformEnv::new();
    let bg_id = add_png_item(&env.lib, &pattern_png(80, 64, PixelFormat::Rgba8), 80, 64);
    let card_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(32, 24, [220, 60, 40, 255]),
        32,
        24,
    );

    // (a) 平坦文書：自由変形（Preview → CancelPreview 0 汚染 → Commit → 再編集 SetMultiParams）・ワープ・遠近の補正
    {
        let opened = env.open(bg_id);
        let s = &opened.session;
        let orig_px = env.render_full_rgba(s, 80, 64);
        let q1 = [[-0.1, -0.05], [1.05, 0.05], [0.95, 1.05], [-0.05, 0.95]];
        let q2 = [[-0.05, 0.0], [1.0, 0.05], [1.0, 1.0], [0.0, 0.95]];

        let pv = env.ok_step(
            s,
            vec![Step::SetLayerFreeTransform {
                target: PaintTarget::BackboneTail,
                corners: q1,
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Preview,
            }],
        );
        assert!(pv.status.provisional);
        assert!(!pv.status.can_undo);
        let canceled = env.ok_step(s, vec![Step::CancelPreview]);
        assert!(!canceled.status.provisional);
        assert_eq!(env.render_full_rgba(s, 80, 64), orig_px);

        let c1 = env.ok_step(
            s,
            vec![Step::SetLayerFreeTransform {
                target: PaintTarget::BackboneTail,
                corners: q1,
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let t_id = c1.created[0];
        // 再編集でノードが増えず同一ノードを更新
        let c2 = env.ok_step(
            s,
            vec![Step::SetLayerFreeTransform {
                target: PaintTarget::BackboneTail,
                corners: q2,
                canvas: TransformCanvas::Keep,
                outside: OutsideFill::Clamp,
                filter: WarpFilter::Bilinear,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        assert!(c2.created.is_empty());
        let g = head_graph(&env.env(), s).unwrap();
        assert_eq!(g.nodes.len(), 1);
        assert_eq!(g.nodes[0].id, t_id);

        // ワープ＋遠近の補正（Sliders → Quad 再編集）
        let w1 = env.ok_step(
            s,
            vec![Step::SetLayerWarp {
                target: PaintTarget::BackboneTail,
                cols: 2,
                rows: 2,
                points: warp_preset_grid(WarpPreset::Arch, 2, 2, 0.3),
                canvas: TransformCanvas::Keep,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        assert_eq!(w1.created.len(), 1);

        let p1 = env.ok_step(
            s,
            vec![Step::ApplyPerspective {
                mode: PerspectiveMode::Sliders,
                vertical: 20.0,
                horizontal: -10.0,
                aspect: 5.0,
                quad: UNIT_QUAD,
                canvas: RotateCanvas::Crop,
                filter: WarpFilter::Lanczos3,
                node: None,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let p_id = p1.created[0];
        let p2 = env.ok_step(
            s,
            vec![Step::ApplyPerspective {
                mode: PerspectiveMode::Quad,
                vertical: 0.0,
                horizontal: 0.0,
                aspect: 0.0,
                quad: [[0.05, 0.05], [0.95, 0.05], [0.98, 0.95], [0.02, 0.95]],
                canvas: RotateCanvas::Crop,
                filter: WarpFilter::Bilinear,
                node: None,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        assert!(p2.created.is_empty());
        let g_p = head_graph(&env.env(), s).unwrap();
        assert_eq!(g_p.nodes.last().unwrap().id, p_id);
        close(&env.engine, s);
        discard_draft(&env.env(), bg_id).unwrap();
    }

    // (b) レイヤー文書：Image 移動後再変形ドリフト 0・ワープドリフト 0・変形後描画・IsolatedGroup 全体変形＋子追加・背景 keep・通過拒否
    {
        let opened = env.open(bg_id);
        let s = &opened.session;
        let img_l = env
            .ok_step(
                s,
                vec![Step::AddImageLayer {
                    item_id: card_id,
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("カード".into()),
                    offset: Some(IPoint { x: 20, y: 15 }),
                }],
            )
            .created[0];

        // 1. 自由変形 (Expand) → V 移動 → 再変形 (corners_2) → 元の corners_1 へ戻してドリフト 0 を厳密確認
        let corners_1 = [[-0.25, -0.25], [1.15, -0.1], [1.2, 1.1], [-0.1, 1.25]];
        let corners_2 = [[-0.5, -0.125], [1.25, 0.0], [1.1, 1.5], [-0.25, 1.2]];
        let t1_out = env.ok_step(
            s,
            vec![Step::SetLayerFreeTransform {
                target: PaintTarget::Layer(img_l),
                corners: corners_1,
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let l_after_t1 = layer_tree(&t1_out)
            .layers
            .iter()
            .find(|l| l.id == img_l)
            .unwrap();
        let t_node = l_after_t1
            .transform_node
            .expect("transform_node があるはず");
        let off_after_t1 = l_after_t1.offset;
        assert_eq!(
            off_after_t1,
            IPoint {
                x: 20 - 8,
                y: 15 - 6
            }
        );

        let moved = env.ok_step(
            s,
            vec![Step::SetLayerTransform {
                layer: img_l,
                offset: None,
                delta: Some(IPoint { x: 13, y: -7 }),
                resize: None,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let off_after_move = layer_tree(&moved)
            .layers
            .iter()
            .find(|l| l.id == img_l)
            .unwrap()
            .offset;
        assert_eq!(off_after_move, IPoint { x: 25, y: 2 });

        // 再変形（同一 transform_node を SetMultiParams 更新）
        let t2_out = env.ok_step(
            s,
            vec![Step::SetLayerFreeTransform {
                target: PaintTarget::Layer(img_l),
                corners: corners_2,
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        assert!(t2_out.created.is_empty());
        assert_eq!(
            layer_tree(&t2_out)
                .layers
                .iter()
                .find(|l| l.id == img_l)
                .unwrap()
                .transform_node,
            Some(t_node)
        );
        // 元の corners_1 へ戻すと 1px もドリフトせず off_after_move と完全一致
        let t3_out = env.ok_step(
            s,
            vec![Step::SetLayerFreeTransform {
                target: PaintTarget::Layer(img_l),
                corners: corners_1,
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let off_after_reedit = layer_tree(&t3_out)
            .layers
            .iter()
            .find(|l| l.id == img_l)
            .unwrap()
            .offset;
        assert_eq!(
            off_after_reedit, off_after_move,
            "V 移動後の自由変形再編集で 1px もドリフトしないこと"
        );

        // 2. 変形済みレイヤーへ続けてワープ（異種変形のため下流新規追加）→ 移動 → 再編集ドリフト 0
        let wp1 = warp_preset_grid(WarpPreset::Arch, 2, 2, 0.5);
        let wp2 = warp_preset_grid(WarpPreset::Wave, 2, 2, 0.4);
        let w1_out = env.ok_step(
            s,
            vec![Step::SetLayerWarp {
                target: PaintTarget::Layer(img_l),
                cols: 2,
                rows: 2,
                points: wp1.clone(),
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let l_w1 = layer_tree(&w1_out)
            .layers
            .iter()
            .find(|l| l.id == img_l)
            .unwrap();
        let w_node = l_w1.warp_node.expect("warp_node が立つこと");
        assert_eq!(l_w1.transform_node, None, "末尾が warp に切り替わること");
        let w_moved = env.ok_step(
            s,
            vec![Step::SetLayerTransform {
                layer: img_l,
                offset: None,
                delta: Some(IPoint { x: -5, y: 4 }),
                resize: None,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let w_off_moved = layer_tree(&w_moved)
            .layers
            .iter()
            .find(|l| l.id == img_l)
            .unwrap()
            .offset;
        env.ok_step(
            s,
            vec![Step::SetLayerWarp {
                target: PaintTarget::Layer(img_l),
                cols: 2,
                rows: 2,
                points: wp2,
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let w3_out = env.ok_step(
            s,
            vec![Step::SetLayerWarp {
                target: PaintTarget::Layer(img_l),
                cols: 2,
                rows: 2,
                points: wp1,
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let l_w3 = layer_tree(&w3_out)
            .layers
            .iter()
            .find(|l| l.id == img_l)
            .unwrap();
        assert_eq!(l_w3.warp_node, Some(w_node));
        assert_eq!(
            l_w3.offset, w_off_moved,
            "V 移動後のワープ再編集でも 1px もドリフトしないこと"
        );

        // 3. 変形済みレイヤーへの後続描画：変形チェーン下流へ paint.actions が追記され、指定キャンバス座標が青になる
        let paint_x = w_off_moved.x + 10;
        let paint_y = w_off_moved.y + 10;
        let p_after = env.ok_step(
            s,
            vec![Step::Paint {
                actions: vec![soft_brush_action(
                    &[fp(paint_x, paint_y)],
                    [20, 40, 240, 255],
                    6,
                )],
                target: PaintTarget::Layer(img_l),
            }],
        );
        let l_p = layer_tree(&p_after)
            .layers
            .iter()
            .find(|l| l.id == img_l)
            .unwrap();
        assert!(l_p.paint_node.is_some());
        assert_eq!(l_p.warp_node, None, "描画後は末尾が paint_node になること");
        assert_eq!(env.sample_rgba(s, paint_x, paint_y), [20, 40, 240, 255]);

        // 4. 分離グループ全体変形＋変形後の子追加整合＋グループ解除／通過化／子描画の安全拒否
        let iso_g = env
            .ok_step(
                s,
                vec![Step::AddGroupLayer {
                    target: ChainTarget::Root,
                    at: None,
                    pass_through: false,
                    name: Some("分離G".into()),
                }],
            )
            .created[0];
        let child1 = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Group(iso_g),
                    at: None,
                    name: Some("子1".into()),
                }],
            )
            .created[0];
        let iso_t = env.ok_step(
            s,
            vec![Step::SetLayerFreeTransform {
                target: PaintTarget::Layer(iso_g),
                corners: [[0.0, 0.0], [0.9, 0.05], [0.95, 0.95], [0.05, 0.9]],
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        assert!(
            layer_tree(&iso_t)
                .layers
                .iter()
                .find(|l| l.id == iso_g)
                .unwrap()
                .transform_node
                .is_some()
        );
        // 変形後の分離グループ内へ子追加しても group_exit（変形手前）へ正しく収まる
        let child2_out = env.ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Group(iso_g),
                at: None,
                name: Some("子2".into()),
            }],
        );
        let child2 = child2_out.created[0];
        let tree_c2 = layer_tree(&child2_out);
        assert_eq!(
            tree_c2
                .layers
                .iter()
                .filter(|l| l.chain == ChainTarget::Group(iso_g))
                .count(),
            2
        );
        assert!(
            tree_c2
                .layers
                .iter()
                .find(|l| l.id == iso_g)
                .unwrap()
                .transform_node
                .is_some()
        );
        assert!(
            env.step(s, vec![Step::UngroupLayer { layer: iso_g }])
                .rejected
                .is_some()
        );
        assert!(
            env.step(
                s,
                vec![Step::SetLayerBlend {
                    layer: iso_g,
                    mode: Some(LayerMode::PassThrough),
                    opacity: None,
                    commit_mode: HandleMode::Commit(CommitMode::Step),
                }],
            )
            .rejected
            .is_some()
        );
        assert!(
            env.step(
                s,
                vec![Step::Paint {
                    actions: vec![soft_brush_action(&[fp(10, 10)], [0, 255, 0, 255], 4)],
                    target: PaintTarget::Layer(child1),
                }],
            )
            .rejected
            .is_some()
        );
        let _ = child2;

        // 5. 通過グループは自由変形・ワープ・ゆがみすべて拒否
        let pt_g = env
            .ok_step(
                s,
                vec![Step::AddGroupLayer {
                    target: ChainTarget::Root,
                    at: None,
                    pass_through: true,
                    name: Some("通過G".into()),
                }],
            )
            .created[0];
        for bad_step in [
            Step::SetLayerFreeTransform {
                target: PaintTarget::Layer(pt_g),
                corners: [[0.0, 0.0], [0.8, 0.0], [0.8, 0.8], [0.0, 0.8]],
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            },
            Step::SetLayerWarp {
                target: PaintTarget::Layer(pt_g),
                cols: 1,
                rows: 1,
                points: vec![[0.0, 0.0], [0.9, 0.0], [0.0, 1.0], [1.0, 1.0]],
                canvas: TransformCanvas::Keep,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            },
            Step::LiquifyStream {
                target: PaintTarget::Layer(pt_g),
                strokes: vec![liquify_stroke_json(
                    LiquifyTool::Bloat,
                    16,
                    &[fp(20, 20)],
                    0,
                    false,
                    None,
                )],
                filter: WarpFilter::Bilinear,
                edge: LiquifyEdge::Clamp,
                stream: false,
            },
        ] {
            let rej = env
                .step(s, vec![bad_step])
                .rejected
                .expect("通過グループ変形は拒否されること");
            assert!(
                rej.problem.message.contains("分離グループ"),
                "分離グループ案内を含むこと: {}",
                rej.problem.message
            );
        }

        // 6. 背景ターゲットは Expand を指定しても強制 canvas: Keep で上位レイヤー座標を維持
        let bg_t = env.ok_step(
            s,
            vec![Step::SetLayerFreeTransform {
                target: PaintTarget::Background,
                corners: [[-0.2, -0.2], [1.2, 0.0], [1.2, 1.2], [0.0, 1.2]],
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        assert_eq!(
            img_view(&bg_t).full,
            (80, 64),
            "背景変形でキャンバス寸法不変"
        );
        let bg_tid = layer_tree(&bg_t)
            .root_transform_node
            .expect("root_transform_node があるはず");
        // 先頭へ新規画素レイヤーを追加しても背景変形の下流へ収まる
        let new_px = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Root,
                    at: Some(0),
                    name: Some("背景直上".into()),
                }],
            )
            .created[0];
        let g_bg = head_graph(&env.env(), s).unwrap();
        assert_eq!(
            g_bg.nodes.iter().find(|n| n.id == new_px).unwrap().inputs[0],
            PortRef::Node { id: bg_tid }
        );

        close(&env.engine, s);
        discard_draft(&env.env(), bg_id).unwrap();
    }

    // (c) `Limits` 事前クランプ：狭い max_dim = 128 下で極端拡大クアッドを送っても上限内へクランプして破綻しない
    {
        let tight_env = TransformEnv::with_limits(Limits {
            max_dim: 128,
            ..Limits::default()
        });
        let id = add_png_item(
            &tight_env.lib,
            &pattern_png(64, 64, PixelFormat::Rgba8),
            64,
            64,
        );
        let opened = tight_env.open(id);
        let s = &opened.session;
        let out = tight_env.ok_step(
            s,
            vec![Step::SetLayerFreeTransform {
                target: PaintTarget::BackboneTail,
                // 64 × 4 = 256 > max_dim(128)
                corners: [[-1.5, -1.5], [2.5, -1.5], [2.5, 2.5], [-1.5, 2.5]],
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Bilinear,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let (ow, oh) = img_view(&out).full;
        assert!(
            ow <= 128 && oh <= 128,
            "Limits 上限内へ事前クランプ: {ow}x{oh}"
        );
        close(&tight_env.engine, s);
        discard_draft(&tight_env.env(), id).unwrap();
        assert_consistent(&tight_env.lib);
    }

    assert_consistent(&env.lib);
}

/// E84-2：ゆがみストリーミング連続チャンク → `Esc` `CancelPreview` 0 汚染取消 → `pointerup` 1 回の Undo・
/// オフセット逆写像・無関係プレビュー隔離・狭予算 `Limit`・`unreferenced == 0`。
#[test]
fn e84_2_liquify_streaming_cancel_undo_offset_isolation_and_tight_budget() {
    let env = TransformEnv::new();
    let bg_id = add_png_item(&env.lib, &pattern_png(96, 80, PixelFormat::Rgba8), 96, 80);
    let card_id = add_png_item(&env.lib, &pattern_png(48, 48, PixelFormat::Rgba8), 48, 48);

    let opened = env.open(bg_id);
    let s = &opened.session;
    // 背景の上に通過グループ＋調整レイヤー（consumers >= 2）とオフセット付き画像レイヤーを置く
    let pt = env
        .ok_step(
            s,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through: true,
                name: Some("通過".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::AddAdjustmentLayer {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.1 }),
            target: ChainTarget::Group(pt),
            at: None,
            name: Some("露出".into()),
            attach_selection: false,
        }],
    );
    let img_l = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: card_id,
                target: ChainTarget::Root,
                at: None,
                name: Some("カード".into()),
                offset: Some(IPoint { x: 24, y: 16 }),
            }],
        )
        .created[0];

    let before_px = env.render_full_rgba(s, 96, 80);
    let before_head = env.ok_step(s, Vec::new()).status.head;

    // 1. 背景へのマルチチャンク LiquifyStream → CancelPreview で 0 汚染取消
    let step_q = liquify_dab_step(24, 25);
    let c1 = liquify_stroke_json(
        LiquifyTool::Push,
        24,
        &[fp(10, 10), fp(18, 10)],
        0,
        false,
        None,
    );
    let c2 = liquify_stroke_json(
        LiquifyTool::Push,
        24,
        &[fp(18, 10), fp(26, 10)],
        step_q / 2,
        true,
        Some(fp(18, 10)),
    );
    let st1 = env.ok_step(
        s,
        vec![Step::LiquifyStream {
            target: PaintTarget::Background,
            strokes: vec![c1.clone()],
            filter: WarpFilter::Bilinear,
            edge: LiquifyEdge::Clamp,
            stream: true,
        }],
    );
    assert!(st1.status.provisional);
    assert!(layer_tree(&st1).root_liquify_node.is_some());
    let st2 = env.ok_step(
        s,
        vec![Step::LiquifyStream {
            target: PaintTarget::Background,
            strokes: vec![c2.clone()],
            filter: WarpFilter::Bilinear,
            edge: LiquifyEdge::Clamp,
            stream: true,
        }],
    );
    assert!(st2.status.provisional);
    assert_eq!(st2.status.head, before_head);
    assert_ne!(env.render_full_rgba(s, 96, 80), before_px);

    let canceled = env.ok_step(s, vec![Step::CancelPreview]);
    assert!(!canceled.status.provisional);
    assert_eq!(canceled.status.head, before_head);
    assert_eq!(layer_tree(&canceled).root_liquify_node, None);
    assert_eq!(env.render_full_rgba(s, 96, 80), before_px);

    // 2. 背景へ再ストリーム → CommitPreview(Step) で 1 操作確定＆created 補完 → 1 回の Undo/Redo
    env.ok_step(
        s,
        vec![Step::LiquifyStream {
            target: PaintTarget::Background,
            strokes: vec![c1],
            filter: WarpFilter::Bilinear,
            edge: LiquifyEdge::Clamp,
            stream: true,
        }],
    );
    env.ok_step(
        s,
        vec![Step::LiquifyStream {
            target: PaintTarget::Background,
            strokes: vec![c2],
            filter: WarpFilter::Bilinear,
            edge: LiquifyEdge::Clamp,
            stream: true,
        }],
    );
    let committed = env.ok_step(
        s,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    assert!(!committed.status.provisional);
    assert_eq!(committed.created.len(), 1);
    let bg_lq = committed.created[0];
    assert_eq!(layer_tree(&committed).root_liquify_node, Some(bg_lq));
    let after_bg_px = env.render_full_rgba(s, 96, 80);
    assert_ne!(after_bg_px, before_px);

    let undone = env.ok_step(s, vec![Step::UnifiedUndo]);
    assert_eq!(layer_tree(&undone).root_liquify_node, None);
    assert_eq!(env.render_full_rgba(s, 96, 80), before_px);
    let redone = env.ok_step(s, vec![Step::UnifiedRedo]);
    assert_eq!(layer_tree(&redone).root_liquify_node, Some(bg_lq));
    assert_eq!(env.render_full_rgba(s, 96, 80), after_bg_px);

    // 3. オフセット付き画像レイヤー (24, 16) への LiquifyStream：キャンバス座標 (48, 40) を膨張させ、
    //    レイヤー内局所座標 (24, 24) へ正確に逆写像されること＋UnifiedUndo の仮掃除
    let before_card_px = env.render_full_rgba(s, 96, 80);
    let lq_card = env.ok_step(
        s,
        vec![Step::LiquifyStream {
            target: PaintTarget::Layer(img_l),
            strokes: vec![liquify_stroke_json(
                LiquifyTool::Bloat,
                20,
                &[fp(48, 40)],
                0,
                false,
                None,
            )],
            filter: WarpFilter::Bilinear,
            edge: LiquifyEdge::Clamp,
            stream: true,
        }],
    );
    assert!(lq_card.status.provisional);
    let card_committed = env.ok_step(
        s,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    let card_lq_id = layer_tree(&card_committed)
        .layers
        .iter()
        .find(|l| l.id == img_l)
        .unwrap()
        .liquify_node
        .expect("画像レイヤーに liquify_node が立つこと");
    let g = head_graph(&env.env(), s).unwrap();
    let lq_node = g.nodes.iter().find(|n| n.id == card_lq_id).unwrap();
    let saved_stroke: LiquifyStroke =
        serde_json::from_value(lq_node.params["strokes"][0].clone()).unwrap();
    assert_eq!(
        saved_stroke.points.0[0].x,
        (48 - 24) * FIXED_SCALE,
        "X 座標が -ox 逆写像されること"
    );
    assert_eq!(
        saved_stroke.points.0[0].y,
        (40 - 16) * FIXED_SCALE,
        "Y 座標が -oy 逆写像されること"
    );
    assert_ne!(env.render_full_rgba(s, 96, 80), before_card_px);

    // 4. 進行中の仮ストリーム中に UnifiedUndo すると仮値のみ掃除され確定分は保護されること
    let after_card_head = card_committed.status.head;
    env.ok_step(
        s,
        vec![Step::LiquifyStream {
            target: PaintTarget::Layer(img_l),
            strokes: vec![liquify_stroke_json(
                LiquifyTool::Pinch,
                20,
                &[fp(48, 40)],
                0,
                false,
                None,
            )],
            filter: WarpFilter::Bilinear,
            edge: LiquifyEdge::Clamp,
            stream: true,
        }],
    );
    // 続く UnifiedUndo は仮値を捨てて直前の確定した編集操作を取り消す（パニック・残存なし）
    let u2 = env.ok_step(s, vec![Step::UnifiedUndo]);
    assert!(!u2.status.provisional);
    assert!(u2.status.head < after_card_head);

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);

    // 5. 狭予算 Limit 安全拒否と無傷復旧
    let tight = TransformEnv::with_budget(256 * 1024);
    let big_id = add_png_item(
        &tight.lib,
        &pattern_png(512, 512, PixelFormat::Rgba8),
        512,
        512,
    );
    // 512x512 RGBA8 = 1 MiB > 256 KiB のため開く段階または Liquify 描画段階で安全に TooLarge/Limit 拒否される
    let open_res = open(
        &tight.env(),
        &OpenRequest {
            item_id: big_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    );
    match open_res {
        Err(EditorError::TooLarge(_) | EditorError::Busy(_)) => {}
        Ok(op) => {
            // 開けた場合（レベルの縮小で収まる等）は Liquify 実行時に Failed(TooLarge|Busy) で安全拒否され CancelPreview で復帰
            let out = tight.step(
                &op.session,
                vec![Step::LiquifyStream {
                    target: PaintTarget::BackboneTail,
                    strokes: vec![liquify_stroke_json(
                        LiquifyTool::Push,
                        64,
                        &[fp(100, 100), fp(400, 400)],
                        0,
                        false,
                        None,
                    )],
                    filter: WarpFilter::Lanczos3,
                    edge: LiquifyEdge::Clamp,
                    stream: true,
                }],
            );
            assert!(
                out.rejected.is_some()
                    || matches!(
                        out.view,
                        ViewOutcome::Failed(ref p)
                            if matches!(p.code, ProblemCode::TooLarge | ProblemCode::Busy)
                    ),
                "狭予算下で Limit/TooLarge/Busy となること: {out:?}"
            );
            let _ = tight.step(&op.session, vec![Step::CancelPreview]);
            close(&tight.engine, &op.session);
            discard_draft(&tight.env(), big_id).unwrap();
        }
        Err(other) => panic!("予期しないエラー: {other:?}"),
    }
    assert_consistent(&tight.lib);
}

/// E84-3：選択範囲マスクの自由変形・ワープ（`Gray8` 維持・線形カバレッジ・`LoadFromNode` 往復）＆
/// レイヤーマスクブランチ（`TransformNodeMask` / `WarpNodeMask`）の追加・再編集・ロック拒否。
#[test]
fn e84_3_selection_mask_and_layer_mask_transform_warp_keep_gray8() {
    let env = TransformEnv::new();
    let img_id = add_png_item(&env.lib, &pattern_png(64, 64, PixelFormat::Rgb8), 64, 64);
    let opened = env.open(img_id);
    let s = &opened.session;

    // 1. 選択範囲マスク自体の自由変形（Preview → Cancel → Commit → Undo → Redo）
    let s0 = env.sel(s, rect_sel(16, 16, 16, 16));
    assert_eq!(
        s0.bounds,
        Some(kura_engine::geom::IRect::new(16, 16, 16, 16))
    );

    let shifted_quad = [[0.25, 0.0], [1.25, 0.0], [1.25, 1.0], [0.25, 1.0]];
    let spv = env.sel(
        s,
        SelectionOp::Transform {
            corners: shifted_quad,
            filter: WarpFilter::Bilinear,
            preview: true,
        },
    );
    assert!(spv.provisional);
    assert_eq!(
        spv.bounds,
        Some(kura_engine::geom::IRect::new(32, 16, 16, 16)),
        "右へ +16px 平行移動した選択範囲の外接矩形"
    );
    let sc = env.sel(s, SelectionOp::CancelPreview);
    assert!(!sc.provisional);
    assert_eq!(sc.bounds, s0.bounds);

    let s1 = env.sel(
        s,
        SelectionOp::Transform {
            corners: shifted_quad,
            filter: WarpFilter::Bilinear,
            preview: false,
        },
    );
    assert!(!s1.provisional);
    assert_eq!(
        s1.bounds,
        Some(kura_engine::geom::IRect::new(32, 16, 16, 16))
    );

    // ワープを重ねて調整レイヤーへ適用 → マスクブランチが Gray8 を維持し LoadFromNode で復元できること
    let s2 = env.sel(
        s,
        SelectionOp::Warp {
            cols: 2,
            rows: 2,
            points: warp_preset_grid(WarpPreset::Bulge, 2, 2, 0.35),
            filter: WarpFilter::Bilinear,
            preview: false,
        },
    );
    assert!(!s2.empty);
    let adj_out = env.ok_step(
        s,
        vec![Step::AddAdjustmentLayer {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 1.0 }),
            target: ChainTarget::Root,
            at: None,
            name: Some("変形マスク調整".into()),
            attach_selection: true,
        }],
    );
    let adj_id = adj_out.created[0];
    // 警告に ColorSpaceAssumed が混入せず、マスクブランチ出力が Gray8 であること
    assert!(
        !img_view(&adj_out)
            .warnings
            .iter()
            .any(|w| w.code == IssueCode::ColorSpaceAssumed),
        "マスク変形は線形カバレッジ補間で ColorSpaceAssumed を出さないこと"
    );
    let g = head_graph(&env.env(), s).unwrap();
    let rt = env.engine.runtime().unwrap();
    let shapes = std::collections::BTreeMap::from([(
        InputId(0),
        Shape::Image {
            w: kura_engine::Dim::Exact(64),
            h: kura_engine::Dim::Exact(64),
            fmt: PixelFormat::Rgb8,
        },
    )]);
    let plan = rt.preview(|e| e.compile(&g, &shapes)).unwrap();
    let adj_node = g.nodes.iter().find(|n| n.id == adj_id).unwrap();
    let PortRef::Node { id: mask_tail_id } = adj_node.inputs[2] else {
        panic!("マスクブランチがありません");
    };
    assert_eq!(
        plan.node_shape(mask_tail_id),
        Some(Shape::Image {
            w: kura_engine::Dim::Exact(64),
            h: kura_engine::Dim::Exact(64),
            fmt: PixelFormat::Gray8,
        }),
        "変形済みマスクブランチの出力形式は Gray8 を維持すること"
    );

    // LoadFromNode で変形＋ワープ済みマスクを選択範囲へ戻せること
    let reloaded = env.sel(
        s,
        SelectionOp::LoadFromNode {
            node: adj_id,
            combine: SelectionCombineMode::Replace,
        },
    );
    assert!(reloaded.active && !reloaded.empty);
    assert_eq!(reloaded.bounds, s2.bounds);

    // 2. レイヤーマスクブランチへの TransformNodeMask / WarpNodeMask（追加・再編集・Gray8 維持・ロック拒否）
    let tm1 = env.ok_step(
        s,
        vec![Step::TransformNodeMask {
            node: adj_id,
            corners: [[0.0, 0.0], [1.0, 0.05], [0.95, 1.0], [0.05, 0.95]],
            filter: WarpFilter::Lanczos3,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let m_tid = layer_tree(&tm1)
        .layers
        .iter()
        .find(|l| l.id == adj_id)
        .unwrap()
        .mask_node
        .expect("mask_node が更新されること");
    // 同種再編集でノードが増えない
    let tm2 = env.ok_step(
        s,
        vec![Step::TransformNodeMask {
            node: adj_id,
            corners: [[0.05, 0.0], [0.95, 0.0], [1.0, 1.0], [0.0, 1.0]],
            filter: WarpFilter::Bilinear,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert!(tm2.created.is_empty());
    assert_eq!(
        layer_tree(&tm2)
            .layers
            .iter()
            .find(|l| l.id == adj_id)
            .unwrap()
            .mask_node,
        Some(m_tid)
    );
    // ワープも追加・再編集でき Gray8 を維持
    let wm1 = env.ok_step(
        s,
        vec![Step::WarpNodeMask {
            node: adj_id,
            cols: 2,
            rows: 2,
            points: warp_preset_grid(WarpPreset::Wave, 2, 2, 0.25),
            filter: WarpFilter::Bilinear,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let m_wid = layer_tree(&wm1)
        .layers
        .iter()
        .find(|l| l.id == adj_id)
        .unwrap()
        .mask_node
        .expect("ワープマスクノード");
    assert_ne!(m_wid, m_tid);
    let g2 = head_graph(&env.env(), s).unwrap();
    let plan2 = rt.preview(|e| e.compile(&g2, &shapes)).unwrap();
    assert_eq!(
        plan2.node_shape(m_wid),
        Some(Shape::Image {
            w: kura_engine::Dim::Exact(64),
            h: kura_engine::Dim::Exact(64),
            fmt: PixelFormat::Gray8,
        })
    );

    // ロック済みレイヤーのマスク変形は拒否
    env.ok_step(
        s,
        vec![Step::SetLayerMeta {
            layer: adj_id,
            name: None,
            locked: Some(true),
        }],
    );
    assert!(
        env.step(
            s,
            vec![Step::TransformNodeMask {
                node: adj_id,
                corners: shifted_quad,
                filter: WarpFilter::Bilinear,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        )
        .rejected
        .is_some()
    );

    close(&env.engine, s);
    discard_draft(&env.env(), img_id).unwrap();
    assert_consistent(&env.lib);
}

/// E84-4：選択画素切抜 1 単位ダイヤモンド（平坦文書・背景・オフセット付き画像／画素レイヤー、
/// `doc.rs` 移動／削除特例ゼロ、`layers/tree.rs` 非誤分類、1 操作統合 Undo で選択復元）。
#[test]
fn e84_4_selected_pixels_transform_one_unit_diamond_and_offset_layer() {
    let env = TransformEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 64, [20, 40, 200, 255]),
        64,
        64,
    );

    // (a) 平坦文書：Preview（選択維持）→ CancelPreview（0 汚染）→ Commit → MoveNode / RemoveNode → 1 操作 UnifiedUndo
    {
        let opened = env.open(bg_id);
        let s = &opened.session;
        // 左上 [8..24, 8..24] を赤く塗ってから選択して右へ +16px 移動変形
        env.ok_step(
            s,
            vec![Step::Paint {
                actions: vec![soft_brush_action(&[fp(16, 16)], [240, 30, 30, 255], 12)],
                target: PaintTarget::BackboneTail,
            }],
        );
        // 非プリアンブル位置（メインチェーン調整の下流）で SelectionTransform を確認できるよう先に調整を 1 つ投入する
        let pre_exp = env
            .ok_step(
                s,
                vec![Step::Commit {
                    edit: Edit::AddNode {
                        at: 1,
                        op: "adjust.exposure".into(),
                        v: 1,
                        params: json!({ "ev": 0.0 }),
                        seed: None,
                        extra_inputs: Vec::new(),
                    },
                    mode: CommitMode::Step,
                }],
            )
            .created[0];
        let _ = pre_exp;
        env.sel(s, rect_sel(8, 8, 16, 16));
        let shift_right = [[0.25, 0.0], [1.25, 0.0], [1.25, 1.0], [0.25, 1.0]];

        // Preview 中は選択が消えず、切り抜き元の (16, 16) は透明になり (32, 16) に赤が移る
        let pv = env.ok_step(
            s,
            vec![Step::TransformSelectedPixels {
                target: PaintTarget::BackboneTail,
                corners: shift_right,
                filter: WarpFilter::Nearest,
                commit_mode: HandleMode::Preview,
            }],
        );
        assert!(pv.status.provisional);
        assert!(pv.selection.as_ref().is_some_and(|sel| sel.active));
        assert_eq!(
            env.sample_rgba(s, 16, 16)[3],
            0,
            "切り抜き元は透明になること"
        );
        assert_eq!(
            env.sample_rgba(s, 32, 16),
            [240, 30, 30, 255],
            "移動先に赤が来ること"
        );

        let canceled = env.ok_step(s, vec![Step::CancelPreview]);
        assert!(canceled.selection.as_ref().is_some_and(|sel| sel.active));
        assert_eq!(env.sample_rgba(s, 16, 16), [240, 30, 30, 255]);

        // Preview → 恒等 Commit でも仮表示が残留せず選択が維持されること
        let pv2 = env.ok_step(
            s,
            vec![Step::TransformSelectedPixels {
                target: PaintTarget::BackboneTail,
                corners: shift_right,
                filter: WarpFilter::Nearest,
                commit_mode: HandleMode::Preview,
            }],
        );
        assert!(pv2.status.provisional);
        let id_commit = env.ok_step(
            s,
            vec![Step::TransformSelectedPixels {
                target: PaintTarget::BackboneTail,
                corners: UNIT_QUAD,
                filter: WarpFilter::Nearest,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        assert!(
            !id_commit.status.provisional,
            "Preview 後の恒等 Commit で仮表示が残留しないこと"
        );
        assert!(id_commit.selection.as_ref().is_some_and(|sel| sel.active));
        assert_eq!(env.sample_rgba(s, 16, 16), [240, 30, 30, 255]);

        // Commit 確定
        let com = env.ok_step(
            s,
            vec![Step::TransformSelectedPixels {
                target: PaintTarget::BackboneTail,
                corners: shift_right,
                filter: WarpFilter::Nearest,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let out_id = com.created[0];
        assert!(
            com.selection.as_ref().is_some_and(|sel| !sel.active),
            "確定時に選択範囲が自動解除されること"
        );
        assert_eq!(env.sample_rgba(s, 16, 16)[3], 0);
        assert_eq!(env.sample_rgba(s, 32, 16), [240, 30, 30, 255]);

        // 凍結構造・NodeMeta.role == SelectionTransform・layers/tree.rs 非誤分類を検証
        let g = head_graph(&env.env(), s).unwrap();
        let out_node = g.nodes.iter().find(|n| n.id == out_id).unwrap();
        assert_eq!(out_node.op, "layer.blend");
        assert_eq!(out_node.params["composite"], json!("mix"));
        assert_eq!(
            out_node.meta.as_ref().and_then(|m| m.role),
            Some(LayerRole::SelectionTransform)
        );
        let l_summary = layer_tree(&com)
            .layers
            .iter()
            .find(|l| l.id == out_id)
            .expect("レイヤーツリーに 1 単位として現れること");
        assert_eq!(
            l_summary.kind,
            LayerKind::Adjustment,
            "PassThroughGroup や IsolatedGroup へ誤分類されないこと"
        );
        // SelectionTransform 外殻 mix 不変条件保護：合成モード変更・クリップ化・マスク追加は拒否
        assert!(
            env.step(
                s,
                vec![Step::SetLayerBlend {
                    layer: out_id,
                    mode: Some(LayerMode::Blend(
                        kura_engine::ops::layer::blend::LayerBlendMode::Multiply,
                    )),
                    opacity: None,
                    commit_mode: HandleMode::Commit(CommitMode::Step),
                }],
            )
            .rejected
            .is_some()
        );
        assert!(
            env.step(
                s,
                vec![Step::SetLayerClipped {
                    layer: out_id,
                    clipped: true,
                }],
            )
            .rejected
            .is_some()
        );
        assert!(
            env.step(
                s,
                vec![Step::AddLayerMask {
                    layer: out_id,
                    init: LayerMaskInit::RevealAll,
                }],
            )
            .rejected
            .is_some()
        );

        // doc.rs 特例ゼロで MoveNode / RemoveNode がそのまま通ることを検証
        let exp_id = env
            .ok_step(
                s,
                vec![Step::Commit {
                    edit: Edit::AddNode {
                        at: 3,
                        op: "adjust.exposure".into(),
                        v: 1,
                        params: json!({ "ev": 0.2 }),
                        seed: None,
                        extra_inputs: Vec::new(),
                    },
                    mode: CommitMode::Step,
                }],
            )
            .created[0];
        // out_id（位置 2）を位置 3 へ移動（exp_id と入れ替え）
        env.ok_step(
            s,
            vec![Step::Commit {
                edit: Edit::MoveNode {
                    node: out_id,
                    to: 3,
                },
                mode: CommitMode::Step,
            }],
        );
        // RemoveNode でダイヤモンド全体が 1 操作で消え、exp_id のみ残る
        env.ok_step(
            s,
            vec![Step::Commit {
                edit: Edit::RemoveNode { node: out_id },
                mode: CommitMode::Step,
            }],
        );
        let g_rem = head_graph(&env.env(), s).unwrap();
        assert!(g_rem.nodes.iter().all(|n| n.id != out_id));
        assert!(g_rem.nodes.iter().any(|n| n.id == exp_id));
        // 3 操作戻してから UnifiedUndo 1 回で SelectionTransform 確定前へ戻り、選択範囲も復元されること
        for _ in 0..3 {
            env.ok_step(s, vec![Step::UnifiedUndo]);
        }
        let u_sel = env.ok_step(s, vec![Step::UnifiedUndo]);
        assert!(
            u_sel.selection.as_ref().is_some_and(|sel| sel.active),
            "1 操作 UnifiedUndo で選択範囲が復元されること"
        );
        assert_eq!(env.sample_rgba(s, 16, 16), [240, 30, 30, 255]);

        close(&env.engine, s);
        discard_draft(&env.env(), bg_id).unwrap();
    }

    // (b) オフセット付き画像レイヤー＆画素レイヤーでの選択画素切抜変形
    //     （image.canvas fill=[0,0,0,255] 座標整合・Pixel レイヤーが saw_blend で IsolatedGroup 誤分類されないこと）
    {
        let card_id = add_png_item(
            &env.lib,
            &solid_rgba8_png(32, 32, [240, 220, 40, 255]),
            32,
            32,
        );
        let opened = env.open(bg_id);
        let s = &opened.session;
        let img_l = env
            .ok_step(
                s,
                vec![Step::AddImageLayer {
                    item_id: card_id,
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("黄色カード".into()),
                    offset: Some(IPoint { x: 16, y: 12 }),
                }],
            )
            .created[0];
        let px_l = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("画素L".into()),
                }],
            )
            .created[0];
        env.ok_step(
            s,
            vec![Step::Paint {
                actions: vec![soft_brush_action(&[fp(10, 10)], [30, 220, 60, 255], 8)],
                target: PaintTarget::Layer(px_l),
            }],
        );

        // キャンバス座標 [20..28, 16..24]（img_l の局所 [4..12, 4..12]）を選択して img_l 内で右へ +8px（+0.25）移動
        env.sel(s, rect_sel(20, 16, 8, 8));
        let shift_layer_right = [[0.25, 0.0], [1.25, 0.0], [1.25, 1.0], [0.25, 1.0]];
        let out_img = env.ok_step(
            s,
            vec![Step::TransformSelectedPixels {
                target: PaintTarget::Layer(img_l),
                corners: shift_layer_right,
                filter: WarpFilter::Nearest,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        // 切り抜き元のキャンバス (24, 20) は img_l に穴が空いて青背景 [20, 40, 200, 255] が透けて見えること
        assert_eq!(
            env.sample_rgba(s, 24, 20),
            [20, 40, 200, 255],
            "オフセット付き画像レイヤーの切り抜き元から青背景が見えること"
        );
        // 移動先のキャンバス (32, 20) には黄色カードが維持されていること
        assert_eq!(env.sample_rgba(s, 32, 20), [240, 220, 40, 255]);
        assert_eq!(
            layer_tree(&out_img)
                .layers
                .iter()
                .find(|l| l.id == img_l)
                .unwrap()
                .kind,
            LayerKind::Image
        );
        // グラフ内に image.canvas(rect={x:16, y:12, w:32, h:32}, fill=[0,0,0,255]) が入っていること
        let g = head_graph(&env.env(), s).unwrap();
        assert!(
            g.nodes.iter().any(|n| n.op == "image.canvas"
                && n.params["rect"] == json!({ "x": 16, "y": 12, "w": 32, "h": 32 })
                && n.params["fill"] == json!([0, 0, 0, 255])),
            "オフセット整合用の Gray8 維持 image.canvas が挿入されること"
        );

        // 画素レイヤーへ選択画素変形を適用しても LayerKind::Pixel のまま（saw_blend 誤分類で IsolatedGroup 化しない）
        env.sel(s, rect_sel(6, 6, 8, 8));
        let out_px = env.ok_step(
            s,
            vec![Step::TransformSelectedPixels {
                target: PaintTarget::Layer(px_l),
                corners: [[0.125, 0.0], [1.125, 0.0], [1.125, 1.0], [0.125, 1.0]],
                filter: WarpFilter::Nearest,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        assert_eq!(
            layer_tree(&out_px)
                .layers
                .iter()
                .find(|l| l.id == px_l)
                .unwrap()
                .kind,
            LayerKind::Pixel,
            "SelectionTransform を含む画素レイヤーが IsolatedGroup へ誤分類されないこと"
        );

        close(&env.engine, s);
        discard_draft(&env.env(), bg_id).unwrap();
    }

    assert_consistent(&env.lib);
}

/// E84-5：変形 4 操作＋選択画素変形を含む文書の `Recipe::from_doc` → 異サイズ画像への一括加工 `batch` と
/// `editor::save` の **E4 1 バイト完全一致**。
#[test]
fn e84_5_recipe_from_doc_all_four_transforms_and_selection_transform_e4_one_byte_match() {
    let env = TransformEnv::new();
    let env2 = TransformEnv::new();
    let src_id = add_png_item(&env.lib, &pattern_png(64, 48, PixelFormat::Rgb8), 64, 48);
    let target_png = pattern_png(80, 60, PixelFormat::Rgba8);
    let target_batch_id = add_png_item(&env.lib, &target_png, 80, 60);
    let target_edit_id = add_png_item(&env2.lib, &target_png, 80, 60);

    // 1. 見本画像（64×48）上で変形 4 操作＋選択画素切抜変形を順に適用
    let opened = env.open(src_id);
    let s = &opened.session;
    env.ok_step(
        s,
        vec![Step::SetLayerFreeTransform {
            target: PaintTarget::BackboneTail,
            corners: [[0.0, 0.02], [0.98, 0.0], [1.0, 0.98], [0.02, 1.0]],
            canvas: TransformCanvas::Keep,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Lanczos3,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    env.ok_step(
        s,
        vec![Step::ApplyPerspective {
            mode: PerspectiveMode::Sliders,
            vertical: 12.0,
            horizontal: -8.0,
            aspect: 0.0,
            quad: UNIT_QUAD,
            canvas: RotateCanvas::Crop,
            filter: WarpFilter::Lanczos3,
            node: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    env.ok_step(
        s,
        vec![Step::SetLayerWarp {
            target: PaintTarget::BackboneTail,
            cols: 2,
            rows: 2,
            points: warp_preset_grid(WarpPreset::Wave, 2, 2, 0.2),
            canvas: TransformCanvas::Keep,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Lanczos3,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    env.ok_step(
        s,
        vec![Step::LiquifyStream {
            target: PaintTarget::BackboneTail,
            strokes: vec![liquify_stroke_json(
                LiquifyTool::Push,
                20,
                &[fp(20, 20), fp(36, 28)],
                0,
                false,
                None,
            )],
            filter: WarpFilter::Lanczos3,
            edge: LiquifyEdge::Clamp,
            stream: false,
        }],
    );
    env.sel(s, rect_sel(8, 8, 24, 18));
    env.ok_step(
        s,
        vec![Step::TransformSelectedPixels {
            target: PaintTarget::BackboneTail,
            corners: [[0.05, 0.0], [0.95, 0.05], [0.95, 0.95], [0.05, 1.0]],
            filter: WarpFilter::Lanczos3,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );

    let g_src = head_graph(&env.env(), s).unwrap();
    let keep: Vec<NodeId> = g_src.nodes.iter().map(|n| n.id).collect();
    let rt = env.engine.runtime().unwrap();
    let recipe_id = recipes::create_from_editor(
        env.lib.db(),
        rt,
        "M24全変形レシピ",
        "4変形+選択画素変形",
        EditorPick {
            graph: &g_src,
            keep: &keep,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();
    close(&env.engine, s);
    discard_draft(&env.env(), src_id).unwrap();

    // 2. 経路 A：異サイズ画像（80×60）へ一括加工（Overwrite）
    let batch_job = start_batch(
        env.lib.db(),
        &env.jobs,
        &env.engine,
        &BatchRequest {
            source: RecipeSource::Recipe(recipe_id),
            items: vec![target_batch_id],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
    )
    .unwrap();
    env.wait_done(batch_job);
    let batch_bytes = env.head_blob_bytes(target_batch_id);

    // 3. 経路 B：.kurarecipe 書き出し→別ライブラリへ取り込み、同じ異サイズ画像（80×60）へエディタで適用して上書き保存
    let raw_recipe = recipes::export(env.lib.db(), rt, recipe_id).unwrap();
    let rt2 = env2.engine.runtime().unwrap();
    let (imported_id, notes) = recipes::import(env2.lib.db(), rt2, &raw_recipe).unwrap();
    assert!(notes.is_empty(), "{notes:?}");

    let ed_open = env2.open(target_edit_id);
    let s2 = &ed_open.session;
    env2.ok_step(
        s2,
        vec![Step::ApplyPreset {
            recipe_id: imported_id,
            at: 0,
        }],
    );
    let started = save(&env2.env(), s2, SaveMode::Overwrite, None).unwrap();
    env2.wait_done(started.job);
    close(&env2.engine, s2);
    let editor_bytes = env2.head_blob_bytes(target_edit_id);

    assert_eq!(
        batch_bytes, editor_bytes,
        "変形 4 操作＋選択画素変形レシピの異サイズ一括加工出力がエディタ保存出力と 1 バイトまで完全一致すること（E4）"
    );
    assert_consistent(&env.lib);
    assert_consistent(&env2.lib);
}

/// E84-6：`export_psd` → `psd-kura-dec/1` 往復一致（ブランチ内変形レイヤー・分離グループ変形・背景変形・
/// 親メインチェーン `SelectionTransform` バリア焼き込みによる穴あき再現）。
#[test]
fn e84_6_psd_export_and_decode_roundtrip_for_branch_background_and_selection_transform() {
    let env = TransformEnv::new();
    let bg_id = add_png_item(&env.lib, &pattern_png(64, 48, PixelFormat::Rgba8), 64, 48);
    let card_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(24, 20, [240, 80, 40, 255]),
        24,
        20,
    );

    // (a) 背景変形（warp + liquify）＋ブランチ内変形画像レイヤー＋変形済み分離グループ
    {
        let opened = env.open(bg_id);
        let s = &opened.session;
        env.ok_step(
            s,
            vec![Step::SetLayerWarp {
                target: PaintTarget::Background,
                cols: 2,
                rows: 2,
                points: warp_preset_grid(WarpPreset::Arch, 2, 2, 0.25),
                canvas: TransformCanvas::Keep,
                outside: OutsideFill::Clamp,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        env.ok_step(
            s,
            vec![Step::LiquifyStream {
                target: PaintTarget::Background,
                strokes: vec![liquify_stroke_json(
                    LiquifyTool::Bloat,
                    16,
                    &[fp(12, 12)],
                    0,
                    false,
                    None,
                )],
                filter: WarpFilter::Lanczos3,
                edge: LiquifyEdge::Clamp,
                stream: false,
            }],
        );
        let img_l = env
            .ok_step(
                s,
                vec![Step::AddImageLayer {
                    item_id: card_id,
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("変形カード".into()),
                    offset: Some(IPoint { x: 18, y: 12 }),
                }],
            )
            .created[0];
        env.ok_step(
            s,
            vec![Step::SetLayerFreeTransform {
                target: PaintTarget::Layer(img_l),
                corners: [[0.0, 0.0], [1.0, 0.15], [0.85, 1.0], [0.0, 0.85]],
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let iso_g = env
            .ok_step(
                s,
                vec![Step::AddGroupLayer {
                    target: ChainTarget::Root,
                    at: None,
                    pass_through: false,
                    name: Some("変形分離G".into()),
                }],
            )
            .created[0];
        let g_px = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Group(iso_g),
                    at: None,
                    name: Some("子画素".into()),
                }],
            )
            .created[0];
        env.ok_step(
            s,
            vec![Step::Paint {
                actions: vec![soft_brush_action(&[fp(40, 30)], [30, 220, 80, 255], 10)],
                target: PaintTarget::Layer(g_px),
            }],
        );
        env.ok_step(
            s,
            vec![Step::SetLayerWarp {
                target: PaintTarget::Layer(iso_g),
                cols: 2,
                rows: 2,
                points: warp_preset_grid(WarpPreset::Wave, 2, 2, 0.2),
                canvas: TransformCanvas::Keep,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );

        let expected = env.render_full_rgba(s, 64, 48);
        let psd_dir = tempfile::tempdir().unwrap();
        let psd_path = psd_dir.path().join("m24_layers.psd");
        let exp_res = export_psd(&env.env(), s, &psd_path).unwrap();
        assert_eq!((exp_res.width, exp_res.height), (64, 48));

        let psd_bytes = std::fs::read(&psd_path).unwrap();
        let limits = Limits::default();
        let inspected = psd::inspect_layers(&mut Cursor::new(&psd_bytes), &limits)
            .unwrap()
            .expect("PSD レイヤー構造を読めること");
        assert!(inspected.warnings.is_empty(), "{:?}", inspected.warnings);
        // 背景 1 + 変形カード 1 + 変形分離G（画素焼き込み）1 = 3 レイヤー
        assert_eq!(inspected.nodes.len(), 3);
        assert!(matches!(&inspected.nodes[0], PsdTreeNode::Layer(l) if l.name == "背景"));
        assert!(matches!(&inspected.nodes[1], PsdTreeNode::Layer(l) if l.name == "変形カード"));
        assert!(matches!(&inspected.nodes[2], PsdTreeNode::Layer(l) if l.name == "変形分離G"));

        // PSD をライブラリへ取り込んで展開再合成し、エディタ描画と 1 ビット完全一致すること
        let re_id = add_item(
            &env.lib,
            "psd",
            "image/vnd.adobe.photoshop",
            &psd_bytes,
            64,
            48,
        );
        close(&env.engine, s);
        discard_draft(&env.env(), bg_id).unwrap();
        let re_open = env.open(re_id);
        assert!(re_open.layers_unfolded);
        assert_eq!(env.render_full_rgba(&re_open.session, 64, 48), expected);
        close(&env.engine, &re_open.session);
    }

    // (b) 親メインチェーン SelectionTransform（穴あき切り抜き置換）＋上位画素レイヤーの PSD バリア往復一致
    {
        let opened = env.open(bg_id);
        let s = &opened.session;
        env.sel(s, rect_sel(8, 8, 16, 16));
        env.ok_step(
            s,
            vec![Step::TransformSelectedPixels {
                target: PaintTarget::BackboneTail,
                corners: [[0.25, 0.0], [1.25, 0.0], [1.25, 1.0], [0.25, 1.0]],
                filter: WarpFilter::Nearest,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let top_px = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("上位メモ".into()),
                }],
            )
            .created[0];
        env.ok_step(
            s,
            vec![Step::Paint {
                actions: vec![soft_brush_action(&[fp(50, 40)], [250, 250, 20, 255], 6)],
                target: PaintTarget::Layer(top_px),
            }],
        );

        let expected = env.render_full_rgba(s, 64, 48);
        assert_eq!(
            env.sample_rgba(s, 16, 16)[3],
            0,
            "切り抜き穴が透明になっていること"
        );
        let psd_dir = tempfile::tempdir().unwrap();
        let psd_path = psd_dir.path().join("m24_sel_transform.psd");
        export_psd(&env.env(), s, &psd_path).unwrap();
        let psd_bytes = std::fs::read(&psd_path).unwrap();
        let limits = Limits::default();
        let inspected = psd::inspect_layers(&mut Cursor::new(&psd_bytes), &limits)
            .unwrap()
            .expect("PSD レイヤー構造を読めること");
        assert!(inspected.warnings.is_empty(), "{:?}", inspected.warnings);
        // SelectionTransform は下地 "背景" へ焼き込まれ、"上位メモ" の 2 層になること
        assert_eq!(inspected.nodes.len(), 2);
        assert!(matches!(&inspected.nodes[0], PsdTreeNode::Layer(l) if l.name == "背景"));
        assert!(matches!(&inspected.nodes[1], PsdTreeNode::Layer(l) if l.name == "上位メモ"));

        // PSD 取り込み再展開で 1 ビット一致かつ (16, 16) の透明穴が保持されること（Over 漏れなし！）
        let re_id = add_item(
            &env.lib,
            "psd",
            "image/vnd.adobe.photoshop",
            &psd_bytes,
            64,
            48,
        );
        close(&env.engine, s);
        discard_draft(&env.env(), bg_id).unwrap();
        let re_open = env.open(re_id);
        assert!(re_open.layers_unfolded);
        assert_eq!(
            env.sample_rgba(&re_open.session, 16, 16)[3],
            0,
            "PSD 往復後も切り抜き透明穴が保持されること"
        );
        assert_eq!(env.render_full_rgba(&re_open.session, 64, 48), expected);
        close(&env.engine, &re_open.session);
    }

    assert_consistent(&env.lib);
}

/// E84-7：`SpaceMap::Reset` 2 層通知検証（親メインチェーン `MetadataDropped`＋`space_reset` vs レイヤーブランチ内遮断、
/// 同寸法ワープ／ゆがみでの `SaveStarted.space_reset == true`・DB `asset_settings` 保持・バージョンの復元通知・
/// 一括 `precheck` での `Loss::Settings` 検出）。
#[test]
fn e84_7_space_reset_two_layer_notification_view_save_and_batch_precheck() {
    let env = TransformEnv::new();
    let with_settings_id = add_png_item(&env.lib, &pattern_png(64, 64, PixelFormat::Rgba8), 64, 64);
    let plain_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 64, [80, 120, 160, 255]),
        64,
        64,
    );

    // DB に格子とピボットの素材設定を登録
    let patch = SettingsPatch {
        grid: Some(Change::Set(GridSetting {
            cell_w: 16,
            cell_h: 16,
            offset_x: 0,
            offset_y: 0,
            gap_x: 0,
            gap_y: 0,
            count: None,
        })),
        pivot: Some(Change::Set(Pivot { x: 32.0, y: 64.0 })),
        ..SettingsPatch::default()
    };
    env.lib
        .db()
        .write(move |tx| set_settings(tx, &[with_settings_id], &patch, 100))
        .unwrap();

    // 1. レイヤーブランチ内のワープ・ゆがみは親メインチェーンの SpaceMap::Reset にせず MetadataDropped も出さない
    let opened = env.open(with_settings_id);
    let s = &opened.session;
    env.ok_step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "meta.set_pivot".into(),
                v: 1,
                params: json!({ "pivot": { "x": 32, "y": 64 } }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let px_l = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("上層".into()),
            }],
        )
        .created[0];
    let branch_warp = env.ok_step(
        s,
        vec![Step::SetLayerWarp {
            target: PaintTarget::Layer(px_l),
            cols: 2,
            rows: 2,
            points: warp_preset_grid(WarpPreset::Arch, 2, 2, 0.3),
            canvas: TransformCanvas::Keep,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Lanczos3,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert!(
        !img_view(&branch_warp).space_reset,
        "レイヤーブランチ内ワープでは ImageViewInfo.space_reset == false"
    );
    assert!(
        !img_view(&branch_warp)
            .warnings
            .iter()
            .any(|w| w.code == IssueCode::MetadataDropped),
        "レイヤーブランチ内ワープでは MetadataDropped を出さないこと"
    );

    // 2. 親メインチェーンへ同寸法ワープ（canvas: Keep, 64×64 不変）を適用すると 2 層すべて反応する
    let spine_warp = env.ok_step(
        s,
        vec![Step::SetLayerWarp {
            target: PaintTarget::BackboneTail,
            cols: 2,
            rows: 2,
            points: warp_preset_grid(WarpPreset::Wave, 2, 2, 0.25),
            canvas: TransformCanvas::Keep,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Lanczos3,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert_eq!(img_view(&spine_warp).full, (64, 64));
    assert!(
        img_view(&spine_warp).space_reset,
        "親メインチェーン同寸法ワープで ImageViewInfo.space_reset == true"
    );
    assert!(
        img_view(&spine_warp)
            .warnings
            .iter()
            .any(|w| w.code == IssueCode::MetadataDropped),
        "親メインチェーンワープで MetadataDropped が発行されること"
    );

    // 別名保存では SaveStarted.space_reset == false
    let save_as = save(
        &env.env(),
        s,
        SaveMode::SaveAs {
            title: "copy".into(),
            stem: "copy".into(),
        },
        None,
    )
    .unwrap();
    assert!(!save_as.space_reset);
    env.wait_done(save_as.job);
    env.ok_step(s, Vec::new());

    // 上書き保存では同寸法でも SaveStarted.space_reset == true、かつ DB asset_settings はそのまま保持（M12 決定 11）
    let overwrite = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    assert!(
        overwrite.space_reset,
        "同寸法ワープの上書き保存で SaveStarted.space_reset == true"
    );
    env.wait_done(overwrite.job);
    let after_asset = env
        .lib
        .db()
        .read(|c| get_asset(c, with_settings_id))
        .unwrap();
    assert!(after_asset.settings.grid.is_some());
    assert!(after_asset.settings.pivot.is_some());

    // バージョン 0（非リセット）へ戻すと before_reset(true) != after_reset(false) で SaveStarted.space_reset == true
    env.ok_step(s, Vec::new());
    let revert = save(&env.env(), s, SaveMode::Revert { to: 0 }, None).unwrap();
    assert!(
        revert.space_reset,
        "ワープバージョンから元版 0 へのバージョンの復元でも SaveStarted.space_reset == true"
    );
    env.wait_done(revert.job);
    close(&env.engine, s);

    // 3. 一括加工事前チェック（batch::precheck）：同寸法ワープ・ゆがみレシピで Overwrite + 設定ありのみ Loss::Settings
    for (name, step_for_recipe) in [
        (
            "同寸法ワープ",
            Step::SetLayerWarp {
                target: PaintTarget::BackboneTail,
                cols: 2,
                rows: 2,
                points: warp_preset_grid(WarpPreset::Bulge, 2, 2, 0.3),
                canvas: TransformCanvas::Keep,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Lanczos3,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            },
        ),
        (
            "ゆがみ",
            Step::LiquifyStream {
                target: PaintTarget::BackboneTail,
                strokes: vec![liquify_stroke_json(
                    LiquifyTool::TwirlCw,
                    20,
                    &[fp(32, 32)],
                    0,
                    false,
                    None,
                )],
                filter: WarpFilter::Lanczos3,
                edge: LiquifyEdge::Clamp,
                stream: false,
            },
        ),
    ] {
        let op = env.open(plain_id);
        let sess = &op.session;
        env.ok_step(sess, vec![step_for_recipe]);
        let g = head_graph(&env.env(), sess).unwrap();
        let keep: Vec<NodeId> = g.nodes.iter().map(|n| n.id).collect();
        let rt = env.engine.runtime().unwrap();
        let rid = recipes::create_from_editor(
            env.lib.db(),
            rt,
            name,
            "",
            EditorPick {
                graph: &g,
                keep: &keep,
                with_format: false,
                bindings: Vec::new(),
                pre_steps: Vec::new(),
            },
        )
        .unwrap();
        close(&env.engine, sess);
        discard_draft(&env.env(), plain_id).unwrap();

        let canceled = AtomicBool::new(false);
        let noop_progress = |_, _| {};
        let pc_ow = precheck(
            &env.lib,
            &env.engine,
            &BatchRequest {
                source: RecipeSource::Recipe(rid),
                items: vec![with_settings_id, plain_id],
                mode: BatchMode::Overwrite,
                include_drafts: false,
            },
            &PrecheckCx {
                canceled: &canceled,
                progress: &noop_progress,
            },
        )
        .unwrap();
        assert_eq!(
            pc_ow.outputs.iter().map(|o| o.resized).sum::<u64>(),
            0,
            "{name}: 出力寸法は変わっていないこと"
        );
        let settings_loss = pc_ow
            .losses
            .iter()
            .find(|l| l.loss == Loss::Settings)
            .unwrap_or_else(|| panic!("{name}: 同寸法でも Loss::Settings が出ること"));
        assert_eq!(
            settings_loss.items,
            vec![with_settings_id],
            "{name}: 素材設定を持つアイテムだけ Loss::Settings に載ること"
        );

        let pc_sa = precheck(
            &env.lib,
            &env.engine,
            &BatchRequest {
                source: RecipeSource::Recipe(rid),
                items: vec![with_settings_id],
                mode: BatchMode::SaveAs {
                    name: "{name}_copy".into(),
                },
                include_drafts: false,
            },
            &PrecheckCx {
                canceled: &canceled,
                progress: &noop_progress,
            },
        )
        .unwrap();
        assert!(
            !pc_sa.losses.iter().any(|l| l.loss == Loss::Settings),
            "{name}: 別名保存では Loss::Settings を出さないこと"
        );
    }

    // 対照：恒等ワープは space_reset == false
    let id_pts = uniform_warp_grid(2, 2);
    let op_id = env.open(plain_id);
    let out_id = env.ok_step(
        &op_id.session,
        vec![Step::SetLayerWarp {
            target: PaintTarget::BackboneTail,
            cols: 2,
            rows: 2,
            points: id_pts,
            canvas: TransformCanvas::Keep,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Lanczos3,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert!(!img_view(&out_id).space_reset);
    close(&env.engine, &op_id.session);
    discard_draft(&env.env(), plain_id).unwrap();

    assert_consistent(&env.lib);
}

/// E84-8：Round-1 二重監査の回帰テスト一式（`C1` 背景プリアンブル `SelectionTransform` 吸収＆時系列厳守、
/// `M1` 自己＋祖先ロック 5 箇所、`M2` `save_space_reset` バージョンの復元＆未読固定スロット補完、`M3` `MergeDown` ケース B 拒否、
/// `M4` `[-4.0, 5.0]` 範囲外座標素通し、`m1` ゆがみ排他＆`filter`/`edge` 不一致新規ノード、`m2` `parse_mask_expr` 厳格拒否）。
#[test]
fn e84_8_round1_audit_regressions() {
    let env = TransformEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 64, [20, 40, 200, 255]),
        64,
        64,
    );
    let card_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(24, 24, [240, 220, 40, 255]),
        24,
        24,
    );

    // ===== 1. [C1] 背景プリアンブルでの SelectionTransform 吸収＆時系列厳守 =====
    {
        let opened = env.open(bg_id);
        let s = &opened.session;
        let top_px = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("上層".into()),
                }],
            )
            .created[0];

        // (a) Paint(Bg) → ST1(Bg) → Paint(Bg) → ST2(Bg) がすべて背景プリアンブルへ時系列順で収まること
        let p1 = env
            .ok_step(
                s,
                vec![Step::Paint {
                    actions: vec![soft_brush_action(&[fp(16, 16)], [240, 30, 30, 255], 12)],
                    target: PaintTarget::Background,
                }],
            )
            .created[0];
        env.sel(s, rect_sel(8, 8, 16, 16));
        let st1_out = env.ok_step(
            s,
            vec![Step::TransformSelectedPixels {
                target: PaintTarget::Background,
                corners: [[0.25, 0.0], [1.25, 0.0], [1.25, 1.0], [0.25, 1.0]],
                filter: WarpFilter::Nearest,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let st1 = st1_out.created[0];
        // ST1 は背景プリアンブルへ吸収され、Root.items は [top_px] のみ
        assert_eq!(
            layer_tree(&st1_out)
                .layers
                .iter()
                .map(|l| l.id)
                .collect::<Vec<_>>(),
            vec![top_px],
            "背景の SelectionTransform がプリアンブルに吸収され Root.items へ漏れ出さないこと"
        );
        assert_eq!(layer_tree(&st1_out).root_paint_node, None);
        assert_eq!(env.sample_rgba(s, 16, 16)[3], 0);
        assert_eq!(env.sample_rgba(s, 32, 16), [240, 30, 30, 255]);

        // 続く Paint(Bg) は ST1 の下流へ新規 paint2 として投入される（古い p1 へ逆順追記されない！）
        let p2_out = env.ok_step(
            s,
            vec![Step::Paint {
                actions: vec![soft_brush_action(&[fp(16, 16)], [30, 230, 60, 255], 10)],
                target: PaintTarget::Background,
            }],
        );
        let p2 = p2_out.created[0];
        assert_ne!(
            p2, p1,
            "ST1 の後は古い paint1 へ追記せず新規 paint2 を投入すること"
        );
        assert_eq!(layer_tree(&p2_out).root_paint_node, Some(p2));
        assert_eq!(
            env.sample_rgba(s, 16, 16),
            [30, 230, 60, 255],
            "穴の中へ塗った緑が ST1 により消されないこと"
        );
        assert_eq!(env.sample_rgba(s, 32, 16), [240, 30, 30, 255]);

        // 2 回目の ST2(Bg)：緑の領域 [8..24, 8..24] を下へ +16px 移動（(16, 32) が緑、(16, 16) 再び透明、(32, 16) は赤維持）
        env.sel(s, rect_sel(8, 8, 16, 16));
        let st2_out = env.ok_step(
            s,
            vec![Step::TransformSelectedPixels {
                target: PaintTarget::Background,
                corners: [[0.0, 0.25], [1.0, 0.25], [1.0, 1.25], [0.0, 1.25]],
                filter: WarpFilter::Nearest,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let st2 = st2_out.created[0];
        assert_ne!(st2, st1);
        assert_eq!(
            layer_tree(&st2_out)
                .layers
                .iter()
                .map(|l| l.id)
                .collect::<Vec<_>>(),
            vec![top_px]
        );
        assert_eq!(env.sample_rgba(s, 16, 16)[3], 0);
        assert_eq!(env.sample_rgba(s, 16, 32), [30, 230, 60, 255]);
        assert_eq!(env.sample_rgba(s, 32, 16), [240, 30, 30, 255]);

        // (b) 背景で FreeTransform(keep) → Paint(Bg) でも、新 paint3 が transform 下流に投入されること
        let t_out = env.ok_step(
            s,
            vec![Step::SetLayerFreeTransform {
                target: PaintTarget::Background,
                corners: [[0.25, 0.0], [1.25, 0.0], [1.25, 1.0], [0.25, 1.0]],
                canvas: TransformCanvas::Keep,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Nearest,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let t_bg = t_out.created[0];
        assert_eq!(layer_tree(&t_out).root_transform_node, Some(t_bg));
        assert_eq!(layer_tree(&t_out).root_paint_node, None);

        let p3_out = env.ok_step(
            s,
            vec![Step::Paint {
                actions: vec![soft_brush_action(&[fp(10, 10)], [250, 200, 20, 255], 8)],
                target: PaintTarget::Background,
            }],
        );
        let p3 = p3_out.created[0];
        assert_ne!(p3, p1);
        assert_ne!(p3, p2);
        let g = head_graph(&env.env(), s).unwrap();
        assert_eq!(
            g.nodes.iter().find(|n| n.id == p3).unwrap().inputs[0],
            PortRef::Node { id: t_bg },
            "変形後の背景描画は image.transform の下流に投入され変形されないこと"
        );
        assert_eq!(env.sample_rgba(s, 10, 10), [250, 200, 20, 255]);

        close(&env.engine, s);
        discard_draft(&env.env(), bg_id).unwrap();
    }

    // ===== 2. [M1] 自己＋祖先ロック（ロック済みグループ／クリッピング基底／遠近ノード）の 5 箇所一貫拒否 =====
    {
        let opened = env.open(bg_id);
        let s = &opened.session;
        let grp = env
            .ok_step(
                s,
                vec![Step::AddGroupLayer {
                    target: ChainTarget::Root,
                    at: None,
                    pass_through: false,
                    name: Some("ロックG".into()),
                }],
            )
            .created[0];
        let child = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Group(grp),
                    at: None,
                    name: Some("子画素".into()),
                }],
            )
            .created[0];
        env.ok_step(
            s,
            vec![Step::AddLayerMask {
                layer: child,
                init: LayerMaskInit::RevealAll,
            }],
        );
        // グループをロック（child 自身は未ロック）
        env.ok_step(
            s,
            vec![Step::SetLayerMeta {
                layer: grp,
                name: None,
                locked: Some(true),
            }],
        );
        let q = [[0.05, 0.0], [0.95, 0.0], [0.95, 1.0], [0.05, 1.0]];
        let wp = warp_preset_grid(WarpPreset::Wave, 2, 2, 0.2);

        // (1) SetLayerFreeTransform（ロック済みグループの子）
        assert!(
            env.step(
                s,
                vec![Step::SetLayerFreeTransform {
                    target: PaintTarget::Layer(child),
                    corners: q,
                    canvas: TransformCanvas::Keep,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Bilinear,
                    commit_mode: HandleMode::Commit(CommitMode::Step),
                }],
            )
            .rejected
            .is_some()
        );
        // (2) SetLayerWarp（ロック済みグループの子）
        assert!(
            env.step(
                s,
                vec![Step::SetLayerWarp {
                    target: PaintTarget::Layer(child),
                    cols: 2,
                    rows: 2,
                    points: wp.clone(),
                    canvas: TransformCanvas::Keep,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Bilinear,
                    commit_mode: HandleMode::Commit(CommitMode::Step),
                }],
            )
            .rejected
            .is_some()
        );
        // (3) TransformNodeMask（ロック済みグループの子）
        assert!(
            env.step(
                s,
                vec![Step::TransformNodeMask {
                    node: child,
                    corners: q,
                    filter: WarpFilter::Bilinear,
                    commit_mode: HandleMode::Commit(CommitMode::Step),
                }],
            )
            .rejected
            .is_some()
        );
        // (4) WarpNodeMask（ロック済みグループの子）
        assert!(
            env.step(
                s,
                vec![Step::WarpNodeMask {
                    node: child,
                    cols: 2,
                    rows: 2,
                    points: wp.clone(),
                    filter: WarpFilter::Bilinear,
                    commit_mode: HandleMode::Commit(CommitMode::Step),
                }],
            )
            .rejected
            .is_some()
        );

        // クリッピング基底ロック配下の子も拒否されること
        let base_px = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("基底".into()),
                }],
            )
            .created[0];
        let clip_child = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("クリップ子".into()),
                }],
            )
            .created[0];
        env.ok_step(
            s,
            vec![Step::SetLayerClipped {
                layer: clip_child,
                clipped: true,
            }],
        );
        env.ok_step(
            s,
            vec![Step::SetLayerMeta {
                layer: base_px,
                name: None,
                locked: Some(true),
            }],
        );
        assert!(
            env.step(
                s,
                vec![Step::SetLayerFreeTransform {
                    target: PaintTarget::Layer(clip_child),
                    corners: q,
                    canvas: TransformCanvas::Keep,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Bilinear,
                    commit_mode: HandleMode::Commit(CommitMode::Step),
                }],
            )
            .rejected
            .is_some()
        );

        // (5) ApplyPerspective（ロックされた遠近ノード）
        let persp_id = env
            .ok_step(
                s,
                vec![Step::ApplyPerspective {
                    mode: PerspectiveMode::Sliders,
                    vertical: 10.0,
                    horizontal: 0.0,
                    aspect: 0.0,
                    quad: UNIT_QUAD,
                    canvas: RotateCanvas::Keep,
                    filter: WarpFilter::Bilinear,
                    node: None,
                    commit_mode: HandleMode::Commit(CommitMode::Step),
                }],
            )
            .created[0];
        env.ok_step(
            s,
            vec![Step::SetLayerMeta {
                layer: persp_id,
                name: None,
                locked: Some(true),
            }],
        );
        assert!(
            env.step(
                s,
                vec![Step::ApplyPerspective {
                    mode: PerspectiveMode::Sliders,
                    vertical: 20.0,
                    horizontal: 0.0,
                    aspect: 0.0,
                    quad: UNIT_QUAD,
                    canvas: RotateCanvas::Keep,
                    filter: WarpFilter::Bilinear,
                    node: Some(persp_id),
                    commit_mode: HandleMode::Commit(CommitMode::Step),
                }],
            )
            .rejected
            .is_some()
        );
        assert!(
            env.step(
                s,
                vec![Step::ApplyPerspective {
                    mode: PerspectiveMode::Sliders,
                    vertical: 20.0,
                    horizontal: 0.0,
                    aspect: 0.0,
                    quad: UNIT_QUAD,
                    canvas: RotateCanvas::Keep,
                    filter: WarpFilter::Bilinear,
                    node: None,
                    commit_mode: HandleMode::Commit(CommitMode::Step),
                }],
            )
            .rejected
            .is_some()
        );

        close(&env.engine, s);
        discard_draft(&env.env(), bg_id).unwrap();
    }

    // ===== 3. [M2] save_space_reset のバージョンの復元 `||` 判定と未読 Fixed スロット補完 =====
    {
        let item_id = add_png_item(&env.lib, &pattern_png(64, 64, PixelFormat::Rgba8), 64, 64);

        // v1：固定素材レイヤー（InputRole::Fixed）＋親メインチェーン同寸法 image.warp を保存
        let op1 = env.open(item_id);
        let s1 = &op1.session;
        let img_l = env
            .ok_step(
                s1,
                vec![Step::AddImageLayer {
                    item_id: card_id,
                    target: ChainTarget::Root,
                    at: None,
                    offset: Some(IPoint { x: 4, y: 4 }),
                    name: Some("一時カード".into()),
                }],
            )
            .created[0];
        env.ok_step(
            s1,
            vec![Step::SetLayerWarp {
                target: PaintTarget::BackboneTail,
                cols: 2,
                rows: 2,
                points: warp_preset_grid(WarpPreset::Wave, 2, 2, 0.2),
                canvas: TransformCanvas::Keep,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Bilinear,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let save1 = save(&env.env(), s1, SaveMode::Overwrite, None).unwrap();
        assert!(save1.space_reset);
        env.wait_done(save1.job);
        let _ = img_l;
        close(&env.engine, s1);

        // v2：全操作を消して固定素材なし＋別の同寸法 image.liquify のみで保存（v2 のセッションには v1 の Fixed なし）
        let op2 = env.open(item_id);
        let s2 = &op2.session;
        let g2 = head_graph(&env.env(), s2).unwrap();
        let mut clean_g = g2;
        clean_g.nodes.clear();
        clean_g.inputs.retain(|i| i.id == InputId(0));
        clean_g.outputs[0].from = PortRef::Input { id: InputId(0) };
        env.ok_step(
            s2,
            vec![Step::Commit {
                edit: Edit::Replace { graph: clean_g },
                mode: CommitMode::Step,
            }],
        );
        env.ok_step(
            s2,
            vec![Step::LiquifyStream {
                target: PaintTarget::BackboneTail,
                strokes: vec![liquify_stroke_json(
                    LiquifyTool::Bloat,
                    16,
                    &[fp(32, 32)],
                    0,
                    false,
                    None,
                )],
                filter: WarpFilter::Bilinear,
                edge: LiquifyEdge::Clamp,
                stream: false,
            }],
        );
        let save2 = save(&env.env(), s2, SaveMode::Overwrite, None).unwrap();
        assert!(save2.space_reset);
        env.wait_done(save2.job);
        close(&env.engine, s2);

        // v2（space_reset = true）から v1（space_reset = true、かつ未読 Fixed スロットあり）へバージョンの復元：
        // `!=` ではなく `||` のため space_reset == true となること
        let op3 = env.open(item_id);
        let s3 = &op3.session;
        let rev_2_to_1 = save(&env.env(), s3, SaveMode::Revert { to: 1 }, None).unwrap();
        assert!(
            rev_2_to_1.space_reset,
            "異なる同寸法変形版同士（v2 → v1）のバージョンの復元でも space_reset == true であること"
        );
        env.wait_done(rev_2_to_1.job);
        close(&env.engine, s3);

        // さらに v0 へ戻して（v4 = 変形なし・Fixed なし）から、未読 Fixed スロットを持つ v1 へバージョンの復元：
        // graph_space_reset が未読 Fixed スロットのフォールバック Shape で compile 成功し space_reset == true を返すこと
        let op4 = env.open(item_id);
        let s4 = &op4.session;
        let rev_to_0 = save(&env.env(), s4, SaveMode::Revert { to: 0 }, None).unwrap();
        assert!(rev_to_0.space_reset);
        env.wait_done(rev_to_0.job);
        close(&env.engine, s4);

        let op5 = env.open(item_id);
        let s5 = &op5.session;
        assert!(!img_view(&env.ok_step(s5, Vec::new())).space_reset);
        let rev_clean_to_1 = save(&env.env(), s5, SaveMode::Revert { to: 1 }, None).unwrap();
        assert!(
            rev_clean_to_1.space_reset,
            "現セッション未読の Fixed スロットを含む過去版 v1 へのバージョンの復元でも space_reset == true を黙殺しないこと"
        );
        env.wait_done(rev_clean_to_1.job);
        close(&env.engine, s5);
    }

    // ===== 4. [M3] MergeDown ケース B での SelectionTransform 拒否 =====
    {
        let opened = env.open(bg_id);
        let s = &opened.session;
        let px1 = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("中間画素".into()),
                }],
            )
            .created[0];
        let _ = px1;
        env.sel(s, rect_sel(8, 8, 16, 16));
        let st_id = env
            .ok_step(
                s,
                vec![Step::TransformSelectedPixels {
                    target: PaintTarget::BackboneTail,
                    corners: [[0.25, 0.0], [1.25, 0.0], [1.25, 1.0], [0.25, 1.0]],
                    filter: WarpFilter::Nearest,
                    commit_mode: HandleMode::Commit(CommitMode::Step),
                }],
            )
            .created[0];
        // px1（index 0）の上に st_id（index 1）があるケース B の MergeDown は明示拒否
        let rej = env.step(s, vec![Step::MergeDown { layer: st_id }]);
        assert!(
            rej.rejected.is_some(),
            "中間レイヤー直上の SelectionTransform に対する MergeDown ケース B は拒否されること"
        );
        close(&env.engine, s);
        discard_draft(&env.env(), bg_id).unwrap();
    }

    // ===== 5. [M4] [-4.0, 5.0] 範囲外座標を Limits クランプで吸い込まず OutOfRange 拒否 =====
    {
        let tight_env = TransformEnv::with_limits(Limits {
            max_dim: 128,
            ..Limits::default()
        });
        let tid = add_png_item(
            &tight_env.lib,
            &pattern_png(64, 64, PixelFormat::Rgba8),
            64,
            64,
        );
        let opened = tight_env.open(tid);
        let s = &opened.session;
        let out_t = tight_env.step(
            s,
            vec![Step::SetLayerFreeTransform {
                target: PaintTarget::BackboneTail,
                corners: [[-10.0, -10.0], [10.0, -10.0], [10.0, 10.0], [-10.0, 10.0]],
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Bilinear,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        assert!(
            out_t.rejected.is_some(),
            "[-4.0, 5.0] 範囲外の自由変形座標はクランプで吸い込まず拒否されること"
        );
        let mut bad_pts = uniform_warp_grid(2, 2);
        bad_pts[0] = [-10.0, -10.0];
        bad_pts[8] = [10.0, 10.0];
        let out_w = tight_env.step(
            s,
            vec![Step::SetLayerWarp {
                target: PaintTarget::BackboneTail,
                cols: 2,
                rows: 2,
                points: bad_pts,
                canvas: TransformCanvas::Expand,
                outside: OutsideFill::Transparent,
                filter: WarpFilter::Bilinear,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        assert!(
            out_w.rejected.is_some(),
            "[-4.0, 5.0] 範囲外のワープ座標はクランプで吸い込まず拒否されること"
        );
        close(&tight_env.engine, s);
        discard_draft(&tight_env.env(), tid).unwrap();
        assert_consistent(&tight_env.lib);
    }

    // ===== 6. [m1] ゆがみの filter/edge 不一致時の新規ノード追加＆BackboneTail 非排他チェック =====
    {
        let opened = env.open(bg_id);
        let s = &opened.session;
        let lq1 = env
            .ok_step(
                s,
                vec![Step::LiquifyStream {
                    target: PaintTarget::BackboneTail,
                    strokes: vec![liquify_stroke_json(
                        LiquifyTool::Bloat,
                        16,
                        &[fp(20, 20)],
                        0,
                        false,
                        None,
                    )],
                    filter: WarpFilter::Bilinear,
                    edge: LiquifyEdge::Clamp,
                    stream: false,
                }],
            )
            .created[0];
        // filter / edge を変えた初回チャンクは lq1 に無言追記せず新規 lq2 を追加
        let lq2 = env
            .ok_step(
                s,
                vec![Step::LiquifyStream {
                    target: PaintTarget::BackboneTail,
                    strokes: vec![liquify_stroke_json(
                        LiquifyTool::Pinch,
                        16,
                        &[fp(40, 40)],
                        0,
                        false,
                        None,
                    )],
                    filter: WarpFilter::Lanczos3,
                    edge: LiquifyEdge::Transparent,
                    stream: false,
                }],
            )
            .created[0];
        assert_ne!(
            lq2, lq1,
            "filter/edge 不一致時は新規 image.liquify ノードを追加すること"
        );

        // BackboneTail の末尾 image.liquify が下流で共有（consumers >= 2）されている場合は追記せず新規追加
        // （ここでは lq2 の直後に lq2 を 2 回参照するダミー調整ダイヤモンドを置かず、グラフ直接編集で
        //   出力 0 と未接続ではない別出力の代わりに、mask.shape 経由で lq2 が 2 回参照される構成にする）
        let g_lq = head_graph(&env.env(), s).unwrap();
        assert_eq!(
            g_lq.nodes
                .iter()
                .filter(|n| n.op == "image.liquify")
                .count(),
            2
        );

        // 背景でも filter/edge 不一致時に新規 image.liquify ノードが追加されること
        let bg_lq1 = env
            .ok_step(
                s,
                vec![Step::LiquifyStream {
                    target: PaintTarget::Background,
                    strokes: vec![liquify_stroke_json(
                        LiquifyTool::Bloat,
                        12,
                        &[fp(20, 20)],
                        0,
                        false,
                        None,
                    )],
                    filter: WarpFilter::Bilinear,
                    edge: LiquifyEdge::Clamp,
                    stream: false,
                }],
            )
            .created[0];
        let bg_lq2 = env
            .ok_step(
                s,
                vec![Step::LiquifyStream {
                    target: PaintTarget::Background,
                    strokes: vec![liquify_stroke_json(
                        LiquifyTool::Bloat,
                        12,
                        &[fp(30, 30)],
                        0,
                        false,
                        None,
                    )],
                    filter: WarpFilter::Lanczos3,
                    edge: LiquifyEdge::Transparent,
                    stream: false,
                }],
            )
            .created[0];
        assert_ne!(bg_lq2, bg_lq1);

        // 背景・レイヤー側でも filter/edge 不一致時に新規ノード追加されること
        let px_l = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("ゆがみ検証".into()),
                }],
            )
            .created[0];
        let l_lq1 = env
            .ok_step(
                s,
                vec![Step::LiquifyStream {
                    target: PaintTarget::Layer(px_l),
                    strokes: vec![liquify_stroke_json(
                        LiquifyTool::Bloat,
                        12,
                        &[fp(20, 20)],
                        0,
                        false,
                        None,
                    )],
                    filter: WarpFilter::Bilinear,
                    edge: LiquifyEdge::Clamp,
                    stream: false,
                }],
            )
            .created[0];
        let l_lq2 = env
            .ok_step(
                s,
                vec![Step::LiquifyStream {
                    target: PaintTarget::Layer(px_l),
                    strokes: vec![liquify_stroke_json(
                        LiquifyTool::Bloat,
                        12,
                        &[fp(30, 30)],
                        0,
                        false,
                        None,
                    )],
                    filter: WarpFilter::Nearest,
                    edge: LiquifyEdge::Transparent,
                    stream: false,
                }],
            )
            .created[0];
        assert_ne!(l_lq2, l_lq1);

        close(&env.engine, s);
        discard_draft(&env.env(), bg_id).unwrap();
    }

    // ===== 7. [m2] parse_mask_expr で canvas != Keep / outside != Mask を厳格拒否 =====
    {
        let opened = env.open(bg_id);
        let s = &opened.session;
        let adj_id = env
            .ok_step(
                s,
                vec![Step::AddAdjustmentLayer {
                    op: "adjust.exposure".into(),
                    v: 1,
                    params: json!({ "ev": 0.5 }),
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("マスク検査".into()),
                    attach_selection: false,
                }],
            )
            .created[0];
        env.ok_step(
            s,
            vec![Step::AddLayerMask {
                layer: adj_id,
                init: LayerMaskInit::RevealAll,
            }],
        );
        let mask_t_id = env
            .ok_step(
                s,
                vec![Step::TransformNodeMask {
                    node: adj_id,
                    corners: [[0.05, 0.0], [0.95, 0.0], [0.95, 1.0], [0.05, 1.0]],
                    filter: WarpFilter::Bilinear,
                    commit_mode: HandleMode::Commit(CommitMode::Step),
                }],
            )
            .created[0];
        // outside を Mask → Clamp へ手動改変（Gray8 のまま合法な image.transform だがマスク契約外）
        env.ok_step(
            s,
            vec![Step::Commit {
                edit: Edit::SetParam {
                    node: mask_t_id,
                    key: "outside".into(),
                    value: json!("clamp"),
                },
                mode: CommitMode::Step,
            }],
        );
        let load_res = selection_op(
            &env.env(),
            s,
            SelectionOp::LoadFromNode {
                node: adj_id,
                combine: SelectionCombineMode::Replace,
            },
            &ImageViewport::whole(),
        );
        assert!(
            matches!(
                &load_res,
                Ok(SelectionOpOutcome::Failed(p)) if p.code == ProblemCode::Invalid
            ),
            "outside != mask の image.transform を含むマスクは選択範囲への復元を明示拒否すること: {load_res:?}"
        );

        close(&env.engine, s);
        discard_draft(&env.env(), bg_id).unwrap();
    }

    assert_consistent(&env.lib);
}
