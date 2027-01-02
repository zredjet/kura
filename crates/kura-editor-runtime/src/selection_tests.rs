//! M21 段 4 結合テスト：`SelectionState`・`kura://` マスクタイル配信・4 種の適用 `Step`・統合 `⌘Z`・
//! `NodeSummary.inputs`・ダイヤモンド内 `op_node` ツール透過・段 6 確定マスク操作・保存 E4 一致。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use kura_engine::budget::Class;
use kura_engine::codec::CodecSet;
use kura_engine::doc::{InputId, PortRef};
use kura_engine::geom::{FixedRect, IPoint, IRect};
use kura_engine::monitor::CancelFlag;
use kura_engine::ops::mask::fill::MaskFillBlend;
use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
use kura_engine::ops::mask::shape::{FillRule, ShapeKind};
use kura_engine::paint::{Brush, BrushShape, Connectivity, FixedPointList, PointList};
use kura_engine::session::{CommitMode, Edit, SubgraphNode, SubgraphPort, SubgraphSplice};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use kura_engine::{Engine, Graph, NoMonitor};
use rusqlite::params;
use serde_json::json;

use super::selection::{PUBLISHED_MASK_MAX_BYTES, PublishedMask};
use super::*;
use kura_core::edit::{ENGINE_WORK_DIR, EditHandler};
use kura_core::jobs::{EventSink, JobKind};
use kura_core::library::Library;
use kura_core_test_support::FakeEngineFactory;

const WAIT: Duration = Duration::from_secs(60);

struct SelEnv {
    _dir: tempfile::TempDir,
    lib: Arc<Library>,
    jobs: JobManager,
    engine: Arc<EngineServices>,
}

impl SelEnv {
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

    fn sel(&self, session: &str, op: SelectionOp) -> SelectionSummary {
        match selection_op(&self.env(), session, op, &ImageViewport::whole()).unwrap() {
            SelectionOpOutcome::Shown(s) => *s,
            other => panic!("選択操作が失敗しました: {other:?}"),
        }
    }

    fn sel_outcome(&self, session: &str, op: SelectionOp) -> SelectionOpOutcome {
        selection_op(&self.env(), session, op, &ImageViewport::whole()).unwrap()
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

/// 2 色＋赤青グラデのテスト用 `Rgb8` 画像（`w × h`）。左半分は暖色グレー、右半分は青寄りで WB・Wand・ColorRange に使いやすい。
fn make_test_rgb8_png(w: u32, h: u32) -> Vec<u8> {
    let mut rows = vec![0u8; (w as usize) * (h as usize) * 3];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) as usize) * 3;
            if x < w / 2 && y < h / 2 {
                // 左上：均一な暖色系パッチ（自動選択・WB スポイト向き）
                rows[off] = 180;
                rows[off + 1] = 140;
                rows[off + 2] = 100;
            } else if x >= w / 2 {
                // 右半分：青系パッチ（色域選択向き）
                rows[off] = 30;
                rows[off + 1] = 110;
                rows[off + 2] = 220;
            } else {
                // 左下：緑系グラデーション
                rows[off] = 40;
                rows[off + 1] = 160u8.saturating_add((x % 60) as u8);
                rows[off + 2] = 60;
            }
        }
    }
    let px = Raster::from_rows(w, h, PixelFormat::Rgb8, None, &rows).unwrap();
    encode_png(&Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    })))
}

fn make_gray8_png(w: u32, h: u32) -> Vec<u8> {
    let mut rows = vec![0u8; (w as usize) * (h as usize)];
    for y in 0..h {
        for x in 0..w {
            rows[(y * w + x) as usize] = ((x * 255) / w.max(1)) as u8;
        }
    }
    let px = Raster::from_rows(w, h, PixelFormat::Gray8, None, &rows).unwrap();
    encode_png(&Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    })))
}

fn make_indexed8_png(w: u32, h: u32) -> Vec<u8> {
    let pal = kura_engine::value::Palette {
        colors: vec![[200, 50, 50, 255], [50, 200, 50, 255], [50, 50, 200, 255]],
    };
    let mut rows = vec![0u8; (w as usize) * (h as usize)];
    for y in 0..h {
        for x in 0..w {
            rows[(y * w + x) as usize] = if x < w / 2 { 0 } else { 1 };
        }
    }
    let px = Raster::from_rows(w, h, PixelFormat::Indexed8, Some(pal), &rows).unwrap();
    encode_png(&Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    })))
}

fn add_wav_item(lib: &Library, rate: u32, frames: u64) -> i64 {
    let mut samples = vec![0i16; frames as usize];
    for (i, s) in samples.iter_mut().enumerate() {
        *s = ((i % 32) as i16 - 16) * 512;
    }
    let data_bytes = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    let hash = *blake3::hash(&wav).as_bytes();
    let path = lib.layout().content_path(&hash, "wav");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &wav).unwrap();
    let size = wav.len() as i64;
    lib.db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO items (hash, ext, kind, mime, size_bytes, duration_ms, title, original_name, original_path,
                                    source_site, imported_at, updated_at, thumb_state, proxy_state, analysis_state)
                 VALUES (?1, 'wav', 'audio', 'audio/wav', ?2, 1000, '音', '音.wav', '/src/音.wav', 'local', 1, 1,
                         'ready', 'not_needed', 'ready')",
                params![&hash[..], size],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
}

fn rect_op(x: i64, y: i64, w: u64, h: u64, combine: SelectionCombineMode) -> SelectionOp {
    SelectionOp::Shape {
        kind: ShapeKind::Rect,
        rect: FixedRect {
            x: x * 256,
            y: y * 256,
            w: w * 256,
            h: h * 256,
        },
        path: Vec::new(),
        fill_rule: FillRule::Nonzero,
        antialias: true,
        combine,
        preview: false,
    }
}

fn mask_stroke_json(mode: MaskPaintMode, pts: &[(i64, i64)], size: u8) -> serde_json::Value {
    let action = MaskPaintAction {
        mode,
        value: 255,
        brush: Brush {
            shape: BrushShape::Circle,
            size,
        },
        points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
    };
    serde_json::to_value(action).unwrap()
}

fn decode_png(bytes: &[u8]) -> Value {
    let engine = Engine::new().unwrap();
    CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(bytes),
            "png",
            &Default::default(),
            engine.limits(),
            &NoMonitor,
        )
        .unwrap()
        .0
}

fn render_direct(png: &[u8], g: &Graph) -> Value {
    let engine = Engine::new().unwrap();
    let val = decode_png(png);
    let plan = engine
        .compile(g, &BTreeMap::from([(InputId(0), val.shape())]))
        .unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        kura_engine::render::InputValue {
            value: val,
            source: kura_engine::Digest::default(),
        },
    )]);
    engine
        .render(&plan, &inputs, &NoMonitor)
        .unwrap()
        .outputs
        .into_iter()
        .find(|o| o.id == kura_engine::doc::OutputId(0))
        .unwrap()
        .value
}

/// 1. 選択作成（図形・パス・自動選択・色域・ブラシ・足す／引く／重なり・整える仮／確定／取消・全選択・反転・解除）が
///    `EditSession` を一切汚さず、`/edit/{session}/selection/{gen}/{level}/{tx}/{ty}` で `Gray8` を配り、`Tile::Zero` は 404 になる。
#[test]
fn selection_ops_do_not_mutate_session_and_serve_gray8_tiles_with_zero_tile_404() {
    let env = SelEnv::new();
    // 2 タイル幅 × 2 タイル高（320×320）にして、左上タイル (0,0) のみ選択 → (1,0),(0,1),(1,1) が Tile::Zero になることを検証
    let png = make_test_rgb8_png(320, 320);
    let id = add_png_item(&env.lib, &png, 320, 320);
    let opened = env.open(id);
    let s = &opened.session;
    assert_eq!(opened.outcome.status.rev, 0);
    assert!(!opened.outcome.status.dirty);
    let init_sel = opened.outcome.selection.as_ref().unwrap();
    assert!(!init_sel.active);
    assert!(init_sel.empty);

    // 矩形選択（左上 (10,20, 60×40) → タイル [0, 0] のみ非空）
    let r1 = env.sel(s, rect_op(10, 20, 60, 40, SelectionCombineMode::Replace));
    assert!(r1.active);
    assert!(!r1.empty);
    assert_eq!(r1.level, 0);
    assert_eq!(r1.bounds, Some(IRect::new(10, 20, 60, 40)));
    assert_eq!(r1.tiles, vec![[0, 0]]);
    assert!(r1.can_undo);
    assert!(r1.unified_can_undo);

    // タイル (0, 0) は生 Gray8 256×256 = 65536 B で取得でき、(10, 20) が 255・(0, 0) が 0
    let t00 = tile::serve_selection(
        &env.engine,
        &SelectionTileRequest {
            session: s,
            generation: r1.generation,
            level: r1.level,
            tx: 0,
            ty: 0,
        },
    )
    .unwrap();
    assert_eq!(t00.len(), 256 * 256);
    assert_eq!(t00[20 * 256 + 10], 255);
    assert_eq!(t00[0], 0);

    // Tile::Zero タイル (1, 0) は 404
    let err_zero = tile::serve_selection(
        &env.engine,
        &SelectionTileRequest {
            session: s,
            generation: r1.generation,
            level: r1.level,
            tx: 1,
            ty: 0,
        },
    )
    .unwrap_err();
    assert_eq!(err_zero.status(), 404);

    // 範囲外・不正世代・不正レベル・未知セッションも 404
    for req in [
        SelectionTileRequest {
            session: s,
            generation: r1.generation + 99,
            level: 0,
            tx: 0,
            ty: 0,
        },
        SelectionTileRequest {
            session: s,
            generation: r1.generation,
            level: 1,
            tx: 0,
            ty: 0,
        },
        SelectionTileRequest {
            session: s,
            generation: r1.generation,
            level: 0,
            tx: 9,
            ty: 9,
        },
        SelectionTileRequest {
            session: "deadbeef",
            generation: r1.generation,
            level: 0,
            tx: 0,
            ty: 0,
        },
    ] {
        assert_eq!(
            tile::serve_selection(&env.engine, &req)
                .unwrap_err()
                .status(),
            404
        );
    }

    // 楕円を足す（右下タイル (1,1) にも掛かる）
    let r2 = env.sel(
        s,
        SelectionOp::Shape {
            kind: ShapeKind::Ellipse,
            rect: FixedRect {
                x: 270 * 256,
                y: 270 * 256,
                w: 30 * 256,
                h: 30 * 256,
            },
            path: Vec::new(),
            fill_rule: FillRule::Nonzero,
            antialias: true,
            combine: SelectionCombineMode::Add,
            preview: false,
        },
    );
    assert!(r2.generation > r1.generation);
    assert!(r2.tiles.contains(&[0, 0]));
    assert!(r2.tiles.contains(&[1, 1]));
    assert!(!r2.tiles.contains(&[1, 0]));

    // パス選択（三角形、置換）
    let tri = FixedPointList(vec![
        IPoint {
            x: 20 * 256,
            y: 20 * 256,
        },
        IPoint {
            x: 80 * 256,
            y: 20 * 256,
        },
        IPoint {
            x: 50 * 256,
            y: 80 * 256,
        },
    ]);
    let r3 = env.sel(
        s,
        SelectionOp::Shape {
            kind: ShapeKind::Path,
            rect: FixedRect::default(),
            path: vec![tri],
            fill_rule: FillRule::Evenodd,
            antialias: true,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
    );
    assert!(!r3.empty);
    assert_eq!(r3.tiles, vec![[0, 0]]);

    // 自動選択（左上均一パッチ (10, 10) を選ぶ）
    let r4 = env.sel(
        s,
        SelectionOp::Wand {
            at: IPoint { x: 10, y: 10 },
            tolerance: 10,
            connectivity: Connectivity::Four,
            contiguous: true,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
    );
    assert_eq!(r4.bounds, Some(IRect::new(0, 0, 160, 160)));

    // 色域選択（右半分の青 [30, 110, 220] を選ぶ）
    let r5 = env.sel(
        s,
        SelectionOp::ColorRange {
            color: [30, 110, 220],
            tolerance: 10,
            softness: 0,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
    );
    assert_eq!(r5.bounds, Some(IRect::new(160, 0, 160, 320)));

    // ブラシで選ぶ（追加＋減算）
    let r6 = env.sel(
        s,
        SelectionOp::Paint {
            actions: vec![mask_stroke_json(
                MaskPaintMode::Add,
                &[(20, 20), (30, 20)],
                10,
            )],
        },
    );
    assert!(r6.bounds.unwrap().x < 25);

    // 整える：仮プレビュー → 取消 → 仮プレビュー → 確定
    let p_ref = env.sel(
        s,
        SelectionOp::Refine {
            morph: 4,
            feather: 3.0,
            invert: false,
            preview: true,
        },
    );
    assert!(p_ref.provisional);
    assert_eq!(p_ref.refine.morph, 4);
    assert!((p_ref.refine.feather - 3.0).abs() < 1e-9);
    let c_ref = env.sel(s, SelectionOp::CancelPreview);
    assert!(!c_ref.provisional);
    assert_eq!(c_ref.refine.morph, 0);
    let _ = env.sel(
        s,
        SelectionOp::Refine {
            morph: 2,
            feather: 1.5,
            invert: false,
            preview: true,
        },
    );
    let k_ref = env.sel(s, SelectionOp::CommitPreview);
    assert!(!k_ref.provisional);
    assert_eq!(k_ref.refine.morph, 2);

    // すべて選択 → 反転（空） → 反転（全選択に戻る） → 解除
    let all = env.sel(s, SelectionOp::SelectAll);
    assert_eq!(all.bounds, Some(IRect::new(0, 0, 320, 320)));
    let inv1 = env.sel(s, SelectionOp::Invert);
    assert!(inv1.empty);
    assert!(inv1.refine.invert);
    let inv2 = env.sel(s, SelectionOp::Invert);
    assert!(!inv2.empty);
    assert!(!inv2.refine.invert);
    let clr = env.sel(s, SelectionOp::Clear);
    assert!(!clr.active);
    assert!(clr.empty);

    // この間 EditSession は rev=0・dirty=false・can_undo=false のまま一切汚れていない
    let v = view(&env.env(), s, &Viewport::whole()).unwrap();
    assert_eq!(v.status.rev, 0);
    assert_eq!(v.status.head, 0);
    assert!(!v.status.dirty);
    assert!(!v.status.can_undo);
    assert_eq!(
        env.lib
            .db()
            .read(|c| kura_core::edit::drafts::get(c, id))
            .unwrap(),
        None
    );

    // Indexed8 で Wand(tolerance != 0) は状態を壊さず Invalid で拒否
    let idx_png = make_indexed8_png(64, 64);
    let idx_id = add_png_item(&env.lib, &idx_png, 64, 64);
    let idx_open = env.open(idx_id);
    let s2 = &idx_open.session;
    let good = env.sel(s2, rect_op(4, 4, 16, 16, SelectionCombineMode::Replace));
    let bad = env.sel_outcome(
        s2,
        SelectionOp::Wand {
            at: IPoint { x: 5, y: 5 },
            tolerance: 12,
            connectivity: Connectivity::Four,
            contiguous: true,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
    );
    assert!(matches!(
        bad,
        SelectionOpOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            ..
        })
    ));
    // 直前の選択が壊れていない
    let after = env.sel(s2, SelectionOp::View);
    assert_eq!(after.bounds, good.bounds);
}

/// 2. 音声（Audio）と複数フレーム列（Frames）では選択操作・適用をパニックせず安全に拒否する。
#[test]
fn selection_rejects_audio_and_frames_without_panic() {
    let env = SelEnv::new();
    // 音声アイテム
    let wav_id = add_wav_item(&env.lib, 44_100, 44_100);
    let wav_open = open(
        &env.env(),
        &OpenRequest {
            item_id: wav_id,
            viewport: Viewport::audio_idle(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    assert!(wav_open.outcome.selection.is_none());
    assert!(matches!(
        env.sel_outcome(&wav_open.session, SelectionOp::SelectAll),
        SelectionOpOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            ..
        })
    ));

    // 画像を sprite.split_grid でフレーム列へ変換すると選択が自動クリアされ、以降の選択操作も拒否される
    let png = make_test_rgb8_png(64, 64);
    let id = add_png_item(&env.lib, &png, 64, 64);
    let opened = env.open(id);
    let s = &opened.session;
    let sel = env.sel(s, rect_op(0, 0, 32, 32, SelectionCombineMode::Replace));
    assert!(sel.active);
    let split = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "sprite.split_grid".into(),
                v: 1,
                params: json!({
                    "grid": { "cellW": 32, "cellH": 32, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 },
                    "durationMs": 100,
                    "skipEmpty": false
                }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(split.rejected.is_none());
    assert!(split.selection.is_none());
    assert!(matches!(
        env.sel_outcome(s, SelectionOp::SelectAll),
        SelectionOpOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            ..
        })
    ));
}

/// 3. 選択履歴 32 操作上限・統合 `⌘Z`/`⇧⌘Z` の 3 ケース・寸法変更自動クリア・色系選択のライブ再評価。
#[test]
fn selection_history_32_steps_unified_undo_three_cases_and_auto_clear() {
    let env = SelEnv::new();
    let png = make_test_rgb8_png(128, 128);
    let id = add_png_item(&env.lib, &png, 128, 128);
    let opened = env.open(id);
    let s = &opened.session;

    // ケース ①：35 回連続で選択変更 → 選択 Undo は最大 32 回（文書は不変）
    for i in 0..35u64 {
        env.sel(
            s,
            rect_op(i as i64, 0, 20, 20, SelectionCombineMode::Replace),
        );
    }
    let mut undone = 0usize;
    loop {
        let cur = env.sel(s, SelectionOp::Undo);
        undone += 1;
        if !cur.can_undo {
            break;
        }
        assert!(undone <= SELECTION_HISTORY_MAX + 1);
    }
    assert_eq!(undone, SELECTION_HISTORY_MAX);
    // 1 回やり直しで戻る
    let redone = env.sel(s, SelectionOp::Redo);
    assert!(redone.active);
    assert_eq!(redone.bounds, Some(IRect::new(3, 0, 20, 20)));

    // 選択解除直後の UnifiedUndo で選択が再復元される
    let cleared = env.sel(s, SelectionOp::Clear);
    assert!(!cleared.active);
    let restored = env.step(s, vec![Step::UnifiedUndo]);
    assert!(restored.selection.as_ref().unwrap().active);
    assert_eq!(
        restored.selection.as_ref().unwrap().bounds,
        Some(IRect::new(3, 0, 20, 20))
    );

    // ケース ③：選択を残したまま右パネルで露出調整 → UnifiedUndo 1 回目は露出だけ戻し選択維持（同じ gen）
    let before_gen = restored.selection.as_ref().unwrap().generation;
    let exp_out = env.step(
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
    assert_eq!(exp_out.doc.order.len(), 1);
    // 幾何選択なので露出変更で再計算されず同じ gen を維持
    assert_eq!(exp_out.selection.as_ref().unwrap().generation, before_gen);
    let u3 = env.step(s, vec![Step::UnifiedUndo]);
    assert!(u3.doc.order.is_empty(), "文書編集が先に 1 操作戻る");
    assert!(u3.selection.as_ref().unwrap().active, "選択範囲は維持");
    assert_eq!(
        u3.selection.as_ref().unwrap().bounds,
        Some(IRect::new(3, 0, 20, 20))
    );

    // ケース ②：選択適用（マスク付き調整）直後の UnifiedUndo 1 回で文書取消＋適用直前選択を同時復元、UnifiedRedo で再適用＋再解除
    let applied = env.step(
        s,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            at: None,
        }],
    );
    assert!(applied.rejected.is_none());
    assert!(!applied.selection.as_ref().unwrap().active);
    assert_eq!(applied.doc.order.len(), 4); // shape + refine + exposure + blend
    let u2 = env.step(s, vec![Step::UnifiedUndo]);
    assert!(u2.doc.order.is_empty());
    assert!(u2.selection.as_ref().unwrap().active);
    assert_eq!(
        u2.selection.as_ref().unwrap().bounds,
        Some(IRect::new(3, 0, 20, 20))
    );
    let r2 = env.step(s, vec![Step::UnifiedRedo]);
    assert_eq!(r2.doc.order.len(), 4);
    assert!(!r2.selection.as_ref().unwrap().active);
    // 直接 Step::Undo でも適用直前の選択が復元される
    let direct_u = env.step(s, vec![Step::Undo]);
    assert!(direct_u.doc.order.is_empty());
    assert!(direct_u.selection.as_ref().unwrap().active);

    // ApplySelectionCrop 後の UnifiedUndo で出力寸法 (128×128) ごと選択範囲が復元される
    let cropped = env.step(s, vec![Step::ApplySelectionCrop]);
    assert!(cropped.rejected.is_none());
    assert_eq!(cropped.selection.as_ref().unwrap().full, (20, 20));
    assert!(!cropped.selection.as_ref().unwrap().active);
    let undo_crop = env.step(s, vec![Step::UnifiedUndo]);
    assert_eq!(undo_crop.selection.as_ref().unwrap().full, (128, 128));
    assert!(undo_crop.selection.as_ref().unwrap().active);
    assert_eq!(
        undo_crop.selection.as_ref().unwrap().bounds,
        Some(IRect::new(3, 0, 20, 20))
    );

    // 通常操作による寸法変化（image.resize）で選択が自動クリアされる
    let resized = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "image.resize".into(),
                v: 1,
                params: json!({ "width": { "px": 64 }, "height": { "px": 64 }, "filter": "bilinear" }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(resized.rejected.is_none());
    assert!(!resized.selection.as_ref().unwrap().active);
    assert_eq!(resized.selection.as_ref().unwrap().full, (64, 64));

    // 色系選択（ColorRange）は文書画素変化（露出上げ）に追従してライブ再評価（gen 更新）される
    let cr = env.sel(
        s,
        SelectionOp::ColorRange {
            color: [180, 140, 100],
            tolerance: 10,
            softness: 0,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
    );
    assert!(!cr.empty);
    let bright = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 1,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 2.5 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let after_cr = bright.selection.as_ref().unwrap();
    assert!(after_cr.active);
    assert!(
        after_cr.generation > cr.generation,
        "色系選択は画素変化で再評価される"
    );
    assert!(
        after_cr.empty,
        "露出 +2.5 で元の [180,140,100] 色域から外れる"
    );
}

/// 4. 選択範囲の適用 4 種（調整／効果・塗る・消す・切り抜く［整数矩形 vs 非矩形／ぼかし／反転］）と途中挿入・拒否条件。
#[test]
fn selection_apply_four_hands_mid_insertion_and_guards() {
    let env = SelEnv::new();
    let png = make_test_rgb8_png(100, 80);
    let id = add_png_item(&env.lib, &png, 100, 80);
    let opened = env.open(id);
    let s = &opened.session;

    // 幾何操作・メタデータ操作は ApplySelectionAdjust で拒否
    env.sel(s, rect_op(10, 10, 30, 30, SelectionCombineMode::Replace));
    for forbidden in [
        (
            "image.crop",
            json!({ "rect": { "x": 0, "y": 0, "w": 100, "h": 80 } }),
        ),
        ("image.resize", json!({ "width": 100, "height": 80 })),
        ("image.rotate", json!({ "angle": 0.0 })),
        ("image.flip", json!({ "axis": "horizontal" })),
        ("meta.set_pivot", json!({ "pivot": { "x": 0, "y": 0 } })),
        ("mask.shape", json!({ "kind": "empty" })),
    ] {
        let out = env.step(
            s,
            vec![Step::ApplySelectionAdjust {
                op: forbidden.0.into(),
                v: 1,
                params: forbidden.1,
                at: None,
            }],
        );
        assert!(
            out.rejected.is_some(),
            "{} はマスク付き調整として拒否されるべき",
            forbidden.0
        );
    }

    // Refine 付き選択を ApplySelectionAdjust で適用しても mask.refine が二重にならない（ちょうど 1 個）
    env.sel(
        s,
        SelectionOp::Refine {
            morph: 1,
            feather: 2.0,
            invert: false,
            preview: false,
        },
    );
    let adj = env.step(
        s,
        vec![Step::ApplySelectionAdjust {
            op: "filter.gaussian_blur".into(),
            v: 1,
            params: json!({ "radius": 2.0 }),
            at: None,
        }],
    );
    assert!(adj.rejected.is_none());
    let g1 = head_graph(&env.env(), s).unwrap();
    assert_eq!(
        g1.nodes.iter().filter(|n| n.op == "mask.refine").count(),
        1,
        "mask.refine は二重にならない"
    );
    assert_eq!(adj.created.len(), 1);
    let first_blend = adj.created[0];
    assert_eq!(
        g1.nodes.iter().find(|n| n.id == first_blend).unwrap().op,
        "layer.blend"
    );

    // メインチェーンの途中（at = Some(0)：既存のマスク付きダイヤモンドの手前）へ ApplySelectionFill を差し込む
    env.sel(s, rect_op(5, 5, 20, 20, SelectionCombineMode::Replace));
    let fill = env.step(
        s,
        vec![Step::ApplySelectionFill {
            color: [255, 0, 0, 255],
            opacity: 0.8,
            blend: MaskFillBlend::Replace,
            at: Some(0),
        }],
    );
    assert!(fill.rejected.is_none());
    let fill_id = fill.created[0];
    let g2 = head_graph(&env.env(), s).unwrap();
    // 既存の first_blend の入力 0 が fill_id へ張り替わっている
    assert_eq!(
        g2.nodes
            .iter()
            .find(|n| n.id == first_blend)
            .unwrap()
            .inputs[0],
        PortRef::Node { id: fill_id }
    );

    // ApplySelectionErase を末尾へ
    env.sel(s, rect_op(50, 10, 20, 20, SelectionCombineMode::Replace));
    let erase = env.step(
        s,
        vec![Step::ApplySelectionErase {
            opacity: 1.0,
            at: None,
        }],
    );
    assert!(erase.rejected.is_none());
    let g3 = head_graph(&env.env(), s).unwrap();
    assert!(g3.nodes.iter().any(|n| n.op == "mask.erase"));

    // 1. 単一無ぼかし整数矩形で ApplySelectionCrop（別セッションの不透明 Rgb8 で形式維持を検証）
    let opened2 = env.open(id);
    let s2 = &opened2.session;
    env.sel(s2, rect_op(10, 10, 40, 30, SelectionCombineMode::Replace));
    let crop_rect = env.step(s2, vec![Step::ApplySelectionCrop]);
    assert!(crop_rect.rejected.is_none());
    let g_rect = head_graph(&env.env(), s2).unwrap();
    assert_eq!(g_rect.nodes.len(), 1);
    assert_eq!(g_rect.nodes[0].op, "image.crop");
    match &crop_rect.view {
        ViewOutcome::Shown(ViewInfo::Image(info)) => {
            assert_eq!(info.full, (40, 30));
            assert_eq!(info.format.as_deref(), Some("rgb8"), "不透明形式を維持");
        }
        other => panic!("unexpected view: {other:?}"),
    }

    // 切り抜き（非 Identity）より手前（at = Some(0)）への途中挿入は座標不一致のため拒否
    env.sel(s2, rect_op(0, 0, 10, 10, SelectionCombineMode::Replace));
    let bad_mid = env.step(
        s2,
        vec![Step::ApplySelectionFill {
            color: [0, 255, 0, 255],
            opacity: 1.0,
            blend: MaskFillBlend::Over,
            at: Some(0),
        }],
    );
    assert!(bad_mid.rejected.is_some());

    // 2. 非矩形（楕円）での ApplySelectionCrop → 反転 mask.refine + mask.erase + image.crop（1 回の Undo・RGBA8 昇格）
    let opened3 = env.open(id);
    let s3 = &opened3.session;
    env.sel(
        s3,
        SelectionOp::Shape {
            kind: ShapeKind::Ellipse,
            rect: FixedRect {
                x: 20 * 256,
                y: 10 * 256,
                w: 40 * 256,
                h: 30 * 256,
            },
            path: Vec::new(),
            fill_rule: FillRule::Nonzero,
            antialias: true,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
    );
    let crop_ellipse = env.step(s3, vec![Step::ApplySelectionCrop]);
    assert!(crop_ellipse.rejected.is_none());
    let g_el = head_graph(&env.env(), s3).unwrap();
    assert!(g_el.nodes.iter().any(|n| n.op == "mask.erase"));
    assert!(g_el.nodes.iter().any(|n| n.op == "image.crop"));
    let ref_node = g_el.nodes.iter().find(|n| n.op == "mask.refine").unwrap();
    assert_eq!(ref_node.params.get("invert"), Some(&json!(true)));
    // 四隅 (0, 0) は楕円の外側なので透明 (alpha == 0)、中央 (20, 15) は不透明 (alpha == 255)
    let corner = sample(&env.env(), s3, 0, 0, 0).unwrap().unwrap();
    assert_eq!(corner.rgba[3], 0);
    let center = sample(&env.env(), s3, 0, 20, 15).unwrap().unwrap();
    assert_eq!(center.rgba[3], 255);

    // 3. 空の選択範囲（互いに素な Intersect）で ApplySelectionCrop は拒否
    env.sel(s3, rect_op(0, 0, 5, 5, SelectionCombineMode::Replace));
    env.sel(s3, rect_op(20, 20, 5, 5, SelectionCombineMode::Intersect));
    let crop_empty = env.step(s3, vec![Step::ApplySelectionCrop]);
    assert!(crop_empty.rejected.is_some());
}

/// 5. `NodeSummary.inputs` とダイヤモンド内 `op_node` への［自動］・［WB スポイト］・［ヒストグラム］・［比較表示］・形式拡張バッジ透過。
#[test]
fn node_summary_inputs_and_diamond_transparent_tools() {
    let env = SelEnv::new();
    let png = make_test_rgb8_png(120, 100);
    let id = add_png_item(&env.lib, &png, 120, 100);
    let opened = env.open(id);
    let s = &opened.session;

    // マスク付き adjust.levels（右半分のみ）とマスク付き adjust.white_balance（全面寄り）を投入し、さらに後ろに image.crop(10, 10, 80, 70) を追加する
    env.sel(s, rect_op(60, 0, 60, 100, SelectionCombineMode::Replace));
    let lv_out = env.step(
        s,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.levels".into(),
            v: 1,
            params: json!({}),
            at: None,
        }],
    );
    assert!(lv_out.rejected.is_none());
    // DocDelta の NodeSummary に inputs が含まれている
    let lv_blend_node = lv_out
        .doc
        .nodes
        .iter()
        .find(|n| n.op == "layer.blend")
        .unwrap();
    assert_eq!(lv_blend_node.inputs.len(), 3);
    let lv_op_id = lv_out
        .doc
        .nodes
        .iter()
        .find(|n| n.op == "adjust.levels")
        .unwrap()
        .id;

    env.sel(s, rect_op(0, 0, 100, 90, SelectionCombineMode::Replace));
    let wb_out = env.step(
        s,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.white_balance".into(),
            v: 1,
            params: json!({}),
            at: None,
        }],
    );
    assert!(wb_out.rejected.is_none());
    let wb_op_id = wb_out
        .doc
        .nodes
        .iter()
        .find(|n| n.op == "adjust.white_balance")
        .unwrap()
        .id;

    // 後ろに crop(10, 10, 80, 70) を投入する
    let cropped = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 2,
                op: "image.crop".into(),
                v: 1,
                params: json!({ "rect": { "x": 10, "y": 10, "w": 80, "h": 70 } }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(cropped.rejected.is_none());

    // ImageViewInfo.nodes にダイヤモンド内の lv_op_id・wb_op_id が含まれ、mappable_from_output == true
    let info = match &cropped.view {
        ViewOutcome::Shown(ViewInfo::Image(i)) => i,
        other => panic!("unexpected: {other:?}"),
    };
    let lv_info = info.nodes.iter().find(|n| n.id == lv_op_id).unwrap();
    assert!(lv_info.mappable_from_output);
    assert_eq!(lv_info.in_format.as_deref(), Some("rgb8"));
    let wb_info = info.nodes.iter().find(|n| n.id == wb_op_id).unwrap();
    assert!(wb_info.mappable_from_output);

    // 1. マスク付き adjust.levels への［自動］
    let auto_lv = env.step(s, vec![Step::AutoAdjust { node: lv_op_id }]);
    assert!(auto_lv.rejected.is_none());

    // 2. マスク付き adjust.white_balance への［グレー点スポイト］（出力座標 (10, 10) → crop 前 (20, 20) の暖色 [180,140,100] を取得する）
    let wb_pick = env.step(
        s,
        vec![Step::WhiteBalancePick {
            node: wb_op_id,
            frame: 0,
            x: 10,
            y: 10,
            in_node_space: false,
        }],
    );
    assert!(
        wb_pick.rejected.is_none(),
        "wb_pick rejected: {:?}",
        wb_pick.rejected
    );
    let g_wb = head_graph(&env.env(), s).unwrap();
    let wb_params = &g_wb.nodes.iter().find(|n| n.id == wb_op_id).unwrap().params;
    assert!(
        wb_params["temperature"].as_f64().unwrap() < -1.0,
        "暖色グレー点から負の色温度が逆算される: {wb_params}"
    );

    // 3. ダイヤモンド内 op_node の入力ヒストグラム
    let hist = histogram_target(&env.env(), s, 0, HistogramTarget::NodeInput(lv_op_id))
        .unwrap()
        .unwrap();
    assert_eq!(hist.node, Some(lv_op_id));
    assert_eq!(hist.count, 120 * 100);

    // 4. ダイヤモンド内 op_node の比較表示（後ろの crop を含む軸平行写像が返る！）
    let cmp = compare_view(
        &env.env(),
        s,
        &ImageViewport::whole(),
        ImageCompare::NodeInput(wb_op_id),
    )
    .unwrap();
    match cmp {
        CompareViewOutcome::Shown(cv) => {
            let m = cv
                .mapping
                .expect("ダイヤモンド内 op_node でも mapping が返る");
            assert!((m.scale_x - 1.0).abs() < 1e-9);
            assert!((m.offset_x - (-10.0)).abs() < 1e-9);
            assert!((m.offset_y - (-10.0)).abs() < 1e-9);
        }
        other => panic!("比較表示失敗: {other:?}"),
    }

    // 5. Gray8 画像にマスク付き adjust.color_balance（赤味加算）を乗せたとき op_node の形式拡張（gray8 → rgb8）が nodes に出る
    let g_png = make_gray8_png(64, 64);
    let gid = add_png_item(&env.lib, &g_png, 64, 64);
    let g_open = env.open(gid);
    env.sel(
        &g_open.session,
        rect_op(0, 0, 32, 32, SelectionCombineMode::Replace),
    );
    let cb_out = env.step(
        &g_open.session,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.color_balance".into(),
            v: 1,
            params: json!({ "midtonesCyanRed": 20.0 }),
            at: None,
        }],
    );
    let cb_op_id = cb_out
        .doc
        .nodes
        .iter()
        .find(|n| n.op == "adjust.color_balance")
        .unwrap()
        .id;
    let g_info = match &cb_out.view {
        ViewOutcome::Shown(ViewInfo::Image(i)) => i,
        other => panic!("unexpected: {other:?}"),
    };
    let cb_node_info = g_info.nodes.iter().find(|n| n.id == cb_op_id).unwrap();
    assert_eq!(cb_node_info.in_format.as_deref(), Some("gray8"));
    assert_eq!(cb_node_info.out_format.as_deref(), Some("rgb8"));
}

/// 6. 段 6 向け確定マスク API：`mask_view`（`Gray16 → Gray8` 変換込み）・`LoadFromNode`・`PaintNodeMask`・`RemoveNodeMask`。
#[test]
fn stage6_confirmed_mask_view_load_paint_and_remove_mask() {
    let env = SelEnv::new();
    let png = make_test_rgb8_png(100, 80);
    let id = add_png_item(&env.lib, &png, 100, 80);
    let opened = env.open(id);
    let s = &opened.session;

    env.sel(s, rect_op(10, 10, 40, 30, SelectionCombineMode::Replace));
    let adj = env.step(
        s,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 1.0 }),
            at: None,
        }],
    );
    let blend_id = adj.created[0];

    // 1. mask_view + /edit/{s}/mask/{key}/{level}/{tx}/{ty}
    let mv = match mask_view(&env.env(), s, blend_id, &ImageViewport::whole()).unwrap() {
        MaskViewOutcome::Shown(v) => *v,
        other => panic!("mask_view 失敗: {other:?}"),
    };
    assert_eq!(mv.tiles, vec![[0, 0]]);
    let tile_bytes = tile::serve_mask(
        &env.engine,
        &MaskTileRequest {
            session: s,
            key: &mv.key,
            level: mv.level,
            tx: 0,
            ty: 0,
        },
    )
    .unwrap();
    assert_eq!(tile_bytes.len(), 100 * 80);
    assert_eq!(tile_bytes[15 * 100 + 15], 255);
    assert_eq!(tile_bytes[0], 0);

    // 2. LoadFromNode（［選択範囲に戻す］）
    let reloaded = env.sel(
        s,
        SelectionOp::LoadFromNode {
            node: blend_id,
            combine: SelectionCombineMode::Replace,
        },
    );
    assert!(reloaded.active);
    assert_eq!(reloaded.bounds, Some(IRect::new(10, 10, 40, 30)));
    env.sel(s, SelectionOp::Clear);

    // 3. PaintNodeMask（［ブラシで修正］）：1 本目で mask.paint を挿入、2 本目で既存 mask.paint へ追記
    let p1 = env.step(
        s,
        vec![Step::PaintNodeMask {
            node: blend_id,
            actions: vec![mask_stroke_json(MaskPaintMode::Add, &[(70, 50)], 8)],
        }],
    );
    assert!(p1.rejected.is_none());
    let g_p1 = head_graph(&env.env(), s).unwrap();
    assert_eq!(
        g_p1.nodes.iter().filter(|n| n.op == "mask.paint").count(),
        1
    );
    let p2 = env.step(
        s,
        vec![Step::PaintNodeMask {
            node: blend_id,
            actions: vec![mask_stroke_json(MaskPaintMode::Add, &[(80, 60)], 8)],
        }],
    );
    assert!(p2.rejected.is_none());
    let g_p2 = head_graph(&env.env(), s).unwrap();
    assert_eq!(
        g_p2.nodes.iter().filter(|n| n.op == "mask.paint").count(),
        1,
        "2 本目は同じ mask.paint へ AppendItems される"
    );
    let paint_node = g_p2.nodes.iter().find(|n| n.op == "mask.paint").unwrap();
    assert_eq!(paint_node.params["actions"].as_array().unwrap().len(), 2);

    // 反転した mask.refine に対して PaintNodeMask(Add) すると、反転後の手前ではなく後ろへ mask.paint → 新 mask.refine が追加され、
    // 塗った箇所 (90, 70) が本当にマスク 255 になる
    let refine_id = g_p2
        .nodes
        .iter()
        .find(|n| n.op == "mask.refine")
        .unwrap()
        .id;
    env.step(
        s,
        vec![Step::Commit {
            edit: Edit::SetParam {
                node: refine_id,
                key: "invert".into(),
                value: json!(true),
            },
            mode: CommitMode::Step,
        }],
    );
    let p3 = env.step(
        s,
        vec![Step::PaintNodeMask {
            node: blend_id,
            actions: vec![mask_stroke_json(MaskPaintMode::Add, &[(20, 20)], 8)],
        }],
    );
    assert!(p3.rejected.is_none());
    let mv_inv = match mask_view(&env.env(), s, blend_id, &ImageViewport::whole()).unwrap() {
        MaskViewOutcome::Shown(v) => *v,
        other => panic!("mask_view 失敗: {other:?}"),
    };
    let inv_bytes = tile::serve_mask(
        &env.engine,
        &MaskTileRequest {
            session: s,
            key: &mv_inv.key,
            level: mv_inv.level,
            tx: 0,
            ty: 0,
        },
    )
    .unwrap();
    assert_eq!(
        inv_bytes[20 * 100 + 20],
        255,
        "反転済みマスクへ Add で塗った (20,20) は 255 になる"
    );

    // 4. Gray16 マスクノードでも mask_view + serve_mask が Gray8 へ正しく変換して配信する
    let shape_id = g_p2.nodes.iter().find(|n| n.op == "mask.shape").unwrap().id;
    env.step(
        s,
        vec![Step::Commit {
            edit: Edit::SetParam {
                node: shape_id,
                key: "format".into(),
                value: json!("gray16"),
            },
            mode: CommitMode::Step,
        }],
    );
    let mv16 = match mask_view(&env.env(), s, blend_id, &ImageViewport::whole()).unwrap() {
        MaskViewOutcome::Shown(v) => *v,
        other => panic!("Gray16 mask_view 失敗: {other:?}"),
    };
    let b16 = tile::serve_mask(
        &env.engine,
        &MaskTileRequest {
            session: s,
            key: &mv16.key,
            level: mv16.level,
            tx: 0,
            ty: 0,
        },
    )
    .unwrap();
    assert_eq!(b16.len(), 100 * 80);

    // 5. RemoveNodeMask（［マスクを外す］）：layer.blend とマスクブランチを回収し adjust.exposure をメインチェーンへ 1 Undo 単位で昇格
    let removed = env.step(s, vec![Step::RemoveNodeMask { node: blend_id }]);
    assert!(removed.rejected.is_none());
    let g_rm = head_graph(&env.env(), s).unwrap();
    assert_eq!(g_rm.nodes.len(), 1);
    assert_eq!(g_rm.nodes[0].op, "adjust.exposure");
    assert_eq!(removed.created, vec![g_rm.nodes[0].id]);
    // 1 回の Undo で元のマスク付きダイヤモンドへ戻る
    let back = env.step(s, vec![Step::UnifiedUndo]);
    assert!(back.doc.order.contains(&blend_id));

    // 後ろに crop があると LoadFromNode は座標系不一致で拒否
    env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 1,
                op: "image.crop".into(),
                v: 1,
                params: json!({ "rect": { "x": 5, "y": 5, "w": 40, "h": 40 } }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(matches!(
        env.sel_outcome(
            s,
            SelectionOp::LoadFromNode {
                node: blend_id,
                combine: SelectionCombineMode::Replace,
            },
        ),
        SelectionOpOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            ..
        })
    ));
}

/// 7. 選択適用（マスク付き調整＋塗る＋消す）の保存が `Engine::render` とバイト一致（E4）し、
///    エディタ閉鎖で公開マスクとメモリ予算が完全に解放される。
#[test]
fn selection_apply_save_matches_e4_and_close_releases_all() {
    let env = SelEnv::new();
    let png = make_test_rgb8_png(96, 64);
    let id = add_png_item(&env.lib, &png, 96, 64);
    let opened = env.open(id);
    let s = &opened.session;

    env.sel(s, rect_op(8, 8, 40, 30, SelectionCombineMode::Replace));
    env.step(
        s,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.75 }),
            at: None,
        }],
    );
    env.sel(s, rect_op(50, 10, 20, 20, SelectionCombineMode::Replace));
    env.step(
        s,
        vec![Step::ApplySelectionFill {
            color: [10, 200, 40, 200],
            opacity: 0.75,
            blend: MaskFillBlend::Over,
            at: None,
        }],
    );
    env.sel(s, rect_op(60, 40, 16, 16, SelectionCombineMode::Replace));
    env.step(
        s,
        vec![Step::ApplySelectionErase {
            opacity: 1.0,
            at: None,
        }],
    );

    // 確認用の選択も開いた状態で保存 → 保存ジョブ実行 → E4 一致確認
    let sel_before_close = env.sel(s, rect_op(0, 0, 16, 16, SelectionCombineMode::Replace));
    let saved_graph = head_graph(&env.env(), s).unwrap();
    let expected = render_direct(&png, &saved_graph);

    env.jobs.start().unwrap();
    let started = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    let job = env.jobs.get(started.job).unwrap();
    assert_eq!(job.state, JobState::Done, "保存失敗: {:?}", job.message);

    // 保存された実ファイルを読んで E4 照合
    let saved_hash: Vec<u8> = env
        .lib
        .db()
        .read(|c| {
            c.query_row("SELECT hash FROM items WHERE id = ?1", [id], |r| r.get(0))
                .map_err(Into::into)
        })
        .unwrap();
    let hash32: [u8; 32] = saved_hash.try_into().unwrap();
    let saved_bytes = std::fs::read(env.lib.layout().content_path(&hash32, "png")).unwrap();
    let actual = decode_png(&saved_bytes);
    assert_eq!(actual.digest().unwrap(), expected.digest().unwrap());

    // 閉じると公開選択マスクは 404 になり、予約枠・確保が 0 に戻る
    close(&env.engine, s);
    assert_eq!(
        tile::serve_selection(
            &env.engine,
            &SelectionTileRequest {
                session: s,
                generation: sel_before_close.generation,
                level: 0,
                tx: 0,
                ty: 0,
            },
        )
        .unwrap_err()
        .status(),
        404
    );
    let usage = env.engine.runtime().unwrap().budget().usage().unwrap();
    assert_eq!(usage.reserved, 0);
    assert_eq!(usage.interactive, 0);
    assert_eq!(usage.standing, 0);
}

/// 8. ロック非競合配信（`Editor::state` のロックを保持したままでも `serve_selection`・`serve_mask` が即座に返る）と、
///    縮小表示レベル（`level > 0`）での選択プレビュー → `ApplySelectionCrop` の等倍厳密外接矩形切り抜き。
#[test]
fn selection_and_mask_tile_serving_never_waits_for_state_lock_and_zoomed_crop_uses_exact_level0() {
    let env = SelEnv::new();
    let png = make_test_rgb8_png(1024, 512);
    let id = add_png_item(&env.lib, &png, 1024, 512);
    let opened = env.open(id);
    let s = &opened.session;

    // 縮小表示（scale = 0.25 → level = 2, 256×128）で楕円を選択
    let zoomed_vp = ImageViewport {
        frame: 0,
        rect: None,
        scale: 0.25,
        interacting: false,
        focus: None,
    };
    let sel = match selection_op(
        &env.env(),
        s,
        SelectionOp::Shape {
            kind: ShapeKind::Ellipse,
            rect: FixedRect {
                x: 101 * 256,
                y: 53 * 256,
                w: 199 * 256,
                h: 97 * 256,
            },
            path: Vec::new(),
            fill_rule: FillRule::Nonzero,
            antialias: true,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
        &zoomed_vp,
    )
    .unwrap()
    {
        SelectionOpOutcome::Shown(v) => *v,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(sel.level, 2);
    assert_eq!(sel.canvas, (256, 128));
    assert_eq!(sel.tiles, vec![[0, 0]]);

    // 状態のロックを保持したまま別スレッド（あるいは同一スレッド）から serve_selection が即座に 200 を返す（デッドロックしない）
    let editor = super::editor_for(&env.engine, s).unwrap();
    {
        let _state_guard = editor.lock_state();
        let bytes = tile::serve_selection(
            &env.engine,
            &SelectionTileRequest {
                session: s,
                generation: sel.generation,
                level: sel.level,
                tx: 0,
                ty: 0,
            },
        )
        .unwrap();
        assert_eq!(bytes.len(), 256 * 128);
    }

    // 縮小表示のまま ApplySelectionCrop してもレベル 0（等倍）の厳密な外接矩形 (101, 53, 199, 97) で切り抜かれる
    let cropped = env.step(s, vec![Step::ApplySelectionCrop]);
    assert!(cropped.rejected.is_none());
    let g = head_graph(&env.env(), s).unwrap();
    let crop_node = g.nodes.iter().find(|n| n.op == "image.crop").unwrap();
    assert_eq!(
        crop_node.params["rect"],
        json!({ "x": 101, "y": 53, "w": 199, "h": 97 })
    );
}

/// 9. C1 回帰：統合 `⌘Z`/`⇧⌘Z` タイムラインと `EditSession` 履歴の 4 経路完全一致。
///    ① Undo 後の新規 Step（Redo 切り捨てで `history_len` 不変でも誤合体しない）
///    ② `CommitMode::Merge` で初期値へ戻して消滅したときに偽エントリを追加しない
///    ③ `Merge 1 → 選択操作 → Merge 2` で `st.session.seal()` により分離され逆順に 1 操作ずつ戻る
///    ④ `add_fixed_item` と `save(..., Some(format))` の形式変更コミットも統合履歴へ乗る
#[test]
fn c1_unified_timeline_stays_in_sync_across_redo_cut_merge_revert_seal_and_aux_commits() {
    let env = SelEnv::new();
    let png = make_test_rgb8_png(64, 48);
    let id = add_png_item(&env.lib, &png, 64, 48);
    let fixed_png = make_gray8_png(32, 32);
    let fixed_id = add_png_item(&env.lib, &fixed_png, 32, 32);
    let opened = env.open(id);
    let s = &opened.session;

    // ① Step1 → Step2 → Step3 → UnifiedUndo → Step4(Step)
    let r1 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.5 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let exp_id = r1.created[0];
    let r2 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::SetParam {
                node: exp_id,
                key: "ev".into(),
                value: json!(1.0),
            },
            mode: CommitMode::Step,
        }],
    );
    let r3 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::SetParam {
                node: exp_id,
                key: "ev".into(),
                value: json!(1.5),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(r3.status.head > r2.status.head);
    let u1 = env.step(s, vec![Step::UnifiedUndo]);
    assert_eq!(u1.status.head, r2.status.head);
    // Redo ブランチを切って新規 Step4 を投入する（history_len は 4 のまま変わらないが別の編集操作）
    let r4 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::SetParam {
                node: exp_id,
                key: "ev".into(),
                value: json!(2.0),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(r4.status.head > r3.status.head);
    // 3 回の UnifiedUndo で r2 → r1 → 0 へ正確に戻る（誤合体していれば 2 回で 0 になってしまう）
    assert_eq!(
        env.step(s, vec![Step::UnifiedUndo]).status.head,
        r2.status.head
    );
    assert_eq!(
        env.step(s, vec![Step::UnifiedUndo]).status.head,
        r1.status.head
    );
    assert_eq!(env.step(s, vec![Step::UnifiedUndo]).status.head, 0);
    assert!(!env.step(s, vec![]).status.can_undo);

    // ② CommitMode::Merge で元の値に戻して EditSession 側で消滅したとき、タイムラインからも消える
    let m0 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.0 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let m_node = m0.created[0];
    let m1 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::SetParam {
                node: m_node,
                key: "ev".into(),
                value: json!(1.0),
            },
            mode: CommitMode::Merge,
        }],
    );
    assert!(m1.status.head > m0.status.head);
    // 元の値 0.0 へ Merge で戻す → EditSession が直前エントリを pop_back して head == m0.status.head に戻る
    let m_back = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::SetParam {
                node: m_node,
                key: "ev".into(),
                value: json!(0.0),
            },
            mode: CommitMode::Merge,
        }],
    );
    assert_eq!(m_back.status.head, m0.status.head);
    // 次の UnifiedUndo 1 回で m0（AddNode）自体が取り消され rev 0 に戻る（余分な偽エントリがない）
    let after_undo = env.step(s, vec![Step::UnifiedUndo]);
    assert_eq!(after_undo.status.head, 0);

    // ③ Merge 1 → 選択操作 → Merge 2 で seal が効き、逆順に 1 操作ずつ戻る
    let s0 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.0 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let s_node = s0.created[0];
    let mg1 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::SetParam {
                node: s_node,
                key: "ev".into(),
                value: json!(0.75),
            },
            mode: CommitMode::Merge,
        }],
    );
    let sel_mid = env.sel(s, rect_op(4, 4, 20, 20, SelectionCombineMode::Replace));
    assert!(sel_mid.active);
    let mg2 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::SetParam {
                node: s_node,
                key: "ev".into(),
                value: json!(1.5),
            },
            mode: CommitMode::Merge,
        }],
    );
    assert!(mg2.status.head > mg1.status.head);
    // UnifiedUndo 1: Merge 2 だけ戻し（ev=0.75）、選択範囲は維持
    let su1 = env.step(s, vec![Step::UnifiedUndo]);
    assert_eq!(su1.status.head, mg1.status.head);
    assert!(su1.selection.as_ref().unwrap().active);
    // UnifiedUndo 2: 選択範囲だけ戻し（解除）、文書は mg1 のまま
    let su2 = env.step(s, vec![Step::UnifiedUndo]);
    assert_eq!(su2.status.head, mg1.status.head);
    assert!(!su2.selection.as_ref().unwrap().active);
    // UnifiedUndo 3: Merge 1 を戻す（s0 へ）
    let su3 = env.step(s, vec![Step::UnifiedUndo]);
    assert_eq!(su3.status.head, s0.status.head);
    // UnifiedRedo × 3 で mg1 → 選択復元 → mg2 へ完全復元
    assert_eq!(
        env.step(s, vec![Step::UnifiedRedo]).status.head,
        mg1.status.head
    );
    let sr2 = env.step(s, vec![Step::UnifiedRedo]);
    assert_eq!(sr2.status.head, mg1.status.head);
    assert!(sr2.selection.as_ref().unwrap().active);
    let sr3 = env.step(s, vec![Step::UnifiedRedo]);
    assert_eq!(sr3.status.head, mg2.status.head);
    assert!(sr3.selection.as_ref().unwrap().active);

    // ④ add_fixed_item および save(..., Some(FormatChoice::To)) も統合タイムラインへ記録される
    let added_fixed = add_fixed_item(&env.env(), s, fixed_id, DecodeOptions::default()).unwrap();
    let rev_fixed = added_fixed.status.head;
    assert!(rev_fixed > mg2.status.head);
    // 形式変更つきの保存（ジョブは起動せず、形式変更コミットが統合タイムラインへ乗ることを確認）
    let save_started = save(
        &env.env(),
        s,
        SaveMode::Overwrite,
        Some(FormatChoice::To {
            format: "webp".into(),
            options: json!({}),
        }),
    )
    .unwrap();
    let rev_fmt = save_started.status.head;
    assert!(rev_fmt > rev_fixed);
    // UnifiedUndo 2 回で形式変更 → 固定素材追加が順に戻る（選択範囲はそのまま）
    let uf1 = env.step(s, vec![Step::UnifiedUndo]);
    assert_eq!(uf1.status.head, rev_fixed);
    assert!(uf1.selection.as_ref().unwrap().active);
    let uf2 = env.step(s, vec![Step::UnifiedUndo]);
    assert_eq!(uf2.status.head, mg2.status.head);
    assert!(uf2.selection.as_ref().unwrap().active);
    // UnifiedRedo 2 回で固定素材追加 → 形式変更に戻る
    assert_eq!(env.step(s, vec![Step::UnifiedRedo]).status.head, rev_fixed);
    assert_eq!(env.step(s, vec![Step::UnifiedRedo]).status.head, rev_fmt);
}

/// 10. C2 回帰：`Published.{selection_now, selection_before, masks}` の対話予算計上（`register_external`＋`lease.extra`）、
///     `Published.masks` の同一 `(node, level)` 置換・32 MiB 上限追い出し、および `relieve()` の早期リターン前解放。
#[test]
fn c2_published_masks_budget_accounting_32mib_cap_and_relieve_without_cache_entries() {
    let env = SelEnv::new();
    let png = make_test_rgb8_png(512, 512);
    let id = add_png_item(&env.lib, &png, 512, 512);
    let opened = env.open(id);
    let s = &opened.session;
    let editor = super::editor_for(&env.engine, s).unwrap();

    // キャッシュを空にして入力のみのベースラインを確認
    let baseline_bytes = {
        let mut g = editor.lock_state();
        let st = g.as_mut().unwrap();
        st.cache.set_capacity(0);
        settle(st);
        assert_eq!(st.lease.extra(), 0);
        st.cache.bytes()
    };

    // 1. レベル 0（Exact）選択マスクは register_external で st.cache に計上され、Clear で 0 B リークなく戻る
    let s1 = env.sel(s, rect_op(0, 0, 512, 512, SelectionCombineMode::Replace));
    let after_s1 = {
        let g = editor.lock_state();
        g.as_ref().unwrap().cache.bytes()
    };
    assert!(
        after_s1 >= baseline_bytes + 512 * 512,
        "レベル 0 選択マスクが外部値として計上される: baseline={baseline_bytes}, after={after_s1}"
    );
    let _s2 = env.sel(s, rect_op(0, 0, 256, 256, SelectionCombineMode::Replace));
    let _s3 = env.sel(s, rect_op(0, 0, 128, 128, SelectionCombineMode::Replace));
    // s1 は selection_before からも追い出されて 404
    assert_eq!(
        tile::serve_selection(
            &env.engine,
            &SelectionTileRequest {
                session: s,
                generation: s1.generation,
                level: 0,
                tx: 0,
                ty: 0,
            },
        )
        .unwrap_err()
        .status(),
        404
    );
    env.sel(s, SelectionOp::Clear);
    {
        let mut g = editor.lock_state();
        let st = g.as_mut().unwrap();
        // entries のみを抜いても外部登録が baseline_bytes に完全一致する（選択マスクのリーク 0）
        let mut ext_only = NodeCache::new(u64::MAX);
        st.register_all_externals(&mut ext_only);
        st.cache.set_capacity(0);
        assert_eq!(st.cache.bytes(), ext_only.bytes());
        assert_eq!(st.lease.extra(), 0);
        settle(st);
    }

    // 2. レベル > 0（Scaled）選択マスクは lease.extra に計上され、Clear で 0 に戻る
    let zoomed = ImageViewport {
        frame: 0,
        rect: None,
        scale: 0.25,
        interacting: false,
        focus: None,
    };
    let sc = match selection_op(
        &env.env(),
        s,
        rect_op(0, 0, 512, 512, SelectionCombineMode::Replace),
        &zoomed,
    )
    .unwrap()
    {
        SelectionOpOutcome::Shown(v) => *v,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(sc.level, 2);
    {
        let g = editor.lock_state();
        assert!(
            g.as_ref().unwrap().lease.extra() >= 128 * 128,
            "Scaled 選択マスクが lease.extra に計上される"
        );
    }
    env.sel(s, SelectionOp::Clear);
    {
        let g = editor.lock_state();
        assert_eq!(g.as_ref().unwrap().lease.extra(), 0);
    }

    // 3. Published.masks：同一 (node, level) の置換と 32 MiB 上限追い出し
    let make_big_mask = |fill: u8| -> PartialValue {
        // 4096 × 3072 Gray8 = 12 MiB（3 枚で 36 MiB > 32 MiB 上限 → 最古が自動追い出し）
        let rows = vec![fill; 4096 * 3072];
        let px = Raster::from_rows(4096, 3072, PixelFormat::Gray8, None, &rows).unwrap();
        PartialValue::full(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        })))
    };
    {
        let mut g = editor.lock_state();
        let st = g.as_mut().unwrap();
        let m1 = make_big_mask(10);
        let m1_bytes = m1.resident_bytes();
        assert_eq!(m1_bytes, 12 * 1024 * 1024);
        editor.publish_mask(
            st,
            PublishedMask {
                key: "0000000000000001".into(),
                node: NodeId(10),
                level: 0,
                bytes: m1_bytes,
                value: m1,
            },
        );
        // 同一 (NodeId(10), level=0) に別のキーで公開 → 古いキーは置換され 1 件のまま
        let m1_new = make_big_mask(20);
        editor.publish_mask(
            st,
            PublishedMask {
                key: "0000000000000002".into(),
                node: NodeId(10),
                level: 0,
                bytes: m1_new.resident_bytes(),
                value: m1_new,
            },
        );
        assert_eq!(editor.lock_published().masks.len(), 1);
        assert!(editor.published_mask_value("0000000000000001", 0).is_none());

        // さらに別ノード 2 枚（合計 36 MiB > 32 MiB）を投入 → 最古 (0000000000000002) が追い出されて 24 MiB に収まる
        for (idx, nid) in [(3u8, 11u32), (4u8, 12u32)] {
            let m = make_big_mask(idx * 30);
            editor.publish_mask(
                st,
                PublishedMask {
                    key: format!("000000000000000{idx}"),
                    node: NodeId(nid),
                    level: 0,
                    bytes: m.resident_bytes(),
                    value: m,
                },
            );
        }
        let pub_g = editor.lock_published();
        let total: u64 = pub_g.masks.iter().map(|m| m.bytes).sum();
        assert!(total <= PUBLISHED_MASK_MAX_BYTES, "total={total}");
        assert_eq!(pub_g.masks.len(), 2);
        drop(pub_g);
        assert!(editor.published_mask_value("0000000000000002", 0).is_none());
    }

    // 4. relieve() の早期リターンバグ回帰：st.cache.entries が 0（st.cache.bytes <= inputs_only.bytes に近い状態）でも、
    //    保存が待機中（parked > 0）なら Published.masks と selection_before が必ず解放される
    env.sel(s, rect_op(0, 0, 64, 64, SelectionCombineMode::Replace));
    env.sel(s, rect_op(64, 64, 64, 64, SelectionCombineMode::Replace));
    assert!(editor.lock_published().selection_before.is_some());
    assert!(!editor.lock_published().masks.is_empty());

    // 別スレッドで予算上限に近い Bulk 確保を要求して budget.usage().parked > 0 を作る
    let budget = env.engine.runtime().unwrap().budget();
    let total_budget = budget.total();
    let park_cancel = Arc::new(CancelFlag::default());
    let park_budget = budget.clone();
    let park_mon = park_cancel.clone();
    let parker = std::thread::spawn(move || {
        let _ = park_budget.acquire(
            total_budget.saturating_sub(1),
            Class::Bulk,
            park_mon.as_ref(),
        );
    });
    // parked > 0 になるまで待機
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while budget.usage().unwrap().parked == 0 {
        assert!(std::time::Instant::now() < deadline, "bulk が待機しません");
        std::thread::sleep(Duration::from_millis(5));
    }

    {
        let mut g = editor.lock_state();
        let st = g.as_mut().unwrap();
        // entries を空にしておく（旧実装では st.cache.bytes() <= inputs_only.bytes() で早期リターンしていた）
        st.cache.set_capacity(0);
        let mut notices = Vec::new();
        editor.relieve(st, &mut notices);
        assert!(
            editor.lock_published().masks.is_empty(),
            "relieve で masks が必ず解放される"
        );
        assert!(
            editor.lock_published().selection_before.is_none(),
            "relieve で selection_before が必ず解放される"
        );
        assert!(
            editor.lock_published().selection_now.is_some(),
            "現在の selection_now は保持される"
        );
        // selection_now 以外のマスクは外部登録からすべて外れている
        assert_eq!(st.lease.extra(), 0);
    }
    park_cancel.cancel();
    parker.join().unwrap();
}

/// 11. C3 回帰：`View`・`preview: true` は後続要求で `Superseded` になる一方、
///     確定操作（`preview: false`・`Paint`）は後続の `supersede` が来ても消えず完走して確定する。
#[test]
fn c3_confirmed_selection_op_never_superseded_while_preview_and_view_are_superseded() {
    let env = SelEnv::new();
    let png = make_test_rgb8_png(64, 64);
    let id = add_png_item(&env.lib, &png, 64, 64);
    let opened = env.open(id);
    let s = opened.session.clone();
    let editor = super::editor_for(&env.engine, &s).unwrap();

    // 1. preview: true は lock_state 待機中に後続の supersede が入ると Superseded になる
    {
        let state_guard = editor.lock_state();
        let probe = editor.selection_latest.issue(editor.cancel.clone());
        let lib = env.lib.clone();
        let eng = env.engine.clone();
        let s_cl = s.clone();
        let handle = std::thread::spawn(move || {
            let jobs_sink: EventSink = Arc::new(|_| {});
            let jobs = JobManager::new(lib.clone(), vec![], jobs_sink).unwrap();
            let eenv = EditorEnv {
                storage: lib.editor_storage(),
                jobs: &jobs,
                engine: &eng,
            };
            selection_op(
                &eenv,
                &s_cl,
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
                    preview: true,
                },
                &ImageViewport::whole(),
            )
            .unwrap()
        });
        while !probe.canceled() {
            std::thread::yield_now();
        }
        // 後続要求が割り込んだ状態を再現
        let newer = editor.selection_latest.issue(editor.cancel.clone());
        editor.selection_latest.supersede(newer.generation());
        drop(state_guard);
        assert!(matches!(
            handle.join().unwrap(),
            SelectionOpOutcome::Superseded
        ));
    }

    // 2. 確定操作（preview: false）は待機中に後続の supersede が入っても潰されず完走・確定する
    {
        let state_guard = editor.lock_state();
        let probe = editor.selection_latest.issue(editor.cancel.clone());
        let lib = env.lib.clone();
        let eng = env.engine.clone();
        let s_cl = s.clone();
        let handle = std::thread::spawn(move || {
            let jobs_sink: EventSink = Arc::new(|_| {});
            let jobs = JobManager::new(lib.clone(), vec![], jobs_sink).unwrap();
            let eenv = EditorEnv {
                storage: lib.editor_storage(),
                jobs: &jobs,
                engine: &eng,
            };
            selection_op(
                &eenv,
                &s_cl,
                rect_op(8, 8, 24, 24, SelectionCombineMode::Replace),
                &ImageViewport::whole(),
            )
            .unwrap()
        });
        while !probe.canceled() {
            std::thread::yield_now();
        }
        let newer = editor.selection_latest.issue(editor.cancel.clone());
        editor.selection_latest.supersede(newer.generation());
        drop(state_guard);
        match handle.join().unwrap() {
            SelectionOpOutcome::Shown(sum) => {
                assert!(sum.active);
                assert!(!sum.provisional);
                assert_eq!(sum.bounds, Some(IRect::new(8, 8, 24, 24)));
            }
            other => panic!("確定選択が supersede されました: {other:?}"),
        }
    }

    // 3. 確定操作（Paint）も同様に後続 supersede で消失しない
    {
        let state_guard = editor.lock_state();
        let probe = editor.selection_latest.issue(editor.cancel.clone());
        let lib = env.lib.clone();
        let eng = env.engine.clone();
        let s_cl = s.clone();
        let paint_act = serde_json::to_value(MaskPaintAction {
            mode: MaskPaintMode::Add,
            value: 255,
            brush: Brush {
                size: 4,
                shape: BrushShape::Square,
            },
            points: PointList(vec![IPoint { x: 40, y: 40 }]),
        })
        .unwrap();
        let handle = std::thread::spawn(move || {
            let jobs_sink: EventSink = Arc::new(|_| {});
            let jobs = JobManager::new(lib.clone(), vec![], jobs_sink).unwrap();
            let eenv = EditorEnv {
                storage: lib.editor_storage(),
                jobs: &jobs,
                engine: &eng,
            };
            selection_op(
                &eenv,
                &s_cl,
                SelectionOp::Paint {
                    actions: vec![paint_act],
                },
                &ImageViewport::whole(),
            )
            .unwrap()
        });
        while !probe.canceled() {
            std::thread::yield_now();
        }
        let newer = editor.selection_latest.issue(editor.cancel.clone());
        editor.selection_latest.supersede(newer.generation());
        drop(state_guard);
        match handle.join().unwrap() {
            SelectionOpOutcome::Shown(sum) => {
                assert!(sum.active);
                assert!(sum.bounds.unwrap().x + i64::from(sum.bounds.unwrap().w) >= 40);
            }
            other => panic!("確定 Paint が supersede されました: {other:?}"),
        }
    }
}

/// 12. M1 回帰：途中挿入（`at < backbone.len()`）は段 3 の `BackboneUnit` 排他消費検証を通し、
///     非単位の共有分岐点を無断書き換えせず `Invalid` で拒否し、標準ダイヤモンド直前は 1 操作で全 `entry_ports` を張り替える。
#[test]
fn m1_mid_insertion_enforces_backbone_unit_exclusive_consumer() {
    let env = SelEnv::new();
    let png = make_test_rgb8_png(64, 64);
    let id = add_png_item(&env.lib, &png, 64, 64);
    let opened = env.open(id);
    let s = &opened.session;

    // 非単位共有分岐点を含むグラフ：
    // Input(0) -> Exp1(1) -> Exp2(2) -> Blend(4, prev=Exp2(2), top=Blur(3, in=Exp1(1)))
    // ここで at = 1（Exp1 と Exp2 の間）では、Node(1) が Exp2(2) だけでなく別ブランチ Blur(3) からも参照されている
    let r1 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.2 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let exp1 = r1.created[0];
    let r2 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 1,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.3 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let exp2 = r2.created[0];
    let r_branch = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "adjust.exposure".into(),
                        v: 1,
                        params: json!({ "ev": -0.4 }),
                        inputs: vec![SubgraphPort::Node { id: exp1 }],
                        seed: None,
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({
                            "mode": "normal",
                            "opacity": 0.5,
                            "offset": { "x": 0, "y": 0 }
                        }),
                        inputs: vec![
                            SubgraphPort::Node { id: exp2 },
                            SubgraphPort::New { index: 0 },
                        ],
                        seed: None,
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 1,
                }),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(r_branch.rejected.is_none());
    let before_graph = head_graph(&env.env(), s).unwrap();

    // at = Some(1) への途中挿入（Adjust / Fill / Erase すべて）は共有分岐点のため無汚染拒否される
    env.sel(s, rect_op(0, 0, 20, 20, SelectionCombineMode::Replace));
    for step_item in [
        Step::ApplySelectionAdjust {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            at: Some(1),
        },
        Step::ApplySelectionFill {
            color: [255, 0, 0, 255],
            opacity: 1.0,
            blend: MaskFillBlend::Over,
            at: Some(1),
        },
        Step::ApplySelectionErase {
            opacity: 1.0,
            at: Some(1),
        },
    ] {
        let rej = env.step(s, vec![step_item]);
        assert!(rej.rejected.is_some(), "非単位共有分岐点の途中挿入は拒否");
        assert_eq!(head_graph(&env.env(), s).unwrap(), before_graph);
    }

    // 標準のマスク付き調整ダイヤモンド直前（at = Some(1)）への途中挿入は全 entry_ports が張り替わって成功する
    let opened2 = env.open(id);
    let s2 = &opened2.session;
    env.step(
        s2,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.2 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    env.sel(s2, rect_op(0, 0, 32, 32, SelectionCombineMode::Replace));
    let diamond = env.step(
        s2,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.8 }),
            at: None,
        }],
    );
    let d_blend = diamond.created[0];
    let g_before = head_graph(&env.env(), s2).unwrap();
    let d_blend_node = g_before.nodes.iter().find(|n| n.id == d_blend).unwrap();
    let PortRef::Node { id: d_op } = d_blend_node.inputs[1] else {
        panic!("expected op node");
    };
    let PortRef::Node { id: d_refine } = d_blend_node.inputs[2] else {
        panic!("expected refine node");
    };
    let PortRef::Node { id: d_shape } = g_before
        .nodes
        .iter()
        .find(|n| n.id == d_refine)
        .unwrap()
        .inputs[0]
    else {
        panic!("expected shape node");
    };

    // at = Some(1)（Exp1 と標準ダイヤモンドの間）へ ApplySelectionAdjust を挿入
    env.sel(s2, rect_op(16, 16, 32, 32, SelectionCombineMode::Replace));
    let mid = env.step(
        s2,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": -0.3 }),
            at: Some(1),
        }],
    );
    assert!(mid.rejected.is_none());
    let new_blend = mid.created[0];
    let g_after = head_graph(&env.env(), s2).unwrap();
    // 元のダイヤモンドの 3 入口（blend.in[0], op.in[0], shape.in[0]）すべてが new_blend へ張り替わっている
    for nid in [d_blend, d_op, d_shape] {
        assert_eq!(
            g_after.nodes.iter().find(|n| n.id == nid).unwrap().inputs[0],
            PortRef::Node { id: new_blend },
            "node {} の入口が張り替わる",
            nid.0
        );
    }
}

/// 13. M2 回帰：`Dim::AtMost`（`image.trim_alpha`）文書で `ApplySelectionAdjust → UnifiedUndo` が
///     確定済み実寸（`resolved_sizes`）を使って選択範囲を正常復元し、`Superseded` 未確定 `rev` で履歴を誤消去しない。
#[test]
fn m2_trim_alpha_atmost_restores_selection_on_unified_undo_and_defers_clear_on_superseded() {
    let env = SelEnv::new();
    // 64×64 RGBA8 のうち [8, 56) × [12, 52)（48×40）だけ不透明
    let mut rows = vec![0u8; 64 * 64 * 4];
    for y in 12..52 {
        for x in 8..56 {
            let off = (y * 64 + x) * 4;
            rows[off] = 200;
            rows[off + 1] = 120;
            rows[off + 2] = 60;
            rows[off + 3] = 255;
        }
    }
    let px = Raster::from_rows(64, 64, PixelFormat::Rgba8, None, &rows).unwrap();
    let png = encode_png(&Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    })));
    let id = add_png_item(&env.lib, &png, 64, 64);
    let opened = env.open(id);
    let s = &opened.session;

    // image.trim_alpha を投入する → 実寸 48×40 が resolved_sizes に記録される
    let trimmed = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "image.trim_alpha".into(),
                v: 1,
                params: json!({ "threshold": 0, "mode": "union" }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(trimmed.rejected.is_none());
    let trim_rev = trimmed.status.head;

    // 48×40 座標系で選択範囲を作る
    let sel = env.sel(s, rect_op(4, 4, 20, 16, SelectionCombineMode::Replace));
    assert_eq!(sel.full, (48, 40));
    assert_eq!(sel.bounds, Some(IRect::new(4, 4, 20, 16)));

    // 適用 → 選択解除
    let applied = env.step(
        s,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            at: None,
        }],
    );
    assert!(applied.rejected.is_none());
    assert!(!applied.selection.as_ref().unwrap().active);

    // UnifiedUndo 1 回で文書が trim_rev へ戻ると同時に、48×40 の選択範囲が正常に復元される！
    let undone = env.step(s, vec![Step::UnifiedUndo]);
    assert_eq!(undone.status.head, trim_rev);
    let restored = undone.selection.as_ref().unwrap();
    assert!(
        restored.active,
        "Dim::AtMost 文書でも適用前の選択が復元される"
    );
    assert_eq!(restored.full, (48, 40));
    assert_eq!(restored.bounds, Some(IRect::new(4, 4, 20, 16)));

    // Superseded シミュレーション：新 rev を投入して render 未完了（resolved_sizes なし）のまま sync_after_step を呼んでも
    // 選択範囲も選択履歴も誤消去されない
    let editor = super::editor_for(&env.engine, s).unwrap();
    {
        let mut g = editor.lock_state();
        let st = g.as_mut().unwrap();
        let _ = editor
            .runtime
            .preview(|e| {
                commit_doc_checked(
                    e,
                    st,
                    Edit::AddNode {
                        at: 1,
                        op: "adjust.exposure".into(),
                        v: 1,
                        params: json!({ "ev": 0.1 }),
                        seed: None,
                        extra_inputs: Vec::new(),
                    },
                    CommitMode::Step,
                )
            })
            .unwrap();
        // st.view_rev は旧 rev、新 rev は resolved_sizes に未登録
        assert!(st.resolved_size(st.session.rev()).is_none());
        let sum = selection::sync_after_step(&editor, st, &ImageViewport::whole()).unwrap();
        assert!(
            sum.active,
            "Superseded 未確定 rev で選択範囲が誤消去されない"
        );
        assert_eq!(sum.full, (48, 40));
    }
}

/// 14. M3 ＋ Minor 8・9 回帰：
///     - M3：評価失敗時に古い世代の公開選択マスクがクリアされ、新しい式と食い違わない
///     - Minor 8：`RemoveNodeMask` が孤立 `layer.blend`・非ゼロ `offset`・2 入力 op を安全に拒否する
///     - Minor 9：`PaintNodeMask` が無効化済み `mask.refine(invert: true)` の後ろに `mask.refine` を二重に追加しない
#[test]
fn m3_and_minors_clear_stale_published_on_eval_error_and_mask_guards() {
    let env = SelEnv::new();
    let png = make_test_rgb8_png(64, 64);
    let id = add_png_item(&env.lib, &png, 64, 64);
    let opened = env.open(id);
    let s = &opened.session;
    let editor = super::editor_for(&env.engine, s).unwrap();

    // 1. M3：選択マスク公開後に評価失敗（キャンセル済み Monitor）が起きた場合、古い公開マスクもクリアされる
    let s1 = env.sel(s, rect_op(0, 0, 32, 32, SelectionCombineMode::Replace));
    assert!(
        tile::serve_selection(
            &env.engine,
            &SelectionTileRequest {
                session: s,
                generation: s1.generation,
                level: 0,
                tx: 0,
                ty: 0,
            },
        )
        .is_ok()
    );
    {
        let mut g = editor.lock_state();
        let st = g.as_mut().unwrap();
        let canceled = CancelFlag::default();
        canceled.cancel();
        let err = selection::evaluate_and_publish_or_clear(
            &editor,
            st,
            &ImageViewport::whole(),
            &canceled,
        );
        assert!(err.is_err());
        assert!(editor.published_selection_value(s1.generation, 0).is_none());
    }

    // 2. Minor 9：無効化済み mask.refine(invert: true) への PaintNodeMask は mask.refine を二重に追加しない
    env.sel(s, rect_op(8, 8, 24, 24, SelectionCombineMode::Replace));
    env.sel(s, SelectionOp::Invert);
    let adj = env.step(
        s,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            at: None,
        }],
    );
    let blend_id = adj.created[0];
    let g_adj = head_graph(&env.env(), s).unwrap();
    let refine_id = g_adj
        .nodes
        .iter()
        .find(|n| n.op == "mask.refine")
        .unwrap()
        .id;
    // mask.refine を無効化
    env.step(
        s,
        vec![Step::Commit {
            edit: Edit::SetEnabled {
                node: refine_id,
                enabled: false,
            },
            mode: CommitMode::Step,
        }],
    );
    let stroke = serde_json::to_value(MaskPaintAction {
        mode: MaskPaintMode::Add,
        value: 255,
        brush: Brush {
            size: 4,
            shape: BrushShape::Square,
        },
        points: PointList(vec![IPoint { x: 40, y: 40 }]),
    })
    .unwrap();
    let painted = env.step(
        s,
        vec![Step::PaintNodeMask {
            node: blend_id,
            actions: vec![stroke],
        }],
    );
    assert!(painted.rejected.is_none());
    let g_painted = head_graph(&env.env(), s).unwrap();
    assert_eq!(
        g_painted
            .nodes
            .iter()
            .filter(|n| n.op == "mask.refine")
            .count(),
        1,
        "無効化済み mask.refine(invert: true) の後ろに mask.refine を二重に追加しない"
    );

    // 3. Minor 8：RemoveNodeMask が非ゼロ offset・孤立 layer.blend・2 入力 op を拒否する
    // 3a. 非ゼロ offset
    env.step(
        s,
        vec![Step::Commit {
            edit: Edit::SetParam {
                node: blend_id,
                key: "offset".into(),
                value: json!({ "x": 4, "y": 0 }),
            },
            mode: CommitMode::Step,
        }],
    );
    let rej_offset = env.step(s, vec![Step::RemoveNodeMask { node: blend_id }]);
    assert!(rej_offset.rejected.is_some());
    // 3b. 孤立 layer.blend（splice: None で挿入）
    let orphan = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "adjust.exposure".into(),
                        v: 1,
                        params: json!({ "ev": 0.1 }),
                        inputs: vec![SubgraphPort::Input { id: InputId(0) }],
                        seed: None,
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.shape".into(),
                        v: 1,
                        params: json!({
                            "kind": "rect",
                            "rect": { "x": 0, "y": 0, "w": 2560, "h": 2560 }
                        }),
                        inputs: vec![SubgraphPort::Input { id: InputId(0) }],
                        seed: None,
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({
                            "mode": "normal",
                            "opacity": 1.0,
                            "offset": { "x": 0, "y": 0 }
                        }),
                        inputs: vec![
                            SubgraphPort::Input { id: InputId(0) },
                            SubgraphPort::New { index: 0 },
                            SubgraphPort::New { index: 1 },
                        ],
                        seed: None,
                        enabled: true,
                    },
                ],
                splice: None,
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(orphan.rejected.is_none());
    let orphan_blend = orphan.created[0];
    let rej_orphan = env.step(s, vec![Step::RemoveNodeMask { node: orphan_blend }]);
    assert!(rej_orphan.rejected.is_some(), "孤立 layer.blend は拒否");

    // 3c. 2 入力 op（mask.fill）を top に持つ layer.blend
    let opened3 = env.open(id);
    let s3 = &opened3.session;
    let two_in = env.step(
        s3,
        vec![Step::Commit {
            edit: Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "mask.shape".into(),
                        v: 1,
                        params: json!({
                            "kind": "rect",
                            "rect": { "x": 0, "y": 0, "w": 2560, "h": 2560 }
                        }),
                        inputs: vec![SubgraphPort::Input { id: InputId(0) }],
                        seed: None,
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.fill".into(),
                        v: 1,
                        params: json!({
                            "color": [255, 0, 0, 255],
                            "opacity": 1.0,
                            "blend": "over"
                        }),
                        inputs: vec![
                            SubgraphPort::Input { id: InputId(0) },
                            SubgraphPort::New { index: 0 },
                        ],
                        seed: None,
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.shape".into(),
                        v: 1,
                        params: json!({
                            "kind": "rect",
                            "rect": { "x": 0, "y": 0, "w": 5120, "h": 5120 }
                        }),
                        inputs: vec![SubgraphPort::Input { id: InputId(0) }],
                        seed: None,
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({
                            "mode": "normal",
                            "opacity": 1.0,
                            "offset": { "x": 0, "y": 0 }
                        }),
                        inputs: vec![
                            SubgraphPort::Input { id: InputId(0) },
                            SubgraphPort::New { index: 1 },
                            SubgraphPort::New { index: 2 },
                        ],
                        seed: None,
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 3,
                }),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(two_in.rejected.is_none());
    let two_in_blend = two_in.created[0];
    let rej_two_in = env.step(s3, vec![Step::RemoveNodeMask { node: two_in_blend }]);
    assert!(
        rej_two_in.rejected.is_some(),
        "2 入力 op を包む blend は拒否"
    );
}

#[test]
fn m21_stage6_paint_node_mask_rejects_downstream_geometry_and_step_paint_appends_at_backbone_tail()
{
    let env = SelEnv::new();
    let png = make_test_rgb8_png(100, 80);
    let id = add_png_item(&env.lib, &png, 100, 80);
    let opened = env.open(id);
    let s = &opened.session;

    // 1. マスク付き調整を 1 単位追加（ノード数 4、メインチェーン単位数 1）
    env.sel(s, rect_op(10, 10, 30, 20, SelectionCombineMode::Replace));
    let applied = env.step(
        s,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            at: None,
        }],
    );
    assert!(applied.rejected.is_none());
    let blend_id = applied.created[0];
    assert_eq!(head_graph(&env.env(), s).unwrap().nodes.len(), 4);

    // 2. C2：マスク付き調整がある文書で Step::Paint（ペン・塗りつぶし）を実行しても BadGraph にならずメインチェーン末尾へ追加＆追記される
    let stroke = |x: i64, y: i64| {
        serde_json::to_value(kura_engine::paint::PaintAction::Stroke {
            tool: kura_engine::paint::Tool::Pen,
            color: Some(kura_engine::paint::PaintColor::Rgba([255, 0, 0, 255])),
            blend: kura_engine::paint::Blend::Over,
            brush: Brush {
                shape: BrushShape::Square,
                size: 2,
            },
            pixel_perfect: false,
            frame: 0,
            points: kura_engine::paint::PointList(vec![IPoint { x, y }]),
        })
        .unwrap()
    };
    let p1 = env.step(
        s,
        vec![Step::Paint {
            actions: vec![stroke(5, 5)],
            target: PaintTarget::BackboneTail,
        }],
    );
    assert!(
        p1.rejected.is_none(),
        "マスク付き文書への初回 Step::Paint が成功する: {:?}",
        p1.rejected
    );
    let g_after_p1 = head_graph(&env.env(), s).unwrap();
    assert_eq!(g_after_p1.nodes.len(), 5);
    assert_eq!(
        g_after_p1
            .nodes
            .iter()
            .filter(|n| n.op == "paint.actions")
            .count(),
        1
    );
    let paint_id = g_after_p1
        .nodes
        .iter()
        .find(|n| n.op == "paint.actions")
        .unwrap()
        .id;

    let p2 = env.step(
        s,
        vec![Step::Paint {
            actions: vec![stroke(15, 15)],
            target: PaintTarget::BackboneTail,
        }],
    );
    assert!(
        p2.rejected.is_none(),
        "連続 Step::Paint は既存メインチェーン末尾 paint.actions へ追記される: {:?}",
        p2.rejected
    );
    let g_after_p2 = head_graph(&env.env(), s).unwrap();
    assert_eq!(g_after_p2.nodes.len(), 5);
    assert_eq!(
        g_after_p2
            .nodes
            .iter()
            .find(|n| n.id == paint_id)
            .unwrap()
            .params["actions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // 3. C1：下流に有効な幾何操作（image.flip）を足すと Step::PaintNodeMask が拒否され、無効化すると再び許可される
    let add_flip = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 2,
                op: "image.flip".into(),
                v: 1,
                params: json!({ "axis": "horizontal" }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(add_flip.rejected.is_none());
    let flip_id = add_flip.created[0];

    let rej_paint = env.step(
        s,
        vec![Step::PaintNodeMask {
            node: blend_id,
            actions: vec![mask_stroke_json(MaskPaintMode::Add, &[(20, 20)], 4)],
        }],
    );
    assert!(
        rej_paint.rejected.is_some(),
        "下流に有効な image.flip があるノードへの PaintNodeMask は拒否される"
    );

    // flip を無効化すれば座標系が恒等に戻るため PaintNodeMask が通る
    let disable_flip = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::SetEnabled {
                node: flip_id,
                enabled: false,
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(disable_flip.rejected.is_none());
    let ok_paint = env.step(
        s,
        vec![Step::PaintNodeMask {
            node: blend_id,
            actions: vec![mask_stroke_json(MaskPaintMode::Add, &[(20, 20)], 4)],
        }],
    );
    assert!(
        ok_paint.rejected.is_none(),
        "下流幾何が無効化されれば PaintNodeMask が再び成功する: {:?}",
        ok_paint.rejected
    );
}
