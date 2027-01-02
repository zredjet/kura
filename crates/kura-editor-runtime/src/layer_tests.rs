//! M22 段 2 結合・受け入れテスト（E73・E33・E4・`unreferenced == 0`）。
//!
//! - 4 種レイヤー（画素・画像・調整・分離／通過グループ）と `LayerTree`、既存単独線形操作の 1 操作昇格
//! - `ChainTarget::{Root, Group, Clip}` チェーン編集（追加・複製 0 B 共有・削除・階層跨ぎ移動・循環／深さ 65 拒否・グループ化／解除・通過⇔分離 1 操作変換）
//! - クリッピング座標不変条件（`B0`＋`L0_place`＋`atop`）・自動解体・グループ／クリップ内マスク編集（`AddLayerMask`・`RemoveLayerMask`・`PaintNodeMask`・`LoadFromNode`・`mask_view`）
//! - 画素レイヤー描画ルーティング（累積 `offset` 逆写像・`image.resize` 後下流 `paint.actions` 監査 M1・ロック／非画素拒否）
//! - 軸平行拡大縮小（`SetMultiParams`）・通過グループ一括移動（`offset`＋`mask.shape` `rect`/`path`、分離グループ子二重移動なし 監査 M5）
//! - 結合（`MergeDown`・`MergeLayers`）・平坦化（`FlattenLayers`）：8/16bit・Display P3 1 ビット一致、1 Undo 復元、全ライフサイクルでの `assert_consistent`（`unreferenced == 0`）＋ E4 一致
//! - レイヤーサムネイル `edit_layer_thumb`・`tile::serve_layer`（96px 最も粗いレベル・透明 404 vs 不透明黒 `Tile::Zero` 200・lock-free・32 MiB LRU・`relieve()` 優先解放）

use std::sync::Arc;
use std::time::Duration;

use kura_engine::NoMonitor;
use kura_engine::budget::Class;
use kura_engine::codec::CodecSet;
use kura_engine::doc::{DecodeOptions, NodeId, PortRef, WorkingColorSpace};
use kura_engine::geom::{FixedRect, IPoint};
use kura_engine::imaging::color::{ColorSpace, standard_icc};
use kura_engine::ops::layer::blend::LayerBlendMode;
use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
use kura_engine::ops::mask::shape::{FillRule, ShapeKind};
use kura_engine::paint::{
    Blend, Brush, BrushShape, FixedPointList, PaintAction, PaintColor, PointList, Tool,
};
use kura_engine::render::region::PartialValue;
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use rusqlite::params;
use serde_json::json;

use super::audio::handles::HandleMode;
use super::layers::{PUBLISHED_LAYER_THUMB_MAX_BYTES, PublishedLayerThumb};
use super::*;
use kura_core::edit::{ENGINE_WORK_DIR, EditHandler};
use kura_core::jobs::{EventSink, JobKind};
use kura_core::library::Library;
use kura_core_test_support::FakeEngineFactory;
use kura_core_test_support::{assert_consistent, assert_done};

const WAIT: Duration = Duration::from_secs(60);

struct LayerEnv {
    _dir: tempfile::TempDir,
    lib: Arc<Library>,
    jobs: JobManager,
    engine: Arc<EngineServices>,
}

impl LayerEnv {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let engine = Arc::new(EngineServices::new(
            Arc::new(FakeEngineFactory::default()),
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

    fn open_draft(&self, item_id: i64) -> Opened {
        open(
            &self.env(),
            &OpenRequest {
                item_id,
                viewport: Viewport::whole(),
                from_draft: true,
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

fn add_png_item(lib: &Library, bytes: &[u8], w: i64, h: i64) -> i64 {
    let hash = *blake3::hash(bytes).as_bytes();
    let path = lib.layout().content_path(&hash, "png");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    let size = bytes.len() as i64;
    lib.db()
        .write(move |tx| {
            kura_core::library::ledger::register(tx, &hash, "png", size as u64, 1)?;
            tx.execute(
                "INSERT INTO items (hash, ext, kind, mime, size_bytes, width, height, title, original_name, original_path,
                                    source_site, imported_at, updated_at, thumb_state, proxy_state, analysis_state)
                 VALUES (?1, 'png', 'image', 'image/png', ?2, ?3, ?4, '絵', '絵.png', '/src/絵.png', 'local', 1, 1,
                         'ready', 'not_needed', 'ready')",
                params![&hash[..], size, w, h],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
}

fn solid_rgba8_png(w: u32, h: u32, rgba: [u8; 4], icc: Option<Arc<Vec<u8>>>) -> Vec<u8> {
    let mut rows = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        rows.extend_from_slice(&rgba);
    }
    let px = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &rows).unwrap();
    encode_png(&Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta {
            icc,
            ..ImageMeta::default()
        },
    })))
}

fn solid_rgba16_png(w: u32, h: u32, rgba: [u16; 4]) -> Vec<u8> {
    let mut rows = Vec::with_capacity((w * h * 8) as usize);
    for _ in 0..(w * h) {
        for c in rgba {
            rows.extend_from_slice(&c.to_le_bytes());
        }
    }
    let px = Raster::from_rows(w, h, PixelFormat::Rgba16, None, &rows).unwrap();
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

fn pen_stroke(pts: &[(i64, i64)], rgba: [u8; 4], size: u8) -> Json {
    serde_json::to_value(PaintAction::Stroke {
        tool: Tool::Pen,
        color: Some(PaintColor::Rgba(rgba)),
        blend: Blend::Replace,
        brush: Brush {
            shape: BrushShape::Square,
            size,
        },
        pixel_perfect: false,
        frame: 0,
        points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
    })
    .unwrap()
}

fn mask_stroke(pts: &[(i64, i64)], mode: MaskPaintMode, size: u8) -> Json {
    serde_json::to_value(MaskPaintAction {
        mode,
        value: 255,
        brush: Brush {
            shape: BrushShape::Square,
            size,
        },
        points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
    })
    .unwrap()
}

fn image_view(out: &StepOutcome) -> &ImageViewInfo {
    match &out.view {
        ViewOutcome::Shown(ViewInfo::Image(v)) => v,
        other => panic!("画像表示ではありません: {other:?}"),
    }
}

fn layer_tree(out: &StepOutcome) -> &LayerTree {
    image_view(out)
        .layers
        .as_ref()
        .expect("LayerTree が返りませんでした")
}

fn find_layer(tree: &LayerTree, id: NodeId) -> &LayerSummary {
    tree.layers
        .iter()
        .find(|l| l.id == id)
        .unwrap_or_else(|| panic!("レイヤー {} が見つかりません", id.0))
}

/// 1. 4 種レイヤー・`LayerTree`・既存単独線形操作の 1 操作昇格・`SetLayerMeta` 0 タイル再描画・ロック保護・可視切替。
#[test]
fn e73_four_layer_kinds_tree_meta_and_standalone_promotion() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 48, [80, 100, 120, 255], None),
        64,
        48,
    );
    let p3_icc = standard_icc(ColorSpace::DisplayP3).clone();
    let img_item = add_png_item(
        &env.lib,
        &solid_rgba8_png(16, 16, [240, 20, 40, 255], Some(p3_icc)),
        16,
        16,
    );

    let opened = env.open(bg_id);
    let s = &opened.session;
    assert_eq!(layer_tree(&opened.outcome).canvas, (64, 48));
    assert!(layer_tree(&opened.outcome).layers.is_empty());

    // 既存 M19/M21 の単独線形操作を 1 個追加 → LayerTree に standalone=true の Adjustment として現れる
    let add_standalone = env.ok_step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 1.0 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let exp_id = add_standalone.created[0];
    let st_layer = find_layer(layer_tree(&add_standalone), exp_id);
    assert_eq!(st_layer.kind, LayerKind::Adjustment);
    assert!(st_layer.standalone);
    assert_eq!(st_layer.op_name.as_deref(), Some("adjust.exposure"));

    // 単独線形操作の合成モード／不透明度を変更 → 1 Undo 単位で layer.blend ダイヤモンドへ昇格
    let promoted = env.ok_step(
        s,
        vec![Step::SetLayerBlend {
            layer: exp_id,
            mode: Some(LayerMode::Blend(LayerBlendMode::Screen)),
            opacity: Some(0.5),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let promoted_id = promoted.created[0];
    let p_layer = find_layer(layer_tree(&promoted), promoted_id);
    assert!(!p_layer.standalone);
    assert_eq!(p_layer.kind, LayerKind::Adjustment);
    assert_eq!(p_layer.mode, LayerMode::Blend(LayerBlendMode::Screen));
    assert!((p_layer.opacity - 0.5).abs() < 1e-12);
    // 1 Undo で元の単独線形操作へ戻る
    let undone = env.ok_step(s, vec![Step::Undo]);
    assert!(find_layer(layer_tree(&undone), exp_id).standalone);

    // 4 種レイヤー（画素・画像［広色域 Display P3 自動昇格］・調整［選択マスク添付］・分離／通過グループ）をすべて追加
    let add_px = env.ok_step(
        s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("線画".into()),
        }],
    );
    let px_id = add_px.created[0];
    assert_eq!(
        find_layer(layer_tree(&add_px), px_id).kind,
        LayerKind::Pixel
    );
    assert_eq!(
        find_layer(layer_tree(&add_px), px_id).name.as_deref(),
        Some("線画")
    );

    let add_img = env.ok_step(
        s,
        vec![Step::AddImageLayer {
            item_id: img_item,
            target: ChainTarget::Root,
            at: None,
            name: Some("スタンプ".into()),
            offset: Some(IPoint { x: 8, y: 4 }),
        }],
    );
    let img_layer_id = add_img.created[0];
    let il = find_layer(layer_tree(&add_img), img_layer_id);
    assert_eq!(il.kind, LayerKind::Image);
    assert_eq!(il.offset, IPoint { x: 8, y: 4 });
    assert_eq!((il.width, il.height), (Some(16), Some(16)));
    assert!(il.fixed_input.is_some());
    // 広色域 P3 固定素材を自動色空間文書へ足すと Display P3 へ自動引き上げされる
    assert_eq!(
        head_graph(&env.env(), s).unwrap().working_color_space,
        Some(WorkingColorSpace::DisplayP3)
    );

    // 選択範囲を作って調整レイヤーへマスク添付
    let _ = selection_op(
        &env.env(),
        s,
        SelectionOp::Shape {
            kind: ShapeKind::Rect,
            rect: FixedRect {
                x: 0,
                y: 0,
                w: 32 * 256,
                h: 48 * 256,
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
    let add_adj = env.ok_step(
        s,
        vec![Step::AddAdjustmentLayer {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": -1.0 }),
            target: ChainTarget::Root,
            at: None,
            name: Some("暗く".into()),
            attach_selection: true,
        }],
    );
    let adj_id = add_adj.created[0];
    let al = find_layer(layer_tree(&add_adj), adj_id);
    assert_eq!(al.kind, LayerKind::Adjustment);
    assert!(al.has_mask);
    assert!(!add_adj.selection.as_ref().unwrap().active);

    let add_iso = env.ok_step(
        s,
        vec![Step::AddGroupLayer {
            target: ChainTarget::Root,
            at: None,
            pass_through: false,
            name: Some("分離群".into()),
        }],
    );
    let iso_id = add_iso.created[0];
    assert_eq!(
        find_layer(layer_tree(&add_iso), iso_id).kind,
        LayerKind::IsolatedGroup
    );

    let add_pt = env.ok_step(
        s,
        vec![Step::AddGroupLayer {
            target: ChainTarget::Root,
            at: None,
            pass_through: true,
            name: Some("通過群".into()),
        }],
    );
    let pt_id = add_pt.created[0];
    assert_eq!(
        find_layer(layer_tree(&add_pt), pt_id).kind,
        LayerKind::PassThroughGroup
    );
    assert_eq!(
        find_layer(layer_tree(&add_pt), pt_id).mode,
        LayerMode::PassThrough
    );

    // SetLayerMeta（リネーム・ロック）は再描画 0 タイル（drawn_nodes == 0）
    let meta_out = env.ok_step(
        s,
        vec![Step::SetLayerMeta {
            layer: px_id,
            name: Some(Some("主線".into())),
            locked: Some(true),
        }],
    );
    let v = image_view(&meta_out);
    assert_eq!(
        v.drawn_nodes, 0,
        "SetLayerMeta でノードが再描画されてはいけない"
    );
    assert_eq!(v.changed, ChangedTiles::Tiles(Vec::new()));
    let pl = find_layer(layer_tree(&meta_out), px_id);
    assert_eq!(pl.name.as_deref(), Some("主線"));
    assert!(pl.locked);

    // ロック中は編集・描画・削除をすべて拒否する
    for blocked in [
        Step::SetLayerBlend {
            layer: px_id,
            mode: Some(LayerMode::Blend(LayerBlendMode::Multiply)),
            opacity: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        },
        Step::SetLayerTransform {
            layer: px_id,
            offset: Some(IPoint { x: 5, y: 5 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        },
        Step::Paint {
            actions: vec![pen_stroke(&[(4, 4)], [255, 0, 0, 255], 4)],
            target: PaintTarget::Layer(px_id),
        },
        Step::AddLayerMask {
            layer: px_id,
            init: LayerMaskInit::RevealAll,
        },
        Step::RemoveLayer { layer: px_id },
    ] {
        let rej = env.step(s, vec![blocked]);
        assert!(
            rej.rejected.is_some(),
            "ロック中レイヤーへの操作が通ってしまいました"
        );
    }

    // ロック解除・名前クリア・可視切替
    let unlock = env.ok_step(
        s,
        vec![Step::SetLayerMeta {
            layer: px_id,
            name: Some(None),
            locked: Some(false),
        }],
    );
    assert_eq!(find_layer(layer_tree(&unlock), px_id).name, None);
    assert!(!find_layer(layer_tree(&unlock), px_id).locked);

    // 画像レイヤーの可視 OFF → ON で画素が変わって戻る
    let px_on = env.sample_rgba(s, 10, 10);
    let hide = env.ok_step(
        s,
        vec![Step::SetLayerVisible {
            layer: img_layer_id,
            visible: false,
        }],
    );
    assert!(!find_layer(layer_tree(&hide), img_layer_id).visible);
    let px_off = env.sample_rgba(s, 10, 10);
    assert_ne!(px_on, px_off);
    env.ok_step(
        s,
        vec![Step::SetLayerVisible {
            layer: img_layer_id,
            visible: true,
        }],
    );
    assert_eq!(env.sample_rgba(s, 10, 10), px_on);

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 2. `ChainTarget` 階層操作（複製 0 B 共有・階層跨ぎ移動・循環拒否・深さ 64 許可／65 拒否・グループ化／解除・通過⇔分離 1 操作変換）。
#[test]
fn e73_chain_target_hierarchy_move_group_ungroup_duplicate_and_depth_limit() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 64, [20, 30, 40, 255], None),
        64,
        64,
    );
    let stamp_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(16, 16, [255, 0, 0, 255], None),
        16,
        16,
    );

    let opened = env.open(bg_id);
    let s = &opened.session;

    let l1 = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: stamp_id,
                target: ChainTarget::Root,
                at: None,
                name: Some("赤".into()),
                offset: Some(IPoint { x: 4, y: 4 }),
            }],
        )
        .created[0];
    let pool_len_before = {
        let ed = super::editor_for(&env.engine, s).unwrap();
        let g = ed.lock_state();
        g.as_ref().unwrap().fixed_pool.len()
    };

    // DuplicateLayer：InputRole::Fixed を 0 B 共有し fixed_pool を増やさない
    let dup_out = env.ok_step(s, vec![Step::DuplicateLayer { layer: l1 }]);
    let l1_dup = dup_out.created[0];
    let pool_len_after = {
        let ed = super::editor_for(&env.engine, s).unwrap();
        let g = ed.lock_state();
        g.as_ref().unwrap().fixed_pool.len()
    };
    assert_eq!(
        pool_len_before, pool_len_after,
        "固定素材は複製で二重保持されない"
    );
    assert_eq!(
        find_layer(layer_tree(&dup_out), l1).fixed_input,
        find_layer(layer_tree(&dup_out), l1_dup).fixed_input
    );

    // GroupLayers（分離グループ）＋ offset 付与 → UngroupLayer で子の offset へ引き継ぎ（外マスクは動かさない）
    let grp_out = env.ok_step(
        s,
        vec![Step::GroupLayers {
            layers: vec![l1, l1_dup],
            pass_through: false,
            name: Some("まとめ".into()),
        }],
    );
    let grp_id = grp_out.created[0];
    assert_eq!(find_layer(layer_tree(&grp_out), l1).parent, Some(grp_id));
    assert_eq!(
        find_layer(layer_tree(&grp_out), l1_dup).parent,
        Some(grp_id)
    );

    env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: grp_id,
            offset: Some(IPoint { x: 10, y: 6 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    // 移動後の描画結果が (14, 10) に赤を置く
    assert_eq!(env.sample_rgba(s, 14, 10), [255, 0, 0, 255]);

    // 分離グループ → 通過グループ 1 操作変換：offset が子へ移され見た目が完全維持される
    let before_pt = env.render_full_rgba(s, 64, 64);
    let to_pt = env.ok_step(
        s,
        vec![Step::SetLayerBlend {
            layer: grp_id,
            mode: Some(LayerMode::PassThrough),
            opacity: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert_eq!(
        find_layer(layer_tree(&to_pt), grp_id).kind,
        LayerKind::PassThroughGroup
    );
    assert_eq!(
        find_layer(layer_tree(&to_pt), l1).offset,
        IPoint { x: 14, y: 10 }
    );
    assert_eq!(env.render_full_rgba(s, 64, 64), before_pt);

    // 通過グループ → 分離グループ 1 操作変換
    let back_iso = env.ok_step(
        s,
        vec![Step::SetLayerBlend {
            layer: grp_id,
            mode: Some(LayerMode::Blend(LayerBlendMode::Normal)),
            opacity: Some(1.0),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert_eq!(
        find_layer(layer_tree(&back_iso), grp_id).kind,
        LayerKind::IsolatedGroup
    );
    assert_eq!(env.render_full_rgba(s, 64, 64), before_pt);

    // グループ内へ別グループを入れて循環移動が拒否されることを確認
    let child_grp = env
        .ok_step(
            s,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Group(grp_id),
                at: None,
                pass_through: false,
                name: Some("子群".into()),
            }],
        )
        .created[0];
    let cyc = env.step(
        s,
        vec![Step::MoveLayer {
            layer: grp_id,
            target: ChainTarget::Group(child_grp),
            at: 0,
        }],
    );
    assert!(
        cyc.rejected.is_some(),
        "親グループを自分の子孫へ移動できてはいけません"
    );

    // グループ内から Root へ階層跨ぎ移動
    let moved_out = env.ok_step(
        s,
        vec![Step::MoveLayer {
            layer: l1_dup,
            target: ChainTarget::Root,
            at: 0,
        }],
    );
    assert_eq!(
        find_layer(layer_tree(&moved_out), l1_dup).chain,
        ChainTarget::Root
    );
    assert_eq!(find_layer(layer_tree(&moved_out), l1_dup).index_in_chain, 0);

    // UngroupLayer（1 操作で子レイヤーを親チェーンへ展開）
    let ungrp = env.ok_step(s, vec![Step::UngroupLayer { layer: grp_id }]);
    assert_eq!(find_layer(layer_tree(&ungrp), l1).chain, ChainTarget::Root);

    // 入れ子深さ上限 64（depth 0..=63 の 64 段は通り、depth 64 ＝ 65 段目は拒否）
    let mut cur_target = ChainTarget::Root;
    for d in 0..MAX_LAYER_DEPTH {
        let g = env.ok_step(
            s,
            vec![Step::AddGroupLayer {
                target: cur_target,
                at: None,
                pass_through: false,
                name: None,
            }],
        );
        let gid = g.created[0];
        assert_eq!(find_layer(layer_tree(&g), gid).depth, d);
        cur_target = ChainTarget::Group(gid);
    }
    let over = env.step(
        s,
        vec![Step::AddPixelLayer {
            target: cur_target,
            at: None,
            name: None,
        }],
    );
    assert!(
        over.rejected.is_some(),
        "入れ子深さ 65 が拒否されませんでした"
    );

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 3. クリッピング座標不変条件・自動解体・グループ／クリップ内レイヤーマスク（`AddLayerMask`・`RemoveLayerMask`・`PaintNodeMask`・`LoadFromNode`・`mask_view`）。
#[test]
fn e73_clipping_coordinate_invariance_auto_collapse_and_masks() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 64, [255, 255, 255, 255], None),
        64,
        64,
    );
    let base_item = add_png_item(
        &env.lib,
        &solid_rgba8_png(20, 20, [0, 0, 255, 255], None),
        20,
        20,
    );
    let top_item = add_png_item(
        &env.lib,
        &solid_rgba8_png(20, 20, [255, 0, 0, 255], None),
        20,
        20,
    );

    let opened = env.open(bg_id);
    let s = &opened.session;

    // 小さいオフセット基底 (20x20 @ offset=(20, 20)) とその上に少しずれた画像レイヤー (20x20 @ offset=(30, 20))
    let base_l = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: base_item,
                target: ChainTarget::Root,
                at: None,
                name: Some("基底".into()),
                offset: Some(IPoint { x: 20, y: 20 }),
            }],
        )
        .created[0];
    let top_l = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: top_item,
                target: ChainTarget::Root,
                at: None,
                name: Some("上".into()),
                offset: Some(IPoint { x: 30, y: 20 }),
            }],
        )
        .created[0];

    // クリップ ON：交差領域 [30, 40) × [20, 40) だけが赤、基底の左半分 [20, 30) は青、基底外 [40, 50) は白（キャンバス座標不変！）
    let clipped = env.ok_step(
        s,
        vec![Step::SetLayerClipped {
            layer: top_l,
            clipped: true,
        }],
    );
    assert!(find_layer(layer_tree(&clipped), base_l).clipped_base);
    assert!(find_layer(layer_tree(&clipped), top_l).clipped);
    assert_eq!(
        find_layer(layer_tree(&clipped), top_l).chain,
        ChainTarget::Clip(base_l)
    );
    assert_eq!(env.sample_rgba(s, 25, 25), [0, 0, 255, 255]);
    assert_eq!(env.sample_rgba(s, 35, 25), [255, 0, 0, 255]);
    assert_eq!(env.sample_rgba(s, 45, 25), [255, 255, 255, 255]);

    // クリップ子へ HideAll マスクを追加 → PaintNodeMask で (35, 25) を白く塗る → LoadFromNode + mask_view がすべて通る
    let masked = env.ok_step(
        s,
        vec![Step::AddLayerMask {
            layer: top_l,
            init: LayerMaskInit::HideAll,
        }],
    );
    assert!(find_layer(layer_tree(&masked), top_l).has_mask);
    // 全黒マスクにより (35, 25) は基底の青に戻る
    assert_eq!(env.sample_rgba(s, 35, 25), [0, 0, 255, 255]);

    // クリップ子のマスクへ PaintNodeMask で加筆 → (35, 25) が赤に戻る
    env.ok_step(
        s,
        vec![Step::PaintNodeMask {
            node: top_l,
            actions: vec![mask_stroke(&[(35, 25)], MaskPaintMode::Add, 6)],
        }],
    );
    assert_eq!(env.sample_rgba(s, 35, 25), [255, 0, 0, 255]);

    // mask_view と LoadFromNode もクリップ子に対して動作する
    let mv = match mask_view(&env.env(), s, top_l, &ImageViewport::whole()).unwrap() {
        MaskViewOutcome::Shown(v) => *v,
        other => panic!("クリップ子の mask_view が失敗しました: {other:?}"),
    };
    assert!(!mv.empty);
    let loaded = match selection_op(
        &env.env(),
        s,
        SelectionOp::LoadFromNode {
            node: top_l,
            combine: SelectionCombineMode::Replace,
        },
        &ImageViewport::whole(),
    )
    .unwrap()
    {
        SelectionOpOutcome::Shown(v) => *v,
        other => panic!("クリップ子の LoadFromNode が失敗しました: {other:?}"),
    };
    assert!(loaded.active && !loaded.empty);

    // RemoveLayerMask でマスクのみ外せる（レイヤー本体とクリッピング維持）
    let unmasked = env.ok_step(s, vec![Step::RemoveLayerMask { layer: top_l }]);
    assert!(!find_layer(layer_tree(&unmasked), top_l).has_mask);
    assert!(find_layer(layer_tree(&unmasked), top_l).clipped);

    // 最後のクリップ子を解除 → ClippedBase が自動解体される（B0+L0_place 消滅）
    let unclipped = env.ok_step(
        s,
        vec![Step::SetLayerClipped {
            layer: top_l,
            clipped: false,
        }],
    );
    assert!(!find_layer(layer_tree(&unclipped), base_l).clipped_base);
    assert!(!find_layer(layer_tree(&unclipped), top_l).clipped);
    assert_eq!(env.sample_rgba(s, 45, 25), [255, 0, 0, 255]);

    // 調整レイヤーへのクリッピングは拒否される
    let adj_l = env
        .ok_step(
            s,
            vec![Step::AddAdjustmentLayer {
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.5 }),
                target: ChainTarget::Root,
                at: None,
                name: None,
                attach_selection: false,
            }],
        )
        .created[0];
    let above_adj = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: None,
            }],
        )
        .created[0];
    let bad_clip = env.step(
        s,
        vec![Step::SetLayerClipped {
            layer: above_adj,
            clipped: true,
        }],
    );
    assert!(
        bad_clip.rejected.is_some(),
        "調整レイヤーへのクリッピングが拒否されませんでした"
    );

    // オフセット付きの分離グループ内マスクへの PaintNodeMask は座標不一致で安全拒否される
    let iso_g = env
        .ok_step(
            s,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through: false,
                name: None,
            }],
        )
        .created[0];
    let child_px = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Group(iso_g),
                at: None,
                name: None,
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::AddLayerMask {
            layer: child_px,
            init: LayerMaskInit::RevealAll,
        }],
    );
    env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: iso_g,
            offset: Some(IPoint { x: 10, y: 0 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let rej_mask = env.step(
        s,
        vec![Step::PaintNodeMask {
            node: child_px,
            actions: vec![mask_stroke(&[(10, 10)], MaskPaintMode::Subtract, 4)],
        }],
    );
    assert!(
        rej_mask.rejected.is_some(),
        "オフセット付き分離グループ内マスクへのキャンバスブラシ編集は拒否されるべきです"
    );
    let _ = adj_l;

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 4. 画素レイヤー描画ルーティング（offset 逆写像・`image.resize` 下流 `paint.actions` 監査 M1）と通過グループ一括移動（監査 M5）。
#[test]
fn e73_pixel_paint_routing_after_resize_and_pass_through_batch_translate() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 64, [10, 10, 10, 255], None),
        64,
        64,
    );
    let stamp_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(8, 8, [0, 200, 0, 255], None),
        8,
        8,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;

    let px_l = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("塗る".into()),
            }],
        )
        .created[0];

    // 画素レイヤーを offset=(10, 12) へ移動してキャンバス座標 (20, 22) に描く → ローカル (10, 10) に描かれ出力 (20, 22) が赤になる
    env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: px_l,
            offset: Some(IPoint { x: 10, y: 12 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(20, 22)], [255, 0, 0, 255], 4)],
            target: PaintTarget::Layer(px_l),
        }],
    );
    assert_eq!(env.sample_rgba(s, 20, 22), [255, 0, 0, 255]);
    assert_eq!(env.sample_rgba(s, 10, 10), [10, 10, 10, 255]);

    // 監査 M1：画素レイヤーを 32×32 に拡大縮小したあと、さらにキャンバス座標 (25, 25) へ緑を描画 →
    // image.resize の「下流」に新規 paint.actions が追加され、縮まず正確にキャンバス (25, 25) に緑が載る
    let resized = env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: px_l,
            offset: Some(IPoint { x: 10, y: 12 }),
            delta: None,
            resize: Some(LayerResizeSpec {
                width: 32,
                height: 32,
                interpolation: LayerInterpolation::Nearest,
            }),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let rz_id = find_layer(layer_tree(&resized), px_l)
        .resize_node
        .expect("resize_node が記録されていません");

    let paint_after_rz = env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(25, 25)], [0, 255, 0, 255], 2)],
            target: PaintTarget::Layer(px_l),
        }],
    );
    let paint2_id = paint_after_rz.created[0];
    let g = head_graph(&env.env(), s).unwrap();
    let paint2_node = g.nodes.iter().find(|n| n.id == paint2_id).unwrap();
    assert_eq!(
        paint2_node.inputs[0],
        PortRef::Node { id: rz_id },
        "image.resize の下流に新規 paint.actions が追加されるべきです"
    );
    assert_eq!(env.sample_rgba(s, 25, 25), [0, 255, 0, 255]);

    // 監査 M5：通過グループ一括移動（直接の画像子＋分離グループ［さらに中に子］＋図形マスク rect/path）
    let pt_g = env
        .ok_step(
            s,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through: true,
                name: Some("一括移動群".into()),
            }],
        )
        .created[0];
    let direct_img = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: stamp_id,
                target: ChainTarget::Group(pt_g),
                at: None,
                name: Some("直接子".into()),
                offset: Some(IPoint { x: 4, y: 4 }),
            }],
        )
        .created[0];
    let nested_iso = env
        .ok_step(
            s,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Group(pt_g),
                at: None,
                pass_through: false,
                name: Some("内部分離群".into()),
            }],
        )
        .created[0];
    let iso_child = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: stamp_id,
                target: ChainTarget::Group(nested_iso),
                at: None,
                name: Some("分離内子".into()),
                offset: Some(IPoint { x: 2, y: 2 }),
            }],
        )
        .created[0];

    // 通過グループ自体にパス図形マスクを添付
    let _ = selection_op(
        &env.env(),
        s,
        SelectionOp::Shape {
            kind: ShapeKind::Path,
            rect: FixedRect::default(),
            path: vec![FixedPointList(vec![
                IPoint { x: 0, y: 0 },
                IPoint { x: 30 * 256, y: 0 },
                IPoint {
                    x: 30 * 256,
                    y: 30 * 256,
                },
                IPoint { x: 0, y: 30 * 256 },
            ])],
            fill_rule: FillRule::Nonzero,
            antialias: false,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
        &ImageViewport::whole(),
    )
    .unwrap();
    env.ok_step(
        s,
        vec![Step::AddLayerMask {
            layer: pt_g,
            init: LayerMaskInit::FromSelection,
        }],
    );

    // 通過グループを delta=(10, 8) で一括移動（1 Undo 単位）
    let shifted = env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: pt_g,
            offset: None,
            delta: Some(IPoint { x: 10, y: 8 }),
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let t = layer_tree(&shifted);
    assert_eq!(find_layer(t, direct_img).offset, IPoint { x: 14, y: 12 });
    assert_eq!(find_layer(t, nested_iso).offset, IPoint { x: 10, y: 8 });
    assert_eq!(
        find_layer(t, iso_child).offset,
        IPoint { x: 2, y: 2 },
        "分離グループ内部の子は二重移動されない"
    );
    // 移動先 (15, 13) に直接子・分離内子の緑があり、移動前 (5, 5) にはない
    assert_eq!(env.sample_rgba(s, 15, 13), [0, 200, 0, 255]);
    assert_eq!(env.sample_rgba(s, 5, 5), [10, 10, 10, 255]);
    // 1 Undo で全子・図形マスクが同時に元位置へ戻る
    let undone = env.ok_step(s, vec![Step::Undo]);
    assert_eq!(
        find_layer(layer_tree(&undone), direct_img).offset,
        IPoint { x: 4, y: 4 }
    );
    assert_eq!(
        find_layer(layer_tree(&undone), nested_iso).offset,
        IPoint { x: 0, y: 0 }
    );
    assert_eq!(env.sample_rgba(s, 5, 5), [0, 200, 0, 255]);

    // 子孫にロックされたレイヤーがあると通過グループ移動を拒否
    env.ok_step(
        s,
        vec![Step::SetLayerMeta {
            layer: direct_img,
            name: None,
            locked: Some(true),
        }],
    );
    let rej_pt = env.step(
        s,
        vec![Step::SetLayerTransform {
            layer: pt_g,
            offset: None,
            delta: Some(IPoint { x: 5, y: 0 }),
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert!(rej_pt.rejected.is_some());

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 5. 結合（`MergeDown`・`MergeLayers`）・平坦化（`FlattenLayers`）：8/16bit・Display P3 1 ビット一致・1 Undo 復元・全経路での `unreferenced == 0` 厳密 GC・E4 一致。
#[test]
fn e73_merge_flatten_1bit_parity_and_ephemeral_blob_strict_gc() {
    let env = LayerEnv::new();
    let p3_icc = standard_icc(ColorSpace::DisplayP3).clone();
    let bg_p3 = add_png_item(
        &env.lib,
        &solid_rgba8_png(32, 32, [60, 120, 180, 255], Some(p3_icc)),
        32,
        32,
    );
    let overlay_item = add_png_item(
        &env.lib,
        &solid_rgba8_png(16, 16, [220, 80, 40, 200], None),
        16,
        16,
    );

    // ===== 経路 1：Display P3 での MergeDown（レイヤー同士）→ 1 ビット一致 → 結合済み画素レイヤーへ直接加筆 → Undo → Redo ブランチの切り捨て即時 GC =====
    let opened = env.open(bg_p3);
    let s = &opened.session;
    assert_eq!(
        head_graph(&env.env(), s).unwrap().working_color_space,
        Some(WorkingColorSpace::DisplayP3)
    );
    let l1 = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("下".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(4, 4), (20, 4)], [250, 200, 10, 255], 6)],
            target: PaintTarget::Layer(l1),
        }],
    );
    let l2 = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: overlay_item,
                target: ChainTarget::Root,
                at: None,
                name: Some("上".into()),
                offset: Some(IPoint { x: 8, y: 2 }),
            }],
        )
        .created[0];
    let pixels_before_merge = env.render_full_rgba(s, 32, 32);

    let merged_out = env.ok_step(s, vec![Step::MergeDown { layer: l2 }]);
    let merged_id = merged_out.created[0];
    assert_eq!(
        find_layer(layer_tree(&merged_out), merged_id).kind,
        LayerKind::Pixel
    );
    assert_eq!(layer_tree(&merged_out).layers.len(), 1);
    assert_eq!(
        env.render_full_rgba(s, 32, 32),
        pixels_before_merge,
        "Display P3 作業色空間での MergeDown 前後で 1 ビット完全一致すること"
    );
    // 結合直後に下書きへ即書き込まれ unreferenced == 0 を保つ
    assert_consistent(&env.lib);

    // 結合済み画素レイヤー（InputRole::Fixed 起点）へそのままブラシで描ける
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(28, 28)], [0, 255, 128, 255], 2)],
            target: PaintTarget::Layer(merged_id),
        }],
    );
    assert_eq!(env.sample_rgba(s, 28, 28), [0, 255, 128, 255]);

    // 2 回 Undo（加筆と MergeDown を戻す）→ 元の 2 レイヤー DAG が復元され DB も unreferenced == 0
    env.ok_step(s, vec![Step::Undo, Step::Undo]);
    assert_eq!(layer_tree(&env.ok_step(s, Vec::new())).layers.len(), 2);
    assert_consistent(&env.lib);

    // 別編集で Redo ブランチを切り捨て → 一時固定ブロブが fixed_pool と DB から即解放される
    env.ok_step(
        s,
        vec![Step::SetLayerVisible {
            layer: l1,
            visible: false,
        }],
    );
    {
        let ed = super::editor_for(&env.engine, s).unwrap();
        let g = ed.lock_state();
        assert!(
            g.as_ref().unwrap().ephemeral_fixed_blobs.is_empty(),
            "Redo ブランチの切り捨て後に一時固定ブロブが解放されていません"
        );
    }
    assert_consistent(&env.lib);

    // ===== 経路 2：MergeDown（背景へ結合）→ Undo → Redo → Save(Overwrite) → E4 1 ビット一致 =====
    env.ok_step(
        s,
        vec![Step::SetLayerVisible {
            layer: l1,
            visible: true,
        }],
    );
    let l3 = env
        .ok_step(
            s,
            vec![Step::AddAdjustmentLayer {
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.4 }),
                target: ChainTarget::Root,
                at: None,
                name: None,
                attach_selection: false,
            }],
        )
        .created[0];
    let _ = l3;
    let pixels_before_flat = env.render_full_rgba(s, 32, 32);
    env.ok_step(s, vec![Step::FlattenLayers]);
    assert!(layer_tree(&env.ok_step(s, Vec::new())).layers.is_empty());
    assert_eq!(
        env.render_full_rgba(s, 32, 32),
        pixels_before_flat,
        "FlattenLayers 前後で 1 ビット完全一致すること"
    );
    // Undo → Redo（一時ブロブが Undo で DB から解放されたあと Redo で決定的に再登録される経路！）
    env.ok_step(s, vec![Step::Undo]);
    assert_consistent(&env.lib);
    env.ok_step(s, vec![Step::Redo]);
    assert_eq!(env.render_full_rgba(s, 32, 32), pixels_before_flat);
    assert_consistent(&env.lib);

    // Overwrite 保存 → 完了待ち → E4 一致 & unreferenced == 0
    let started = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    env.wait_done(started.job);
    env.ok_step(s, Vec::new()); // sync_save
    assert_consistent(&env.lib);

    // E4 確認：保存された実ファイルを読み直した全画素がエディタ表示と完全一致
    let saved_ver = env
        .lib
        .db()
        .read(|c| kura_core::edit::versions::head(c, bg_p3))
        .unwrap()
        .unwrap();
    let saved_path = env
        .lib
        .layout()
        .content_path(&saved_ver.hash, &saved_ver.ext);
    let saved_bytes = std::fs::read(&saved_path).unwrap();
    let limits = kura_engine::Limits::default();
    let (decoded, _) = CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(&saved_bytes),
            "png",
            &DecodeOptions::default(),
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(saved_img) = decoded else {
        panic!("保存結果が画像ではありません");
    };
    let rows = saved_img.px.to_rows().unwrap();
    let saved_rgba: Vec<[u8; 4]> = rows.as_chunks::<4>().0.to_vec();
    assert_eq!(
        saved_rgba, pixels_before_flat,
        "E4：保存ファイルとエディタ表示が 1 ビット一致"
    );

    // ===== 経路 3：SaveAs 後も同じエディタでさらに編集・再保存しても unreferenced == 0（再登録経路） =====
    let l_extra = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("追加".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(2, 2)], [255, 255, 0, 255], 4)],
            target: PaintTarget::Layer(l_extra),
        }],
    );
    env.ok_step(s, vec![Step::FlattenLayers]);
    let save_as = save(
        &env.env(),
        s,
        SaveMode::SaveAs {
            title: "複製保存".into(),
            stem: "copy".into(),
        },
        None,
    )
    .unwrap();
    env.wait_done(save_as.job);
    env.ok_step(s, Vec::new());
    assert_consistent(&env.lib);

    // SaveAs 後にまだ開いているエディタでさらに 1 操作足してから上書き保存（ensure_head_ephemeral_blobs_in_db が再登録）
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(30, 30)], [0, 128, 255, 255], 2)],
            target: PaintTarget::BackboneTail,
        }],
    );
    let ow2 = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    env.wait_done(ow2.job);
    env.ok_step(s, Vec::new());
    close(&env.engine, s);
    assert_consistent(&env.lib);

    // ===== 経路 4：未保存クローズ → 下書き保持 → 下書きから開き直し → 下書き破棄 → unreferenced == 0 =====
    let opened2 = env.open(bg_p3);
    let s2 = &opened2.session;
    let m1 = env
        .ok_step(
            s2,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: None,
            }],
        )
        .created[0];
    let m2 = env
        .ok_step(
            s2,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: None,
            }],
        )
        .created[0];
    env.ok_step(
        s2,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(10, 10)], [255, 0, 255, 255], 4)],
            target: PaintTarget::Layer(m1),
        }],
    );
    env.ok_step(
        s2,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(16, 16)], [0, 255, 255, 255], 4)],
            target: PaintTarget::Layer(m2),
        }],
    );
    let before_ml = env.render_full_rgba(s2, 32, 32);
    let ml_out = env.ok_step(
        s2,
        vec![Step::MergeLayers {
            layers: vec![m1, m2],
        }],
    );
    assert_eq!(ml_out.created.len(), 1);
    assert_eq!(env.render_full_rgba(s2, 32, 32), before_ml);
    close(&env.engine, s2);
    assert_consistent(&env.lib);

    // 下書きから開き直しても結合済み画像が読める
    let resumed = env.open_draft(bg_p3);
    let s3 = &resumed.session;
    assert_eq!(env.render_full_rgba(s3, 32, 32), before_ml);
    close(&env.engine, s3);
    discard_draft(&env.env(), bg_p3).unwrap();
    assert_consistent(&env.lib);

    // ===== 経路 5：16 ビット RGBA16 での MergeDown も 16 ビット精度を維持 =====
    let bg16 = add_png_item(
        &env.lib,
        &solid_rgba16_png(16, 16, [10000, 20000, 30000, 65535]),
        16,
        16,
    );
    let o16 = env.open(bg16);
    let s16 = &o16.session;
    let p16 = env
        .ok_step(
            s16,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: None,
            }],
        )
        .created[0];
    env.ok_step(
        s16,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(8, 8)], [200, 100, 50, 255], 4)],
            target: PaintTarget::Layer(p16),
        }],
    );
    let before16 = env.render_full_rgba(s16, 16, 16);
    env.ok_step(s16, vec![Step::MergeDown { layer: p16 }]);
    assert_eq!(env.render_full_rgba(s16, 16, 16), before16);
    // 16 ビット形式が維持されている
    assert_eq!(
        image_view(&env.ok_step(s16, Vec::new())).format.as_deref(),
        Some("rgba16")
    );
    close(&env.engine, s16);
    discard_draft(&env.env(), bg16).unwrap();
    assert_consistent(&env.lib);

    // ===== 経路 6：バージョンの復元（Revert v0）→ ゴミ箱 → ゴミ箱を空にする → 全ブロブ完全解放（unreferenced == 0） =====
    let opened_rev = env.open(bg_p3);
    let sr = &opened_rev.session;
    let rev_job = save(&env.env(), sr, SaveMode::Revert { to: 0 }, None).unwrap();
    env.wait_done(rev_job.job);
    close(&env.engine, sr);
    assert_consistent(&env.lib);
    env.lib
        .db()
        .write(move |tx| kura_core::items::trash(tx, &[bg_p3], 100))
        .unwrap();
    let _ = env.lib.empty_trash().unwrap();
    assert_consistent(&env.lib);
}

/// 7. レシピ見本モードでの結合／平坦化拒否、統合 Undo/Redo と結合の連動、既存 `Step::Paint { target_layer: None }` 互換。
#[test]
fn e73_recipe_mode_rejects_merge_unified_undo_and_legacy_paint_compat() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(32, 32, [40, 60, 80, 255], None),
        32,
        32,
    );

    // 空レシピを作って見本モードで開く → MergeDown / MergeLayers / FlattenLayers がすべて拒否される
    let recipe = kura_engine::recipe::Recipe {
        name: "見本".into(),
        description: String::new(),
        kind: kura_engine::recipe::RecipeKind::Each,
        graph: kura_engine::Graph::new_single(),
        bindings: Vec::new(),
        ml_inputs: Vec::new(),
        pre_steps: Vec::new(),
    };
    let recipe_id = env
        .lib
        .db()
        .write(move |tx| kura_core::edit::recipes::insert(tx, &recipe, 1))
        .unwrap();
    let opened_r = open_recipe(
        &env.env(),
        &OpenRequest {
            item_id: bg_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
        recipe_id,
    )
    .unwrap();
    let sr = &opened_r.session;
    let px = env
        .ok_step(
            sr,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: None,
            }],
        )
        .created[0];
    assert!(
        env.step(sr, vec![Step::MergeDown { layer: px }])
            .rejected
            .is_some()
    );
    assert!(env.step(sr, vec![Step::FlattenLayers]).rejected.is_some());
    close(&env.engine, sr);
    assert_consistent(&env.lib);

    // 統合 Undo / Redo と結合の連動＋従来 Step::Paint { target_layer: None } 互換
    let opened = env.open(bg_id);
    let s = &opened.session;
    let p1 = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("L1".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(4, 4)], [255, 0, 0, 255], 4)],
            target: PaintTarget::Layer(p1),
        }],
    );
    // 選択範囲を作成してから平坦化
    let _ = selection_op(
        &env.env(),
        s,
        SelectionOp::Shape {
            kind: ShapeKind::Rect,
            rect: FixedRect {
                x: 0,
                y: 0,
                w: 16 * 256,
                h: 16 * 256,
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
    env.ok_step(s, vec![Step::FlattenLayers]);
    assert!(layer_tree(&env.ok_step(s, Vec::new())).layers.is_empty());
    // UnifiedUndo 1 回で平坦化が戻る
    let u1 = env.ok_step(s, vec![Step::UnifiedUndo]);
    assert_eq!(layer_tree(&u1).layers.len(), 1);
    // UnifiedRedo で再び平坦化が戻る
    let r1 = env.ok_step(s, vec![Step::UnifiedRedo]);
    assert!(layer_tree(&r1).layers.is_empty());

    // 従来互換：target_layer: None でメインチェーン末尾に paint.actions を投入できる
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(24, 24)], [0, 255, 0, 255], 4)],
            target: PaintTarget::BackboneTail,
        }],
    );
    assert_eq!(env.sample_rgba(s, 24, 24), [0, 255, 0, 255]);

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 6. `edit_layer_thumb`・`tile::serve_layer`（96px 最も粗いレベル・透明 404 vs 不透明黒 `Tile::Zero` 200・lock-free・32 MiB LRU・`relieve()` 優先解放）。
#[test]
fn e73_layer_thumb_serve_opaque_zero_lru_relieve_and_lock_free() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(&env.lib, &solid_rgb8_png(1024, 512, [0, 0, 0]), 1024, 512);
    let black_rgb8 = add_png_item(&env.lib, &solid_rgb8_png(64, 64, [0, 0, 0]), 64, 64);

    let opened = env.open(bg_id);
    let s = &opened.session;

    // 1. 空の画素レイヤー（全面透明 Tile::Zero）→ empty == true・タイル 404
    let empty_px = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("空".into()),
            }],
        )
        .created[0];
    let empty_thumb = match layer_thumb(&env.env(), s, empty_px).unwrap() {
        LayerThumbOutcome::Shown(t) => *t,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(empty_thumb.empty);
    assert!(empty_thumb.tiles.is_empty());
    // 1024×512 に対して長辺 96px 目標の最も粗いレベル（MAX_LEVEL = 3 → 128×64）が選ばれる
    assert_eq!(empty_thumb.level, 3);
    assert_eq!(empty_thumb.canvas, (128, 64));
    let zero_err = tile::serve_layer(
        &env.engine,
        &LayerTileRequest {
            session: s,
            key: &empty_thumb.key,
            level: empty_thumb.level,
            tx: 0,
            ty: 0,
        },
    )
    .unwrap_err();
    assert_eq!(zero_err.status(), 404);

    // 2. 不透明黒 Rgb8 画像レイヤー（Tile::Zero だが不透明黒！）→ empty == false・200 RGBA8 [0, 0, 0, 255]
    let blk_layer = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: black_rgb8,
                target: ChainTarget::Root,
                at: None,
                name: Some("黒".into()),
                offset: None,
            }],
        )
        .created[0];
    let blk_thumb = match layer_thumb(&env.env(), s, blk_layer).unwrap() {
        LayerThumbOutcome::Shown(t) => *t,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(
        !blk_thumb.empty,
        "不透明黒 Rgb8 の Tile::Zero は透明扱いにしてはいけません"
    );
    assert_eq!(blk_thumb.tiles, vec![[0, 0]]);
    let blk_rgba = tile::serve_layer(
        &env.engine,
        &LayerTileRequest {
            session: s,
            key: &blk_thumb.key,
            level: blk_thumb.level,
            tx: 0,
            ty: 0,
        },
    )
    .unwrap();
    assert_eq!(blk_rgba.len(), 64 * 64 * 4);
    assert_eq!(&blk_rgba[0..4], &[0, 0, 0, 255]);

    // 3. lock-free 配信：Editor::state のロックを保持したまま別スレッドから serve_layer が待たずに成功する
    let editor = super::editor_for(&env.engine, s).unwrap();
    let _state_lock = editor.lock_state();
    let served_concurrent = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tile::serve_layer(
                    &env.engine,
                    &LayerTileRequest {
                        session: s,
                        key: &blk_thumb.key,
                        level: blk_thumb.level,
                        tx: 0,
                        ty: 0,
                    },
                )
            })
            .join()
            .unwrap()
    });
    assert!(
        served_concurrent.is_ok(),
        "serve_layer は Editor::state のロックを待たない"
    );
    drop(_state_lock);

    // 4. 32 MiB LRU 上限と relieve() 優先解放（予算待ち時）
    {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().unwrap();
        let chunk = PUBLISHED_LAYER_THUMB_MAX_BYTES / 2 + 1024;
        let dummy_val = PartialValue::full(Value::Image(Arc::new(Image {
            px: Raster::zeroed(16, 16, PixelFormat::Rgba8, None).unwrap(),
            meta: ImageMeta::default(),
        })));
        for i in 0u32..4 {
            editor.publish_layer_thumb(
                st,
                PublishedLayerThumb {
                    key: format!("{i:016x}"),
                    node: NodeId(100 + i),
                    level: 0,
                    bytes: chunk,
                    value: dummy_val.clone(),
                },
            );
        }
        let pub_len = editor.lock_published().layer_thumbs.len();
        assert!(
            pub_len <= 2,
            "32 MiB 上限で古いサムネイルが追い出されるべきです（件数={pub_len}）"
        );

        // 予算待ちを作って relieve() が公開レイヤーサムネイル LRU を空にすることを検証
        let budget = editor.runtime.budget();
        let cancel_bg = Arc::new(kura_engine::monitor::CancelFlag::default());
        let cancel_bg2 = cancel_bg.clone();
        let b3 = budget.clone();
        let hold_bytes = budget.total().saturating_sub(1024).max(1);
        let parked_thread = std::thread::spawn(move || {
            let _ = b3.acquire(hold_bytes, Class::Bulk, cancel_bg2.as_ref());
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while budget.usage().map(|u| u.parked).unwrap_or(0) == 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            budget.usage().map(|u| u.parked).unwrap_or(0) > 0,
            "予算待ちを再現できませんでした"
        );
        let mut notices = Vec::new();
        editor.relieve(st, &mut notices);
        assert!(
            editor.lock_published().layer_thumbs.is_empty(),
            "relieve() は公開レイヤーサムネイル LRU を優先解放するべきです"
        );
        cancel_bg.cancel();
        let _ = parked_thread.join();
    }

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 回帰 [C1]：`FlattenLayers` で `root_input = Input(1)` となったあと、同じ `Input(1)` を参照する
/// `ClippedBase` / `IsolatedGroup` / `PassThroughGroup` を移動・モード切替しても内容ブランチの固定素材入力が破壊されないこと。
#[test]
fn e73_reg_c1_extract_unit_preserves_same_fixed_input_after_flatten() {
    let env = LayerEnv::new();
    // sRGB ICC 付き緑 32×32 PNG（平坦化で生成される Input(1) と 1 ビット同一ハッシュになるため、
    // bg_id 自身を AddImageLayer すると確実に同じ Input(1) を共有参照する）
    let green_png = solid_rgba8_png(
        32,
        32,
        [20, 180, 40, 255],
        Some(standard_icc(ColorSpace::Srgb).clone()),
    );
    let bg_id = add_png_item(&env.lib, &green_png, 32, 32);

    let opened = env.open(bg_id);
    let s = &opened.session;

    // 空の画素レイヤーを乗せて FlattenLayers → root_input が Input(1)（green_png と同一ハッシュ）になる
    let _empty_px = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: None,
            }],
        )
        .created[0];
    env.ok_step(s, vec![Step::FlattenLayers]);

    // 同じ bg_id を AddImageLayer → reuse_existing により同じ Input(1) を共有する画像レイヤーを作る
    let img_clip_base = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: bg_id,
                target: ChainTarget::Root,
                at: None,
                name: Some("緑基底".into()),
                offset: Some(IPoint { x: 4, y: 4 }),
            }],
        )
        .created[0];
    let layers_now = image_view(&env.ok_step(s, Vec::new()))
        .layers
        .clone()
        .unwrap();
    let base_sum = layers_now
        .layers
        .iter()
        .find(|l| l.id == img_clip_base)
        .unwrap();
    let shared_input = base_sum.fixed_input.expect("固定素材スロットがあるはず");
    let (prev_port, content_port) = {
        let ed = editor_of(&env.env(), s).unwrap();
        let guard = ed.lock_state();
        let g = guard.as_ref().unwrap().session.head().to_graph();
        let n = g.nodes.iter().find(|n| n.id == img_clip_base).unwrap();
        (n.inputs[0], n.inputs[1])
    };
    assert_eq!(
        prev_port,
        PortRef::Input { id: shared_input },
        "平坦化後の root_input と画像レイヤーの fixed_input が同一 InputId を共有する前提であること"
    );
    assert_eq!(content_port, PortRef::Input { id: shared_input });

    // 1) ClippedBase：img_clip_base にクリップ子を追加し、青全面レイヤーの上へ移動
    let clip_child = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Clip(img_clip_base),
                at: None,
                name: Some("白点".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(10, 10)], [255, 255, 255, 255], 2)],
            target: PaintTarget::Layer(clip_child),
        }],
    );
    let blue_layer = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("青全面".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(16, 16)], [10, 20, 220, 255], 64)],
            target: PaintTarget::Layer(blue_layer),
        }],
    );
    // img_clip_base（ClippedBase, prev == Input(1)）を青全面レイヤーの上（at = 1）へ移動
    let moved_clip = env.ok_step(
        s,
        vec![Step::MoveLayer {
            layer: img_clip_base,
            target: ChainTarget::Root,
            at: 1,
        }],
    );
    // 移動後も (6, 6) は緑（Input(1) 維持！青に置き換わっていない）、(1, 1) はオフセット外なので青、
    // クリップ子の (10, 10) は白であること
    assert_eq!(env.sample_rgba(s, 6, 6), [20, 180, 40, 255]);
    assert_eq!(env.sample_rgba(s, 1, 1), [10, 20, 220, 255]);
    assert_eq!(env.sample_rgba(s, 10, 10), [255, 255, 255, 255]);
    // LayerSummary の fixed_input が shared_input のままであることも直接確認
    let moved_clip_sum = image_view(&moved_clip)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == img_clip_base)
        .unwrap();
    assert_eq!(
        moved_clip_sum.fixed_input,
        Some(shared_input),
        "ClippedBase 移動後も固定素材入力が保持されること"
    );

    // 2) IsolatedGroup：先頭（prev == Input(1)）に同じ shared_input を参照する画像レイヤー入りの分離グループを置き、
    //    青レイヤーの上へ移動＋通過⇔分離モード切替しても内容ブランチが破壊されないこと
    let g_iso = env
        .ok_step(
            s,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: Some(0),
                pass_through: false,
                name: Some("分離G".into()),
            }],
        )
        .created[0];
    let img_in_iso = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: bg_id,
                target: ChainTarget::Group(g_iso),
                at: None,
                name: Some("分離内緑".into()),
                offset: Some(IPoint { x: 2, y: 2 }),
            }],
        )
        .created[0];
    // 分離グループを最前面（青レイヤー＋ClippedBase の上、at = 2）へ移動
    env.ok_step(
        s,
        vec![Step::MoveLayer {
            layer: g_iso,
            target: ChainTarget::Root,
            at: 2,
        }],
    );
    assert_eq!(env.sample_rgba(s, 2, 2), [20, 180, 40, 255]);
    assert_eq!(env.sample_rgba(s, 0, 0), [10, 20, 220, 255]);

    // 3) PassThroughGroup：先頭（prev == Input(1)）へ戻してから通過化し、再び最前面へ移動＆分離へ戻しても壊れないこと
    env.ok_step(
        s,
        vec![Step::MoveLayer {
            layer: g_iso,
            target: ChainTarget::Root,
            at: 0,
        }],
    );
    env.ok_step(
        s,
        vec![Step::SetLayerBlend {
            layer: g_iso,
            mode: Some(LayerMode::PassThrough),
            opacity: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    // この時点で g_iso は PassThroughGroup で prev == Input(1)、先頭子 img_in_iso.inputs[1] == Input(1)！
    // 最前面へ移動 → さらに分離グループへ切替
    env.ok_step(
        s,
        vec![Step::MoveLayer {
            layer: g_iso,
            target: ChainTarget::Root,
            at: 2,
        }],
    );
    assert_eq!(env.sample_rgba(s, 2, 2), [20, 180, 40, 255]);
    assert_eq!(env.sample_rgba(s, 0, 0), [10, 20, 220, 255]);
    let after_iso = env.ok_step(
        s,
        vec![Step::SetLayerBlend {
            layer: g_iso,
            mode: Some(LayerMode::Blend(LayerBlendMode::Normal)),
            opacity: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert_eq!(env.sample_rgba(s, 2, 2), [20, 180, 40, 255]);
    let final_img_sum = image_view(&after_iso)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == img_in_iso)
        .unwrap();
    assert_eq!(
        final_img_sum.fixed_input,
        Some(shared_input),
        "IsolatedGroup / PassThroughGroup の移動・モード切替後も子の固定素材入力が保持されること"
    );

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 回帰 [C2]：`offset != (0, 0)` かつ `resize` 付きの `IsolatedGroup` を `ClippedBase` とし、
/// そこへクリップされた画素レイヤー `L1` への描画・マスク添付・マスクブラシ・選択読み戻しが
/// キャンバス座標系どおりに動作すること（`G` の `offset` 二重加算や `G.resize` 誤拒否が起きないこと）。
#[test]
fn e73_reg_c2_clipped_child_on_shifted_resized_isolated_group_uses_canvas_coords() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 64, [0, 0, 0, 255], None),
        64,
        64,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;

    // 分離グループ G の中に画素レイヤー g_child を作って全面赤塗り
    let g_id = env
        .ok_step(
            s,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through: false,
                name: Some("基底グループ".into()),
            }],
        )
        .created[0];
    let g_child = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Group(g_id),
                at: None,
                name: Some("赤下地".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(32, 32)], [200, 0, 0, 255], 128)],
            target: PaintTarget::Layer(g_child),
        }],
    );
    // G に offset=(10, 8) と resize=(48, 48) を設定（キャンバス上 [10..58, 8..56] が赤になる）
    env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: g_id,
            offset: Some(IPoint { x: 10, y: 8 }),
            delta: None,
            resize: Some(LayerResizeSpec {
                width: 48,
                height: 48,
                interpolation: LayerInterpolation::Nearest,
            }),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert_eq!(env.sample_rgba(s, 20, 20), [200, 0, 0, 255]);
    assert_eq!(env.sample_rgba(s, 2, 2), [0, 0, 0, 255]);

    // 対照：G の内側子 g_child への直接描画は G.resize_node のため拒否されること
    let inner_paint = env.step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(20, 20)], [0, 0, 255, 255], 2)],
            target: PaintTarget::Layer(g_child),
        }],
    );
    assert!(
        inner_paint.rejected.is_some(),
        "拡大縮小付き分離グループの内側子への直接描画は拒否されるべき"
    );

    // G を ClippedBase にして、クリップ子画素レイヤー L1 を追加（L1.chain == Clip(G), L1.parent == Some(G)）
    let l1 = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Clip(g_id),
                at: None,
                name: Some("クリップ子".into()),
            }],
        )
        .created[0];

    // 1) L1 へキャンバス座標 (20, 20) と (30, 28) のうち (20, 20) だけ緑を描画：
    //    G.resize_node で誤拒否されず、G.offset (10, 8) も誤加算されず正確に (20, 20) が緑になること
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(20, 20)], [0, 255, 0, 255], 4)],
            target: PaintTarget::Layer(l1),
        }],
    );
    assert_eq!(
        env.sample_rgba(s, 20, 20),
        [0, 255, 0, 255],
        "クリップ子はキャンバス座標 (20, 20) にそのまま描かれること"
    );
    assert_eq!(
        env.sample_rgba(s, 30, 28),
        [200, 0, 0, 255],
        "G.offset=(10,8) が誤加算された座標へは描かれないこと"
    );
    assert_eq!(
        env.sample_rgba(s, 10, 12),
        [200, 0, 0, 255],
        "G.offset が逆減算された座標へも描かれないこと"
    );

    // 2) キャンバス座標 [16..24, 16..24] の選択範囲から L1 へマスク添付（G.offset/G.resize で誤拒否されない）
    let _ = selection_op(
        &env.env(),
        s,
        SelectionOp::Shape {
            kind: ShapeKind::Rect,
            rect: FixedRect {
                x: 16 * 256,
                y: 16 * 256,
                w: 8 * 256,
                h: 8 * 256,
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
    env.ok_step(
        s,
        vec![Step::AddLayerMask {
            layer: l1,
            init: LayerMaskInit::FromSelection,
        }],
    );
    assert_eq!(env.sample_rgba(s, 20, 20), [0, 255, 0, 255]);

    // 3) L1 のマスクへの PaintNodeMask（(20, 20) を Subtract）と LoadFromNode が誤拒否されず動作すること
    env.ok_step(
        s,
        vec![Step::PaintNodeMask {
            node: l1,
            actions: vec![mask_stroke(&[(20, 20)], MaskPaintMode::Subtract, 4)],
        }],
    );
    assert_eq!(
        env.sample_rgba(s, 20, 20),
        [200, 0, 0, 255],
        "マスク減算で (20, 20) の緑が隠れて土台の赤が覗くこと"
    );
    let loaded = match selection_op(
        &env.env(),
        s,
        SelectionOp::LoadFromNode {
            node: l1,
            combine: SelectionCombineMode::Replace,
        },
        &ImageViewport::whole(),
    )
    .unwrap()
    {
        SelectionOpOutcome::Shown(v) => *v,
        other => panic!("クリップ子 L1 の LoadFromNode が失敗しました: {other:?}"),
    };
    assert!(
        loaded.active,
        "クリップ子 L1 のマスクを選択範囲へ戻せること"
    );

    // 4) 選択範囲付き調整レイヤーの挿入：G の内側（ChainTarget::Group(g_id)）は拒否され、
    //    G のクリップチェーン（ChainTarget::Clip(g_id)）は親（キャンバス）座標系なので許可されること
    let rej_inner_adj = env.step(
        s,
        vec![Step::AddAdjustmentLayer {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.25 }),
            target: ChainTarget::Group(g_id),
            at: None,
            name: None,
            attach_selection: true,
        }],
    );
    assert!(
        rej_inner_adj.rejected.is_some(),
        "offset/resize 付き分離グループの内側への選択付き調整レイヤー挿入は拒否されるべき"
    );
    env.ok_step(
        s,
        vec![Step::AddAdjustmentLayer {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.25 }),
            target: ChainTarget::Clip(g_id),
            at: None,
            name: Some("クリップ調整".into()),
            attach_selection: true,
        }],
    );

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 回帰 [C3a/b/c]：一時固定ブロブの 3 つの台帳整合性境界：
/// - (a) 下書き再開後の結合レイヤー削除（DB 解放）→ Undo → 上書き保存
/// - (b) 単一バッチ `[Step::MergeDown, Step::Undo]` 直後の `unreferenced == 0` → Redo → 保存
/// - (c) `Save` が `Busy` で失敗した直後のロールバックと `unreferenced == 0`
#[test]
fn e73_reg_c3_ephemeral_blob_draft_resume_single_batch_undo_and_busy_save_rollback() {
    // ===== (a) 下書き再開 → 結合レイヤー削除 → DB 解放確認 → Undo → 上書き保存 =====
    {
        let env = LayerEnv::new();
        let bg_a = add_png_item(
            &env.lib,
            &solid_rgba8_png(32, 32, [30, 40, 50, 255], None),
            32,
            32,
        );
        let opened = env.open(bg_a);
        let s = &opened.session;
        let p1 = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("P1".into()),
                }],
            )
            .created[0];
        let p2 = env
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
            vec![Step::Paint {
                actions: vec![pen_stroke(&[(8, 8)], [240, 60, 20, 255], 4)],
                target: PaintTarget::Layer(p1),
            }],
        );
        env.ok_step(
            s,
            vec![Step::Paint {
                actions: vec![pen_stroke(&[(16, 16)], [20, 220, 120, 255], 4)],
                target: PaintTarget::Layer(p2),
            }],
        );
        let merged_id = env.ok_step(s, vec![Step::MergeDown { layer: p2 }]).created[0];
        let merged_hash = {
            let ed = editor_of(&env.env(), s).unwrap();
            let guard = ed.lock_state();
            guard
                .as_ref()
                .unwrap()
                .session
                .head()
                .inputs()
                .iter()
                .find_map(|slot| match slot.role {
                    kura_engine::doc::InputRole::Fixed { hash } => Some(hash),
                    _ => None,
                })
                .expect("結合で一時固定ブロブが生成されるはず")
        };
        let pixels_merged = env.render_full_rgba(s, 32, 32);
        close(&env.engine, s);
        assert_consistent(&env.lib);

        // 下書きから開き直す（`is_draft_only_blob` により下書き専有の一時固定 PNG が再捕捉される）
        let resumed = env.open_draft(bg_a);
        let sr = &resumed.session;
        // 結合レイヤーを削除 → 非同期下書き書き込み（1 回目は間引きなし）が完了すると DB から merged_hash が解放される
        env.ok_step(sr, vec![Step::RemoveLayer { layer: merged_id }]);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while env
            .lib
            .db()
            .read(|c| kura_core::library::ledger::id_of(c, &merged_hash.0))
            .unwrap()
            .is_some()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "結合レイヤー削除後の下書き書き換えで一時ブロブが DB から解放されませんでした"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_consistent(&env.lib);

        // Undo で復活 → 上書き保存が NotFound にならず成功し、unreferenced == 0 を満たすこと
        env.ok_step(sr, vec![Step::Undo]);
        assert_eq!(env.render_full_rgba(sr, 32, 32), pixels_merged);
        let saved = save(&env.env(), sr, SaveMode::Overwrite, None).unwrap();
        env.wait_done(saved.job);
        env.ok_step(sr, Vec::new());
        close(&env.engine, sr);
        assert_consistent(&env.lib);
    }

    // ===== (b) 単一バッチ `[Step::MergeDown, Step::Undo]` 直後の unreferenced == 0 → Redo → 保存 =====
    {
        let env = LayerEnv::new();
        let bg_b = add_png_item(
            &env.lib,
            &solid_rgba8_png(32, 32, [60, 70, 80, 255], None),
            32,
            32,
        );
        let opened = env.open(bg_b);
        let s = &opened.session;
        let q1 = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Root,
                    at: None,
                    name: None,
                }],
            )
            .created[0];
        let q2 = env
            .ok_step(
                s,
                vec![Step::AddPixelLayer {
                    target: ChainTarget::Root,
                    at: None,
                    name: None,
                }],
            )
            .created[0];
        env.ok_step(
            s,
            vec![Step::Paint {
                actions: vec![pen_stroke(&[(12, 12)], [255, 200, 0, 255], 4)],
                target: PaintTarget::Layer(q1),
            }],
        );
        env.ok_step(
            s,
            vec![Step::Paint {
                actions: vec![pen_stroke(&[(20, 20)], [0, 180, 255, 255], 4)],
                target: PaintTarget::Layer(q2),
            }],
        );
        let expected_pixels = env.render_full_rgba(s, 32, 32);

        // 単一バッチで [MergeDown, Undo]（head_rev が実行前後で不変！）
        env.ok_step(s, vec![Step::MergeDown { layer: q2 }, Step::Undo]);
        assert_consistent(&env.lib);

        // 直後に Redo → 保存も透過的に再登録されて成功すること
        env.ok_step(s, vec![Step::Redo]);
        assert_eq!(env.render_full_rgba(s, 32, 32), expected_pixels);
        assert_consistent(&env.lib);
        let saved = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
        env.wait_done(saved.job);
        env.ok_step(s, Vec::new());
        close(&env.engine, s);
        assert_consistent(&env.lib);
    }

    // ===== (c) Save が Busy で失敗した際の再登録一時ブロブの即ロールバック =====
    {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let engine = Arc::new(EngineServices::new(
            Arc::new(FakeEngineFactory::default()),
            lib.layout().staging_dir().join(ENGINE_WORK_DIR),
        ));
        let sink: EventSink = Arc::new(|_| {});
        // 意図的に jobs.start() を呼ばず、先行保存ジョブが queued で待機し Busy を返す状態を作る
        let jobs = JobManager::new(
            lib.clone(),
            vec![(JobKind::Edit, Arc::new(EditHandler::new(engine.clone())))],
            sink,
        )
        .unwrap();
        let env = EditorEnv {
            storage: lib.editor_storage(),
            jobs: &jobs,
            engine: &engine,
        };
        let bg_c = add_png_item(
            &lib,
            &solid_rgba8_png(32, 32, [10, 20, 30, 255], None),
            32,
            32,
        );
        let opened = open(
            &env,
            &OpenRequest {
                item_id: bg_c,
                viewport: Viewport::whole(),
                from_draft: false,
                flatten_layers: false,
            },
        )
        .unwrap();
        let s = &opened.session;
        let r1 = step(
            &env,
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: None,
            }],
            &Viewport::whole(),
        )
        .unwrap()
        .created[0];
        let _ = step(
            &env,
            s,
            vec![Step::Paint {
                actions: vec![pen_stroke(&[(6, 6)], [255, 80, 120, 255], 4)],
                target: PaintTarget::Layer(r1),
            }],
            &Viewport::whole(),
        )
        .unwrap();
        let _ = step(&env, s, vec![Step::FlattenLayers], &Viewport::whole()).unwrap();
        let flat_hash = {
            let ed = editor_of(&env, s).unwrap();
            let guard = ed.lock_state();
            guard
                .as_ref()
                .unwrap()
                .session
                .head()
                .inputs()
                .iter()
                .find_map(|slot| match slot.role {
                    kura_engine::doc::InputRole::Fixed { hash } => Some(hash),
                    _ => None,
                })
                .expect("平坦化の一時固定ブロブがあるはず")
        };

        // 下書きを破棄して DB から flat_hash を一度解放する（st.session.head() と fixed_pool には残存）
        discard_draft(&env, bg_c).unwrap();
        assert!(
            lib.db()
                .read(|c| kura_core::library::ledger::id_of(c, &flat_hash.0))
                .unwrap()
                .is_none(),
            "下書き破棄後は DB から flat_hash が消えていること"
        );
        assert_consistent(&lib);

        // 先行する待機中保存ジョブ（空グラフの上書き）を 1 件投入して Busy 条件を作る
        let head_ver = lib
            .db()
            .read(|c| kura_core::edit::versions::head(c, bg_c))
            .unwrap()
            .unwrap();
        let _blocking = kura_core::edit::save::start_save(
            lib.db(),
            &jobs,
            &kura_core::edit::save::SaveRequest {
                item_id: bg_c,
                base: kura_core::edit::Base {
                    hash: head_ver.hash,
                    version: head_ver.version,
                },
                action: kura_core::edit::save::SaveAction::Overwrite {
                    graph: kura_engine::Graph::new_single(),
                },
            },
        )
        .unwrap();

        // ここで save() を呼ぶと ensure_head_ephemeral_blobs_in_db が再登録した直後に start_save が Busy で失敗し、
        // 再登録された flat_hash が即ロールバックされて unreferenced == 0 を死守すること
        let err = save(&env, s, SaveMode::Overwrite, None).unwrap_err();
        assert!(
            matches!(err, EditorError::Busy(_)),
            "Busy エラーが返るべきです: {err:?}"
        );
        assert!(
            lib.db()
                .read(|c| kura_core::library::ledger::id_of(c, &flat_hash.0))
                .unwrap()
                .is_none(),
            "Busy 失敗で再登録一時ブロブが即ロールバックされること"
        );
        // 待機中ジョブが 1 件ある最中でも、ファイル・台帳・未参照ブロブは厳密に (0, 0, 0) であること
        let report = kura_core::library::check_integrity(
            lib.db(),
            lib.layout(),
            0,
            kura_core::library::IntegrityDepth::Startup,
        )
        .unwrap();
        assert_eq!(
            (
                report.missing_files,
                report.orphan_files,
                report.unreferenced_blobs
            ),
            (0, 0, 0),
            "Busy 失敗直後も unreferenced == 0 であること: {report:?}"
        );

        // 先行ジョブを消化させて閉じたあとも完全整合していること
        jobs.start().unwrap();
        assert!(jobs.wait_idle(WAIT));
        close(&engine, s);
        assert_consistent(&lib);
    }
}

/// 回帰 [M1]：下流に `image.crop` があるときの選択範囲転用拒否（`AddAdjustmentLayer(attach_selection: true)`・
/// `AddLayerMask(FromSelection)`）と、`AddLayerMask(RevealAll)` の `ref_port` 実寸（クロップ前寸法）生成。
#[test]
fn e73_reg_m1_downstream_crop_selection_guards_and_reveal_all_ref_dims() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 48, [100, 120, 140, 255], None),
        64,
        48,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;

    // 画素レイヤー L1 を追加し、その下流（後ろ）に image.crop(20×16) を置く
    let l1 = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("上流画素".into()),
            }],
        )
        .created[0];
    let _crop_id = env
        .ok_step(
            s,
            vec![Step::Commit {
                edit: Edit::AddNode {
                    op: "image.crop".into(),
                    v: 1,
                    params: json!({ "rect": { "x": 0, "y": 0, "w": 20, "h": 16 } }),
                    at: 1,
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            }],
        )
        .created[0];

    // 出力 0（20×16）上に矩形選択範囲を作成
    let _ = selection_op(
        &env.env(),
        s,
        SelectionOp::Shape {
            kind: ShapeKind::Rect,
            rect: FixedRect {
                x: 2 * 256,
                y: 2 * 256,
                w: 8 * 256,
                h: 8 * 256,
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

    // 1) crop の手前（at = Some(0)）へ選択付き調整レイヤーを追加 → 拒否されること
    let rej_adj = env.step(
        s,
        vec![Step::AddAdjustmentLayer {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            target: ChainTarget::Root,
            at: Some(0),
            name: None,
            attach_selection: true,
        }],
    );
    assert!(
        rej_adj.rejected.is_some(),
        "下流に crop がある位置への選択付き調整レイヤー挿入は拒否されるべき"
    );

    // 2) crop の上流にある L1 へ FromSelection でマスクを追加 → 拒否されること
    let rej_mask = env.step(
        s,
        vec![Step::AddLayerMask {
            layer: l1,
            init: LayerMaskInit::FromSelection,
        }],
    );
    assert!(
        rej_mask.rejected.is_some(),
        "下流に crop があるレイヤーへの FromSelection マスク追加は拒否されるべき"
    );

    // 3) 一方、L1 への RevealAll マスク追加は成功し、mask.shape の矩形寸法が出力 0（20×16）ではなく
    //    L1 の入力ポート実寸（64×48）になっていること
    env.ok_step(
        s,
        vec![Step::AddLayerMask {
            layer: l1,
            init: LayerMaskInit::RevealAll,
        }],
    );
    let g = {
        let ed = editor_of(&env.env(), s).unwrap();
        let guard = ed.lock_state();
        guard.as_ref().unwrap().session.head().to_graph()
    };
    let shape_node = g
        .nodes
        .iter()
        .find(|n| n.op == "mask.shape")
        .expect("mask.shape ノードが生成されているはず");
    let rect = shape_node.params.get("rect").unwrap();
    assert_eq!(rect.get("w").and_then(|v| v.as_u64()), Some(64 * 256));
    assert_eq!(rect.get("h").and_then(|v| v.as_u64()), Some(48 * 256));

    // 対照：crop の後ろ（at = None、出力 0 末尾）なら選択付き調整レイヤー追加は許可されること
    env.ok_step(
        s,
        vec![Step::AddAdjustmentLayer {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            target: ChainTarget::Root,
            at: None,
            name: Some("末尾調整".into()),
            attach_selection: true,
        }],
    );

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 回帰 [M2]：`resize` 付き分離グループの `UngroupLayer` 拒否と、
/// `ChainTarget::Clip` 内グループの `UngroupLayer` における単独調整レイヤーの `atop` 昇格。
#[test]
fn e73_reg_m2_ungroup_rejects_resized_isolated_and_promotes_standalone_in_clip() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(32, 32, [40, 40, 40, 255], None),
        32,
        32,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;

    // 1) resize 付き分離グループの UngroupLayer は明示エラーで拒否されること
    let g_res = env
        .ok_step(
            s,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through: false,
                name: Some("拡大G".into()),
            }],
        )
        .created[0];
    let _child = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Group(g_res),
                at: None,
                name: None,
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: g_res,
            offset: None,
            delta: None,
            resize: Some(LayerResizeSpec {
                width: 24,
                height: 24,
                interpolation: LayerInterpolation::Smooth,
            }),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let rej_ungroup = env.step(s, vec![Step::UngroupLayer { layer: g_res }]);
    assert!(
        rej_ungroup.rejected.is_some(),
        "resize 付き分離グループのグループ解除は拒否されるべき"
    );

    // 2) ChainTarget::Clip(base) 内にある分離グループが単独ノード（blend 未ラップ）の調整操作を含むとき、
    //    UngroupLayer が単独調整を layer.blend(composite = "atop") に昇格させて展開すること
    let base = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("基底".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(16, 16)], [100, 100, 100, 255], 16)],
            target: PaintTarget::Layer(base),
        }],
    );
    let g_clip = env
        .ok_step(
            s,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Clip(base),
                at: None,
                pass_through: false,
                name: Some("クリップ内G".into()),
            }],
        )
        .created[0];
    // g_clip 内のチェーンへ単独ノード adjust.exposure を直接差し込んだ文書を構成する
    let standalone_adj_id = {
        let ed = editor_of(&env.env(), s).unwrap();
        let mut guard = ed.lock_state();
        let st = guard.as_mut().unwrap();
        let mut g = st.session.head().to_graph();
        let adj_id = NodeId(g.next_id);
        g.next_id += 1;
        let gn = g.nodes.iter_mut().find(|n| n.id == g_clip).unwrap();
        let g0_port = gn.inputs[1];
        gn.inputs[1] = PortRef::Node { id: adj_id };
        g.nodes.push(kura_engine::doc::Node {
            id: adj_id,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 1.0 }),
            inputs: vec![g0_port],
            seed: u64::from(adj_id.0),
            enabled: true,
            meta: None,
        });
        g.sort_dfs().unwrap();
        ed.runtime
            .preview(|e| commit_doc_checked(e, st, Edit::Replace { graph: g }, CommitMode::Step))
            .unwrap();
        adj_id
    };
    let before_tree = image_view(&env.ok_step(s, Vec::new()))
        .layers
        .clone()
        .unwrap();
    let before_adj = before_tree
        .layers
        .iter()
        .find(|l| l.id == standalone_adj_id)
        .unwrap();
    assert!(before_adj.standalone, "解除前は単独調整ノードであること");

    let ungrouped = env.ok_step(s, vec![Step::UngroupLayer { layer: g_clip }]);
    assert_eq!(ungrouped.created.len(), 1);
    let promoted_id = ungrouped.created[0];
    assert_ne!(
        promoted_id, standalone_adj_id,
        "layer.blend 包みへ昇格して新しい代表 ID になっていること"
    );
    let after_tree = image_view(&ungrouped).layers.clone().unwrap();
    let promoted_sum = after_tree
        .layers
        .iter()
        .find(|l| l.id == promoted_id)
        .unwrap();
    assert_eq!(promoted_sum.chain, ChainTarget::Clip(base));
    assert!(promoted_sum.clipped);
    assert!(!promoted_sum.standalone);
    assert_eq!(promoted_sum.op_node, Some(standalone_adj_id));

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// 回帰 [M3・Minor 4]：通過グループ一括移動時の `mask.paint` / `mask.wand` 座標追従（1 Undo 復元）と、
/// 結合・平坦化時の `dpi`（`pHYs`）保持＋Undo→Redo→保存の決定的ハッシュ一致。
#[test]
fn e73_reg_m3_and_minor4_pass_through_mask_paint_wand_and_dpi_preservation() {
    let env = LayerEnv::new();

    // ===== M3-1: mask.paint 付きレイヤーを含む通過グループの平行移動と 1 Undo 復元 =====
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(48, 48, [0, 0, 0, 255], None),
        48,
        48,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;

    let pt = env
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
    let px = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Group(pt),
                at: None,
                name: Some("手塗りマスク付".into()),
            }],
        )
        .created[0];
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(24, 24)], [230, 30, 30, 255], 96)],
            target: PaintTarget::Layer(px),
        }],
    );
    env.ok_step(
        s,
        vec![Step::AddLayerMask {
            layer: px,
            init: LayerMaskInit::HideAll,
        }],
    );
    env.ok_step(
        s,
        vec![Step::PaintNodeMask {
            node: px,
            actions: vec![mask_stroke(&[(8, 8)], MaskPaintMode::Add, 4)],
        }],
    );
    assert_eq!(env.sample_rgba(s, 8, 8), [230, 30, 30, 255]);
    assert_eq!(env.sample_rgba(s, 18, 14), [0, 0, 0, 255]);

    // 通過グループを (+10, +6) 一括移動 → mask.paint のストローク座標も (+10, +6) 追従する
    env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: pt,
            offset: None,
            delta: Some(IPoint { x: 10, y: 6 }),
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert_eq!(
        env.sample_rgba(s, 8, 8),
        [0, 0, 0, 255],
        "移動後は元の (8, 8) がマスク外になること"
    );
    assert_eq!(
        env.sample_rgba(s, 18, 14),
        [230, 30, 30, 255],
        "mask.paint のストロークが (+10, +6) 追従して (18, 14) が表示されること"
    );

    // 1 Undo で元の座標へ完全復元
    env.ok_step(s, vec![Step::Undo]);
    assert_eq!(env.sample_rgba(s, 8, 8), [230, 30, 30, 255]);
    assert_eq!(env.sample_rgba(s, 18, 14), [0, 0, 0, 255]);

    // ===== M3-2: mask.wand 付きレイヤーを含む通過グループの移動で mask.wand.at も (+10, +6) 追従 =====
    let px_wand = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Group(pt),
                at: None,
                name: Some("ワンドマスク付".into()),
            }],
        )
        .created[0];
    let _ = selection_op(
        &env.env(),
        s,
        SelectionOp::Wand {
            at: IPoint { x: 5, y: 7 },
            tolerance: 16,
            connectivity: kura_engine::paint::fill::Connectivity::Four,
            contiguous: true,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
        &ImageViewport::whole(),
    )
    .unwrap();
    env.ok_step(
        s,
        vec![Step::AddLayerMask {
            layer: px_wand,
            init: LayerMaskInit::FromSelection,
        }],
    );
    env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: pt,
            offset: None,
            delta: Some(IPoint { x: 10, y: 6 }),
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let g_wand = {
        let ed = editor_of(&env.env(), s).unwrap();
        let guard = ed.lock_state();
        guard.as_ref().unwrap().session.head().to_graph()
    };
    let wand_node = g_wand
        .nodes
        .iter()
        .find(|n| n.op == "mask.wand")
        .expect("mask.wand ノードがあるはず");
    assert_eq!(
        wand_node.params.get("at"),
        Some(&json!({ "x": 15, "y": 13 })),
        "mask.wand の起点座標 at も (+10, +6) 追従すること"
    );
    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);

    // ===== Minor 4: dpi = Some((300, 300)) が FlattenLayers → Undo → Redo → Save で保持されること =====
    let rows = [80u8, 120, 160, 255].repeat(32 * 32);
    let px_dpi = Raster::from_rows(32, 32, PixelFormat::Rgba8, None, &rows).unwrap();
    let png_dpi = encode_png(&Value::Image(Arc::new(Image {
        px: px_dpi,
        meta: ImageMeta {
            dpi: Some((300, 300)),
            ..ImageMeta::default()
        },
    })));
    let dpi_item = add_png_item(&env.lib, &png_dpi, 32, 32);
    let o_dpi = env.open(dpi_item);
    let sd = &o_dpi.session;
    let lp = env
        .ok_step(
            sd,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: None,
            }],
        )
        .created[0];
    env.ok_step(
        sd,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(10, 10)], [255, 255, 0, 255], 4)],
            target: PaintTarget::Layer(lp),
        }],
    );
    env.ok_step(sd, vec![Step::FlattenLayers]);
    // Undo（DB 解放）→ Redo（pHYs 付き PNG を決定的に再生成・ハッシュ一致確認）→ Save
    env.ok_step(sd, vec![Step::Undo]);
    env.ok_step(sd, vec![Step::Redo]);
    let save_dpi = save(&env.env(), sd, SaveMode::Overwrite, None).unwrap();
    env.wait_done(save_dpi.job);
    env.ok_step(sd, Vec::new());
    close(&env.engine, sd);
    assert_consistent(&env.lib);

    let head_ver = env
        .lib
        .db()
        .read(|c| kura_core::edit::versions::head(c, dpi_item))
        .unwrap()
        .unwrap();
    let saved_bytes =
        std::fs::read(env.lib.layout().content_path(&head_ver.hash, &head_ver.ext)).unwrap();
    let (decoded, _) = CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(&saved_bytes),
            "png",
            &DecodeOptions::default(),
            &kura_engine::Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(saved_img) = decoded else {
        panic!("画像ではありません");
    };
    assert_eq!(
        saved_img.meta.dpi,
        Some((300, 300)),
        "結合・平坦化＋Undo→Redo→保存後も DPI (300, 300) が保持されること"
    );
}

/// 回帰 [R2-M1]：下書き専有となった外部作成 PNG（非 `png-kura-enc/1`）を再開後に削除→Undo しても
/// 対話編集がエラー化せず継続でき、同一セッション内の別一時ブロブも含めて `unreferenced == 0` を守りつつ、
/// `Save` 時は S29 契約どおり `EditorError::NotFound`（`Failed` ではない）を返すこと。
#[test]
fn e73_reg_r2_m1_external_png_draft_only_undo_and_s29_not_found() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(32, 32, [0, 0, 0, 255], None),
        32,
        32,
    );

    // `png-kura-enc/1` の PNG へ正当な `sRGB` チャンク（長さ 1、データ [0]、CRC32 = 0xAECE1CE9）を
    // IHDR（先頭 8 + 25 = 33 バイト）直後に差し込み、有効かつ非 `png-kura-enc/1` な外部 PNG を作る
    let base_png = solid_rgba8_png(16, 16, [220, 40, 200, 255], None);
    let mut ext_png = Vec::with_capacity(base_png.len() + 13);
    ext_png.extend_from_slice(&base_png[..33]);
    ext_png.extend_from_slice(&1u32.to_be_bytes());
    ext_png.extend_from_slice(b"sRGB");
    ext_png.push(0u8);
    ext_png.extend_from_slice(&0xAECE_1CE9u32.to_be_bytes());
    ext_png.extend_from_slice(&base_png[33..]);

    // 外部 PNG が正常デコードでき、かつ `png-kura-enc/1` 再エンコード結果とはハッシュが異なることを事前検証
    let (decoded_ext, _) = CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(&ext_png),
            "png",
            &DecodeOptions::default(),
            &kura_engine::Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let reencoded = encode_png(&decoded_ext);
    let ext_hash = *blake3::hash(&ext_png).as_bytes();
    let re_hash = *blake3::hash(&reencoded).as_bytes();
    assert_ne!(
        ext_hash, re_hash,
        "外部作成 PNG のハッシュが png-kura-enc/1 再エンコードと異なる前提であること"
    );

    let ext_id = add_png_item(&env.lib, &ext_png, 16, 16);

    // 1. AddImageLayer(ext_id) → 未保存クローズ（下書きに ext_hash が載る）→ 元アイテム ext_id をゴミ箱から完全削除
    let opened = env.open(bg_id);
    let s = &opened.session;
    let ext_layer = env
        .ok_step(
            s,
            vec![Step::AddImageLayer {
                item_id: ext_id,
                target: ChainTarget::Root,
                at: None,
                name: Some("外部PNG".into()),
                offset: Some(IPoint { x: 4, y: 4 }),
            }],
        )
        .created[0];
    assert_eq!(env.sample_rgba(s, 6, 6), [220, 40, 200, 255]);
    close(&env.engine, s);
    assert_consistent(&env.lib);

    env.lib
        .db()
        .write(move |tx| kura_core::items::trash(tx, &[ext_id], 100))
        .unwrap();
    let _ = env.lib.empty_trash().unwrap();
    // ext_hash は edit_draft_blobs のみから参照されて DB に残存していること
    assert!(
        env.lib
            .db()
            .read(|c| kura_core::library::ledger::id_of(c, &ext_hash))
            .unwrap()
            .is_some(),
        "下書き専有の外部 PNG が edit_draft_blobs に保護されて残っていること"
    );
    assert_consistent(&env.lib);

    // 2. 下書きから再開 → 外部 PNG レイヤー削除（DB から ext_hash 物理解放）→ Undo がエラーにならず対話継続できること
    let resumed = env.open_draft(bg_id);
    let sr = &resumed.session;
    env.ok_step(sr, vec![Step::RemoveLayer { layer: ext_layer }]);
    assert!(
        env.lib
            .db()
            .read(|c| kura_core::library::ledger::id_of(c, &ext_hash))
            .unwrap()
            .is_none(),
        "外部 PNG レイヤー削除後の即時下書き書き換えで ext_hash が DB から解放されること"
    );
    assert_consistent(&env.lib);

    // Undo で外部 PNG が復活：EditorError::Failed にならず成功し、fixed_pool 経由で正しく描画継続できる
    env.ok_step(sr, vec![Step::Undo]);
    assert_eq!(env.sample_rgba(sr, 6, 6), [220, 40, 200, 255]);
    assert!(
        env.lib
            .db()
            .read(|c| kura_core::library::ledger::id_of(c, &ext_hash))
            .unwrap()
            .is_none(),
        "外部 PNG は DB へ不正再登録されないこと"
    );
    assert_consistent(&env.lib);

    // 3. 後続編集＋新規一時ブロブ H2 を作る MergeDown もエラー化せず、unreferenced == 0 を維持すること
    let p1 = env
        .ok_step(
            sr,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("P1".into()),
            }],
        )
        .created[0];
    let p2 = env
        .ok_step(
            sr,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("P2".into()),
            }],
        )
        .created[0];
    env.ok_step(
        sr,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(24, 24)], [0, 200, 255, 255], 4)],
            target: PaintTarget::Layer(p1),
        }],
    );
    env.ok_step(
        sr,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(26, 26)], [255, 200, 0, 255], 4)],
            target: PaintTarget::Layer(p2),
        }],
    );
    let _merged_p = env.ok_step(sr, vec![Step::MergeDown { layer: p2 }]).created[0];
    assert_eq!(env.sample_rgba(sr, 6, 6), [220, 40, 200, 255]);
    assert_eq!(env.sample_rgba(sr, 24, 24), [0, 200, 255, 255]);
    assert_eq!(env.sample_rgba(sr, 26, 26), [255, 200, 0, 255]);
    // 同じ文書頭に DB 欠損の ext_hash があるため下書きは書けないが、新規一時ブロブ H2 も即解放され unreferenced == 0！
    assert_consistent(&env.lib);

    // 4. Save 時は S29 契約どおり EditorError::NotFound（Failed ではない）が返り、途中復元した H2 もロールバックされること
    let save_err = save(&env.env(), sr, SaveMode::Overwrite, None).unwrap_err();
    assert!(
        matches!(save_err, EditorError::NotFound(_)),
        "DB 欠損の外部 PNG を含む保存は NotFound を返すべきです: {save_err:?}"
    );
    assert_consistent(&env.lib);

    // 5. 外部 PNG レイヤーを取り除けば、H2 が再登録されて上書き保存が成功すること
    env.ok_step(sr, vec![Step::RemoveLayer { layer: ext_layer }]);
    let saved = save(&env.env(), sr, SaveMode::Overwrite, None).unwrap();
    env.wait_done(saved.job);
    env.ok_step(sr, Vec::new());
    close(&env.engine, sr);
    assert_consistent(&env.lib);
}

/// M23 段 1：`Step::Paint` でオフセット付き画素レイヤーへ `PaintAction::SoftStroke` を描くとき、
/// `1/256 px` 固定小数点座標が `(-ox * 256, -oy * 256)` で正しく逆写像されて指定キャンバス座標に描かれること。
#[test]
fn m23_stage1_soft_stroke_on_offset_pixel_layer_shifts_fixed_points() {
    use kura_engine::geom::FIXED_SCALE;
    use kura_engine::paint::{FixedPointList, SoftBlendMode, SoftBrush, SoftTool};

    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(48, 48, [10, 20, 30, 255], None),
        48,
        48,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;

    let px = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("ソフト筆".into()),
            }],
        )
        .created[0];
    // レイヤーを (+10, +6) 平行移動した状態でキャンバス座標 (24.5, 20.5) に柔らかいブラシを打つ
    env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: px,
            offset: Some(IPoint { x: 10, y: 6 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let soft = serde_json::to_value(PaintAction::SoftStroke {
        tool: SoftTool::Brush,
        color: Some(PaintColor::Rgba([240, 60, 20, 255])),
        blend: SoftBlendMode::Normal,
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size: 6,
            hardness: 100,
            spacing: 25,
        },
        flow: 100,
        opacity: 100,
        frame: 0,
        points: FixedPointList(vec![IPoint {
            x: 24 * FIXED_SCALE + 128,
            y: 20 * FIXED_SCALE + 128,
        }]),
    })
    .unwrap();
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![soft],
            target: PaintTarget::Layer(px),
        }],
    );

    assert_eq!(
        env.sample_rgba(s, 24, 20),
        [240, 60, 20, 255],
        "逆写像後の柔らかいブラシがキャンバス座標 (24, 20) へ描かれること"
    );
    assert_eq!(
        env.sample_rgba(s, 34, 26),
        [10, 20, 30, 255],
        "二重オフセット先 (34, 26) は背景色のまま"
    );

    // 柔らかい消しゴムで同じキャンバス座標 (24.5, 20.5) を消去すると背景色に戻る
    let erase = serde_json::to_value(PaintAction::SoftStroke {
        tool: SoftTool::Eraser,
        color: None,
        blend: SoftBlendMode::Normal,
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size: 10,
            hardness: 100,
            spacing: 25,
        },
        flow: 100,
        opacity: 100,
        frame: 0,
        points: FixedPointList(vec![IPoint {
            x: 24 * FIXED_SCALE + 128,
            y: 20 * FIXED_SCALE + 128,
        }]),
    })
    .unwrap();
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![erase],
            target: PaintTarget::Layer(px),
        }],
    );
    assert_eq!(
        env.sample_rgba(s, 24, 20),
        [10, 20, 30, 255],
        "柔らかい消しゴムも同じ逆写像座標で消去できること"
    );

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// M23 段 2：`Step::Paint` でオフセット付き画素レイヤーへ `PaintAction::Gradient` を描くとき、
/// `start`/`end`（`1/256 px`）が `(-ox * 256, -oy * 256)` で正しく逆写像されること。
#[test]
fn m23_stage2_gradient_on_offset_pixel_layer_shifts_endpoints() {
    use kura_engine::geom::FIXED_SCALE;
    use kura_engine::paint::{GradientKind, GradientStop, SoftBlendMode};

    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(48, 48, [10, 20, 30, 255], None),
        48,
        48,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;

    let px = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("グラデ".into()),
            }],
        )
        .created[0];
    // レイヤーを (+10, +6) 平行移動した状態でキャンバス X=[20, 30] の線形グラデーション（赤→青）を適用
    env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: px,
            offset: Some(IPoint { x: 10, y: 6 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let grad = serde_json::to_value(PaintAction::Gradient {
        kind: GradientKind::Linear,
        start: IPoint {
            x: 20 * FIXED_SCALE,
            y: 12 * FIXED_SCALE,
        },
        end: IPoint {
            x: 30 * FIXED_SCALE,
            y: 12 * FIXED_SCALE,
        },
        stops: vec![
            GradientStop {
                pos: 0,
                color: [255, 0, 0, 255],
            },
            GradientStop {
                pos: 65_535,
                color: [0, 0, 255, 255],
            },
        ],
        opacity: 100,
        blend: SoftBlendMode::Normal,
        dither: false,
        frame: 0,
    })
    .unwrap();
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![grad],
            target: PaintTarget::Layer(px),
        }],
    );

    // キャンバス x=18 (< 20) は赤、x=32 (> 30) は青、x=25 は紫中間になること
    assert_eq!(env.sample_rgba(s, 18, 12), [255, 0, 0, 255]);
    assert_eq!(env.sample_rgba(s, 32, 12), [0, 0, 255, 255]);
    let mid = env.sample_rgba(s, 25, 12);
    assert!(
        mid[0] > 80 && mid[0] < 180 && mid[2] > 80 && mid[2] < 180,
        "中央 x=25 が赤と青の中間色になること: {mid:?}"
    );

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

/// M23 段 3：`Step::Paint` でオフセット付き画素レイヤーへ `PaintAction::Retouch` を適用するとき、
/// `points`・`prev_dab`（絶対座標）のみ `(-ox * 256, -oy * 256)` 逆写像され、
/// `Clone.delta`・`HealMode::Source.delta`（相対ベクトル）は 1 ビットもシフトされないこと。
#[test]
fn m23_stage3_retouch_on_offset_pixel_layer_shifts_points_and_prev_dab_but_not_delta() {
    use kura_engine::geom::FIXED_SCALE;
    use kura_engine::paint::{
        BrushShape, FixedPointList, HealMode, RetouchKind, SoftBlendMode, SoftBrush,
    };

    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(48, 48, [10, 20, 30, 255], None),
        48,
        48,
    );
    let opened = env.open(bg_id);
    let s = &opened.session;

    let px = env
        .ok_step(
            s,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("修正テスト".into()),
            }],
        )
        .created[0];
    // レイヤーを (+10, +6) へ移動し、キャンバス座標で赤点を描いてからコピースタンプ・指先・ソース修復を送る
    env.ok_step(
        s,
        vec![Step::SetLayerTransform {
            layer: px,
            offset: Some(IPoint { x: 10, y: 6 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen_stroke(&[(16, 12)], [240, 30, 30, 255], 6)],
            target: PaintTarget::Layer(px),
        }],
    );
    assert_eq!(env.sample_rgba(s, 16, 12), [240, 30, 30, 255]);

    let brush = SoftBrush {
        shape: BrushShape::Circle,
        size: 6,
        hardness: 100,
        spacing: 25,
    };
    let clone_delta = IPoint {
        x: -10 * FIXED_SCALE,
        y: -4 * FIXED_SCALE,
    };
    let heal_delta = IPoint {
        x: -8 * FIXED_SCALE,
        y: -2 * FIXED_SCALE,
    };
    let clone_act = serde_json::to_value(PaintAction::Retouch {
        kind: RetouchKind::Clone {
            delta: clone_delta,
            flow: 100,
            blend: SoftBlendMode::Normal,
        },
        brush,
        points: FixedPointList(vec![IPoint {
            x: 26 * FIXED_SCALE + 128,
            y: 16 * FIXED_SCALE + 128,
        }]),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
        frame: 0,
    })
    .unwrap();
    let smudge_cont = serde_json::to_value(PaintAction::Retouch {
        kind: RetouchKind::Smudge { strength: 50 },
        brush,
        points: FixedPointList(vec![
            IPoint {
                x: 34 * FIXED_SCALE + 128,
                y: 16 * FIXED_SCALE + 128,
            },
            IPoint {
                x: 36 * FIXED_SCALE + 128,
                y: 16 * FIXED_SCALE + 128,
            },
        ]),
        carry_rem: 64,
        skip_first: true,
        prev_dab: Some(IPoint {
            x: 33 * FIXED_SCALE + 128,
            y: 16 * FIXED_SCALE + 128,
        }),
        frame: 0,
    })
    .unwrap();
    let heal_act = serde_json::to_value(PaintAction::Retouch {
        kind: RetouchKind::Heal {
            mode: HealMode::Source { delta: heal_delta },
        },
        brush,
        points: FixedPointList(vec![IPoint {
            x: 40 * FIXED_SCALE + 128,
            y: 16 * FIXED_SCALE + 128,
        }]),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
        frame: 0,
    })
    .unwrap();

    env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![clone_act, smudge_cont, heal_act],
            target: PaintTarget::Layer(px),
        }],
    );

    // キャンバス (26, 16) にソース (16, 12) の赤が正しくコピーされていること
    assert_eq!(env.sample_rgba(s, 26, 16), [240, 30, 30, 255]);

    // 文書内の保存アクションを直接検証：points / prev_dab は (-10*256, -6*256) シフト、delta は完全不変
    let g = {
        let ed = editor_of(&env.env(), s).unwrap();
        let guard = ed.lock_state();
        guard.as_ref().unwrap().session.head().to_graph()
    };
    let paint_node = g
        .nodes
        .iter()
        .find(|n| n.op == "paint.actions")
        .expect("paint.actions ノードがあるはず");
    let raw_actions = paint_node.params["actions"].as_array().unwrap();
    // [0]=pen, [1]=clone, [2]=smudge_cont, [3]=heal
    let stored_clone: PaintAction = serde_json::from_value(raw_actions[1].clone()).unwrap();
    let stored_smudge: PaintAction = serde_json::from_value(raw_actions[2].clone()).unwrap();
    let stored_heal: PaintAction = serde_json::from_value(raw_actions[3].clone()).unwrap();

    match stored_clone {
        PaintAction::Retouch {
            kind: RetouchKind::Clone { delta, .. },
            points,
            ..
        } => {
            assert_eq!(delta, clone_delta, "Clone.delta はシフトしてはならない");
            assert_eq!(
                points.0[0],
                IPoint {
                    x: 16 * FIXED_SCALE + 128,
                    y: 10 * FIXED_SCALE + 128,
                }
            );
        }
        other => panic!("Clone ではない: {other:?}"),
    }
    match stored_smudge {
        PaintAction::Retouch {
            kind: RetouchKind::Smudge { .. },
            points,
            prev_dab,
            ..
        } => {
            assert_eq!(
                points.0[0],
                IPoint {
                    x: 24 * FIXED_SCALE + 128,
                    y: 10 * FIXED_SCALE + 128,
                }
            );
            assert_eq!(
                prev_dab,
                Some(IPoint {
                    x: 23 * FIXED_SCALE + 128,
                    y: 10 * FIXED_SCALE + 128,
                }),
                "Smudge.prev_dab は絶対座標として逆写像されること"
            );
        }
        other => panic!("Smudge ではない: {other:?}"),
    }
    match stored_heal {
        PaintAction::Retouch {
            kind:
                RetouchKind::Heal {
                    mode: HealMode::Source { delta },
                },
            points,
            ..
        } => {
            assert_eq!(
                delta, heal_delta,
                "Heal::Source.delta はシフトしてはならない"
            );
            assert_eq!(
                points.0[0],
                IPoint {
                    x: 30 * FIXED_SCALE + 128,
                    y: 10 * FIXED_SCALE + 128,
                }
            );
        }
        other => panic!("Heal ではない: {other:?}"),
    }

    close(&env.engine, s);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

fn m27_2_fx_shadow_stroke_json() -> serde_json::Value {
    json!({
        "stroke": {
            "enabled": true,
            "width": 4,
            "position": "outside",
            "color": [20, 40, 220, 255],
            "opacity": 100
        },
        "dropShadow": {
            "enabled": true,
            "color": [0, 0, 0, 255],
            "opacity": 80,
            "offsetX": 4,
            "offsetY": 6,
            "blur": 6,
            "spread": 1
        },
        "outerGlow": null,
        "innerGlow": null
    })
}

fn m27_2_add_centered_rect_mask(
    env: &LayerEnv,
    sid: &str,
    layer: NodeId,
    x: i64,
    y: i64,
    w: u64,
    h: u64,
) -> NodeId {
    let out = env.ok_step(
        sid,
        vec![Step::AddLayerMask {
            layer,
            init: LayerMaskInit::RevealAll,
        }],
    );
    let refine_id = find_layer(image_view(&out).layers.as_ref().unwrap(), layer)
        .mask_node
        .expect("mask.refine があるはず");
    let head = editor_of(&env.env(), sid)
        .unwrap()
        .lock_state()
        .as_ref()
        .unwrap()
        .session
        .head()
        .to_graph();
    let shape_id = head
        .nodes
        .iter()
        .find(|n| n.id == refine_id)
        .and_then(|n| match n.inputs.first() {
            Some(PortRef::Node { id }) => Some(*id),
            _ => None,
        })
        .expect("mask.shape があるはず");
    env.ok_step(
        sid,
        vec![Step::Commit {
            edit: Edit::SetParams {
                node: shape_id,
                params: json!({
                    "kind": "rect",
                    "rect": { "x": x * 256, "y": y * 256, "w": w * 256, "h": h * 256 },
                    "path": [],
                    "fillRule": "nonzero",
                    "antialias": false,
                    "format": "gray8",
                }),
            },
            mode: CommitMode::Step,
        }],
    );
    shape_id
}

#[test]
fn m27_2_wrap_masked_layer_for_effects_visual_proof_and_undo_redo() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(160, 120, [0, 0, 0, 0], None),
        160,
        120,
    );
    let fg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(160, 120, [220, 40, 40, 255], None),
        160,
        120,
    );
    let opened = env.open(bg_id);
    let sid = opened.session.clone();

    // 1. 全面赤画像レイヤー＋中央矩形マスク（50..110, 35..85）＋境界線・ドロップシャドウ
    let add_out = env.ok_step(
        &sid,
        vec![Step::AddImageLayer {
            item_id: fg_id,
            target: ChainTarget::Root,
            at: None,
            name: Some("切り抜き".into()),
            offset: None,
        }],
    );
    let lid = add_out.created[0];
    m27_2_add_centered_rect_mask(&env, &sid, lid, 50, 35, 60, 50);
    let fx_params = m27_2_fx_shadow_stroke_json();
    let pre_fx_out = env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: lid,
            params: fx_params.clone(),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let pre_tree = image_view(&pre_fx_out).layers.clone().unwrap();
    let pre_layer = find_layer(&pre_tree, lid).clone();
    let fx_id = pre_layer.effects_node.expect("layer.effects があるはず");
    let expected_pad = pre_layer.effects_pad.expect("effects_pad があるはず");
    assert_eq!(
        pre_layer.offset,
        IPoint {
            x: -i64::from(expected_pad[0]),
            y: -i64::from(expected_pad[1]),
        }
    );

    // BEFORE: マスクが効果を切るため、マスク切り抜き外の画素は透明 (alpha == 0)
    assert_eq!(env.sample_rgba(&sid, 80, 60), [220, 40, 40, 255]);
    assert_eq!(
        env.sample_rgba(&sid, 47, 60)[3],
        0,
        "包む前は外側境界線も切られる"
    );
    assert_eq!(
        env.sample_rgba(&sid, 113, 60)[3],
        0,
        "包む前は右境界線も切られる"
    );
    assert_eq!(
        env.sample_rgba(&sid, 80, 90)[3],
        0,
        "包む前は下側影も切られる"
    );

    let pre_pixels = env.render_full_rgba(&sid, 160, 120);
    let pre_node_count = editor_of(&env.env(), &sid)
        .unwrap()
        .lock_state()
        .as_ref()
        .unwrap()
        .session
        .head()
        .to_graph()
        .nodes
        .len();

    // 2. 1 操作で分離グループへ包む
    let wrap_out = env.ok_step(&sid, vec![Step::WrapMaskedLayerForEffects { layer: lid }]);
    assert_eq!(wrap_out.created.len(), 1);
    let gid = wrap_out.created[0];
    let post_tree = image_view(&wrap_out).layers.clone().unwrap();
    assert_eq!(post_tree.layers.len(), 2);
    let group = find_layer(&post_tree, gid);
    let inner = find_layer(&post_tree, lid);
    assert_eq!(group.kind, LayerKind::IsolatedGroup);
    assert_eq!(group.name.as_deref(), Some("切り抜き（効果）"));
    assert_eq!(group.effects_node, Some(fx_id));
    assert!(group.effects_enabled);
    assert_eq!(group.effects_pad, Some(expected_pad));
    assert_eq!(
        group.offset,
        IPoint {
            x: -i64::from(expected_pad[0]),
            y: -i64::from(expected_pad[1]),
        }
    );
    assert_eq!(inner.parent, Some(gid));
    assert_eq!(inner.chain, ChainTarget::Group(gid));
    assert_eq!(inner.effects_node, None);
    assert!(inner.has_mask);
    assert_eq!(inner.offset, IPoint { x: 0, y: 0 });
    assert_eq!(inner.mode, LayerMode::Blend(LayerBlendMode::Normal));
    assert_eq!(inner.opacity, 1.0);
    assert!(inner.visible);

    // AFTER: マスク切り抜き外の境界線・影が alpha > 0 で描画される
    assert_eq!(env.sample_rgba(&sid, 80, 60), [220, 40, 40, 255]);
    assert!(
        env.sample_rgba(&sid, 47, 60)[3] > 0,
        "包んだ後は左側境界線が描画される"
    );
    assert!(
        env.sample_rgba(&sid, 113, 60)[3] > 0,
        "包んだ後は右側境界線が描画される"
    );
    assert!(
        env.sample_rgba(&sid, 80, 90)[3] > 0,
        "包んだ後は下側ドロップシャドウが描画される"
    );
    let post_pixels = env.render_full_rgba(&sid, 160, 120);

    // 効果付き分離グループは解除を拒否する（structure.rs:928）
    let ungroup_rej = env.step(&sid, vec![Step::UngroupLayer { layer: gid }]);
    assert!(ungroup_rej.rejected.is_some());

    // 3. 単一 Undo でグラフ・属性・効果・全画素が完全復元される
    let undo_out = env.ok_step(&sid, vec![Step::Undo]);
    let undo_tree = image_view(&undo_out).layers.clone().unwrap();
    assert_eq!(undo_tree.layers.len(), pre_tree.layers.len());
    let undo_layer = find_layer(&undo_tree, lid);
    assert_eq!(undo_layer.parent, None);
    assert_eq!(undo_layer.chain, ChainTarget::Root);
    assert_eq!(undo_layer.effects_node, Some(fx_id));
    assert_eq!(undo_layer.effects_pad, Some(expected_pad));
    assert_eq!(undo_layer.offset, pre_layer.offset);
    assert!(undo_layer.has_mask);
    let undo_node_count = editor_of(&env.env(), &sid)
        .unwrap()
        .lock_state()
        .as_ref()
        .unwrap()
        .session
        .head()
        .to_graph()
        .nodes
        .len();
    assert_eq!(undo_node_count, pre_node_count);
    assert_eq!(env.render_full_rgba(&sid, 160, 120), pre_pixels);

    // 4. Redo で分離グループ＋シルエット効果の全画素が完全再現される
    let redo_out = env.ok_step(&sid, vec![Step::Redo]);
    let redo_tree = image_view(&redo_out).layers.clone().unwrap();
    assert_eq!(find_layer(&redo_tree, gid).effects_node, Some(fx_id));
    assert_eq!(env.render_full_rgba(&sid, 160, 120), post_pixels);

    // 効果を外すとグループ解除が通る
    env.ok_step(&sid, vec![Step::RemoveLayerEffects { layer: gid }]);
    let ungrouped = env.ok_step(&sid, vec![Step::UngroupLayer { layer: gid }]);
    let ug_tree = image_view(&ungrouped).layers.clone().unwrap();
    assert_eq!(ug_tree.layers.len(), 1);
    assert_eq!(find_layer(&ug_tree, lid).chain, ChainTarget::Root);

    // 5. 効果なしのマスク付きレイヤー → 包んだ後に外側グループへ効果を掛けてもシルエット描画される
    let nofx_wrap = env.ok_step(&sid, vec![Step::WrapMaskedLayerForEffects { layer: lid }]);
    let gid2 = nofx_wrap.created[0];
    let nofx_tree = image_view(&nofx_wrap).layers.clone().unwrap();
    let g2 = find_layer(&nofx_tree, gid2);
    assert_eq!(g2.effects_node, None);
    assert_eq!(g2.offset, IPoint { x: 0, y: 0 });
    env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: gid2,
            params: fx_params,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert!(env.sample_rgba(&sid, 47, 60)[3] > 0);
    assert!(env.sample_rgba(&sid, 80, 90)[3] > 0);

    // 6. 無効化された layer.effects を持つマスク付きレイヤー → enabled == false のまま外殻へ移設
    env.ok_step(&sid, vec![Step::Undo]);
    env.ok_step(&sid, vec![Step::Undo]);
    let fx_add = env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: lid,
            params: m27_2_fx_shadow_stroke_json(),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let dis_fx_id = find_layer(image_view(&fx_add).layers.as_ref().unwrap(), lid)
        .effects_node
        .unwrap();
    env.ok_step(
        &sid,
        vec![Step::SetLayerVisible {
            layer: dis_fx_id,
            visible: false,
        }],
    );
    let dis_wrap = env.ok_step(&sid, vec![Step::WrapMaskedLayerForEffects { layer: lid }]);
    let gid3 = dis_wrap.created[0];
    let g3 = find_layer(image_view(&dis_wrap).layers.as_ref().unwrap(), gid3);
    assert_eq!(g3.effects_node, Some(dis_fx_id));
    assert!(!g3.effects_enabled);
    assert_eq!(g3.offset, IPoint { x: 0, y: 0 });
    env.ok_step(
        &sid,
        vec![Step::SetLayerVisible {
            layer: dis_fx_id,
            visible: true,
        }],
    );
    assert!(env.sample_rgba(&sid, 47, 60)[3] > 0);

    close(&env.engine, &sid);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn m27_2_wrap_masked_layer_preserves_blend_opacity_visible_and_guards() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(120, 90, [255, 255, 255, 255], None),
        120,
        90,
    );
    let fg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(80, 60, [200, 60, 60, 255], None),
        80,
        60,
    );
    let opened = env.open(bg_id);
    let sid = opened.session.clone();

    // 1. Multiply / 0.5 / visible=false / 非ゼロ body_offset=(12, 8)＋長名＋効果付き
    let long_name = "あ".repeat(128);
    let add_out = env.ok_step(
        &sid,
        vec![Step::AddImageLayer {
            item_id: fg_id,
            target: ChainTarget::Root,
            at: None,
            name: Some(long_name),
            offset: Some(IPoint { x: 12, y: 8 }),
        }],
    );
    let lid = add_out.created[0];
    m27_2_add_centered_rect_mask(&env, &sid, lid, 20, 15, 40, 30);
    env.ok_step(
        &sid,
        vec![
            Step::SetLayerBlend {
                layer: lid,
                mode: Some(LayerMode::Blend(LayerBlendMode::Multiply)),
                opacity: Some(0.5),
                commit_mode: HandleMode::Commit(CommitMode::Step),
            },
            Step::SetLayerVisible {
                layer: lid,
                visible: false,
            },
        ],
    );
    let fx_out = env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: lid,
            params: m27_2_fx_shadow_stroke_json(),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let pad = find_layer(image_view(&fx_out).layers.as_ref().unwrap(), lid)
        .effects_pad
        .unwrap();
    let wrap_out = env.ok_step(&sid, vec![Step::WrapMaskedLayerForEffects { layer: lid }]);
    let gid = wrap_out.created[0];
    let tree = image_view(&wrap_out).layers.clone().unwrap();
    let group = find_layer(&tree, gid);
    let inner = find_layer(&tree, lid);
    assert_eq!(group.mode, LayerMode::Blend(LayerBlendMode::Multiply));
    assert!((group.opacity - 0.5).abs() < 1e-6);
    assert!(!group.visible);
    assert_eq!(
        group.offset,
        IPoint {
            x: -i64::from(pad[0]),
            y: -i64::from(pad[1]),
        }
    );
    let gname = group.name.as_deref().unwrap();
    assert!(gname.ends_with("（効果）"));
    assert!(gname.chars().count() <= kura_engine::doc::MAX_NODE_META_NAME_CHARS);
    assert!(gname.len() <= kura_engine::doc::MAX_NODE_META_NAME_BYTES);

    assert_eq!(inner.mode, LayerMode::Blend(LayerBlendMode::Normal));
    assert!((inner.opacity - 1.0).abs() < 1e-6);
    assert!(inner.visible);
    assert_eq!(inner.offset, IPoint { x: 12, y: 8 });
    assert!(inner.has_mask);

    // 二重ラップ拒否（すでに分離グループの単独子）
    let dbl_rej = env.step(&sid, vec![Step::WrapMaskedLayerForEffects { layer: lid }]);
    assert!(
        dbl_rej
            .rejected
            .as_ref()
            .is_some_and(|r| r.problem.message.contains("すでに分離グループ")),
        "{:?}",
        dbl_rej.rejected
    );

    // Undo で Multiply / 0.5 / visible=false / offset が内側に戻る
    let undo_out = env.ok_step(&sid, vec![Step::Undo]);
    let undo_inner = find_layer(image_view(&undo_out).layers.as_ref().unwrap(), lid);
    assert_eq!(undo_inner.mode, LayerMode::Blend(LayerBlendMode::Multiply));
    assert!((undo_inner.opacity - 0.5).abs() < 1e-6);
    assert!(!undo_inner.visible);
    assert_eq!(
        undo_inner.offset,
        IPoint {
            x: 12 - i64::from(pad[0]),
            y: 8 - i64::from(pad[1]),
        }
    );

    // 2. 適格性ガード：マスクなし / 調整 / 分離グループ / 通過グループ / ロック / clipped / clippedBase
    let plain_out = env.ok_step(
        &sid,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: None,
        }],
    );
    let plain_id = plain_out.created[0];
    let rej_unmasked = env.step(
        &sid,
        vec![Step::WrapMaskedLayerForEffects { layer: plain_id }],
    );
    assert!(rej_unmasked.rejected.is_some());

    let adj_out = env.ok_step(
        &sid,
        vec![Step::AddAdjustmentLayer {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.2 }),
            target: ChainTarget::Root,
            at: None,
            name: None,
            attach_selection: false,
        }],
    );
    let adj_id = adj_out.created[0];
    env.ok_step(
        &sid,
        vec![Step::AddLayerMask {
            layer: adj_id,
            init: LayerMaskInit::RevealAll,
        }],
    );
    assert!(
        env.step(
            &sid,
            vec![Step::WrapMaskedLayerForEffects { layer: adj_id }]
        )
        .rejected
        .is_some()
    );

    for pass_through in [false, true] {
        let g_out = env.ok_step(
            &sid,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through,
                name: None,
            }],
        );
        let group_id = g_out.created[0];
        env.ok_step(
            &sid,
            vec![Step::AddLayerMask {
                layer: group_id,
                init: LayerMaskInit::RevealAll,
            }],
        );
        assert!(
            env.step(
                &sid,
                vec![Step::WrapMaskedLayerForEffects { layer: group_id }],
            )
            .rejected
            .is_some()
        );
    }

    // clipped / clippedBase（両方マスク付き）を拒否
    let base_out = env.ok_step(
        &sid,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: None,
        }],
    );
    let base_id = base_out.created[0];
    let child_out = env.ok_step(
        &sid,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Clip(base_id),
            at: None,
            name: None,
        }],
    );
    let clip_child_id = child_out.created[0];
    env.ok_step(
        &sid,
        vec![
            Step::AddLayerMask {
                layer: base_id,
                init: LayerMaskInit::RevealAll,
            },
            Step::AddLayerMask {
                layer: clip_child_id,
                init: LayerMaskInit::RevealAll,
            },
        ],
    );
    assert!(
        env.step(
            &sid,
            vec![Step::WrapMaskedLayerForEffects { layer: base_id }],
        )
        .rejected
        .is_some()
    );
    assert!(
        env.step(
            &sid,
            vec![Step::WrapMaskedLayerForEffects {
                layer: clip_child_id,
            }],
        )
        .rejected
        .is_some()
    );

    // ロック済みマスクレイヤーを拒否
    let lock_out = env.ok_step(
        &sid,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: None,
        }],
    );
    let lock_id = lock_out.created[0];
    env.ok_step(
        &sid,
        vec![
            Step::AddLayerMask {
                layer: lock_id,
                init: LayerMaskInit::RevealAll,
            },
            Step::SetLayerMeta {
                layer: lock_id,
                name: None,
                locked: Some(true),
            },
        ],
    );
    assert!(
        env.step(
            &sid,
            vec![Step::WrapMaskedLayerForEffects { layer: lock_id }],
        )
        .rejected
        .is_some()
    );

    // 3. 兄弟が 2 つ以上ある分離グループ内のマスク付きレイヤーはラップ許可
    let iso_out = env.ok_step(
        &sid,
        vec![Step::AddGroupLayer {
            target: ChainTarget::Root,
            at: None,
            pass_through: false,
            name: None,
        }],
    );
    let iso_id = iso_out.created[0];
    let sib1_out = env.ok_step(
        &sid,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Group(iso_id),
            at: None,
            name: None,
        }],
    );
    let sib1 = sib1_out.created[0];
    env.ok_step(
        &sid,
        vec![
            Step::AddPixelLayer {
                target: ChainTarget::Group(iso_id),
                at: None,
                name: None,
            },
            Step::AddLayerMask {
                layer: sib1,
                init: LayerMaskInit::RevealAll,
            },
        ],
    );
    let sib_wrap = env.ok_step(&sid, vec![Step::WrapMaskedLayerForEffects { layer: sib1 }]);
    let new_gid = sib_wrap.created[0];
    let sib_tree = image_view(&sib_wrap).layers.as_ref().unwrap();
    assert_eq!(find_layer(sib_tree, new_gid).parent, Some(iso_id));
    assert_eq!(find_layer(sib_tree, sib1).parent, Some(new_gid));

    close(&env.engine, &sid);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn m27_2_wrap_masked_layer_psd_export_parity() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(120, 90, [0, 0, 0, 0], None),
        120,
        90,
    );
    let fg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(120, 90, [220, 40, 40, 255], None),
        120,
        90,
    );
    let opened = env.open(bg_id);
    let sid = opened.session.clone();

    let add_out = env.ok_step(
        &sid,
        vec![Step::AddImageLayer {
            item_id: fg_id,
            target: ChainTarget::Root,
            at: None,
            name: Some("影対象".into()),
            offset: None,
        }],
    );
    let lid = add_out.created[0];
    m27_2_add_centered_rect_mask(&env, &sid, lid, 35, 25, 50, 40);
    env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: lid,
            params: m27_2_fx_shadow_stroke_json(),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    env.ok_step(&sid, vec![Step::WrapMaskedLayerForEffects { layer: lid }]);

    let psd_path = env._dir.path().join("wrapped_silhouette_fx.psd");
    let exported = export_psd(&env.env(), &sid, &psd_path).unwrap();
    assert!(exported.size_bytes > 0);
    let psd_bytes = std::fs::read(&psd_path).unwrap();
    let info = kura_engine::codec::psd::inspect_layers(
        &mut std::io::Cursor::new(&psd_bytes),
        &kura_engine::Limits::default(),
    )
    .unwrap()
    .expect("書き出した PSD はレイヤー文書");
    assert_eq!(info.width, 120);
    assert_eq!(info.height, 90);
    assert!(!info.nodes.is_empty());

    // 1 ビット往復一致確認：書き出した PSD を開き直して画素が完全一致することを確認
    let expected_rgba = env.render_full_rgba(&sid, 120, 90);
    let psd_hash = *blake3::hash(&psd_bytes).as_bytes();
    let psd_content_path = env.lib.layout().content_path(&psd_hash, "psd");
    std::fs::create_dir_all(psd_content_path.parent().unwrap()).unwrap();
    std::fs::write(&psd_content_path, &psd_bytes).unwrap();
    let psd_size = psd_bytes.len() as i64;
    let psd_item_id = env
        .lib
        .db()
        .write(move |tx| {
            kura_core::library::ledger::register(tx, &psd_hash, "psd", psd_size as u64, 1)?;
            tx.execute(
                "INSERT INTO items (hash, ext, kind, mime, size_bytes, width, height, title, original_name, original_path,
                                    source_site, imported_at, updated_at, thumb_state, proxy_state, analysis_state)
                 VALUES (?1, 'psd', 'image', 'image/vnd.adobe.photoshop', ?2, 120, 90, 'psd', 'wrapped.psd', '/src/wrapped.psd', 'local', 1, 1,
                         'ready', 'not_needed', 'ready')",
                params![&psd_hash[..], psd_size],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap();
    close(&env.engine, &sid);
    let reopened = env.open(psd_item_id);
    assert!(reopened.layers_unfolded);
    assert_eq!(
        env.render_full_rgba(&reopened.session, 120, 90),
        expected_rgba,
        "PSD 書き出し往復は 1 ビット完全一致"
    );
    close(&env.engine, &reopened.session);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn m27_2_wrap_masked_layer_24mp_memory_and_latency() {
    // FakeEngineFactory::default() は 64 MiB 固定のため、デスクトップ既定相当の 1 GiB 予算（NFR-17）で確認する。
    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
    let factory = FakeEngineFactory::default().with_budget(1024 * 1024 * 1024);
    let engine = Arc::new(EngineServices::new(
        Arc::new(factory),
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
    let env = LayerEnv {
        _dir: dir,
        lib,
        jobs,
        engine,
    };
    let w = 6000u32;
    let h = 4000u32;
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(w, h, [0, 0, 0, 0], None),
        i64::from(w),
        i64::from(h),
    );
    let fg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(w, h, [220, 40, 40, 255], None),
        i64::from(w),
        i64::from(h),
    );
    let preview_vp = Viewport::Image(view::ImageViewport {
        frame: 0,
        rect: Some(kura_engine::geom::IRect::new(0, 0, w, h)),
        scale: 1280.0 / 6000.0,
        interacting: false,
        focus: None,
    });
    let opened = open(
        &env.env(),
        &OpenRequest {
            item_id: bg_id,
            viewport: preview_vp.clone(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let sid = opened.session.clone();

    let add_out = step(
        &env.env(),
        &sid,
        vec![Step::AddImageLayer {
            item_id: fg_id,
            target: ChainTarget::Root,
            at: None,
            name: Some("24MP".into()),
            offset: None,
        }],
        &preview_vp,
    )
    .unwrap();
    assert_eq!(add_out.rejected, None);
    let lid = add_out.created[0];
    let mask_out = step(
        &env.env(),
        &sid,
        vec![Step::AddLayerMask {
            layer: lid,
            init: LayerMaskInit::RevealAll,
        }],
        &preview_vp,
    )
    .unwrap();
    assert_eq!(mask_out.rejected, None);
    let refine_id = find_layer(image_view(&mask_out).layers.as_ref().unwrap(), lid)
        .mask_node
        .unwrap();
    let head = editor_of(&env.env(), &sid)
        .unwrap()
        .lock_state()
        .as_ref()
        .unwrap()
        .session
        .head()
        .to_graph();
    let shape_id = head
        .nodes
        .iter()
        .find(|n| n.id == refine_id)
        .and_then(|n| match n.inputs.first() {
            Some(PortRef::Node { id }) => Some(*id),
            _ => None,
        })
        .unwrap();
    let setup_out = step(
        &env.env(),
        &sid,
        vec![
            Step::Commit {
                edit: Edit::SetParams {
                    node: shape_id,
                    params: json!({
                        "kind": "rect",
                        "rect": { "x": 2000 * 256, "y": 1000 * 256, "w": 2000 * 256, "h": 2000 * 256 },
                        "path": [],
                        "fillRule": "nonzero",
                        "antialias": false,
                        "format": "gray8",
                    }),
                },
                mode: CommitMode::Step,
            },
            Step::SetLayerEffects {
                layer: lid,
                params: m27_2_fx_shadow_stroke_json(),
                commit_mode: HandleMode::Commit(CommitMode::Step),
            },
        ],
        &preview_vp,
    )
    .unwrap();
    assert_eq!(setup_out.rejected, None);
    let expected_pad = find_layer(image_view(&setup_out).layers.as_ref().unwrap(), lid)
        .effects_pad
        .expect("24MP テスト前に effects_pad があるはず");
    assert!(expected_pad.iter().any(|&p| p > 0));

    let ed = editor_of(&env.env(), &sid).unwrap();
    let budget = ed.runtime.budget();
    let t0 = std::time::Instant::now();
    let wrap_out = step(
        &env.env(),
        &sid,
        vec![Step::WrapMaskedLayerForEffects { layer: lid }],
        &preview_vp,
    )
    .unwrap();
    let wrap_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(wrap_out.rejected, None);
    let gid = wrap_out.created[0];
    let wrapped_group = find_layer(image_view(&wrap_out).layers.as_ref().unwrap(), gid);
    assert!(wrapped_group.effects_enabled);
    assert_eq!(wrapped_group.effects_pad, Some(expected_pad));
    let shown = matches!(wrap_out.view, ViewOutcome::Shown(_));
    assert!(
        shown,
        "24MP プレビュー描画が成功すること: {:?}",
        wrap_out.view
    );

    let t1 = std::time::Instant::now();
    let view_out = view(&env.env(), &sid, &preview_vp).unwrap();
    let view_ms = t1.elapsed().as_secs_f64() * 1000.0;
    assert!(matches!(view_out.view, ViewOutcome::Shown(_)));

    let used_bytes = budget.used().unwrap();
    let total_bytes = budget.total();
    let usage = budget.usage().unwrap();
    println!(
        "24MP M27-2: wrap+preview={wrap_ms:.2}ms view_warm={view_ms:.2}ms budget_used={used_bytes}B budget_total={total_bytes}B usage={usage:?}"
    );
    assert!(used_bytes <= total_bytes);

    close(&env.engine, &sid);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn m27_2_rejects_pixel_dependent_masks_and_sets_dto_flag() {
    use kura_engine::paint::fill::Connectivity;
    use selection::{SelectionCombineMode, SelectionOp, selection_op};

    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 48, [30, 110, 220, 255], None),
        64,
        48,
    );
    let fg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 48, [220, 40, 40, 255], None),
        64,
        48,
    );
    let opened = env.open(bg_id);
    let sid = opened.session.clone();

    // 1. mask.wand マスク付きレイヤー → mask_reads_prev_pixels == true & 拒否
    let l_wand = env
        .ok_step(
            &sid,
            vec![Step::AddImageLayer {
                item_id: fg_id,
                target: ChainTarget::Root,
                at: None,
                name: Some("wand".into()),
                offset: None,
            }],
        )
        .created[0];
    let ivp = view::ImageViewport::whole();
    let _ = selection_op(
        &env.env(),
        &sid,
        SelectionOp::Wand {
            at: IPoint { x: 10, y: 10 },
            tolerance: 10,
            connectivity: Connectivity::Four,
            contiguous: true,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
        &ivp,
    )
    .unwrap();
    let wand_mask_out = env.ok_step(
        &sid,
        vec![Step::AddLayerMask {
            layer: l_wand,
            init: LayerMaskInit::FromSelection,
        }],
    );
    assert!(
        find_layer(image_view(&wand_mask_out).layers.as_ref().unwrap(), l_wand)
            .mask_reads_prev_pixels
    );
    let rej_wand = env.step(
        &sid,
        vec![Step::WrapMaskedLayerForEffects { layer: l_wand }],
    );
    assert!(
        rej_wand
            .rejected
            .as_ref()
            .is_some_and(|r| r.problem.message.contains("下地の画素を参照するマスク")),
        "{:?}",
        rej_wand.rejected
    );

    // 2. 下地の l_wand の上にある通常 mask.shape レイヤーは誤陽性なし（false & ラップ可）
    let l_upper = env
        .ok_step(
            &sid,
            vec![Step::AddImageLayer {
                item_id: fg_id,
                target: ChainTarget::Root,
                at: None,
                name: Some("upper".into()),
                offset: None,
            }],
        )
        .created[0];
    let upper_mask_out = env.ok_step(
        &sid,
        vec![Step::AddLayerMask {
            layer: l_upper,
            init: LayerMaskInit::RevealAll,
        }],
    );
    assert!(
        !find_layer(
            image_view(&upper_mask_out).layers.as_ref().unwrap(),
            l_upper
        )
        .mask_reads_prev_pixels
    );
    env.ok_step(
        &sid,
        vec![Step::WrapMaskedLayerForEffects { layer: l_upper }],
    );

    // 3. mask.color_range（反転＋合成＋ブラシ追記）マスク付きレイヤー → mask_reads_prev_pixels == true & 拒否
    let l_cr = env
        .ok_step(
            &sid,
            vec![Step::AddImageLayer {
                item_id: fg_id,
                target: ChainTarget::Root,
                at: None,
                name: Some("cr".into()),
                offset: None,
            }],
        )
        .created[0];
    let _ = selection_op(
        &env.env(),
        &sid,
        SelectionOp::ColorRange {
            color: [30, 110, 220],
            tolerance: 10,
            softness: 0,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
        &ivp,
    )
    .unwrap();
    let _ = selection_op(&env.env(), &sid, SelectionOp::Invert, &ivp).unwrap();
    let _ = selection_op(
        &env.env(),
        &sid,
        SelectionOp::Shape {
            kind: ShapeKind::Rect,
            rect: FixedRect {
                x: 0,
                y: 0,
                w: 8 * 256,
                h: 8 * 256,
            },
            path: Vec::new(),
            fill_rule: FillRule::Nonzero,
            antialias: false,
            combine: SelectionCombineMode::Add,
            preview: false,
        },
        &ivp,
    )
    .unwrap();
    let cr_mask_out = env.ok_step(
        &sid,
        vec![Step::AddLayerMask {
            layer: l_cr,
            init: LayerMaskInit::FromSelection,
        }],
    );
    let painted_out = env.ok_step(
        &sid,
        vec![Step::PaintNodeMask {
            node: l_cr,
            actions: vec![
                serde_json::to_value(MaskPaintAction {
                    mode: MaskPaintMode::Add,
                    value: 255,
                    brush: Brush {
                        shape: BrushShape::Circle,
                        size: 3,
                    },
                    points: PointList(vec![IPoint { x: 5, y: 5 }]),
                })
                .unwrap(),
            ],
        }],
    );
    assert!(
        find_layer(image_view(&cr_mask_out).layers.as_ref().unwrap(), l_cr).mask_reads_prev_pixels
    );
    assert!(
        find_layer(image_view(&painted_out).layers.as_ref().unwrap(), l_cr).mask_reads_prev_pixels
    );
    let rej_cr = env.step(&sid, vec![Step::WrapMaskedLayerForEffects { layer: l_cr }]);
    assert!(
        rej_cr
            .rejected
            .as_ref()
            .is_some_and(|r| r.problem.message.contains("下地の画素を参照するマスク")),
        "{:?}",
        rej_cr.rejected
    );

    close(&env.engine, &sid);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn m27_2_downstream_crop_resize_and_trim_alpha_use_prev_dims() {
    for (label, post_op, post_params, expected_out_w, expected_out_h) in [
        (
            "crop",
            "image.crop",
            json!({ "rect": { "x": 0, "y": 0, "w": 40, "h": 30 } }),
            40i64,
            30i64,
        ),
        (
            "resize",
            "image.resize",
            json!({ "width": { "px": 50 }, "height": { "px": 40 }, "filter": "bilinear" }),
            50i64,
            40i64,
        ),
        (
            "trim_alpha",
            "image.trim_alpha",
            json!({ "threshold": 0, "mode": "union" }),
            60i64,
            50i64,
        ),
    ] {
        let env = LayerEnv::new();
        let bg_id = add_png_item(
            &env.lib,
            &solid_rgba8_png(100, 80, [0, 0, 0, 0], None),
            100,
            80,
        );
        let fg_id = add_png_item(
            &env.lib,
            &solid_rgba8_png(100, 80, [220, 40, 40, 255], None),
            100,
            80,
        );
        let opened = env.open(bg_id);
        let sid = opened.session.clone();

        let lid = env
            .ok_step(
                &sid,
                vec![Step::AddImageLayer {
                    item_id: fg_id,
                    target: ChainTarget::Root,
                    at: None,
                    name: Some(label.into()),
                    offset: None,
                }],
            )
            .created[0];
        // 切り抜き外領域（crop 40x30 の外 x=60..80, y=50..70）にマスクを置く
        m27_2_add_centered_rect_mask(&env, &sid, lid, 20, 15, 60, 50);

        env.ok_step(
            &sid,
            vec![Step::Commit {
                edit: Edit::AddNode {
                    at: 1,
                    op: post_op.into(),
                    v: 1,
                    params: post_params,
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            }],
        );

        let pre_w = expected_out_w;
        let pre_h = expected_out_h;
        let pre_pixels = env.render_full_rgba(&sid, pre_w, pre_h);
        if label == "trim_alpha" {
            assert!(
                sample(&env.env(), &sid, 0, 60, 0).unwrap().is_none(),
                "trim_alpha 後は実寸 60×50 に切り詰められているはず"
            );
        }

        let wrap_out = env.ok_step(&sid, vec![Step::WrapMaskedLayerForEffects { layer: lid }]);
        let gid = wrap_out.created[0];
        let g = editor_of(&env.env(), &sid)
            .unwrap()
            .lock_state()
            .as_ref()
            .unwrap()
            .session
            .head()
            .to_graph();
        let group_node = g.nodes.iter().find(|n| n.id == gid).unwrap();
        let inner_node = g.nodes.iter().find(|n| n.id == lid).unwrap();
        let PortRef::Node { id: g0_id } = inner_node.inputs[0] else {
            panic!("{label}: inner.inputs[0] は g0 のはず");
        };
        let g0_node = g.nodes.iter().find(|n| n.id == g0_id).unwrap();
        assert_eq!(g0_node.op, "image.blank", "{label}");
        assert_eq!(
            g0_node.params["width"],
            json!(100),
            "{label}: g0 幅は layer.prev 実寸"
        );
        assert_eq!(
            g0_node.params["height"],
            json!(80),
            "{label}: g0 高さは layer.prev 実寸"
        );
        assert_eq!(group_node.inputs[1], PortRef::Node { id: lid });
        assert_eq!(
            env.render_full_rgba(&sid, pre_w, pre_h),
            pre_pixels,
            "{label}: 効果なしラップ前後で全画素一致"
        );

        close(&env.engine, &sid);
        discard_draft(&env.env(), bg_id).unwrap();
        assert_consistent(&env.lib);
    }
}

#[test]
fn m27_2_in_place_wrap_preserves_downstream_transform_order() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(80, 60, [0, 0, 0, 0], None),
        80,
        60,
    );
    let fg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(80, 60, [220, 40, 40, 255], None),
        80,
        60,
    );
    let opened = env.open(bg_id);
    let sid = opened.session.clone();

    let lid = env
        .ok_step(
            &sid,
            vec![Step::AddImageLayer {
                item_id: fg_id,
                target: ChainTarget::Root,
                at: None,
                name: Some("bottom".into()),
                offset: None,
            }],
        )
        .created[0];
    m27_2_add_centered_rect_mask(&env, &sid, lid, 20, 15, 30, 20);

    let xform_out = env.ok_step(
        &sid,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 1,
                op: "image.transform".into(),
                v: 1,
                params: json!({
                    "corners": [[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]],
                    "canvas": "keep",
                    "outside": "transparent",
                    "filter": "nearest"
                }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let xform_id = xform_out.created[0];
    let pre_pixels = env.render_full_rgba(&sid, 80, 60);

    let wrap_out = env.ok_step(&sid, vec![Step::WrapMaskedLayerForEffects { layer: lid }]);
    let gid = wrap_out.created[0];
    let g = editor_of(&env.env(), &sid)
        .unwrap()
        .lock_state()
        .as_ref()
        .unwrap()
        .session
        .head()
        .to_graph();
    let xform_node = g.nodes.iter().find(|n| n.id == xform_id).unwrap();
    assert_eq!(
        xform_node.inputs[0],
        PortRef::Node { id: gid },
        "下流 image.transform(Keep) がラップ後も gid の下流に残ること"
    );
    assert_eq!(g.outputs[0].from, PortRef::Node { id: xform_id });
    assert_eq!(env.render_full_rgba(&sid, 80, 60), pre_pixels);

    close(&env.engine, &sid);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn m27_2_ungroup_restores_group_attrs_onto_sole_default_child() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(80, 60, [255, 255, 255, 255], None),
        80,
        60,
    );
    let fg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(80, 60, [200, 60, 60, 255], None),
        80,
        60,
    );
    let opened = env.open(bg_id);
    let sid = opened.session.clone();

    let lid = env
        .ok_step(
            &sid,
            vec![Step::AddImageLayer {
                item_id: fg_id,
                target: ChainTarget::Root,
                at: None,
                name: Some("roundtrip".into()),
                offset: None,
            }],
        )
        .created[0];
    m27_2_add_centered_rect_mask(&env, &sid, lid, 20, 15, 40, 30);
    env.ok_step(
        &sid,
        vec![
            Step::SetLayerBlend {
                layer: lid,
                mode: Some(LayerMode::Blend(LayerBlendMode::Multiply)),
                opacity: Some(0.5),
                commit_mode: HandleMode::Commit(CommitMode::Step),
            },
            Step::SetLayerVisible {
                layer: lid,
                visible: false,
            },
            Step::SetLayerEffects {
                layer: lid,
                params: m27_2_fx_shadow_stroke_json(),
                commit_mode: HandleMode::Commit(CommitMode::Step),
            },
        ],
    );

    let gid = env
        .ok_step(&sid, vec![Step::WrapMaskedLayerForEffects { layer: lid }])
        .created[0];
    env.ok_step(&sid, vec![Step::RemoveLayerEffects { layer: gid }]);
    let ug_out = env.ok_step(&sid, vec![Step::UngroupLayer { layer: gid }]);
    let restored = find_layer(image_view(&ug_out).layers.as_ref().unwrap(), lid);
    assert_eq!(restored.mode, LayerMode::Blend(LayerBlendMode::Multiply));
    assert!((restored.opacity - 0.5).abs() < 1e-6);
    assert!(!restored.visible);
    assert_eq!(restored.parent, None);

    close(&env.engine, &sid);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn m27_2_ungroup_skips_restore_for_selection_transform_and_locked_child() {
    let env = LayerEnv::new();
    let bg_id = add_png_item(
        &env.lib,
        &solid_rgba8_png(64, 48, [255, 255, 255, 255], None),
        64,
        48,
    );
    let opened = env.open(bg_id);
    let sid = opened.session.clone();

    // 1. ロックされた単一子（Normal / 1.0 / visible = true）を Multiply 分離グループで包んで解除しても、
    //    ロック済み子の合成モード・不透明度・可視状態は変更しない
    let gid_locked = env
        .ok_step(
            &sid,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through: false,
                name: Some("locked_wrap".into()),
            }],
        )
        .created[0];
    let locked_child = env
        .ok_step(
            &sid,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Group(gid_locked),
                at: None,
                name: Some("locked_child".into()),
            }],
        )
        .created[0];
    env.ok_step(
        &sid,
        vec![
            Step::SetLayerMeta {
                layer: locked_child,
                name: None,
                locked: Some(true),
            },
            Step::SetLayerBlend {
                layer: gid_locked,
                mode: Some(LayerMode::Blend(LayerBlendMode::Multiply)),
                opacity: Some(0.4),
                commit_mode: HandleMode::Commit(CommitMode::Step),
            },
        ],
    );
    let ug_locked = env.ok_step(&sid, vec![Step::UngroupLayer { layer: gid_locked }]);
    let child_after = find_layer(
        image_view(&ug_locked).layers.as_ref().unwrap(),
        locked_child,
    );
    assert_eq!(child_after.mode, LayerMode::Blend(LayerBlendMode::Normal));
    assert!((child_after.opacity - 1.0).abs() < 1e-6);
    assert!(child_after.visible);
    assert!(child_after.locked);

    // 2. SelectionTransform（composite = "mix"）を単独子に持つ Multiply 分離グループの解除が
    //    Blend::infer 違反を起こさず成功し、SelectionTransform の mix / Normal / 1.0 を保つ
    let gid_st = env
        .ok_step(
            &sid,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through: false,
                name: Some("st_wrap".into()),
            }],
        )
        .created[0];
    env.ok_step(
        &sid,
        vec![Step::SetLayerBlend {
            layer: gid_st,
            mode: Some(LayerMode::Blend(LayerBlendMode::Multiply)),
            opacity: Some(0.5),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let mut g = editor_of(&env.env(), &sid)
        .unwrap()
        .lock_state()
        .as_ref()
        .unwrap()
        .session
        .head()
        .to_graph();
    let g_node = g.nodes.iter().find(|n| n.id == gid_st).unwrap().clone();
    let g0_port = g_node.inputs[1];
    let st_id = NodeId(g.next_id);
    g.next_id += 1;
    g.nodes.push(kura_engine::doc::Node {
        id: st_id,
        op: "layer.blend".into(),
        v: 2,
        params: json!({
            "mode": "normal",
            "opacity": 1.0,
            "offset": { "x": 0, "y": 0 },
            "composite": "mix"
        }),
        inputs: vec![g0_port, g0_port],
        seed: u64::from(st_id.0),
        enabled: true,
        meta: Some(kura_engine::doc::NodeMeta {
            name: None,
            locked: false,
            role: Some(kura_engine::doc::LayerRole::SelectionTransform),
        }),
    });
    if let Some(gn) = g.nodes.iter_mut().find(|n| n.id == gid_st) {
        gn.inputs[1] = PortRef::Node { id: st_id };
    }
    g.sort_dfs().unwrap();
    env.ok_step(
        &sid,
        vec![Step::Commit {
            edit: Edit::Replace { graph: g },
            mode: CommitMode::Step,
        }],
    );
    env.ok_step(&sid, vec![Step::UngroupLayer { layer: gid_st }]);
    let after_g = editor_of(&env.env(), &sid)
        .unwrap()
        .lock_state()
        .as_ref()
        .unwrap()
        .session
        .head()
        .to_graph();
    let st_node = after_g.nodes.iter().find(|n| n.id == st_id).unwrap();
    assert_eq!(st_node.params["mode"], json!("normal"));
    assert_eq!(st_node.params["opacity"].as_f64(), Some(1.0));
    assert_eq!(st_node.params["composite"], json!("mix"));

    close(&env.engine, &sid);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}
