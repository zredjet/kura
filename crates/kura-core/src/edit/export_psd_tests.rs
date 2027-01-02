//! M22 段 4（E75）：`kura-core` レイヤー付き PSD 書き出し（調整焼き込み案 E1・エディタ未保存書き出し・
//! ライブラリ書き出し・パス境界・中止後片付け・狭予算拒否・`has_layered_items`）の結合テスト。

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use kura_engine::budget::Class;
use kura_engine::codec::CodecSet;
use kura_engine::codec::psd;
use kura_engine::doc::{DecodeOptions, FormatChoice, WorkingColorSpace};
use kura_engine::geom::{FixedRect, IPoint};
use kura_engine::imaging::color::{ColorSpace, standard_icc};
use kura_engine::monitor::CancelFlag;
use kura_engine::ops::layer::blend::LayerBlendMode;
use kura_engine::ops::mask::shape::{FillRule, ShapeKind};
use kura_engine::paint::{Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, RasterBuilder, Value};
use kura_engine::{EngineError, Limits, NoMonitor};
use kura_test_support::testfiles::{AseCel, AseFrame, AseLayer, FileGen};
use rusqlite::params;
use serde_json::json;

use crate::edit::editor::audio::handles::HandleMode;
use crate::edit::editor::layers::{ChainTarget, LayerMaskInit, LayerMode, PaintTarget};
use crate::edit::editor::selection::{SelectionCombineMode, SelectionOp};
use crate::edit::editor::view::ImageViewport;
use crate::edit::editor::{
    EditorEnv, EditorError, OpenRequest, SaveMode, Step, Viewport, cancel_export_psd, close,
    export_psd, open, save, selection_op, step,
};
use crate::edit::export_psd::export_graph_to_psd_file;
use crate::edit::save_tests::{assert_consistent, assert_done};
use crate::edit::services::fake::FakeEngineFactory;
use crate::edit::services::{EngineFactory, EngineServices};
use crate::edit::{ENGINE_WORK_DIR, EditHandler, RuntimeConfig};
use crate::export::{
    ExportHandler, ExportInput, ExportOptions, ExportResult, FormatTarget, has_layered_items,
    preview_entries, start_export,
};
use crate::jobs::{EventSink, JobId, JobKind, JobManager, JobRecord, JobState};
use crate::library::{Library, ledger};

const WAIT: Duration = Duration::from_secs(30);

struct PsdEnv {
    _dir: tempfile::TempDir,
    lib: Arc<Library>,
    jobs: JobManager,
    engine: Arc<EngineServices>,
}

impl PsdEnv {
    fn new() -> Self {
        Self::with_factory(Arc::new(FakeEngineFactory::default()))
    }

    fn with_factory(factory: Arc<dyn EngineFactory>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("psd.kuralib")).unwrap());
        let engine = Arc::new(EngineServices::new(
            factory,
            lib.layout().staging_dir().join(ENGINE_WORK_DIR),
        ));
        let sink: EventSink = Arc::new(|_| {});
        let jobs = JobManager::new(
            lib.clone(),
            vec![
                (JobKind::Edit, Arc::new(EditHandler::new(engine.clone()))),
                (
                    JobKind::Export,
                    Arc::new(ExportHandler::new(Some(engine.clone()))),
                ),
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
            library: &self.lib,
            jobs: &self.jobs,
            engine: &self.engine,
        }
    }

    fn add_item(&self, ext: &str, bytes: &[u8], w: i64, h: i64, title: &str) -> i64 {
        let hash = *blake3::hash(bytes).as_bytes();
        let dst = self.lib.layout().content_path(&hash, ext);
        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(&dst, bytes).unwrap();
        let size = bytes.len() as i64;
        let mime = match ext {
            "psd" => "image/vnd.adobe.photoshop",
            "ase" | "aseprite" => "image/x-aseprite",
            _ => "image/png",
        };
        let orig_name = format!("{title}.{ext}");
        let orig_path = format!("/tmp/{orig_name}");
        let ext_s = ext.to_string();
        let title_s = title.to_string();
        self.lib
            .db()
            .write(move |tx| {
                ledger::register(tx, &hash, &ext_s, size as u64, 1)?;
                tx.execute(
                    "INSERT INTO items (hash, ext, kind, mime, size_bytes, width, height, title, original_name, original_path,
                                        source_site, imported_at, updated_at, thumb_state, proxy_state, analysis_state)
                     VALUES (?1, ?2, 'image', ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'local', 1, 1,
                             'ready', 'not_needed', 'ready')",
                    params![&hash[..], ext_s, mime, size, w, h, title_s, orig_name, orig_path],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .unwrap()
    }

    fn wait_record(&self, id: JobId) -> JobRecord {
        assert!(
            self.jobs.wait_idle(WAIT),
            "ジョブ {id} が時間内に終わりませんでした"
        );
        self.jobs.get(id).unwrap()
    }

    fn wait_done(&self, id: JobId) {
        let rec = self.wait_record(id);
        assert_done(&rec);
    }

    fn ok_step(&self, session: &str, steps: Vec<Step>) -> crate::edit::editor::StepOutcome {
        let out = step(&self.env(), session, steps, &Viewport::whole()).unwrap();
        assert_eq!(
            out.rejected, None,
            "編集操作が拒否されました: {:?}",
            out.rejected
        );
        out
    }
}

impl Drop for PsdEnv {
    fn drop(&mut self) {
        self.engine.close_editor();
        self.jobs.shutdown();
    }
}

fn encode_png(img: &Image) -> Vec<u8> {
    CodecSet::pinned()
        .encode_bytes(
            &Value::Image(Arc::new(img.clone())),
            "png",
            &json!({}),
            &NoMonitor,
        )
        .unwrap()
        .0
}

fn make_gradient_rgba8(
    w: u32,
    h: u32,
    icc: Option<Arc<Vec<u8>>>,
    dpi: Option<(u32, u32)>,
) -> Image {
    let mut b = RasterBuilder::new(w, h, PixelFormat::Rgba8, None).unwrap();
    let mut row = vec![0u8; w as usize * 4];
    for y in 0..h {
        for x in 0..w {
            let off = x as usize * 4;
            let a = if x < 2 && y < 2 {
                0
            } else if x < 6 {
                180
            } else {
                255
            };
            if a == 0 {
                row[off..off + 4].fill(0);
            } else {
                row[off] = (30 + (x * 6) % 200) as u8;
                row[off + 1] = (50 + (y * 7) % 180) as u8;
                row[off + 2] = (180u32.saturating_sub(x * 3)) as u8;
                row[off + 3] = a;
            }
        }
        b.push_row(&row).unwrap();
    }
    Image {
        px: b.finish().unwrap(),
        meta: ImageMeta {
            icc,
            dpi,
            ..ImageMeta::default()
        },
    }
}

fn make_solid_patch(w: u32, h: u32, px: [u8; 4]) -> Image {
    Image {
        px: Raster::filled(w, h, PixelFormat::Rgba8, None, &px).unwrap(),
        meta: ImageMeta::default(),
    }
}

fn pen_stroke_json(color: [u8; 4], pts: &[(i64, i64)]) -> serde_json::Value {
    let action = PaintAction::Stroke {
        tool: Tool::Pen,
        brush: Brush {
            size: 5,
            shape: BrushShape::Circle,
        },
        color: Some(PaintColor::Rgba(color)),
        blend: Blend::Over,
        pixel_perfect: false,
        frame: 0,
        points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
    };
    serde_json::to_value(action).unwrap()
}

/// 開いているエディタの確定頭を等倍で描いて出力 `Image` を取得する（往復一致検証用）。
fn render_editor_head(env: &PsdEnv, session: &str) -> Image {
    let ed = env.engine.editor_for(session).unwrap();
    let (graph, output, inputs, shapes) = ed.snapshot_head_for_test();
    let plan = ed
        .runtime_for_test()
        .bulk(|e| e.compile(&graph, &shapes))
        .unwrap();
    let res = ed
        .runtime_for_test()
        .bulk(|e| e.render(&plan, &inputs, &NoMonitor))
        .unwrap();
    let Value::Image(img) = res
        .outputs
        .into_iter()
        .find(|o| o.id == output)
        .unwrap()
        .value
    else {
        panic!("expected image");
    };
    (*img).clone()
}

fn assert_pixels_exact(a: &Raster, b: &Raster, label: &str) {
    assert_eq!(a.width(), b.width(), "{label} width");
    assert_eq!(a.height(), b.height(), "{label} height");
    assert_eq!(a.format(), b.format(), "{label} format");
    for ty in 0..a.tiles_y() {
        for tx in 0..a.tiles_x() {
            assert_eq!(a.tile(tx, ty), b.tile(tx, ty), "{label} tile ({tx},{ty})");
        }
    }
}

#[test]
fn e75_core_editor_adjustment_baking_groups_clipping_p3_fixed_roundtrip() {
    let env = PsdEnv::new();
    let p3_icc = standard_icc(ColorSpace::DisplayP3);
    let base_img = make_gradient_rgba8(32, 24, Some(p3_icc.clone()), Some((300, 300)));
    let fixed_img = make_solid_patch(12, 10, [240, 120, 40, 200]);

    let base_id = env.add_item("png", &encode_png(&base_img), 32, 24, "base_p3");
    let fixed_id = env.add_item("png", &encode_png(&fixed_img), 12, 10, "sticker");

    let opened = open(
        &env.env(),
        &OpenRequest {
            item_id: base_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let s = &opened.session;

    // 1. 固定素材の画像レイヤー（offset=(6,4)・Screen・opacity=204/255=0.8）
    let r_img = env.ok_step(
        s,
        vec![Step::AddImageLayer {
            target: ChainTarget::Root,
            at: None,
            item_id: fixed_id,
            name: Some("ステッカー画像".into()),
            offset: Some(IPoint { x: 6, y: 4 }),
        }],
    );
    let img_layer_id = r_img.created[0];
    let _ = env.ok_step(
        s,
        vec![Step::SetLayerBlend {
            layer: img_layer_id,
            mode: Some(LayerMode::Blend(LayerBlendMode::Screen)),
            opacity: Some(204.0 / 255.0),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );

    // 2. 画素レイヤー＋ペン描画（Multiply・opacity=153/255=0.6・日本語＋絵文字名）
    let r_px = env.ok_step(
        s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("筆レイヤー🎨".into()),
        }],
    );
    let px_layer_id = r_px.created[0];
    let _ = env.ok_step(
        s,
        vec![
            Step::Paint {
                target: PaintTarget::Layer(px_layer_id),
                actions: vec![pen_stroke_json([20, 180, 230, 220], &[(4, 4), (24, 18)])],
            },
            Step::SetLayerBlend {
                layer: px_layer_id,
                mode: Some(LayerMode::Blend(LayerBlendMode::Multiply)),
                opacity: Some(153.0 / 255.0),
                commit_mode: HandleMode::Commit(CommitMode::Step),
            },
        ],
    );

    // 3. マスク付き調整レイヤー（adjust.exposure +0.75、Overlay、opacity=204/255=0.8、矩形選択からマスク作成）
    let _ = selection_op(
        &env.env(),
        s,
        SelectionOp::Shape {
            kind: ShapeKind::Rect,
            rect: FixedRect {
                x: 4 * 256,
                y: 3 * 256,
                w: 22 * 256,
                h: 16 * 256,
            },
            path: Vec::new(),
            fill_rule: FillRule::Evenodd,
            antialias: false,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
        &ImageViewport::whole(),
    )
    .unwrap();
    let r_adj = env.ok_step(
        s,
        vec![Step::AddAdjustmentLayer {
            target: ChainTarget::Root,
            at: None,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.75 }),
            name: Some("露出調整".into()),
            attach_selection: true,
        }],
    );
    let adj_id = r_adj.created[0];
    let _ = env.ok_step(
        s,
        vec![Step::SetLayerBlend {
            layer: adj_id,
            mode: Some(LayerMode::Blend(LayerBlendMode::Overlay)),
            opacity: Some(204.0 / 255.0),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );

    // 4. 追加調整レイヤー（通過グループ内配置用）＋分離グループ＋クリッピング＋マスク＆ロック
    let r_clip_adj = env.ok_step(
        s,
        vec![Step::AddAdjustmentLayer {
            target: ChainTarget::Root,
            at: None,
            op: "adjust.hsl".into(),
            v: 1,
            params: json!({ "hue": 35, "saturation": 35, "lightness": 0 }),
            name: Some("通過内色相".into()),
            attach_selection: false,
        }],
    );
    let clip_adj_id = r_clip_adj.created[0];
    let r_grp = env.ok_step(
        s,
        vec![Step::GroupLayers {
            layers: vec![img_layer_id, px_layer_id],
            name: Some("分離グループ".into()),
            pass_through: false,
        }],
    );
    let grp_id = r_grp.created[0];
    let _ = env.ok_step(
        s,
        vec![
            Step::SetLayerClipped {
                layer: adj_id,
                clipped: true,
            },
            Step::GroupLayers {
                layers: vec![clip_adj_id],
                name: Some("通過グループ".into()),
                pass_through: true,
            },
            Step::AddLayerMask {
                layer: grp_id,
                init: LayerMaskInit::RevealAll,
            },
            Step::SetLayerMeta {
                layer: grp_id,
                name: None,
                locked: Some(true),
            },
        ],
    );

    // 未保存編集中（dirty == true）の状態を記録
    let before_view = env.ok_step(s, vec![]);
    assert!(before_view.status.dirty);
    let rev_before = before_view.status.rev;
    let undo_before = before_view.status.can_undo;
    let ref_img = render_editor_head(&env, s);

    // レイヤー付き PSD 書き出し実行
    let out_psd = env._dir.path().join("exported_e1.psd");
    let exported = export_psd(&env.env(), s, &out_psd).unwrap();
    assert_eq!(exported.path, out_psd);
    assert_eq!(
        (exported.width, exported.height, exported.depth),
        (32, 24, 8)
    );
    assert!(exported.size_bytes > 0);
    assert!(exported.layer_count >= 5);

    // セッション状態（rev・dirty・Undo）および DB 台帳を一切汚していないこと
    let after_view = env.ok_step(s, vec![]);
    assert_eq!(after_view.status.rev, rev_before);
    assert!(after_view.status.dirty);
    assert_eq!(after_view.status.can_undo, undo_before);
    close(&env.engine, s);
    assert_consistent(&env.lib);

    // 書き出した PSD を構造検査：未対応警告 0 件・ICC Display P3・DPI 300×300
    let psd_bytes = std::fs::read(&out_psd).unwrap();
    let doc = psd::inspect_layers(&mut Cursor::new(&psd_bytes), &Limits::default())
        .unwrap()
        .expect("レイヤー付き PSD として展開できる");
    assert!(doc.warnings.is_empty(), "{:?}", doc.warnings);
    assert_eq!(doc.meta.dpi, Some((300, 300)));
    assert_eq!(
        doc.meta.icc.as_deref().map(Vec::as_slice),
        Some(p3_icc.as_slice())
    );

    // 書き出した PSD を別アイテムとして取り込み、レイヤー展開で開いて描いた結果が元と 1 ビット完全一致！
    let re_id = env.add_item("psd", &psd_bytes, 32, 24, "reimported_e1");
    let re_open = open(
        &env.env(),
        &OpenRequest {
            item_id: re_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    assert!(re_open.layers_unfolded);
    assert!(re_open.layer_import_warnings.is_empty());
    let re_img = render_editor_head(&env, &re_open.session);
    assert_pixels_exact(&ref_img.px, &re_img.px, "調整焼き込み E1 PSD 往復再合成");
    close(&env.engine, &re_open.session);
    assert_consistent(&env.lib);
}

#[test]
fn e75_core_geometry_barrier_crop_and_mask_erase_roundtrip() {
    let env = PsdEnv::new();
    let base_img = make_gradient_rgba8(32, 24, None, None);
    let item_id = env.add_item("png", &encode_png(&base_img), 32, 24, "crop_base");

    let opened = open(
        &env.env(),
        &OpenRequest {
            item_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let s = &opened.session;

    // 1. 単独 image.crop（バリア）のあとに画素レイヤーを追加
    let _ = env.ok_step(
        s,
        vec![Step::Commit {
            edit: kura_engine::session::Edit::AddNode {
                at: 0,
                op: "image.crop".into(),
                v: 1,
                params: json!({ "rect": { "x": 4, "y": 4, "w": 20, "h": 14 } }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let r_px = env.ok_step(
        s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("クロップ後描画".into()),
        }],
    );
    let px_id = r_px.created[0];
    let _ = env.ok_step(
        s,
        vec![Step::Paint {
            target: PaintTarget::Layer(px_id),
            actions: vec![pen_stroke_json([255, 80, 40, 255], &[(2, 2), (16, 10)])],
        }],
    );

    let ref_img = render_editor_head(&env, s);
    let out_psd = env._dir.path().join("cropped_layers.psd");
    let res = export_psd(&env.env(), s, &out_psd).unwrap();
    assert_eq!((res.width, res.height), (20, 14));
    assert_eq!(
        res.layer_count, 2,
        "クロップ済み背景＋クロップ後描画の 2 層"
    );
    close(&env.engine, s);

    let psd_bytes = std::fs::read(&out_psd).unwrap();
    let re_id = env.add_item("psd", &psd_bytes, 20, 14, "re_crop");
    let re_open = open(
        &env.env(),
        &OpenRequest {
            item_id: re_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    assert!(re_open.layers_unfolded);
    let re_img = render_editor_head(&env, &re_open.session);
    assert_pixels_exact(&ref_img.px, &re_img.px, "クロップバリア後 PSD 往復");
    close(&env.engine, &re_open.session);
}

#[test]
fn e75_core_path_guard_cancel_cleanup_and_tight_budget_refusal() {
    let env = PsdEnv::new();
    let img = make_gradient_rgba8(24, 24, None, None);
    let item_id = env.add_item("png", &encode_png(&img), 24, 24, "guard");
    let opened = open(
        &env.env(),
        &OpenRequest {
            item_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let s = &opened.session;

    // 1. ライブラリ内部への書き出しを拒否（直接パス・シンボリックリンク先とも）
    let inside = env.lib.layout().root().join("hack.psd");
    let err_in = export_psd(&env.env(), s, &inside).unwrap_err();
    assert!(matches!(err_in, EditorError::Invalid { .. }), "{err_in:?}");

    #[cfg(unix)]
    {
        let link = env._dir.path().join("sym_to_lib.psd");
        std::os::unix::fs::symlink(env.lib.layout().db_path(), &link).unwrap();
        let err_sym = export_psd(&env.env(), s, &link).unwrap_err();
        assert!(
            matches!(err_sym, EditorError::Invalid { .. }),
            "{err_sym:?}"
        );

        let dangling = env._dir.path().join("sym_dangling_to_lib.psd");
        std::os::unix::fs::symlink(env.lib.layout().root().join("new_evil.psd"), &dangling)
            .unwrap();
        let err_dang = export_psd(&env.env(), s, &dangling).unwrap_err();
        assert!(
            matches!(err_dang, EditorError::Invalid { .. }),
            "{err_dang:?}"
        );
    }

    // 2. 相対パス拒否
    let err_rel = export_psd(&env.env(), s, Path::new("relative.psd")).unwrap_err();
    assert!(
        matches!(err_rel, EditorError::Invalid { .. }),
        "{err_rel:?}"
    );

    // 3. 中止時は一時ファイルを残さず Canceled で戻る
    let ed = env.engine.editor_for(s).unwrap();
    let (graph, output, inputs, shapes) = ed.snapshot_head_for_test();
    let cancel_dir = env._dir.path().join("cancel_out");
    std::fs::create_dir_all(&cancel_dir).unwrap();
    let cancel_target = cancel_dir.join("canceled.psd");
    let cancel = CancelFlag::default();
    cancel.cancel();
    let err_c = export_graph_to_psd_file(
        ed.runtime_for_test(),
        &graph,
        output,
        &inputs,
        &shapes,
        &cancel_target,
        Class::Interactive,
        0,
        &cancel,
    )
    .unwrap_err();
    assert!(matches!(err_c, EngineError::Canceled), "{err_c:?}");
    assert!(!cancel_target.exists());
    assert_eq!(
        std::fs::read_dir(&cancel_dir).unwrap().count(),
        0,
        "中止後に .part 一時ファイルを一切残さない"
    );
    assert!(!cancel_export_psd(&env.env(), s), "実行中でなければ false");
    close(&env.engine, s);

    // 4. 狭予算ではパニックせず Limit/TooLarge で安全拒否
    struct TinyBudgetFactory;
    impl EngineFactory for TinyBudgetFactory {
        fn runtime_config(&self) -> RuntimeConfig {
            let mut cfg = FakeEngineFactory::default().runtime_config();
            cfg.budget = Some(64 * 1024); // 64 KiB
            cfg
        }
        fn codecs(&self, work_dir: &Path) -> CodecSet {
            FakeEngineFactory::default().codecs(work_dir)
        }
    }
    let tiny = PsdEnv::with_factory(Arc::new(TinyBudgetFactory));
    let big = make_gradient_rgba8(512, 512, None, None); // 1 MiB > 64 KiB
    let big_id = tiny.add_item("png", &encode_png(&big), 512, 512, "big");
    let dest_dir = tiny._dir.path().join("tiny_out");
    std::fs::create_dir_all(&dest_dir).unwrap();
    let job_id = start_export(
        &tiny.jobs,
        &ExportInput {
            dest: dest_dir.clone(),
            entries: vec![big_id],
            options: ExportOptions {
                image: FormatTarget::To {
                    format: "psd".into(),
                },
                ..ExportOptions::default()
            },
        },
    )
    .unwrap();
    let done = tiny.wait_record(job_id);
    assert_eq!(done.state, JobState::Done);
    let res: ExportResult = serde_json::from_str(done.result_json.as_deref().unwrap()).unwrap();
    assert_eq!(res.exported, 0);
    assert_eq!(
        res.failed, 1,
        "狭予算ではパニックせず 1 件失敗として安全終了"
    );
    assert_consistent(&tiny.lib);
}

#[test]
fn e75_core_library_export_layered_psd_mixed_and_has_layered_items() {
    let env = PsdEnv::new();
    let img_a = make_gradient_rgba8(24, 20, None, Some((150, 150)));
    let img_b = make_solid_patch(16, 16, [40, 200, 120, 255]);
    let item_a = env.add_item("png", &encode_png(&img_a), 24, 20, "layered_a");
    let item_b = env.add_item("png", &encode_png(&img_b), 16, 16, "plain_b");

    // Item C：未編集 1 コマ 2 層 Aseprite
    let ase_bytes = FileGen::Aseprite {
        w: 16,
        h: 16,
        depth: 32,
        flags: 1,
        transparent: 0,
        palette_len: 2,
        layers: vec![
            AseLayer {
                flags: 1,
                kind: 0,
                level: 0,
                blend: 0,
                opacity: 255,
            },
            AseLayer {
                flags: 1,
                kind: 0,
                level: 0,
                blend: 1, // Multiply
                opacity: 204,
            },
        ],
        frames: vec![AseFrame {
            duration: 100,
            cels: vec![
                AseCel {
                    layer: 0,
                    x: 0,
                    y: 0,
                    opacity: 255,
                    z: 0,
                    kind: 2,
                    w: 16,
                    h: 16,
                    link: 0,
                    flip: false,
                },
                AseCel {
                    layer: 1,
                    x: 2,
                    y: 2,
                    opacity: 255,
                    z: 0,
                    kind: 2,
                    w: 10,
                    h: 10,
                    link: 0,
                    flip: false,
                },
            ],
        }],
        tileset: None,
        tags: vec![],
        slices: vec![],
        seed: 7,
        opaque_palette: false,
    }
    .bytes()
    .unwrap();
    let item_c = env.add_item("ase", &ase_bytes, 16, 16, "sprite_c");

    // 編集前：Item A・B はレイヤーなし、Item C（1 コマ多層 Aseprite）はレイヤーあり
    let has = |entries: &[i64]| has_layered_items(&env.lib, Some(&env.engine), entries).unwrap();
    assert!(!has(&[item_a]));
    assert!(!has(&[item_b]));
    assert!(has(&[item_c]));

    // Item A へ画素レイヤー＋調整レイヤーを加えて上書き保存（バージョン 1 は平坦 PNG だが文書にレイヤーツリーを保持！）
    let opened = open(
        &env.env(),
        &OpenRequest {
            item_id: item_a,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let s = &opened.session;
    let r_px = env.ok_step(
        s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("上書き層".into()),
        }],
    );
    let _ = env.ok_step(
        s,
        vec![
            Step::Paint {
                target: PaintTarget::Layer(r_px.created[0]),
                actions: vec![pen_stroke_json([250, 50, 90, 220], &[(3, 3), (20, 16)])],
            },
            Step::AddAdjustmentLayer {
                target: ChainTarget::Root,
                at: None,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": -0.4 }),
                name: Some("暗め調整".into()),
                attach_selection: false,
            },
        ],
    );
    let ref_a = render_editor_head(&env, s);
    let saved = save(
        &env.env(),
        s,
        SaveMode::Overwrite,
        Some(FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        }),
    )
    .unwrap();
    env.wait_done(saved.job);
    close(&env.engine, s);

    // 上書き後（ヘッドファイル自体は PNG）でも Item A はレイヤー文書持ちとして判定される！
    assert!(has(&[item_a]));
    assert!(!has(&[item_b]));
    assert!(has(&[item_b, item_a]));

    // 書き出しプレビュー：拡張子が .psd になり convert = Some("psd")
    let opts = ExportOptions {
        image: FormatTarget::To {
            format: "psd".into(),
        },
        ..ExportOptions::default()
    };
    let preview = env
        .lib
        .db()
        .read(|c| preview_entries(c, &[item_a, item_b, item_c], &opts, None, 50))
        .unwrap();
    assert_eq!(preview.total, 3);
    assert_eq!(preview.names[0].name, "layered_a.psd");
    assert_eq!(preview.names[0].convert.as_deref(), Some("psd"));
    assert_eq!(preview.names[1].name, "plain_b.psd");
    assert_eq!(preview.names[2].name, "sprite_c.psd");

    // ライブラリ書き出しジョブを実行（レイヤー編集済み PNG + 平坦 PNG + 1 コマ多層 Aseprite 混在）
    let out_dir = env._dir.path().join("lib_export_psd");
    std::fs::create_dir_all(&out_dir).unwrap();
    let job_id = start_export(
        &env.jobs,
        &ExportInput {
            dest: out_dir.clone(),
            entries: vec![item_a, item_b, item_c],
            options: opts,
        },
    )
    .unwrap();
    env.wait_done(job_id);
    let done = env.wait_record(job_id);
    let res: ExportResult = serde_json::from_str(done.result_json.as_deref().unwrap()).unwrap();
    assert_eq!((res.exported, res.converted, res.failed), (3, 3, 0));
    assert!(res.manifest.is_some());

    // Item A の書き出し PSD：背景＋上書き層＋暗め調整（焼き込み）の 3 層を保ち再合成が 1 ビット一致！
    let psd_a = std::fs::read(out_dir.join("layered_a.psd")).unwrap();
    let doc_a = psd::inspect_layers(&mut Cursor::new(&psd_a), &Limits::default())
        .unwrap()
        .expect("Item A は多層 PSD");
    assert_eq!(doc_a.nodes.len(), 3);
    assert!(doc_a.warnings.is_empty());
    let re_a = env.add_item("psd", &psd_a, 24, 20, "re_lib_a");
    let op_a = open(
        &env.env(),
        &OpenRequest {
            item_id: re_a,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let got_a = render_editor_head(&env, &op_a.session);
    assert_pixels_exact(&ref_a.px, &got_a.px, "ライブラリ書き出し Item A 往復");
    close(&env.engine, &op_a.session);

    // Item B の書き出し PSD：1 層 PSD・平坦デコードが元と 1 ビット一致
    let psd_b = std::fs::read(out_dir.join("plain_b.psd")).unwrap();
    let doc_b = psd::inspect_layers(&mut Cursor::new(&psd_b), &Limits::default())
        .unwrap()
        .expect("Item B は 1 層 PSD");
    assert_eq!(doc_b.nodes.len(), 1);
    let (flat_b, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(&psd_b),
            "psd",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(flat_b_img) = flat_b else {
        panic!("image");
    };
    assert_pixels_exact(&img_b.px, &flat_b_img.px, "ライブラリ書き出し Item B");

    // Item C（1 コマ多層 Aseprite）の書き出し PSD：2 層展開されて保存され、再合成が Kura 展開 Aseprite と 1 ビット一致
    let psd_c = std::fs::read(out_dir.join("sprite_c.psd")).unwrap();
    let doc_c = psd::inspect_layers(&mut Cursor::new(&psd_c), &Limits::default())
        .unwrap()
        .expect("Item C は 2 層 PSD");
    assert_eq!(doc_c.nodes.len(), 2);
    let op_c_orig = open(
        &env.env(),
        &OpenRequest {
            item_id: item_c,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    assert!(op_c_orig.layers_unfolded);
    let ref_c = render_editor_head(&env, &op_c_orig.session);
    close(&env.engine, &op_c_orig.session);

    let re_c = env.add_item("psd", &psd_c, 16, 16, "re_lib_c");
    let op_c = open(
        &env.env(),
        &OpenRequest {
            item_id: re_c,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let got_c = render_editor_head(&env, &op_c.session);
    assert_pixels_exact(
        &ref_c.px,
        &got_c.px,
        "ライブラリ書き出し Aseprite->PSD 往復",
    );
    close(&env.engine, &op_c.session);

    assert_consistent(&env.lib);
}

fn budget_factory(budget_bytes: u64) -> Arc<dyn EngineFactory> {
    struct CustomBudgetFactory(u64);
    impl EngineFactory for CustomBudgetFactory {
        fn runtime_config(&self) -> RuntimeConfig {
            let mut cfg = FakeEngineFactory::default().runtime_config();
            cfg.budget = Some(self.0);
            cfg.preview_threads = Some(2);
            cfg.bulk_threads = Some(2);
            cfg
        }
        fn codecs(&self, work_dir: &Path) -> CodecSet {
            FakeEngineFactory::default().codecs(work_dir)
        }
    }
    Arc::new(CustomBudgetFactory(budget_bytes))
}

/// 監査 C1(a) 回帰：別スレッドの並行 Bulk リースが予算の大半を一時保持している状態から
/// ライブラリ `ExportHandler` でレイヤー付き PSD を書き出しても即 `Limit` にならず、
/// 協調待機後に 1 ビット一致の多層 PSD を完走できること。
#[test]
fn e75_core_c1a_concurrent_bulk_waits_cooperatively_without_false_limit() {
    let budget_bytes = 24 * 1024 * 1024; // 24 MiB
    let env = PsdEnv::with_factory(budget_factory(budget_bytes));
    let img = make_gradient_rgba8(64, 48, None, None);
    let item_id = env.add_item("png", &encode_png(&img), 64, 48, "concurrent_bulk");

    let opened = open(
        &env.env(),
        &OpenRequest {
            item_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let s = &opened.session;
    let r_px = env.ok_step(
        s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("並行テスト層".into()),
        }],
    );
    let _ = env.ok_step(
        s,
        vec![
            Step::Paint {
                target: PaintTarget::Layer(r_px.created[0]),
                actions: vec![pen_stroke_json([240, 80, 30, 230], &[(4, 4), (56, 40)])],
            },
            Step::AddAdjustmentLayer {
                target: ChainTarget::Root,
                at: None,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.35 }),
                name: Some("露出調整".into()),
                attach_selection: false,
            },
        ],
    );
    let ref_img = render_editor_head(&env, s);
    let saved = save(
        &env.env(),
        s,
        SaveMode::Overwrite,
        Some(FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        }),
    )
    .unwrap();
    env.wait_done(saved.job);
    close(&env.engine, s);

    // 並行 Bulk ジョブが予算のほぼ全量（23.5 MiB）を 120ms 保持したあと解放する
    let runtime = env.engine.runtime().unwrap().clone();
    let blocker = runtime
        .budget()
        .acquire(budget_bytes - 512 * 1024, Class::Bulk, &NoMonitor)
        .unwrap();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        drop(blocker);
    });

    let out_dir = tempfile::tempdir().unwrap();
    let opts = ExportOptions {
        image: FormatTarget::To {
            format: "psd".into(),
        },
        ..ExportOptions::default()
    };
    let job_id = start_export(
        &env.jobs,
        &ExportInput {
            dest: out_dir.path().to_path_buf(),
            entries: vec![item_id],
            options: opts,
        },
    )
    .unwrap();
    let rec = env.wait_record(job_id);
    releaser.join().unwrap();
    assert_done(&rec);

    let res: ExportResult = serde_json::from_str(rec.result_json.as_deref().unwrap()).unwrap();
    assert_eq!((res.exported, res.converted, res.failed), (1, 1, 0));
    let psd_bytes = std::fs::read(out_dir.path().join("concurrent_bulk.psd")).unwrap();
    let doc = psd::inspect_layers(&mut Cursor::new(&psd_bytes), &Limits::default())
        .unwrap()
        .expect("多層 PSD として書き出される");
    assert_eq!(doc.nodes.len(), 3);

    let re = env.add_item("psd", &psd_bytes, 64, 48, "re_concurrent");
    let op_re = open(
        &env.env(),
        &OpenRequest {
            item_id: re,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let got = render_editor_head(&env, &op_re.session);
    assert_pixels_exact(&ref_img.px, &got.px, "C1(a) 並行 Bulk 待機後の PSD 往復");
    close(&env.engine, &op_re.session);
    assert_consistent(&env.lib);
}

/// 監査 C1(b) 回帰：狭めの予算下でエディタのプレビューキャッシュを充填した状態から
/// `editor::export_psd` を呼んだとき、追い出し可能キャッシュを解放して `Limit` 自滅せず成功すること。
#[test]
fn e75_core_c1b_editor_export_psd_evicts_reclaimable_cache_under_tight_budget() {
    // 512×384 RGBA8 = 768 KiB / 枚。多段キャッシュで数 MiB 溜まる状態で予算 6 MiB に絞る
    let budget_bytes = 6 * 1024 * 1024;
    let env = PsdEnv::with_factory(budget_factory(budget_bytes));
    let img = make_gradient_rgba8(512, 384, None, None);
    let item_id = env.add_item("png", &encode_png(&img), 512, 384, "tight_editor_cache");

    let opened = open(
        &env.env(),
        &OpenRequest {
            item_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let s = &opened.session;

    // 複数レイヤー＋調整を投入してプレビューキャッシュを充填する
    let mut steps = Vec::new();
    for i in 0..3 {
        steps.push(Step::AddAdjustmentLayer {
            target: ChainTarget::Root,
            at: None,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.1 * f64::from(i + 1) }),
            name: Some(format!("調整 {i}")),
            attach_selection: false,
        });
    }
    let _ = env.ok_step(s, steps);
    // 100% 表示も踏んでキャッシュを増やす
    let _ = crate::edit::editor::view(&env.env(), s, &Viewport::whole()).unwrap();

    let usage_before = env.engine.runtime().unwrap().budget().usage().unwrap();
    assert!(
        usage_before.interactive > 0,
        "書き出し前にエディタキャッシュが予算を占有している"
    );

    let out_dir = tempfile::tempdir().unwrap();
    let out_psd = out_dir.path().join("tight_editor_out.psd");
    let exported = export_psd(&env.env(), s, &out_psd).unwrap();
    assert_eq!(
        (exported.width, exported.height, exported.depth),
        (512, 384, 8)
    );
    assert_eq!(exported.layer_count, 4);

    // 書き出し後もエディタセッション・キャッシュ外部登録は健全で、通常編集・再描画が続行できる
    let ref_img = render_editor_head(&env, s);
    close(&env.engine, s);

    // 4 層 PSD の再読込検証は標準予算環境で行い、狭予算で書き出した PSD の 1 ビット完全一致を確認する
    let verify_env = PsdEnv::new();
    let psd_bytes = std::fs::read(&out_psd).unwrap();
    let re = verify_env.add_item("psd", &psd_bytes, 512, 384, "re_tight_editor");
    let op_re = open(
        &verify_env.env(),
        &OpenRequest {
            item_id: re,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let got = render_editor_head(&verify_env, &op_re.session);
    assert_pixels_exact(
        &ref_img.px,
        &got.px,
        "C1(b) 狭予算キャッシュ解放後 PSD 往復",
    );
    close(&verify_env.engine, &op_re.session);
    assert_consistent(&env.lib);
    assert_consistent(&verify_env.lib);
}

/// 監査 C2 回帰：グループ（通過・分離）配下に置かれた単独バリア（`mask.erase`・半透明 `Rgba8` 上の
/// 単独 `adjust.invert`）を PSD 書き出ししても、消去穴の復活やアルファ二重加算が起きず
/// 読み戻し再合成が 1 ビット完全一致すること。
#[test]
fn e75_core_c2_grouped_standalone_barriers_preserve_exact_pixels() {
    let env = PsdEnv::new();
    // 半透明領域を含む RGBA8 元画像
    let base = make_gradient_rgba8(24, 24, None, Some((100, 180)));
    let item_id = env.add_item("png", &encode_png(&base), 24, 24, "grouped_barrier");

    // 1. 通過グループ配下の単独 mask.erase ＋ その上の通常画素レイヤー
    let opened = open(
        &env.env(),
        &OpenRequest {
            item_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let s = &opened.session;

    let _ = selection_op(
        &env.env(),
        s,
        SelectionOp::Shape {
            kind: ShapeKind::Rect,
            rect: FixedRect {
                x: 4 * 256,
                y: 4 * 256,
                w: 12 * 256,
                h: 12 * 256,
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
    let r_erase = env.ok_step(
        s,
        vec![Step::ApplySelectionErase {
            at: None,
            opacity: 1.0,
        }],
    );
    let erase_id = r_erase.created[0];
    // 単独 mask.erase を通過グループで包む
    let _ = env.ok_step(
        s,
        vec![Step::GroupLayers {
            layers: vec![erase_id],
            pass_through: true,
            name: Some("消去グループ".into()),
        }],
    );
    // グループの上に画素レイヤーを 1 枚追加
    let r_top = env.ok_step(
        s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("上乗せ層".into()),
        }],
    );
    let _ = env.ok_step(
        s,
        vec![Step::Paint {
            target: PaintTarget::Layer(r_top.created[0]),
            actions: vec![pen_stroke_json([20, 230, 120, 255], &[(1, 1), (3, 3)])],
        }],
    );
    let ref_erase = render_editor_head(&env, s);

    let out_dir = tempfile::tempdir().unwrap();
    let psd_erase_path = out_dir.path().join("grouped_erase.psd");
    let _ = export_psd(&env.env(), s, &psd_erase_path).unwrap();
    close(&env.engine, s);

    let psd_erase_bytes = std::fs::read(&psd_erase_path).unwrap();
    let re1 = env.add_item("psd", &psd_erase_bytes, 24, 24, "re_grouped_erase");
    let op_re1 = open(
        &env.env(),
        &OpenRequest {
            item_id: re1,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let got_erase = render_editor_head(&env, &op_re1.session);
    assert_pixels_exact(
        &ref_erase.px,
        &got_erase.px,
        "C2 通過グループ内 mask.erase 往復（消去穴が復活しない）",
    );
    close(&env.engine, &op_re1.session);

    // 2. 半透明 Rgba8 上の単独 adjust.invert を通過グループで包む（アルファ二重加算防止）
    let opened2 = open(
        &env.env(),
        &OpenRequest {
            item_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let s2 = &opened2.session;
    let r_inv = env.ok_step(
        s2,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.invert".into(),
                v: 1,
                params: json!({}),
                extra_inputs: Vec::new(),
                seed: Some(1),
            },
            mode: CommitMode::Step,
        }],
    );
    let inv_id = r_inv.created[0];
    let _ = env.ok_step(
        s2,
        vec![Step::GroupLayers {
            layers: vec![inv_id],
            pass_through: true,
            name: Some("反転グループ".into()),
        }],
    );
    let ref_inv = render_editor_head(&env, s2);
    let psd_inv_path = out_dir.path().join("grouped_invert_alpha.psd");
    let _ = export_psd(&env.env(), s2, &psd_inv_path).unwrap();
    close(&env.engine, s2);

    let psd_inv_bytes = std::fs::read(&psd_inv_path).unwrap();
    let re2 = env.add_item("psd", &psd_inv_bytes, 24, 24, "re_grouped_inv");
    let op_re2 = open(
        &env.env(),
        &OpenRequest {
            item_id: re2,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let got_inv = render_editor_head(&env, &op_re2.session);
    // 半透明（a = 180）と不透明（a = 255）は 1 ビット完全一致、完全透明（a = 0）は視覚的に完全透明（a = 0）一致
    // （adjust.invert は a = 0 の不可視 RGB を [255,255,255,0] へ反転するが、PSD 展開後の layer.blend は [0,0,0,0] へ正規化する）
    assert_eq!(
        (ref_inv.px.width(), ref_inv.px.height(), ref_inv.px.format()),
        (got_inv.px.width(), got_inv.px.height(), got_inv.px.format())
    );
    let mut saw_semitransparent = false;
    for ty in 0..ref_inv.px.tiles_y() {
        for tx in 0..ref_inv.px.tiles_x() {
            let a = ref_inv.px.tile(tx, ty);
            let b = got_inv.px.tile(tx, ty);
            for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
                assert_eq!(pa[3], pb[3], "アルファ値が完全一致（二重加算なし）");
                if pa[3] > 0 {
                    if pa[3] < 255 {
                        saw_semitransparent = true;
                    }
                    assert_eq!(pa, pb, "可視画素は 1 ビット完全一致");
                }
            }
        }
    }
    assert!(saw_semitransparent, "半透明画素を実際に検証した");
    close(&env.engine, &op_re2.session);
    assert_consistent(&env.lib);
}

/// 監査 M1 + M3 回帰：1 コマ多層 Aseprite を編集保存（v1）してからバージョン 0 へ戻した（v2, `doc_id = None`）
/// 状態でも、`has_layered_items` が `true` を返しライブラリ書き出しが多層 PSD として展開出力すること、
/// および 2 コマ Aseprite アニメは 128 バイトヘッダ判定で `false` となること。
#[test]
fn e75_core_m1_m3_reverted_v0_aseprite_and_multiframe_header_check() {
    let env = PsdEnv::new();
    let make_ase = |frames: usize| {
        FileGen::Aseprite {
            w: 16,
            h: 16,
            depth: 32,
            flags: 1,
            transparent: 0,
            palette_len: 2,
            layers: vec![
                AseLayer {
                    flags: 1,
                    kind: 0,
                    level: 0,
                    blend: 0,
                    opacity: 255,
                },
                AseLayer {
                    flags: 1,
                    kind: 0,
                    level: 0,
                    blend: 1,
                    opacity: 204,
                },
            ],
            frames: (0..frames)
                .map(|_| AseFrame {
                    duration: 100,
                    cels: vec![
                        AseCel {
                            layer: 0,
                            x: 0,
                            y: 0,
                            opacity: 255,
                            z: 0,
                            kind: 2,
                            w: 16,
                            h: 16,
                            link: 0,
                            flip: false,
                        },
                        AseCel {
                            layer: 1,
                            x: 2,
                            y: 2,
                            opacity: 255,
                            z: 0,
                            kind: 2,
                            w: 10,
                            h: 10,
                            link: 0,
                            flip: false,
                        },
                    ],
                })
                .collect(),
            tileset: None,
            tags: vec![],
            slices: vec![],
            seed: 19,
            opaque_palette: false,
        }
        .bytes()
        .unwrap()
    };
    let item_1f = env.add_item("ase", &make_ase(1), 16, 16, "ase_revert_1f");
    let item_2f = env.add_item("ase", &make_ase(2), 16, 16, "ase_anim_2f");

    // 2 コマアニメは 128 バイトヘッダ軽量判定で false、1 コマは true
    assert!(!has_layered_items(&env.lib, Some(&env.engine), &[item_2f]).unwrap());
    assert!(has_layered_items(&env.lib, Some(&env.engine), &[item_1f]).unwrap());

    // 1 コマ Aseprite を開いて平坦 1 枚編集（adjust.invert のみ）で v1 上書き保存 → バージョン 0 へ戻す（v2, doc_id = None）
    let opened = open(
        &env.env(),
        &OpenRequest {
            item_id: item_1f,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: true,
        },
    )
    .unwrap();
    let s = &opened.session;
    let _ = env.ok_step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.invert".into(),
                v: 1,
                params: json!({}),
                extra_inputs: Vec::new(),
                seed: Some(1),
            },
            mode: CommitMode::Step,
        }],
    );
    let saved_v1 = save(
        &env.env(),
        s,
        SaveMode::Overwrite,
        Some(FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        }),
    )
    .unwrap();
    env.wait_done(saved_v1.job);

    // v1 は layer.blend なしの線形 PNG 保存なので false
    assert!(!has_layered_items(&env.lib, Some(&env.engine), &[item_1f]).unwrap());

    // バージョン 0 へ戻す（v2: head.version == 2, head.doc_id == None）
    let reverted = save(&env.env(), s, SaveMode::Revert { to: 0 }, None).unwrap();
    env.wait_done(reverted.job);
    close(&env.engine, s);

    let head = env
        .lib
        .db()
        .read(|c| crate::edit::versions::head(c, item_1f))
        .unwrap()
        .unwrap();
    assert!(head.version >= 2, "バージョン 0 戻し後は head.version >= 2");
    assert!(
        has_layered_items(&env.lib, Some(&env.engine), &[item_1f]).unwrap(),
        "バージョン 0 戻し後の 1 コマ多層 Aseprite はレイヤーありと判定される"
    );

    // ライブラリ書き出しで 2 層 PSD として展開出力されること（平坦 1 層にならないこと）
    let out_dir = tempfile::tempdir().unwrap();
    let job_id = start_export(
        &env.jobs,
        &ExportInput {
            dest: out_dir.path().to_path_buf(),
            entries: vec![item_1f],
            options: ExportOptions {
                image: FormatTarget::To {
                    format: "psd".into(),
                },
                ..ExportOptions::default()
            },
        },
    )
    .unwrap();
    env.wait_done(job_id);
    let psd_bytes = std::fs::read(out_dir.path().join("ase_revert_1f.psd")).unwrap();
    let doc = psd::inspect_layers(&mut Cursor::new(&psd_bytes), &Limits::default())
        .unwrap()
        .expect("バージョン 0 戻し Aseprite は多層 PSD として書き出される");
    assert_eq!(doc.nodes.len(), 2);
    assert_consistent(&env.lib);
}

/// 監査 m4 補強：未保存エディタでの `MergeDown`＋Undo→Redo＋`SetWorkingColorSpace(DisplayP3)`、
/// オフセット付き `IsolatedGroup`（＋`ClippedBase`）、非表示調整レイヤー・非表示グループ往復、
/// および同時 `edit_export_psd` の `Busy` 拒否と完了後復帰を確認する。
#[test]
fn e75_core_m4_merge_undo_redo_offset_group_hidden_and_busy_recovery() {
    let env = PsdEnv::new();
    let bg = make_gradient_rgba8(32, 24, None, None);
    let item_id = env.add_item("png", &encode_png(&bg), 32, 24, "m4_complex");

    let opened = open(
        &env.env(),
        &OpenRequest {
            item_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let s = &opened.session;

    // 1. 作業色空間を Display P3 へ変更し、画素 2 層を MergeDown → Undo → Redo
    let _ = env.ok_step(
        s,
        vec![Step::Commit {
            edit: Edit::SetWorkingColorSpace {
                color_space: Some(WorkingColorSpace::DisplayP3),
            },
            mode: CommitMode::Step,
        }],
    );
    let r_p1 = env.ok_step(
        s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("下層".into()),
        }],
    );
    let r_p2 = env.ok_step(
        s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("上層".into()),
        }],
    );
    let _ = env.ok_step(
        s,
        vec![
            Step::Paint {
                target: PaintTarget::Layer(r_p1.created[0]),
                actions: vec![pen_stroke_json([220, 60, 40, 230], &[(2, 2), (16, 12)])],
            },
            Step::Paint {
                target: PaintTarget::Layer(r_p2.created[0]),
                actions: vec![pen_stroke_json([40, 120, 240, 210], &[(8, 4), (24, 18)])],
            },
        ],
    );
    let _ = env.ok_step(
        s,
        vec![Step::MergeDown {
            layer: r_p2.created[0],
        }],
    );
    let _ = env.ok_step(s, vec![Step::Undo, Step::Redo]);

    // 2. オフセット付き IsolatedGroup ＋ クリップ子レイヤー
    let r_gchild = env.ok_step(
        s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("分離子".into()),
        }],
    );
    let _ = env.ok_step(
        s,
        vec![Step::Paint {
            target: PaintTarget::Layer(r_gchild.created[0]),
            actions: vec![pen_stroke_json([245, 210, 30, 255], &[(4, 4), (12, 12)])],
        }],
    );
    let r_grp = env.ok_step(
        s,
        vec![Step::GroupLayers {
            layers: vec![r_gchild.created[0]],
            pass_through: false,
            name: Some("移動済み分離グループ".into()),
        }],
    );
    let grp_id = r_grp.created[0];
    let _ = env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: grp_id,
            offset: Some(IPoint { x: 6, y: 4 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let r_clip = env.ok_step(
        s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("クリップ子".into()),
        }],
    );
    let _ = env.ok_step(
        s,
        vec![
            Step::Paint {
                target: PaintTarget::Layer(r_clip.created[0]),
                actions: vec![pen_stroke_json([200, 30, 220, 255], &[(6, 4), (20, 18)])],
            },
            Step::SetLayerClipped {
                layer: r_clip.created[0],
                clipped: true,
            },
        ],
    );

    // 3. 非表示調整レイヤーと非表示グループ
    let r_hid_adj = env.ok_step(
        s,
        vec![Step::AddAdjustmentLayer {
            target: ChainTarget::Root,
            at: None,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 2.0 }),
            name: Some("非表示調整".into()),
            attach_selection: false,
        }],
    );
    let _ = env.ok_step(
        s,
        vec![Step::SetLayerVisible {
            layer: r_hid_adj.created[0],
            visible: false,
        }],
    );
    let r_hid_child = env.ok_step(
        s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("非表示グループ子".into()),
        }],
    );
    let _ = env.ok_step(
        s,
        vec![Step::Paint {
            target: PaintTarget::Layer(r_hid_child.created[0]),
            actions: vec![pen_stroke_json([10, 10, 10, 255], &[(0, 0), (30, 22)])],
        }],
    );
    let r_hid_grp = env.ok_step(
        s,
        vec![Step::GroupLayers {
            layers: vec![r_hid_child.created[0]],
            pass_through: false,
            name: Some("非表示グループ".into()),
        }],
    );
    let _ = env.ok_step(
        s,
        vec![Step::SetLayerVisible {
            layer: r_hid_grp.created[0],
            visible: false,
        }],
    );

    let ref_img = render_editor_head(&env, s);

    // 4. 同時 edit_export_psd の Busy 拒否と完了後の復帰
    let out_dir = tempfile::tempdir().unwrap();
    let out_psd = out_dir.path().join("m4_complex.psd");
    let out_psd2 = out_dir.path().join("m4_complex_2.psd");
    {
        // psd_export_cancel スロットが埋まっている間は Busy で拒否される
        let editor = env.engine.editor_for(s).unwrap();
        let mut slot = editor.psd_export_cancel_for_test().lock().unwrap();
        *slot = Some(Arc::new(CancelFlag::default()));
        drop(slot);
        let busy_err = export_psd(&env.env(), s, &out_psd2).unwrap_err();
        assert!(matches!(busy_err, EditorError::Busy(_)), "{busy_err:?}");
        assert!(!out_psd2.exists());
        *editor.psd_export_cancel_for_test().lock().unwrap() = None;
    }

    // 解放後は通常どおり成功し、Display P3 ICC・非表示フラグ・オフセット付き分離グループ＋クリップが往復一致
    let res = export_psd(&env.env(), s, &out_psd).unwrap();
    assert_eq!((res.width, res.height, res.depth), (32, 24, 8));
    close(&env.engine, s);

    let psd_bytes = std::fs::read(&out_psd).unwrap();
    let doc = psd::inspect_layers(&mut Cursor::new(&psd_bytes), &Limits::default())
        .unwrap()
        .expect("PSD 解析");
    assert_eq!(
        doc.meta.icc.as_deref().map(Vec::as_slice),
        Some(standard_icc(ColorSpace::DisplayP3).as_slice())
    );
    // 非表示調整・非表示グループが visible == false で保存されていること
    let mut saw_hidden_adj = false;
    let mut saw_hidden_grp = false;
    for node in &doc.nodes {
        match node {
            psd::PsdTreeNode::Layer(l) if l.name == "非表示調整" => {
                assert!(!l.visible);
                saw_hidden_adj = true;
            }
            psd::PsdTreeNode::Group(g) if g.name == "非表示グループ" => {
                assert!(!g.visible);
                saw_hidden_grp = true;
            }
            _ => {}
        }
    }
    assert!(saw_hidden_adj && saw_hidden_grp);

    let re = env.add_item("psd", &psd_bytes, 32, 24, "re_m4_complex");
    let op_re = open(
        &env.env(),
        &OpenRequest {
            item_id: re,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let got = render_editor_head(&env, &op_re.session);
    assert_pixels_exact(
        &ref_img.px,
        &got.px,
        "m4 MergeDown+Undo/Redo+P3+移動分離グループ+クリップ+非表示 往復",
    );
    close(&env.engine, &op_re.session);
    assert_consistent(&env.lib);
}

#[test]
fn m27_2_resolve_output_meta_inherits_spatial_meta_for_identity_wrapped_group() {
    use crate::edit::export_psd::resolve_save_output_meta;
    use kura_engine::doc::{
        Graph, InputId, InputRole, LayerRole, Node, NodeId, NodeMeta, OutputId, OutputSpec, PortRef,
    };
    use kura_engine::geom::IPoint;
    use kura_engine::value::{Grid, Image, ImageMeta, PixelFormat, Raster, Value};

    let make_meta_img = |w: u32, h: u32, grid: Option<Grid>, pivot: Option<IPoint>| {
        let px = Raster::from_rows(
            w,
            h,
            PixelFormat::Rgba8,
            None,
            &vec![200u8; (w * h * 4) as usize],
        )
        .unwrap();
        Image {
            px,
            meta: ImageMeta {
                grid,
                pivot,
                ..ImageMeta::default()
            },
        }
    };
    let grid = Grid {
        cell_w: 8,
        cell_h: 8,
        offset_x: 0,
        offset_y: 0,
        gap_x: 0,
        gap_y: 0,
    };
    let pivot = IPoint { x: 8, y: 8 };
    let primary_img = Arc::new(make_meta_img(16, 16, Some(grid), Some(pivot)));
    let out_val = Value::Image(Arc::new(make_meta_img(16, 16, None, None)));

    let build_graph = |fx: Option<bool>| Graph {
        schema: kura_engine::doc::SCHEMA,
        rules: kura_engine::doc::RULES,
        next_id: 10,
        inputs: vec![kura_engine::doc::InputSlot {
            id: InputId(0),
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        }],
        nodes: {
            let mut nodes = vec![
                Node {
                    id: NodeId(1),
                    op: "image.blank".into(),
                    v: 1,
                    params: json!({ "width": 16, "height": 16, "format": "rgba8", "color": [0, 0, 0, 0] }),
                    inputs: Vec::new(),
                    seed: 1,
                    enabled: true,
                    meta: None,
                },
                Node {
                    id: NodeId(2),
                    op: "image.blank".into(),
                    v: 1,
                    params: json!({ "width": 16, "height": 16, "format": "rgba8", "color": [0, 0, 0, 0] }),
                    inputs: Vec::new(),
                    seed: 2,
                    enabled: true,
                    meta: None,
                },
                Node {
                    id: NodeId(3),
                    op: "layer.blend".into(),
                    v: 2,
                    params: json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
                    inputs: vec![
                        PortRef::Node { id: NodeId(2) },
                        PortRef::Input { id: InputId(0) },
                    ],
                    seed: 3,
                    enabled: true,
                    meta: Some(NodeMeta {
                        name: None,
                        locked: false,
                        role: Some(LayerRole::Image),
                    }),
                },
            ];
            let group_top = if let Some(enabled) = fx {
                nodes.push(Node {
                    id: NodeId(4),
                    op: "layer.effects".into(),
                    v: 1,
                    params: json!({
                        "stroke": null,
                        "dropShadow": null,
                        "outerGlow": null,
                        "innerGlow": { "enabled": true, "color": [255, 255, 255, 255], "opacity": 80, "blur": 4, "choke": 0 }
                    }),
                    inputs: vec![PortRef::Node { id: NodeId(3) }],
                    seed: 4,
                    enabled,
                    meta: None,
                });
                PortRef::Node { id: NodeId(4) }
            } else {
                PortRef::Node { id: NodeId(3) }
            };
            nodes.push(Node {
                id: NodeId(5),
                op: "layer.blend".into(),
                v: 2,
                params: json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
                inputs: vec![PortRef::Node { id: NodeId(1) }, group_top],
                seed: 5,
                enabled: true,
                meta: Some(NodeMeta { name: None, locked: false, role: Some(LayerRole::IsolatedGroup) }),
            });
            nodes
        },
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(5) },
            format: kura_engine::doc::FormatChoice::Keep,
            quantize: None,
            expand: kura_engine::doc::Expand::One,
        }],
        working_color_space: None,
    };

    let rt = crate::edit::EngineRuntime::new(&crate::edit::RuntimeConfig::default()).unwrap();
    let shapes =
        std::collections::BTreeMap::from([(InputId(0), Value::Image(primary_img.clone()).shape())]);
    let inputs = std::collections::BTreeMap::from([(
        InputId(0),
        kura_engine::render::InputValue {
            value: Value::Image(primary_img),
            source: kura_engine::Digest([1; 32]),
        },
    )]);

    // 効果なし & 無効効果：grid / pivot を継承
    for fx in [None, Some(false)] {
        let g = build_graph(fx);
        let plan = rt.preview(|e| e.compile(&g, &shapes)).unwrap();
        let resolved = resolve_save_output_meta(&g, &plan, OutputId(0), &inputs, &out_val)
            .expect("恒等単一子分離グループなら空間メタデータを継承すること");
        let Value::Image(img) = resolved else {
            panic!("Value::Image のはず");
        };
        assert_eq!(img.meta.grid, Some(grid), "fx={fx:?}");
        assert_eq!(img.meta.pivot, Some(pivot), "fx={fx:?}");
    }

    // 有効効果（pad==0 の innerGlow のみでも）：継承しない
    let g_fx = build_graph(Some(true));
    let plan_fx = rt.preview(|e| e.compile(&g_fx, &shapes)).unwrap();
    assert!(
        resolve_save_output_meta(&g_fx, &plan_fx, OutputId(0), &inputs, &out_val).is_none(),
        "有効な layer.effects 付き分離グループでは空間メタデータを継承しないこと"
    );
}
