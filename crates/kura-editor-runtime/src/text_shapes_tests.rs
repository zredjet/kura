//! M25 段 4 受け入れテスト（E89：`kura-core`／IPC 統合・スキーマ 5→6・`Dim::AtMost` 実寸解決・
//! `layer.effects` 排他吸収＆`ClippedBase` 配置・0 ドリフト原子補償［編集／`SetEnabled`／削除／効果あり変形］・
//! 単一フォント同期取り込み＆重複排除・PSD E1 焼き込み往復 1 ビット一致・レシピ E4 異サイズ一括 1 バイト一致・`unreferenced == 0`）。

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use kura_engine::NoMonitor;
use kura_engine::codec::{CodecSet, psd};
use kura_engine::doc::{InputRole, NodeId, PortRef, SCHEMA};
use kura_engine::font_gen::{FontPreset, preset_bytes};
use kura_engine::geom::IPoint;
use kura_engine::imaging::warp::{OutsideFill, TransformCanvas, WarpFilter};
use kura_engine::ops::image::liquify::{LiquifyEdge, LiquifyStroke, LiquifyTool};
use kura_engine::ops::image::warp::uniform_warp_grid;
use kura_engine::ops::layer::effects::{
    DropShadowEffect, LayerEffectsParams, StrokeEffect, effects_pad,
};
use kura_engine::ops::shape::render::{
    ShapeKind as VectorShapeKind, ShapeRenderParams, shape_bounds,
};
use kura_engine::ops::text::render::{TextRenderParams, text_layout_metrics};
use kura_engine::paint::{
    BrushShape, FixedPointList, PaintAction, PaintColor, SoftBlendMode, SoftBrush, SoftTool,
};
use kura_engine::recipe::Recipe;
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use serde_json::json;

use super::audio::handles::HandleMode;
use super::*;
use kura_core::edit::batch::{BatchHandler, BatchMode, BatchRequest, RecipeSource, start_batch};
use kura_core::edit::recipes::{self, EditorPick};
use kura_core::edit::{ENGINE_WORK_DIR, EditHandler, EngineFactory, versions};
use kura_core::import::{MediaKind, import_font_file, list_library_fonts};
use kura_core::jobs::{EventSink, JobKind};
use kura_core::library::Library;
use kura_core::media::{MediaBackend, MediaError, MediaInfo, ThumbFormat, ThumbTargets};
use kura_core_test_support::FakeEngineFactory;
use kura_core_test_support::{assert_consistent, assert_done};

const WAIT: Duration = Duration::from_secs(60);

struct NoopMediaBackend;

impl MediaBackend for NoopMediaBackend {
    fn probe(&self, _path: &Path, _kind: MediaKind) -> std::result::Result<MediaInfo, MediaError> {
        Err(MediaError::Unsupported)
    }

    fn image_thumbnails(
        &self,
        _path: &Path,
        _out: &ThumbTargets,
    ) -> std::result::Result<ThumbFormat, MediaError> {
        Err(MediaError::Unsupported)
    }

    fn video_thumbnails(
        &self,
        _path: &Path,
        _at_sec: f64,
        _out: &ThumbTargets,
    ) -> std::result::Result<ThumbFormat, MediaError> {
        Err(MediaError::Unsupported)
    }

    fn audio_artwork(
        &self,
        _path: &Path,
        _art: &Path,
        _out: &ThumbTargets,
    ) -> std::result::Result<Option<ThumbFormat>, MediaError> {
        Err(MediaError::Unsupported)
    }

    fn font_thumbnails(
        &self,
        _path: &Path,
        _out: &ThumbTargets,
    ) -> std::result::Result<ThumbFormat, MediaError> {
        Err(MediaError::Unsupported)
    }
}

struct M25Env {
    _dir: tempfile::TempDir,
    lib: Arc<Library>,
    jobs: JobManager,
    engine: Arc<EngineServices>,
}

impl M25Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let factory: Arc<dyn EngineFactory> = Arc::new(FakeEngineFactory::default());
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
        self.open_with_vp(item_id, Viewport::whole())
    }

    fn open_with_vp(&self, item_id: i64, viewport: Viewport) -> Opened {
        open(
            &self.env(),
            &OpenRequest {
                item_id,
                viewport,
                from_draft: false,
                flatten_layers: false,
            },
        )
        .unwrap()
    }

    fn step_vp(&self, session: &str, steps: Vec<Step>, vp: &Viewport) -> StepOutcome {
        step(&self.env(), session, steps, vp).unwrap()
    }

    fn step(&self, session: &str, steps: Vec<Step>) -> StepOutcome {
        self.step_vp(session, steps, &Viewport::whole())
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

    fn ok_step_vp(&self, session: &str, steps: Vec<Step>, vp: &Viewport) -> StepOutcome {
        let out = self.step_vp(session, steps, vp);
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

    fn add_png(&self, name: &str, w: u32, h: u32, bg: [u8; 4]) -> i64 {
        let bytes = solid_png(w, h, bg);
        add_file_item(
            &self.lib,
            &bytes,
            "png",
            MediaKind::Image,
            name,
            Some((w, h)),
        )
    }

    fn import_preset_font(&self, dir: &Path, filename: &str, preset: FontPreset) -> i64 {
        let path = dir.join(filename);
        std::fs::write(&path, preset_bytes(preset)).unwrap();
        let codecs = self.engine.codecs();
        import_font_file(&self.lib, &self.jobs, &codecs, &NoopMediaBackend, &path)
            .unwrap()
            .item_id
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

fn solid_png(w: u32, h: u32, bg: [u8; 4]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for _ in 0..(w as usize * h as usize) {
        raw.extend_from_slice(&bg);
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

fn add_file_item(
    lib: &Library,
    bytes: &[u8],
    ext: &str,
    kind: MediaKind,
    name: &str,
    dims: Option<(u32, u32)>,
) -> i64 {
    let hash = *blake3::hash(bytes).as_bytes();
    let dest = lib.layout().content_path(&hash, ext);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(&dest, bytes).unwrap();
    let ext_s = ext.to_string();
    let name_s = name.to_string();
    let size = bytes.len() as i64;
    let now = kura_core::time::now_ms();
    let (w, h) = dims.map_or((None, None), |(w, h)| {
        (Some(i64::from(w)), Some(i64::from(h)))
    });
    lib.db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name,
                                    source_site, imported_at, updated_at, width, height,
                                    proxy_state, analysis_state)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'local', ?7, ?7, ?8, ?9, 'not_needed', 'not_needed')",
                rusqlite::params![
                    &hash[..],
                    ext_s,
                    kind.as_str(),
                    size,
                    name_s,
                    name_s,
                    now,
                    w,
                    h
                ],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
}

fn layers_of(outcome: &StepOutcome) -> &LayerTree {
    match &outcome.view {
        ViewOutcome::Shown(ViewInfo::Image(img)) => img.layers.as_ref().expect("layers あり"),
        other => panic!("画像ビューではありません: {other:?}"),
    }
}

fn find_layer(outcome: &StepOutcome, id: NodeId) -> &LayerSummary {
    layers_of(outcome)
        .layers
        .iter()
        .find(|l| l.id == id)
        .unwrap_or_else(|| panic!("レイヤー {} が見つかりません", id.0))
}

/// 最小のビットマップ専用 SFNT（`head` + `maxp` + `cmap` + `sbix`）を合成する。
fn make_sbix_bitmap_sfnt() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
    out.extend_from_slice(&4u16.to_be_bytes());
    out.extend_from_slice(&64u16.to_be_bytes());
    out.extend_from_slice(&2u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    let mut tags = [*b"cmap", *b"head", *b"maxp", *b"sbix"];
    tags.sort();
    let mut offset = 12u32 + 4 * 16;
    for tag in tags {
        out.extend_from_slice(&tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&offset.to_be_bytes());
        out.extend_from_slice(&16u32.to_be_bytes());
        offset += 16;
    }
    out.resize(offset as usize, 0);
    out
}

fn sample_drop_shadow_and_stroke_json(
    blur: u32,
    offset_x: i32,
    stroke_width: u32,
) -> serde_json::Value {
    json!({
        "stroke": {
            "enabled": true,
            "width": stroke_width,
            "position": "outside",
            "color": [20, 40, 220, 255],
            "opacity": 100
        },
        "dropShadow": {
            "enabled": true,
            "color": [0, 0, 0, 255],
            "opacity": 70,
            "offsetX": offset_x,
            "offsetY": 5,
            "blur": blur,
            "spread": 1
        },
        "outerGlow": null,
        "innerGlow": null
    })
}

fn expected_pad_for(val: &serde_json::Value) -> [u32; 4] {
    let p: LayerEffectsParams = serde_json::from_value(val.clone()).unwrap();
    effects_pad(&p)
}

/// E89-1：単一フォントファイル同期取り込みの重複排除・ゴミ箱復元・セキュリティ検証・ライブラリ一覧・`unreferenced == 0`。
#[test]
fn e89_1_import_font_file_dedup_security_and_library_list() {
    let env = M25Env::new();
    let ext_dir = tempfile::tempdir().unwrap();
    let codecs = env.engine.codecs();

    let ttf_path = ext_dir.path().join("KuraStandard.ttf");
    let ttc_path = ext_dir.path().join("KuraMulti.ttc");
    let woff_path = ext_dir.path().join("KuraWeb.woff");
    let ttf_bytes = preset_bytes(FontPreset::Standard);
    std::fs::write(&ttf_path, &ttf_bytes).unwrap();
    std::fs::write(&ttc_path, preset_bytes(FontPreset::Ttc2Face)).unwrap();
    std::fs::write(&woff_path, preset_bytes(FontPreset::Woff1)).unwrap();

    // 1. 新規取り込み
    let imp1 =
        import_font_file(&env.lib, &env.jobs, &codecs, &NoopMediaBackend, &ttf_path).unwrap();
    assert!(!imp1.already_existed);
    assert_eq!(imp1.ext, "ttf");
    assert_eq!(imp1.hash, *blake3::hash(&ttf_bytes).as_bytes());
    assert_eq!(
        std::fs::read(&ttf_path).unwrap(),
        ttf_bytes,
        "元ファイル非改変"
    );

    // 2. 同一ファイル再取り込みは重複アイテムを作らず同じ item_id を再利用
    let imp1_dup =
        import_font_file(&env.lib, &env.jobs, &codecs, &NoopMediaBackend, &ttf_path).unwrap();
    assert!(imp1_dup.already_existed);
    assert_eq!(imp1_dup.item_id, imp1.item_id);
    assert_eq!(imp1_dup.hash, imp1.hash);

    // 3. ゴミ箱へ入れた後に再取り込みすると復元されて再利用される
    env.lib
        .db()
        .write({
            let id = imp1.item_id;
            move |tx| {
                tx.execute("UPDATE items SET trashed_at = 12345 WHERE id = ?1", [id])?;
                Ok(())
            }
        })
        .unwrap();
    let imp1_restored =
        import_font_file(&env.lib, &env.jobs, &codecs, &NoopMediaBackend, &ttf_path).unwrap();
    assert!(imp1_restored.already_existed);
    assert_eq!(imp1_restored.item_id, imp1.item_id);

    // 4. TTC / WOFF1 も取り込み、ライブラリ一覧へ反映される
    let imp_ttc =
        import_font_file(&env.lib, &env.jobs, &codecs, &NoopMediaBackend, &ttc_path).unwrap();
    let imp_woff =
        import_font_file(&env.lib, &env.jobs, &codecs, &NoopMediaBackend, &woff_path).unwrap();
    assert!(!imp_ttc.already_existed && !imp_woff.already_existed);

    let list = list_library_fonts(&env.lib, &codecs).unwrap();
    assert_eq!(list.len(), 3);
    for entry in &list {
        assert!(entry.supported, "{entry:?}");
        assert!(entry.unsupported_reason.is_none());
    }
    let ttc_entry = list.iter().find(|e| e.item_id == imp_ttc.item_id).unwrap();
    assert_eq!(ttc_entry.faces, 2);

    // 5. セキュリティ拒否群（相対パス・不在・ディレクトリ・ライブラリ内・空・WOFF2・PNG 偽装 .ttf・sbix ビットマップ専用）
    assert!(
        import_font_file(
            &env.lib,
            &env.jobs,
            &codecs,
            &NoopMediaBackend,
            Path::new("relative.ttf")
        )
        .is_err()
    );
    assert!(
        import_font_file(
            &env.lib,
            &env.jobs,
            &codecs,
            &NoopMediaBackend,
            &ext_dir.path().join("missing.ttf")
        )
        .is_err()
    );
    assert!(
        import_font_file(
            &env.lib,
            &env.jobs,
            &codecs,
            &NoopMediaBackend,
            ext_dir.path()
        )
        .is_err()
    );
    let inside_lib = env.lib.layout().content_path(&imp1.hash, &imp1.ext);
    assert!(
        import_font_file(&env.lib, &env.jobs, &codecs, &NoopMediaBackend, &inside_lib).is_err(),
        "ライブラリ内部ファイル直接取り込み拒否"
    );

    let empty = ext_dir.path().join("empty.ttf");
    std::fs::write(&empty, b"").unwrap();
    assert!(import_font_file(&env.lib, &env.jobs, &codecs, &NoopMediaBackend, &empty).is_err());

    let woff2 = ext_dir.path().join("web.woff2");
    std::fs::write(&woff2, b"wOF2\x00\x01\x00\x00dummy").unwrap();
    let woff2_err =
        import_font_file(&env.lib, &env.jobs, &codecs, &NoopMediaBackend, &woff2).unwrap_err();
    assert!(woff2_err.to_string().contains("WOFF2"), "{woff2_err}");

    let spoofed = ext_dir.path().join("not_a_font.ttf");
    std::fs::write(&spoofed, solid_png(8, 8, [255, 0, 0, 255])).unwrap();
    assert!(import_font_file(&env.lib, &env.jobs, &codecs, &NoopMediaBackend, &spoofed).is_err());

    let sbix = ext_dir.path().join("emoji_sbix.ttf");
    std::fs::write(&sbix, make_sbix_bitmap_sfnt()).unwrap();
    assert!(import_font_file(&env.lib, &env.jobs, &codecs, &NoopMediaBackend, &sbix).is_err());

    // ライブラリに既存の WOFF2 がある場合も list_library_fonts は非対応＋理由付きで返す
    let woff2_id = add_file_item(
        &env.lib,
        b"wOF2\x00\x01\x00\x00dummy",
        "woff2",
        MediaKind::Font,
        "LegacyWoff2",
        None,
    );
    let list2 = list_library_fonts(&env.lib, &codecs).unwrap();
    let w2 = list2.iter().find(|e| e.item_id == woff2_id).unwrap();
    assert!(!w2.supported);
    assert!(
        w2.unsupported_reason
            .as_deref()
            .is_some_and(|s| s.contains("WOFF2"))
    );

    // R2-M1 回帰：同一フォントファイルへの 2 スレッド同時 import_font_file が UNIQUE 競合せず両方成功し、同一 (item_id, hash) を返す
    let race_path = ext_dir.path().join("ConcurrentVar.ttf");
    std::fs::write(&race_path, preset_bytes(FontPreset::Variable)).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let (res_a, res_b) = std::thread::scope(|s| {
        let b1 = &barrier;
        let p1 = &race_path;
        let lib1 = &env.lib;
        let jobs1 = &env.jobs;
        let c1 = &codecs;
        let h1 = s.spawn(move || {
            b1.wait();
            import_font_file(lib1, jobs1, c1, &NoopMediaBackend, p1)
        });
        let b2 = &barrier;
        let p2 = &race_path;
        let lib2 = &env.lib;
        let jobs2 = &env.jobs;
        let c2 = &codecs;
        let h2 = s.spawn(move || {
            b2.wait();
            import_font_file(lib2, jobs2, c2, &NoopMediaBackend, p2)
        });
        (h1.join().unwrap(), h2.join().unwrap())
    });
    let r_a = res_a.expect("並走スレッド 1 は成功すべき");
    let r_b = res_b.expect("並走スレッド 2 も UNIQUE 競合せず成功すべき");
    assert_eq!(r_a.item_id, r_b.item_id);
    assert_eq!(r_a.hash, r_b.hash);
    assert_eq!(r_a.ext, r_b.ext);
    assert_ne!(
        r_a.already_existed, r_b.already_existed,
        "先着 1 件のみ新規作成・後着 1 件は既存再利用"
    );

    assert_consistent(&env.lib);
}

/// E89-2：文字レイヤーの追加・冷キャッシュ＆縮小レベルプレビュー時の `Dim::AtMost` 実寸解決・
/// 移動／自由変形／ワープ連携・0 ドリフト再編集・フォント差し替え・保存＆再オープン 1 ビット一致。
#[test]
fn e89_2_text_layer_cold_cache_atmost_dims_transform_warp_and_0_drift_edit() {
    let env = M25Env::new();
    let font_dir = tempfile::tempdir().unwrap();
    let f_primary = env.import_preset_font(font_dir.path(), "Primary.ttf", FontPreset::Standard);
    let f_fallback =
        env.import_preset_font(font_dir.path(), "Fallback.ttf", FontPreset::FallbackExtra);
    let img_id = env.add_png("canvas.png", 320, 240, [240, 240, 240, 255]);

    // レベル 2 縮小プレビュー（冷キャッシュ・interacting: true）のビューポートで開いて操作する
    let scaled_vp = Viewport::Image(ImageViewport {
        frame: 0,
        rect: None,
        scale: 0.25,
        interacting: true,
        focus: None,
    });
    let opened = env.open_with_vp(img_id, scaled_vp.clone());
    let sid = opened.session.clone();

    let text_params = json!({
        "text": "Hi★",
        "fontSize": 28.0,
        "fill": { "kind": "solid", "color": [15, 30, 60, 255] }
    });
    let anchor = IPoint { x: 60, y: 80 };
    let add_out = env.ok_step_vp(
        &sid,
        vec![Step::AddTextLayer {
            font_item_id: f_primary,
            fallback_font_item_ids: vec![f_fallback],
            params: text_params.clone(),
            anchor,
            target: ChainTarget::Root,
            at: None,
            name: Some("見出し".into()),
        }],
        &scaled_vp,
    );
    let layer_id = add_out.created[0];
    let summary = find_layer(&add_out, layer_id);
    assert_eq!(summary.kind, LayerKind::Text);
    assert!(summary.text_node.is_some());
    assert!(summary.shape_node.is_none());
    assert!(!summary.has_downstream_transform);

    // 期待される厳密実寸法を text_layout_metrics で独立計算し、Dim::AtMost::max() 上界が出ていないことを確認
    let codecs = env.engine.codecs();
    let (v1, _) = codecs
        .decode(
            &mut Cursor::new(preset_bytes(FontPreset::Standard)),
            "ttf",
            &DecodeOptions::default(),
            &kura_engine::Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let (v2, _) = codecs
        .decode(
            &mut Cursor::new(preset_bytes(FontPreset::FallbackExtra)),
            "ttf",
            &DecodeOptions::default(),
            &kura_engine::Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let (Value::Font(fd1), Value::Font(fd2)) = (v1, v2) else {
        panic!("Font でない");
    };
    let parsed_p: TextRenderParams = serde_json::from_value(text_params).unwrap();
    // M2 回帰：text_layout_metrics は未検証の不正引数（NaN・負値・上限超過文字列）を compile 前に Invalid で拒否する
    let mut bad_nan = parsed_p.clone();
    bad_nan.font_size = f64::NAN;
    assert!(matches!(
        text_layout_metrics(&bad_nan, &[fd1.as_ref()], &kura_engine::Limits::default()),
        Err(kura_engine::EngineError::Invalid(_))
    ));
    let mut bad_neg = parsed_p.clone();
    bad_neg.font_size = -12.0;
    assert!(matches!(
        text_layout_metrics(&bad_neg, &[fd1.as_ref()], &kura_engine::Limits::default()),
        Err(kura_engine::EngineError::Invalid(_))
    ));
    let mut bad_huge = parsed_p.clone();
    bad_huge.text = "a".repeat(70_000);
    assert!(matches!(
        text_layout_metrics(&bad_huge, &[fd1.as_ref()], &kura_engine::Limits::default()),
        Err(kura_engine::EngineError::Invalid(_))
    ));

    let m1 = text_layout_metrics(
        &parsed_p,
        &[fd1.as_ref(), fd2.as_ref()],
        &kura_engine::Limits::default(),
    )
    .unwrap();
    assert_eq!(summary.width, Some(u64::from(m1.width)));
    assert_eq!(summary.height, Some(u64::from(m1.height)));
    assert_eq!(summary.text_origin, Some([m1.origin_x, m1.origin_y]));
    assert_eq!(
        summary.offset,
        IPoint {
            x: anchor.x + m1.origin_x,
            y: anchor.y + m1.origin_y
        }
    );

    // レイヤーサムネイルも Dim::AtMost::max() ではなく実寸法を返す
    let thumb = match layer_thumb(&env.env(), &sid, layer_id).unwrap() {
        LayerThumbOutcome::Shown(info) => info,
        other => panic!("サムネイル失敗: {other:?}"),
    };
    assert_eq!(thumb.full, (u64::from(m1.width), u64::from(m1.height)));
    assert!(!thumb.empty);

    // 文字サイズと内容を変更 → 0 ドリフトでアンカー点が完全固定される
    let updated_params = json!({
        "text": "Hello★Kura",
        "fontSize": 42.0,
        "fill": { "kind": "solid", "color": [180, 20, 40, 255] }
    });
    let parsed_p2: TextRenderParams = serde_json::from_value(updated_params.clone()).unwrap();
    let m2 = text_layout_metrics(
        &parsed_p2,
        &[fd1.as_ref(), fd2.as_ref()],
        &kura_engine::Limits::default(),
    )
    .unwrap();
    let upd_out = env.ok_step(
        &sid,
        vec![Step::UpdateTextLayer {
            layer: layer_id,
            params: updated_params,
            font_item_ids: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let s2 = find_layer(&upd_out, layer_id);
    assert_eq!(s2.width, Some(u64::from(m2.width)));
    assert_eq!(s2.height, Some(u64::from(m2.height)));
    assert_eq!(s2.text_origin, Some([m2.origin_x, m2.origin_y]));
    assert_eq!(
        s2.offset,
        IPoint {
            x: anchor.x + m2.origin_x,
            y: anchor.y + m2.origin_y
        },
        "文字サイズ変更後もアンカー基準位置は 0px ドリフト"
    );

    // フォントを主フォントのみへ差し替え → 未使用フォールバック InputSlot が自動剪定される
    let swap_out = env.ok_step(
        &sid,
        vec![Step::UpdateTextLayer {
            layer: layer_id,
            params: json!({
                "text": "Kura",
                "fontSize": 32.0,
                "fill": { "kind": "solid", "color": [20, 40, 120, 255] }
            }),
            font_item_ids: Some(vec![f_primary]),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let g_after_swap = head_graph(&env.env(), &sid).unwrap();
    assert_eq!(g_after_swap.schema, SCHEMA);
    let fixed_count = g_after_swap
        .inputs
        .iter()
        .filter(|s| matches!(s.role, InputRole::Fixed { .. }))
        .count();
    assert_eq!(
        fixed_count, 1,
        "未使用のフォールバックフォントスロットは剪定される"
    );
    let s3 = find_layer(&swap_out, layer_id);
    let text_w = s3.width.unwrap();
    let text_h = s3.height.unwrap();

    // 文字レイヤーへの移動（V）・自由変形（⌘T）・ワープが Dim::AtMost 上でも完全に動作する
    let move_out = env.ok_step(
        &sid,
        vec![Step::SetLayerTransform {
            layer: layer_id,
            offset: None,
            delta: Some(IPoint { x: 15, y: -10 }),
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert_eq!(
        find_layer(&move_out, layer_id).offset,
        IPoint {
            x: s3.offset.x + 15,
            y: s3.offset.y - 10
        }
    );

    let ft_out = env.ok_step(
        &sid,
        vec![Step::SetLayerFreeTransform {
            target: PaintTarget::Layer(layer_id),
            corners: [[-0.05, 0.0], [1.05, 0.05], [1.0, 1.0], [0.0, 0.95]],
            canvas: TransformCanvas::Expand,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Lanczos3,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let s_ft = find_layer(&ft_out, layer_id);
    assert!(s_ft.transform_node.is_some());
    assert!(s_ft.has_downstream_transform);
    assert_eq!(
        s_ft.transform_base_width,
        Some(text_w),
        "下流変形の基準幅は実寸（Dim::AtMost::max() ではない）"
    );
    assert_eq!(s_ft.transform_base_height, Some(text_h));

    // 下流変形がある状態でも非破壊テキスト再編集が可能で画素が即反映される
    let before_reedit = env.render_full_rgba(&sid, 320, 240);
    env.ok_step(
        &sid,
        vec![Step::UpdateTextLayer {
            layer: layer_id,
            params: json!({
                "text": "KURA!",
                "fontSize": 36.0,
                "fill": { "kind": "solid", "color": [220, 30, 30, 255] }
            }),
            font_item_ids: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let after_reedit = env.render_full_rgba(&sid, 320, 240);
    assert_ne!(before_reedit, after_reedit);

    // ワープも適用可能
    let mut warp_pts = uniform_warp_grid(1, 1);
    warp_pts[1] = [1.08, 0.06];
    let warp_out = env.ok_step(
        &sid,
        vec![Step::SetLayerWarp {
            target: PaintTarget::Layer(layer_id),
            cols: 1,
            rows: 1,
            points: warp_pts,
            canvas: TransformCanvas::Expand,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Bilinear,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert!(find_layer(&warp_out, layer_id).warp_node.is_some());

    // 上書き保存 → 閉じて再オープン → 1 ビット完全一致＆unreferenced == 0
    let before_save = env.render_full_rgba(&sid, 320, 240);
    let started = save(&env.env(), &sid, SaveMode::Overwrite, None).unwrap();
    env.wait_done(started.job);
    close(&env.engine, &sid);

    let reopened = env.open(img_id);
    let after_reopen = env.render_full_rgba(&reopened.session, 320, 240);
    assert_eq!(before_save, after_reopen);
    close(&env.engine, &reopened.session);
    assert_consistent(&env.lib);
}

/// E89-3：図形レイヤーの追加・0 ドリフト更新・`ConvertShapeToPath` 1 ビット完全一致と 1 回の Undo。
#[test]
fn e89_3_shape_layer_add_update_0_drift_and_convert_to_path_1bit() {
    let env = M25Env::new();
    let img_id = env.add_png("shape_canvas.png", 240, 200, [255, 255, 255, 255]);
    let opened = env.open(img_id);
    let sid = opened.session.clone();

    let shape1 = json!({
        "shape": { "kind": "star", "width": 90.0, "height": 90.0, "points": 5, "innerRatio": 0.45 },
        "fill": { "kind": "solid", "color": [230, 120, 30, 255] },
        "stroke": {
            "color": [20, 40, 120, 255],
            "width": 2.0,
            "align": "outside",
            "cap": "round",
            "join": "round",
            "miterLimit": 4.0,
            "dash": [],
            "dashOffset": 0.0
        }
    });
    let anchor = IPoint { x: 120, y: 100 };
    let add_out = env.ok_step(
        &sid,
        vec![Step::AddShapeLayer {
            params: shape1.clone(),
            anchor,
            target: ChainTarget::Root,
            at: None,
            name: Some("星".into()),
        }],
    );
    let lid = add_out.created[0];
    let s1 = find_layer(&add_out, lid);
    assert_eq!(s1.kind, LayerKind::Shape);
    assert!(s1.shape_node.is_some());
    let b1 = shape_bounds(&serde_json::from_value::<ShapeRenderParams>(shape1).unwrap()).unwrap();
    assert_eq!(s1.width, Some(u64::from(b1.full_width)));
    assert_eq!(s1.height, Some(u64::from(b1.full_height)));
    assert_eq!(s1.shape_origin, Some([b1.origin_x, b1.origin_y]));
    assert_eq!(
        s1.offset,
        IPoint {
            x: anchor.x + b1.origin_x,
            y: anchor.y + b1.origin_y
        }
    );

    // 外側線の太さを 2 -> 12 に変更しても、origin 差分補償により中心（アンカー）は 0px ドリフト
    let shape2 = json!({
        "shape": { "kind": "star", "width": 90.0, "height": 90.0, "points": 5, "innerRatio": 0.45 },
        "fill": { "kind": "solid", "color": [230, 120, 30, 255] },
        "stroke": {
            "color": [20, 40, 120, 255],
            "width": 12.0,
            "align": "outside",
            "cap": "round",
            "join": "round",
            "miterLimit": 4.0,
            "dash": [],
            "dashOffset": 0.0
        }
    });
    let b2 = shape_bounds(&serde_json::from_value::<ShapeRenderParams>(shape2.clone()).unwrap())
        .unwrap();
    assert_ne!(
        b1.origin_x, b2.origin_x,
        "外側線拡幅で origin が変化すること"
    );
    let upd_out = env.ok_step(
        &sid,
        vec![Step::UpdateShapeLayer {
            layer: lid,
            params: shape2.clone(),
            anchor_delta: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let s2 = find_layer(&upd_out, lid);
    assert_eq!(
        s2.offset,
        IPoint {
            x: anchor.x + b2.origin_x,
            y: anchor.y + b2.origin_y
        },
        "外側線拡幅後もアンカーは 0px ドリフト"
    );

    // M25 段 6：anchor_delta 指定で左上ハンドルリサイズ相当のオフセット＋形状更新を 1 Undo 単位で原子適用・復元
    let delta_out = env.ok_step(
        &sid,
        vec![Step::UpdateShapeLayer {
            layer: lid,
            params: shape2.clone(),
            anchor_delta: Some(IPoint { x: -12, y: 8 }),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let s_delta = find_layer(&delta_out, lid);
    assert_eq!(
        s_delta.offset,
        IPoint {
            x: anchor.x + b2.origin_x - 12,
            y: anchor.y + b2.origin_y + 8
        },
        "anchor_delta 分だけオフセットが原子更新されること"
    );
    let undo_delta = env.ok_step(&sid, vec![Step::Undo]);
    assert_eq!(
        find_layer(&undo_delta, lid).offset,
        s2.offset,
        "1 回の Undo で anchor_delta 更新前のオフセットへ復元されること"
    );

    // ConvertShapeToPath：変換前後で 1 ビット完全一致・1 回の Undo で元プリミティブへ復帰
    let px_before = env.render_full_rgba(&sid, 240, 200);
    env.ok_step(&sid, vec![Step::ConvertShapeToPath { layer: lid }]);
    let px_after = env.render_full_rgba(&sid, 240, 200);
    assert_eq!(px_before, px_after, "パス変換前後で 1 ビット完全一致");

    let g_path = head_graph(&env.env(), &sid).unwrap();
    let sn = g_path
        .nodes
        .iter()
        .find(|n| n.op == "shape.render")
        .unwrap();
    let p_after: ShapeRenderParams = serde_json::from_value(sn.params.clone()).unwrap();
    assert!(matches!(p_after.shape, VectorShapeKind::Path { .. }));

    env.ok_step(&sid, vec![Step::Undo]);
    let g_undo = head_graph(&env.env(), &sid).unwrap();
    let sn_u = g_undo
        .nodes
        .iter()
        .find(|n| n.op == "shape.render")
        .unwrap();
    let p_undo: ShapeRenderParams = serde_json::from_value(sn_u.params.clone()).unwrap();
    assert!(matches!(p_undo.shape, VectorShapeKind::Star { .. }));

    // 下流変形（自由変形）ありの図形レイヤーで非ゼロ anchor_delta を渡すと安全に Invalid 拒否される（M25 段 6 m2）
    env.ok_step(
        &sid,
        vec![Step::SetLayerFreeTransform {
            target: PaintTarget::Layer(lid),
            corners: [[-0.04, 0.0], [1.04, 0.0], [1.0, 1.0], [0.0, 1.0]],
            canvas: TransformCanvas::Expand,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Bilinear,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let rej = env.step(
        &sid,
        vec![Step::UpdateShapeLayer {
            layer: lid,
            params: shape2.clone(),
            anchor_delta: Some(IPoint { x: 5, y: 0 }),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let prob = rej
        .rejected
        .expect("下流変形あり図形への非ゼロ anchor_delta は拒否されること")
        .problem;
    assert!(
        prob.message.contains("anchor_delta"),
        "予期しないエラー: {}",
        prob.message
    );
    // anchor_delta: None のパラメータ更新自体は下流変形があっても通る
    env.ok_step(
        &sid,
        vec![Step::UpdateShapeLayer {
            layer: lid,
            params: shape2,
            anchor_delta: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );

    close(&env.engine, &sid);
    assert_consistent(&env.lib);
}

/// E89-4：レイヤー効果の 0 ドリフト原子補償（追加・更新・操作タブ `SetEnabled` ON⇔OFF・直接 `SetParam`・
/// 操作タブ `RemoveNode`・`RemoveLayerEffects`）および調整レイヤー・通過グループへの拒否。
#[test]
fn e89_4_layer_effects_0_drift_toggle_remove_and_disallowed_targets() {
    let env = M25Env::new();
    let img_id = env.add_png("fx_canvas.png", 200, 160, [255, 255, 255, 255]);
    let opened = env.open(img_id);
    let sid = opened.session.clone();

    // 1. 調整レイヤー・通過グループへの効果設定は明確な日本語エラーで拒否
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
    let pt_out = env.ok_step(
        &sid,
        vec![Step::AddGroupLayer {
            target: ChainTarget::Root,
            at: None,
            pass_through: true,
            name: None,
        }],
    );
    let pt_id = pt_out.created[0];
    let fx_params1 = sample_drop_shadow_and_stroke_json(6, 4, 3);
    for disallowed in [adj_id, pt_id] {
        let rej = env.step(
            &sid,
            vec![Step::SetLayerEffects {
                layer: disallowed,
                params: fx_params1.clone(),
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );
        let prob = rej.rejected.expect("拒否されるべき").problem;
        assert!(
            prob.message.contains("調整レイヤーや通過グループ"),
            "{}",
            prob.message
        );
    }

    // 2. 図形レイヤー（(60, 40) に 40x30 の赤い矩形）を追加し、本体位置を厳密検証
    let rect_params = json!({
        "shape": { "kind": "rect", "width": 40.0, "height": 30.0 },
        "fill": { "kind": "solid", "color": [220, 30, 30, 255] },
        "stroke": null
    });
    let rect_bounds =
        shape_bounds(&serde_json::from_value::<ShapeRenderParams>(rect_params.clone()).unwrap())
            .unwrap();
    let add_out = env.ok_step(
        &sid,
        vec![Step::AddShapeLayer {
            params: rect_params,
            anchor: IPoint { x: 60, y: 40 },
            target: ChainTarget::Root,
            at: None,
            name: Some("赤矩形".into()),
        }],
    );
    let lid = add_out.created[0];
    let body_offset = find_layer(&add_out, lid).offset;
    assert_eq!(
        body_offset,
        IPoint {
            x: 60 + rect_bounds.origin_x,
            y: 40 + rect_bounds.origin_y
        }
    );
    assert_eq!(env.sample_rgba(&sid, 60, 40), [220, 30, 30, 255]);
    assert_eq!(env.sample_rgba(&sid, 99, 69), [220, 30, 30, 255]);

    // 3. 効果追加：blend.offset = body_offset - (pad_l, pad_t)、赤矩形本体の座標は 1px も動かない
    let pad1 = expected_pad_for(&fx_params1);
    assert!(pad1[0] > 0 && pad1[1] > 0);
    let fx_out1 = env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: lid,
            params: fx_params1,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let s_fx1 = find_layer(&fx_out1, lid);
    let fx_id = s_fx1.effects_node.expect("effects_node が認識される");
    assert!(s_fx1.effects_enabled);
    assert_eq!(s_fx1.effects_pad, Some(pad1));
    assert_eq!(
        s_fx1.offset,
        IPoint {
            x: body_offset.x - i64::from(pad1[0]),
            y: body_offset.y - i64::from(pad1[1]),
        }
    );
    assert_eq!(
        s_fx1.width,
        Some(u64::from(rect_bounds.full_width) + u64::from(pad1[0]) + u64::from(pad1[2]))
    );
    assert_eq!(
        s_fx1.height,
        Some(u64::from(rect_bounds.full_height) + u64::from(pad1[1]) + u64::from(pad1[3]))
    );
    // 赤矩形本体四隅の内部画素が完全維持されている
    assert_eq!(env.sample_rgba(&sid, 61, 41), [220, 30, 30, 255]);
    assert_eq!(env.sample_rgba(&sid, 98, 68), [220, 30, 30, 255]);

    // 4. 効果パラメータ変更（SetMultiParams O(1) 経路）：pad 変化を原子補償し 0px ドリフト
    let fx_params2 = sample_drop_shadow_and_stroke_json(12, 8, 6);
    let pad2 = expected_pad_for(&fx_params2);
    assert_ne!(pad1, pad2);
    let fx_out2 = env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: lid,
            params: fx_params2,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let s_fx2 = find_layer(&fx_out2, lid);
    assert_eq!(s_fx2.effects_pad, Some(pad2));
    assert_eq!(
        s_fx2.offset,
        IPoint {
            x: body_offset.x - i64::from(pad2[0]),
            y: body_offset.y - i64::from(pad2[1]),
        }
    );
    assert_eq!(env.sample_rgba(&sid, 61, 41), [220, 30, 30, 255]);
    assert_eq!(env.sample_rgba(&sid, 98, 68), [220, 30, 30, 255]);

    // 5. 操作タブからの SetEnabled(fx_id, false)：effects_node 排他吸収維持＆offset 原子補償＆本体 0px ドリフト
    let off_out = env.ok_step(
        &sid,
        vec![Step::Commit {
            edit: Edit::SetEnabled {
                node: fx_id,
                enabled: false,
            },
            mode: CommitMode::Step,
        }],
    );
    let s_off = find_layer(&off_out, lid);
    assert_eq!(
        s_off.effects_node,
        Some(fx_id),
        "無効化中も effects_node を喪失しない"
    );
    assert!(!s_off.effects_enabled);
    assert_eq!(s_off.effects_pad, None);
    assert_eq!(
        s_off.offset, body_offset,
        "無効化時に offset が本体位置へ原子復帰"
    );
    assert_eq!(s_off.width, Some(u64::from(rect_bounds.full_width)));
    assert_eq!(s_off.height, Some(u64::from(rect_bounds.full_height)));
    assert_eq!(env.sample_rgba(&sid, 60, 40), [220, 30, 30, 255]);
    assert_eq!(env.sample_rgba(&sid, 59, 40), [255, 255, 255, 255]);

    // 1 回の Undo で即座に有効＋補償済み offset へ戻る
    let undo_on = env.ok_step(&sid, vec![Step::Undo]);
    let s_undo_on = find_layer(&undo_on, lid);
    assert!(s_undo_on.effects_enabled);
    assert_eq!(s_undo_on.effects_pad, Some(pad2));
    assert_eq!(
        s_undo_on.offset,
        IPoint {
            x: body_offset.x - i64::from(pad2[0]),
            y: body_offset.y - i64::from(pad2[1]),
        }
    );

    // 6. 操作タブからの直接 Edit::SetParam（stroke 太さ変更）でも自動 0 ドリフト補償
    let direct_stroke = json!({
        "enabled": true,
        "width": 10,
        "position": "outside",
        "color": [20, 40, 220, 255],
        "opacity": 100
    });
    let sp_out = env.ok_step(
        &sid,
        vec![Step::Commit {
            edit: Edit::SetParam {
                node: fx_id,
                key: "stroke".into(),
                value: direct_stroke,
            },
            mode: CommitMode::Step,
        }],
    );
    let s_sp = find_layer(&sp_out, lid);
    let pad_sp = s_sp.effects_pad.unwrap();
    assert_eq!(
        s_sp.offset,
        IPoint {
            x: body_offset.x - i64::from(pad_sp[0]),
            y: body_offset.y - i64::from(pad_sp[1]),
        }
    );
    assert_eq!(env.sample_rgba(&sid, 61, 41), [220, 30, 30, 255]);

    // 6b. C3 回帰：操作タブからの Edit::SetParams は部分マージではなく丸ごと置換＋0 ドリフト原子補償
    //     (a) dropShadow を省略して stroke のみ渡すと dropShadow が None へリセットされ offset も stroke 専用 pad へ更新
    let stroke_only_json = json!({
        "stroke": {
            "enabled": true,
            "width": 5,
            "position": "outside",
            "color": [10, 120, 220, 255],
            "opacity": 100
        }
    });
    let pad_stroke_only = expected_pad_for(&stroke_only_json);
    assert_ne!(
        pad_stroke_only, pad_sp,
        "dropShadow 省略で pad が縮小すること"
    );
    let setp_partial = env.ok_step(
        &sid,
        vec![Step::Commit {
            edit: Edit::SetParams {
                node: fx_id,
                params: stroke_only_json,
            },
            mode: CommitMode::Step,
        }],
    );
    let s_partial = find_layer(&setp_partial, lid);
    assert!(s_partial.effects_enabled);
    assert_eq!(s_partial.effects_pad, Some(pad_stroke_only));
    assert_eq!(
        s_partial.offset,
        IPoint {
            x: body_offset.x - i64::from(pad_stroke_only[0]),
            y: body_offset.y - i64::from(pad_stroke_only[1]),
        }
    );
    let g_partial = head_graph(&env.env(), &sid).unwrap();
    let fx_partial: LayerEffectsParams = serde_json::from_value(
        g_partial
            .nodes
            .iter()
            .find(|n| n.id == fx_id)
            .unwrap()
            .params
            .clone(),
    )
    .unwrap();
    assert!(
        fx_partial.drop_shadow.is_none(),
        "SetParams で省略した dropShadow がリセットされる"
    );
    assert_eq!(env.sample_rgba(&sid, 61, 41), [220, 30, 30, 255]);

    //     (b) SetParams({}) 全リセットで全効果解除＋offset が body_offset へ 0 ドリフト復帰＋1 回の Undo/Redo 往復
    let setp_clear = env.ok_step(
        &sid,
        vec![Step::Commit {
            edit: Edit::SetParams {
                node: fx_id,
                params: json!({}),
            },
            mode: CommitMode::Step,
        }],
    );
    let s_clear = find_layer(&setp_clear, lid);
    assert_eq!(s_clear.effects_node, Some(fx_id));
    assert!(!s_clear.effects_enabled);
    assert_eq!(s_clear.effects_pad, Some([0, 0, 0, 0]));
    assert_eq!(
        s_clear.offset, body_offset,
        "SetParams({{}}) 全リセットで offset が本体位置へ原子復帰"
    );
    assert_eq!(env.sample_rgba(&sid, 60, 40), [220, 30, 30, 255]);
    assert_eq!(env.sample_rgba(&sid, 59, 40), [255, 255, 255, 255]);

    let undo_clear = env.ok_step(&sid, vec![Step::Undo]);
    assert_eq!(
        find_layer(&undo_clear, lid).effects_pad,
        Some(pad_stroke_only)
    );
    assert_eq!(
        find_layer(&undo_clear, lid).offset,
        IPoint {
            x: body_offset.x - i64::from(pad_stroke_only[0]),
            y: body_offset.y - i64::from(pad_stroke_only[1]),
        }
    );
    let redo_clear = env.ok_step(&sid, vec![Step::Redo]);
    assert_eq!(find_layer(&redo_clear, lid).offset, body_offset);
    assert!(!find_layer(&redo_clear, lid).effects_enabled);
    // 後続の RemoveNode テストのため、非ゼロ pad 状態（stroke のみ）へ 1 操作戻しておく
    env.ok_step(&sid, vec![Step::Undo]);

    // 7. 操作タブからの Edit::RemoveNode(fx_id) でも 1 操作撤去＆offset 復元＆0px ドリフト
    let rm_out = env.ok_step(
        &sid,
        vec![Step::Commit {
            edit: Edit::RemoveNode { node: fx_id },
            mode: CommitMode::Step,
        }],
    );
    let s_rm = find_layer(&rm_out, lid);
    assert_eq!(s_rm.effects_node, None);
    assert!(!s_rm.effects_enabled);
    assert_eq!(s_rm.effects_pad, None);
    assert_eq!(s_rm.offset, body_offset);
    assert_eq!(env.sample_rgba(&sid, 60, 40), [220, 30, 30, 255]);
    assert_eq!(env.sample_rgba(&sid, 59, 40), [255, 255, 255, 255]);

    // 1 回の Undo で効果が戻り、続けて Step::RemoveLayerEffects で再度外せる
    env.ok_step(&sid, vec![Step::Undo]);
    let rm2_out = env.ok_step(&sid, vec![Step::RemoveLayerEffects { layer: lid }]);
    assert_eq!(find_layer(&rm2_out, lid).effects_node, None);
    assert_eq!(find_layer(&rm2_out, lid).offset, body_offset);

    // 8. 分離グループに効果が付いている間は通過切替・グループ解除を拒否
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
    env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: iso_id,
            params: sample_drop_shadow_and_stroke_json(4, 2, 2),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let rej_pt = env.step(
        &sid,
        vec![Step::SetLayerBlend {
            layer: iso_id,
            mode: Some(LayerMode::PassThrough),
            opacity: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    assert!(rej_pt.rejected.is_some());
    let rej_ug = env.step(&sid, vec![Step::UngroupLayer { layer: iso_id }]);
    assert!(rej_ug.rejected.is_some());

    close(&env.engine, &sid);
    assert_consistent(&env.lib);
}

/// E89-5：既に `layer.effects` が付いたレイヤーへの移動 `V`・自由変形 `⌘T`・ワープ・描画・ゆがみで
/// 常に `[transform_chain]` / `paint` が `layer.effects` 上流へ配置され 0px ドリフトとなることを 1 ビット照合で検証。
#[test]
fn e89_5_effects_plus_transform_warp_paint_liquify_canonical_order_and_0_drift() {
    let env = M25Env::new();
    let img_a = env.add_png("a.png", 200, 160, [245, 245, 245, 255]);

    let shape_params = json!({
        "shape": { "kind": "rect", "width": 50.0, "height": 40.0 },
        "fill": { "kind": "solid", "color": [30, 150, 90, 255] },
        "stroke": null
    });
    let fx_params = sample_drop_shadow_and_stroke_json(6, 5, 4);
    let corners = [[-0.10, -0.05], [1.10, 0.08], [1.05, 1.12], [-0.04, 0.96]];

    // 経路 A：先に layer.effects を付けてから移動 → 自由変形（expand）→ 自由変形再編集
    let open_a = env.open(img_a);
    let sid_a = open_a.session.clone();
    let lid_a = env
        .ok_step(
            &sid_a,
            vec![Step::AddShapeLayer {
                params: shape_params.clone(),
                anchor: IPoint { x: 60, y: 50 },
                target: ChainTarget::Root,
                at: None,
                name: None,
            }],
        )
        .created[0];
    env.ok_step(
        &sid_a,
        vec![Step::SetLayerEffects {
            layer: lid_a,
            params: fx_params.clone(),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    env.ok_step(
        &sid_a,
        vec![Step::SetLayerTransform {
            layer: lid_a,
            offset: None,
            delta: Some(IPoint { x: 12, y: -8 }),
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let ft_a = env.ok_step(
        &sid_a,
        vec![Step::SetLayerFreeTransform {
            target: PaintTarget::Layer(lid_a),
            corners,
            canvas: TransformCanvas::Expand,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Lanczos3,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    // カノニカル順検証：shape.render -> image.transform -> layer.effects -> layer.blend
    let s_a = find_layer(&ft_a, lid_a);
    let t_id = s_a.transform_node.expect("transform_node が認識される");
    let fx_id = s_a.effects_node.expect("effects_node が維持される");
    let g_a = head_graph(&env.env(), &sid_a).unwrap();
    let fx_node = g_a.nodes.iter().find(|n| n.id == fx_id).unwrap();
    assert_eq!(
        fx_node.inputs[0],
        PortRef::Node { id: t_id },
        "transform は effects の上流"
    );
    let rgba_a = env.render_full_rgba(&sid_a, 200, 160);
    close(&env.engine, &sid_a);
    discard_draft(&env.env(), img_a).unwrap();

    // 経路 B（参照）：先に移動 → 自由変形（expand）してから同じ layer.effects を付ける
    let open_b = env.open(img_a);
    let sid_b = open_b.session.clone();
    let lid_b = env
        .ok_step(
            &sid_b,
            vec![Step::AddShapeLayer {
                params: shape_params,
                anchor: IPoint { x: 60, y: 50 },
                target: ChainTarget::Root,
                at: None,
                name: None,
            }],
        )
        .created[0];
    env.ok_step(
        &sid_b,
        vec![Step::SetLayerTransform {
            layer: lid_b,
            offset: None,
            delta: Some(IPoint { x: 12, y: -8 }),
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    env.ok_step(
        &sid_b,
        vec![Step::SetLayerFreeTransform {
            target: PaintTarget::Layer(lid_b),
            corners,
            canvas: TransformCanvas::Expand,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Lanczos3,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    env.ok_step(
        &sid_b,
        vec![Step::SetLayerEffects {
            layer: lid_b,
            params: fx_params.clone(),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let rgba_b = env.render_full_rgba(&sid_b, 200, 160);
    close(&env.engine, &sid_b);

    assert_eq!(
        rgba_a, rgba_b,
        "効果ありレイヤーへの移動＋自由変形は、変形後に同じ効果を付けた場合と 1 ビット完全一致（0px ドリフト）"
    );

    // 効果付き画素レイヤーへの直接描画（Paint）＆ゆがみ（Liquify）が body_offset 基準で上流に正しく入る
    let img_c = env.add_png("c.png", 160, 120, [255, 255, 255, 255]);
    let open_c = env.open(img_c);
    let sid_c = open_c.session.clone();
    let pix_id = env
        .ok_step(
            &sid_c,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: None,
            }],
        )
        .created[0];
    env.ok_step(
        &sid_c,
        vec![Step::SetLayerEffects {
            layer: pix_id,
            params: fx_params,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let dot = serde_json::to_value(PaintAction::SoftStroke {
        frame: 0,
        tool: SoftTool::Brush,
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size: 16,
            hardness: 100,
            spacing: 25,
        },
        color: Some(PaintColor::Rgba([200, 20, 180, 255])),
        opacity: 100,
        flow: 100,
        blend: SoftBlendMode::Normal,
        points: FixedPointList(vec![IPoint {
            x: 80 * 256,
            y: 60 * 256,
        }]),
    })
    .unwrap();
    let paint_out = env.ok_step(
        &sid_c,
        vec![Step::Paint {
            actions: vec![dot],
            target: PaintTarget::Layer(pix_id),
        }],
    );
    assert!(find_layer(&paint_out, pix_id).paint_node.is_some());
    assert!(find_layer(&paint_out, pix_id).effects_enabled);
    // キャンバス (80, 60) に正確に本体色が描かれている（effects_pad 分ズレていない！）
    assert_eq!(env.sample_rgba(&sid_c, 80, 60), [200, 20, 180, 255]);

    let lq_stroke = serde_json::to_value(LiquifyStroke {
        tool: LiquifyTool::Push,
        size: 24,
        hardness: 50,
        strength: 80,
        spacing: 25,
        points: FixedPointList(vec![
            IPoint {
                x: 80 * 256,
                y: 60 * 256,
            },
            IPoint {
                x: 92 * 256,
                y: 60 * 256,
            },
        ]),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
    })
    .unwrap();
    let lq_out = env.ok_step(
        &sid_c,
        vec![Step::LiquifyStream {
            target: PaintTarget::Layer(pix_id),
            strokes: vec![lq_stroke],
            filter: WarpFilter::Bilinear,
            edge: LiquifyEdge::Transparent,
            stream: false,
        }],
    );
    assert!(find_layer(&lq_out, pix_id).liquify_node.is_some());
    assert!(find_layer(&lq_out, pix_id).effects_enabled);

    close(&env.engine, &sid_c);
    assert_consistent(&env.lib);
}

/// E89-6：`ClippedBase` への `layer.effects` 配置契約（外側 `layer.blend` 直前・`offset = (-left, -top)`・
/// `l0_place.offset` 維持・`SetEnabled` 0 ドリフト）および効果付き通常レイヤーのクリップ昇格⇔解除往復。
#[test]
fn e89_6_clipped_base_layer_effects_and_promotion_collapse_0_drift() {
    let env = M25Env::new();
    let img_id = env.add_png("clip_fx.png", 200, 160, [255, 255, 255, 255]);
    let opened = env.open(img_id);
    let sid = opened.session.clone();

    let base_id = env
        .ok_step(
            &sid,
            vec![Step::AddShapeLayer {
                params: json!({
                    "shape": { "kind": "rect", "width": 60.0, "height": 50.0 },
                    "fill": { "kind": "solid", "color": [40, 180, 60, 255] },
                    "stroke": null
                }),
                anchor: IPoint { x: 50, y: 40 },
                target: ChainTarget::Root,
                at: None,
                name: Some("基底".into()),
            }],
        )
        .created[0];
    let fx_params = sample_drop_shadow_and_stroke_json(6, 5, 4);
    let pad = expected_pad_for(&fx_params);

    // 1. 先に通常レイヤーへ効果を付けてからクリップ子を追加（ensure_clipped_base が外側へ引き継ぐ）
    env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: base_id,
            params: fx_params,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let child_id = env
        .ok_step(
            &sid,
            vec![Step::AddShapeLayer {
                params: json!({
                    "shape": { "kind": "rect", "width": 120.0, "height": 25.0 },
                    "fill": { "kind": "solid", "color": [230, 40, 40, 255] },
                    "stroke": null
                }),
                anchor: IPoint { x: 20, y: 40 },
                target: ChainTarget::Clip(base_id),
                at: None,
                name: Some("クリップ子".into()),
            }],
        )
        .created[0];

    let after_clip = self::view(&env.env(), &sid, &Viewport::whole()).unwrap();
    let s_base = find_layer(&after_clip, base_id);
    assert!(s_base.clipped_base);
    assert_eq!(
        s_base.offset,
        IPoint { x: 49, y: 39 },
        "l0_place.offset は基底本体位置（anchor + shape_origin）を維持"
    );
    let fx_id = s_base
        .effects_node
        .expect("ClippedBase の effects_node が維持される");
    assert!(s_base.effects_enabled);
    assert_eq!(s_base.effects_pad, Some(pad));

    // 外側 layer.blend（base_id）の offset が厳密に (-pad_l, -pad_t) であることをグラフで検証
    let g_cb = head_graph(&env.env(), &sid).unwrap();
    let outer_n = g_cb.nodes.iter().find(|n| n.id == base_id).unwrap();
    let outer_bp: kura_engine::ops::layer::blend::BlendParams =
        serde_json::from_value(outer_n.params.clone()).unwrap();
    assert_eq!(
        outer_bp.offset,
        IPoint {
            x: -i64::from(pad[0]),
            y: -i64::from(pad[1]),
        }
    );
    assert_eq!(outer_n.inputs[1], PortRef::Node { id: fx_id });

    // クリップ子は基底矩形の上半分 (50..110, 40..65) だけ赤くなり、外側 (30, 50) は赤く漏れない
    assert_eq!(env.sample_rgba(&sid, 60, 50), [230, 40, 40, 255]);
    assert_eq!(env.sample_rgba(&sid, 60, 75), [40, 180, 60, 255]);
    assert_eq!(env.sample_rgba(&sid, 25, 50), [255, 255, 255, 255]);

    // 2. ClippedBase の effects_node を操作タブから無効化 → 外側 offset が (0,0) に戻り本体 0px ドリフト
    let off_out = env.ok_step(
        &sid,
        vec![Step::Commit {
            edit: Edit::SetEnabled {
                node: fx_id,
                enabled: false,
            },
            mode: CommitMode::Step,
        }],
    );
    let s_off = find_layer(&off_out, base_id);
    assert!(s_off.clipped_base);
    assert_eq!(s_off.effects_node, Some(fx_id));
    assert!(!s_off.effects_enabled);
    assert_eq!(s_off.effects_pad, None);
    assert_eq!(s_off.offset, IPoint { x: 49, y: 39 });
    let g_off = head_graph(&env.env(), &sid).unwrap();
    let outer_off: kura_engine::ops::layer::blend::BlendParams = serde_json::from_value(
        g_off
            .nodes
            .iter()
            .find(|n| n.id == base_id)
            .unwrap()
            .params
            .clone(),
    )
    .unwrap();
    assert_eq!(outer_off.offset, IPoint { x: 0, y: 0 });
    assert_eq!(env.sample_rgba(&sid, 60, 50), [230, 40, 40, 255]);
    assert_eq!(env.sample_rgba(&sid, 60, 75), [40, 180, 60, 255]);

    // 再有効化してからクリップ子を解除（collapse_clipped_base_if_empty）→ 通常レイヤー＋効果へ 0px ドリフト復帰
    env.ok_step(
        &sid,
        vec![Step::Commit {
            edit: Edit::SetEnabled {
                node: fx_id,
                enabled: true,
            },
            mode: CommitMode::Step,
        }],
    );
    let unclip_out = env.ok_step(&sid, vec![Step::RemoveLayer { layer: child_id }]);
    let s_un = find_layer(&unclip_out, base_id);
    assert!(!s_un.clipped_base);
    assert_eq!(s_un.effects_node, Some(fx_id));
    assert!(s_un.effects_enabled);
    assert_eq!(s_un.effects_pad, Some(pad));
    assert_eq!(
        s_un.offset,
        IPoint {
            x: 49 - i64::from(pad[0]),
            y: 39 - i64::from(pad[1]),
        }
    );
    assert_eq!(env.sample_rgba(&sid, 60, 50), [40, 180, 60, 255]);

    // 3. C1 回帰：既存の通常レイヤーを文字レイヤー・図形レイヤーへ SetLayerClipped(true) → MoveLayer → SetLayerClipped(false) 往復
    let font_dir = tempfile::tempdir().unwrap();
    let font_id = env.import_preset_font(font_dir.path(), "ClipFont.ttf", FontPreset::Standard);
    let text_base = env
        .ok_step(
            &sid,
            vec![Step::AddTextLayer {
                font_item_id: font_id,
                fallback_font_item_ids: Vec::new(),
                params: json!({
                    "text": "Clip",
                    "fontSize": 28.0,
                    "fill": { "kind": "solid", "color": [20, 20, 20, 255] }
                }),
                anchor: IPoint { x: 20, y: 120 },
                target: ChainTarget::Root,
                at: None,
                name: Some("文字基底".into()),
            }],
        )
        .created[0];
    let existing_top = env
        .ok_step(
            &sid,
            vec![Step::AddShapeLayer {
                params: json!({
                    "shape": { "kind": "rect", "width": 90.0, "height": 30.0 },
                    "fill": { "kind": "solid", "color": [240, 180, 20, 255] },
                    "stroke": null
                }),
                anchor: IPoint { x: 15, y: 100 },
                target: ChainTarget::Root,
                at: None,
                name: Some("既存上層".into()),
            }],
        )
        .created[0];
    // 既存レイヤーを直下の文字レイヤーへ SetLayerClipped(true)（内部で move_layer(Clip(text_base))）
    let clip_text = env.ok_step(
        &sid,
        vec![Step::SetLayerClipped {
            layer: existing_top,
            clipped: true,
        }],
    );
    assert!(find_layer(&clip_text, text_base).clipped_base);
    assert!(find_layer(&clip_text, existing_top).clipped);
    assert_eq!(
        find_layer(&clip_text, existing_top).chain,
        ChainTarget::Clip(text_base)
    );

    // D&D MoveLayer で既存の図形レイヤー（base_id）のクリッピングチェーンへ直接移動
    let move_to_shape = env.ok_step(
        &sid,
        vec![Step::MoveLayer {
            layer: existing_top,
            target: ChainTarget::Clip(base_id),
            at: 0,
        }],
    );
    assert!(!find_layer(&move_to_shape, text_base).clipped_base);
    assert!(find_layer(&move_to_shape, base_id).clipped_base);
    assert_eq!(
        find_layer(&move_to_shape, existing_top).chain,
        ChainTarget::Clip(base_id)
    );
    // SetLayerClipped(false) で安全解除
    let unclip_top = env.ok_step(
        &sid,
        vec![Step::SetLayerClipped {
            layer: existing_top,
            clipped: false,
        }],
    );
    assert!(!find_layer(&unclip_top, base_id).clipped_base);
    assert!(!find_layer(&unclip_top, existing_top).clipped);

    // 4. m4 回帰：祖先グループがロックされている子グループ配下への追加・クリップは is_effectively_locked で一貫拒否
    let outer_grp = env
        .ok_step(
            &sid,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through: false,
                name: Some("外ロック".into()),
            }],
        )
        .created[0];
    let inner_grp = env
        .ok_step(
            &sid,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Group(outer_grp),
                at: None,
                pass_through: false,
                name: Some("内子".into()),
            }],
        )
        .created[0];
    env.ok_step(
        &sid,
        vec![Step::SetLayerMeta {
            layer: outer_grp,
            name: None,
            locked: Some(true),
        }],
    );
    let locked_add = env.step(
        &sid,
        vec![Step::AddShapeLayer {
            params: json!({
                "shape": { "kind": "rect", "width": 10.0, "height": 10.0 },
                "fill": { "kind": "solid", "color": [0, 0, 0, 255] },
                "stroke": null
            }),
            anchor: IPoint { x: 0, y: 0 },
            target: ChainTarget::Group(inner_grp),
            at: None,
            name: None,
        }],
    );
    assert!(
        locked_add.rejected.is_some(),
        "祖先がロックされた子グループ内への挿入は拒否されるべき"
    );

    close(&env.engine, &sid);
    assert_consistent(&env.lib);
}

/// E89-7：PSD 書き出し E1（文字・図形・効果・下流変形＋効果・`ClippedBase`＋効果・分離グループ＋効果）の
/// 焼き込み往復 1 ビット完全一致。
#[test]
fn e89_7_export_psd_e1_roundtrip_text_shape_effects_clipped_base_and_group() {
    let env = M25Env::new();
    let dir = tempfile::tempdir().unwrap();
    let font_id = env.import_preset_font(dir.path(), "PsdFont.ttf", FontPreset::Standard);
    let img_id = env.add_png("psd_src.png", 200, 160, [240, 242, 248, 255]);
    let opened = env.open(img_id);
    let sid = opened.session.clone();

    // 1. 文字レイヤー＋ドロップシャドウ
    let text_lid = env
        .ok_step(
            &sid,
            vec![Step::AddTextLayer {
                font_item_id: font_id,
                fallback_font_item_ids: Vec::new(),
                params: json!({
                    "text": "Kura",
                    "fontSize": 28.0,
                    "fill": { "kind": "solid", "color": [20, 30, 90, 255] }
                }),
                anchor: IPoint { x: 20, y: 40 },
                target: ChainTarget::Root,
                at: None,
                name: Some("タイトル文字".into()),
            }],
        )
        .created[0];
    env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: text_lid,
            params: sample_drop_shadow_and_stroke_json(4, 3, 2),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );

    // 2. 図形レイヤー＋自由変形＋境界線効果
    let shape_lid = env
        .ok_step(
            &sid,
            vec![Step::AddShapeLayer {
                params: json!({
                    "shape": { "kind": "ellipse", "width": 50.0, "height": 34.0 },
                    "fill": { "kind": "solid", "color": [220, 130, 30, 255] },
                    "stroke": null
                }),
                anchor: IPoint { x: 120, y: 35 },
                target: ChainTarget::Root,
                at: None,
                name: Some("変形楕円".into()),
            }],
        )
        .created[0];
    env.ok_step(
        &sid,
        vec![Step::SetLayerFreeTransform {
            target: PaintTarget::Layer(shape_lid),
            corners: [[0.0, 0.05], [1.0, 0.0], [0.95, 1.0], [0.05, 0.95]],
            canvas: TransformCanvas::Expand,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Bilinear,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: shape_lid,
            params: sample_drop_shadow_and_stroke_json(3, 2, 2),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );

    // 3. ClippedBase＋外側効果
    let cb_id = env
        .ok_step(
            &sid,
            vec![Step::AddShapeLayer {
                params: json!({
                    "shape": { "kind": "rect", "width": 50.0, "height": 40.0 },
                    "fill": { "kind": "solid", "color": [40, 160, 120, 255] },
                    "stroke": null
                }),
                anchor: IPoint { x: 25, y: 95 },
                target: ChainTarget::Root,
                at: None,
                name: Some("クリップ基底".into()),
            }],
        )
        .created[0];
    env.ok_step(
        &sid,
        vec![Step::AddShapeLayer {
            params: json!({
                "shape": { "kind": "rect", "width": 80.0, "height": 20.0 },
                "fill": { "kind": "solid", "color": [210, 40, 90, 255] },
                "stroke": null
            }),
            anchor: IPoint { x: 15, y: 95 },
            target: ChainTarget::Clip(cb_id),
            at: None,
            name: Some("赤帯".into()),
        }],
    );
    env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: cb_id,
            params: sample_drop_shadow_and_stroke_json(4, 3, 2),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );

    // 4. 分離グループ＋グループ効果
    let grp_id = env
        .ok_step(
            &sid,
            vec![Step::AddGroupLayer {
                target: ChainTarget::Root,
                at: None,
                pass_through: false,
                name: Some("効果グループ".into()),
            }],
        )
        .created[0];
    env.ok_step(
        &sid,
        vec![Step::AddShapeLayer {
            params: json!({
                "shape": { "kind": "polygon", "width": 40.0, "height": 40.0, "sides": 6 },
                "fill": { "kind": "solid", "color": [90, 60, 210, 255] },
                "stroke": null
            }),
            anchor: IPoint { x: 140, y: 115 },
            target: ChainTarget::Group(grp_id),
            at: None,
            name: None,
        }],
    );
    env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: grp_id,
            params: sample_drop_shadow_and_stroke_json(3, 2, 2),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );

    let expected_rgba = env.render_full_rgba(&sid, 200, 160);
    let psd_path = dir.path().join("m25_stage4_roundtrip.psd");
    let exported = export_psd(&env.env(), &sid, &psd_path).unwrap();
    assert!(exported.size_bytes > 0);
    close(&env.engine, &sid);

    let psd_bytes = std::fs::read(&psd_path).unwrap();
    let info = psd::inspect_layers(
        &mut Cursor::new(&psd_bytes),
        &kura_engine::Limits::default(),
    )
    .unwrap()
    .expect("書き出した PSD はレイヤー文書");
    assert!(
        info.nodes.len() >= 5,
        "背景＋4 焼き込みレイヤー: {:?}",
        info.nodes.len()
    );

    // 書き出した PSD をライブラリへ取り込んでレイヤー展開で開き直し、再合成結果が 1 ビット完全一致することを確認
    let psd_item_id = add_file_item(
        &env.lib,
        &psd_bytes,
        "psd",
        MediaKind::Image,
        "roundtrip.psd",
        Some((200, 160)),
    );
    let reopened = env.open(psd_item_id);
    assert!(reopened.layers_unfolded);
    let roundtrip_rgba = env.render_full_rgba(&reopened.session, 200, 160);
    assert_eq!(
        expected_rgba, roundtrip_rgba,
        "文字・図形・効果・ClippedBase+効果・分離グループ+効果の PSD 書き出し往復は 1 ビット完全一致"
    );
    close(&env.engine, &reopened.session);
    assert_consistent(&env.lib);
}

/// E89-8：レシピ E4（`shape.render`＋`layer.effects` 文書の `.kurarecipe` 往復→異サイズ一括適用 1 バイト一致、
/// および `InputRole::Fixed` フォントを参照する文字レイヤー文書の明確な日本語案内拒否）。
#[test]
fn e89_8_recipe_e4_shape_effects_different_size_batch_and_text_fixed_rejection() {
    let env = M25Env::new();
    let dir = tempfile::tempdir().unwrap();
    let font_id = env.import_preset_font(dir.path(), "RecipeFont.ttf", FontPreset::Standard);
    let small_id = env.add_png("small.png", 120, 90, [230, 235, 245, 255]);
    let large_id = env.add_png("large.png", 180, 140, [210, 220, 230, 255]);

    let shape_params = json!({
        "shape": {
            "kind": "roundedRect",
            "width": 64.0,
            "height": 36.0,
            "radius": 8.0
        },
        "fill": {
            "kind": "linearGradient",
            "start": [0.0, 0.0],
            "end": [1.0, 1.0],
            "stops": [
                { "offset": 0.0, "color": [255, 110, 40, 255] },
                { "offset": 1.0, "color": [40, 120, 240, 255] }
            ]
        },
        "stroke": {
            "color": [255, 255, 255, 255],
            "width": 2.0,
            "align": "inside",
            "cap": "round",
            "join": "round",
            "miterLimit": 4.0,
            "dash": [6.0, 3.0],
            "dashOffset": 0.0
        }
    });
    let fx_params = serde_json::to_value(LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            width: 2,
            position: kura_engine::ops::layer::effects::StrokePosition::Outside,
            color: [15, 25, 60, 255],
            opacity: 100,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            color: [0, 0, 0, 255],
            opacity: 60,
            offset_x: 3,
            offset_y: 4,
            blur: 5,
            spread: 1,
        }),
        outer_glow: None,
        inner_glow: None,
        preview_pad: None,
    })
    .unwrap();

    // 1. 120x90 画像上で図形＋効果を作成し、レシピとして保存 → .kurarecipe 往復
    let opened = env.open(small_id);
    let sid = opened.session.clone();
    let lid = env
        .ok_step(
            &sid,
            vec![Step::AddShapeLayer {
                params: shape_params.clone(),
                anchor: IPoint { x: 18, y: 16 },
                target: ChainTarget::Root,
                at: None,
                name: Some("バッジ".into()),
            }],
        )
        .created[0];
    env.ok_step(
        &sid,
        vec![Step::SetLayerEffects {
            layer: lid,
            params: fx_params.clone(),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let g_shape = head_graph(&env.env(), &sid).unwrap();
    let runtime = env.engine.runtime().unwrap();
    let keep_ids: Vec<NodeId> = g_shape.nodes.iter().map(|n| n.id).collect();
    let saved_rec_id = recipes::create_from_editor(
        env.lib.db(),
        runtime,
        "図形バッジ効果",
        "M25 段 4 E4",
        EditorPick {
            graph: &g_shape,
            keep: &keep_ids,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();
    let loaded_rec = recipes::get(env.lib.db(), runtime, saved_rec_id).unwrap();
    let recipe_file_bytes = loaded_rec.recipe.to_file().unwrap();
    let reimported = runtime
        .preview(|e| e.load_recipe(&recipe_file_bytes))
        .unwrap();
    assert_eq!(reimported.recipe, loaded_rec.recipe);
    close(&env.engine, &sid);

    // 2. 異サイズ 180x140 画像へレシピを一括適用（SaveAs）
    let batch_job = start_batch(
        env.lib.db(),
        &env.jobs,
        &env.engine,
        &BatchRequest {
            source: RecipeSource::Recipe(saved_rec_id),
            items: vec![large_id],
            mode: BatchMode::SaveAs {
                name: kura_core::edit::batch::DEFAULT_SAVE_AS_NAME.into(),
            },
            include_drafts: false,
        },
    )
    .unwrap();
    env.wait_done(batch_job);
    let batch_copy_id: i64 = env
        .lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT id FROM items WHERE id NOT IN (?1, ?2, ?3) ORDER BY id DESC LIMIT 1",
                rusqlite::params![font_id, small_id, large_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let batch_png = env.head_blob_bytes(batch_copy_id);

    // 3. 同じ 180x140 画像を別ライブラリのエディタで直接開いて同じ図形＋効果を適用して上書き保存 → 1 バイト一致
    //    （同一ライブラリ内では完全一致ハッシュが重複検査で弾かれるため独立ライブラリで厳密照合）
    let env_direct = M25Env::new();
    let direct_large_id = env_direct.add_png("large.png", 180, 140, [210, 220, 230, 255]);
    let open_l = env_direct.open(direct_large_id);
    let sid_l = open_l.session.clone();
    let lid_l = env_direct
        .ok_step(
            &sid_l,
            vec![Step::AddShapeLayer {
                params: shape_params,
                anchor: IPoint { x: 18, y: 16 },
                target: ChainTarget::Root,
                at: None,
                name: Some("バッジ".into()),
            }],
        )
        .created[0];
    env_direct.ok_step(
        &sid_l,
        vec![Step::SetLayerEffects {
            layer: lid_l,
            params: fx_params,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let save_l = save(&env_direct.env(), &sid_l, SaveMode::Overwrite, None).unwrap();
    env_direct.wait_done(save_l.job);
    close(&env_direct.engine, &sid_l);
    let editor_png = env_direct.head_blob_bytes(direct_large_id);
    assert_consistent(&env_direct.lib);

    assert_eq!(
        batch_png, editor_png,
        "shape.render＋layer.effects レシピの異サイズ一括適用はエディタ直接適用と 1 バイト一致"
    );

    // 4. InputRole::Fixed フォントを参照する文字レイヤー文書は RECIPE_SCHEMA 1 の固定素材規則で日本語案内拒否
    let open_t = env.open(small_id);
    let sid_t = open_t.session.clone();
    env.ok_step(
        &sid_t,
        vec![Step::AddTextLayer {
            font_item_id: font_id,
            fallback_font_item_ids: Vec::new(),
            params: json!({ "text": "NG", "fontSize": 24.0 }),
            anchor: IPoint { x: 10, y: 30 },
            target: ChainTarget::Root,
            at: None,
            name: None,
        }],
    );
    let g_text = head_graph(&env.env(), &sid_t).unwrap();
    let err = Recipe::from_doc(
        "文字レシピ".into(),
        String::new(),
        &g_text,
        &|_| true,
        false,
        Vec::new(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("固定の素材"),
        "固定素材フォントは案内拒否されるべき: {err}"
    );
    close(&env.engine, &sid_t);
    assert_consistent(&env.lib);
}

/// E89-9：文字レイヤーの下書き保存・再開・破棄および削除／Undo／Redo 往復で `unreferenced == 0` を維持する。
#[test]
fn e89_9_text_layer_draft_save_reopen_and_unreferenced_zero() {
    let env = M25Env::new();
    let dir = tempfile::tempdir().unwrap();
    let font_id = env.import_preset_font(dir.path(), "DraftFont.ttf", FontPreset::Standard);
    let img_id = env.add_png("draft_img.png", 160, 120, [255, 255, 255, 255]);

    let opened = env.open(img_id);
    let sid = opened.session.clone();
    let lid = env
        .ok_step(
            &sid,
            vec![Step::AddTextLayer {
                font_item_id: font_id,
                fallback_font_item_ids: Vec::new(),
                params: json!({
                    "text": "Draft",
                    "fontSize": 26.0,
                    "fill": { "kind": "solid", "color": [10, 10, 10, 255] }
                }),
                anchor: IPoint { x: 20, y: 50 },
                target: ChainTarget::Root,
                at: None,
                name: None,
            }],
        )
        .created[0];
    let expected = env.render_full_rgba(&sid, 160, 120);
    // 閉じると下書きが保存される
    close(&env.engine, &sid);
    assert_consistent(&env.lib);

    // 下書きから開き直して 1 ビット一致を確認
    let reopened = open(
        &env.env(),
        &OpenRequest {
            item_id: img_id,
            viewport: Viewport::whole(),
            from_draft: true,
            flatten_layers: false,
        },
    )
    .unwrap();
    assert!(reopened.draft.opened);
    assert_eq!(env.render_full_rgba(&reopened.session, 160, 120), expected);

    // 削除 → Undo → Redo → 閉鎖 → 下書き破棄のすべてで unreferenced == 0
    env.ok_step(&reopened.session, vec![Step::RemoveLayer { layer: lid }]);
    env.ok_step(&reopened.session, vec![Step::Undo]);
    env.ok_step(&reopened.session, vec![Step::Redo]);
    close(&env.engine, &reopened.session);
    discard_draft(&env.env(), img_id).unwrap();
    assert_consistent(&env.lib);
}

/// E90-2（`kura-core` 独立ライブラリ間）：OS フォント列挙を一切呼ばず、2 つの独立ライブラリへ
/// 同一写真と固定素材フォント（ライブラリ A は Standard TTF、ライブラリ B は同一 SFNT の WOFF 1.0＋
/// 可変フォント＋補助フォント）を取り込み、横書き（可変軸＋フォールバック）＋縦書き＋図形＋4 種同時
/// レイヤー効果の文書を保存したとき、書き出し PNG が 1 バイトまで完全一致することを実証する。
#[test]
fn e90_os_font_independent_determinism_across_libraries() {
    let run_in_library = |use_woff1: bool| -> Vec<u8> {
        let env = M25Env::new();
        let dir = tempfile::tempdir().unwrap();
        let img_id = env.add_png("canvas.png", 320, 240, [36, 44, 62, 255]);
        let primary_font = if use_woff1 {
            env.import_preset_font(dir.path(), "Standard.woff", FontPreset::Woff1)
        } else {
            env.import_preset_font(dir.path(), "Standard.ttf", FontPreset::Standard)
        };
        let var_font = env.import_preset_font(dir.path(), "Var.ttf", FontPreset::Variable);
        let fb_font = env.import_preset_font(dir.path(), "Fallback.ttf", FontPreset::FallbackExtra);

        let opened = env.open(img_id);
        let sid = opened.session.clone();

        // 1. 図形＋4 種同時効果
        let shape_lid = env
            .ok_step(
                &sid,
                vec![Step::AddShapeLayer {
                    params: json!({
                        "shape": { "kind": "roundedRect", "width": 120.0, "height": 76.0, "radius": 14.0 },
                        "fill": {
                            "kind": "linearGradient",
                            "start": [0.0, 0.0],
                            "end": [1.0, 1.0],
                            "stops": [
                                { "offset": 0.0, "color": [255, 200, 80, 240] },
                                { "offset": 1.0, "color": [210, 72, 110, 240] }
                            ]
                        },
                        "stroke": {
                            "color": [240, 244, 252, 255],
                            "width": 3.0,
                            "align": "outside",
                            "cap": "round",
                            "join": "round"
                        }
                    }),
                    anchor: IPoint { x: 24, y: 120 },
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("図形".into()),
                }],
            )
            .created[0];
        let fx_all4 = json!({
            "stroke": {
                "enabled": true,
                "position": "outside",
                "width": 2,
                "color": [255, 250, 230, 255],
                "opacity": 95
            },
            "dropShadow": {
                "enabled": true,
                "offsetX": 4,
                "offsetY": 6,
                "blur": 6,
                "spread": 1,
                "color": [10, 12, 20, 255],
                "opacity": 80
            },
            "outerGlow": {
                "enabled": true,
                "blur": 5,
                "spread": 1,
                "color": [80, 190, 255, 255],
                "opacity": 70
            },
            "innerGlow": {
                "enabled": true,
                "blur": 3,
                "choke": 1,
                "color": [255, 240, 150, 255],
                "opacity": 60
            }
        });
        env.ok_step(
            &sid,
            vec![Step::SetLayerEffects {
                layer: shape_lid,
                params: fx_all4.clone(),
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );

        // 2. 横書き日英混在（可変フォント軸＋補助フォールバック）＋効果
        let horiz_lid = env
            .ok_step(
                &sid,
                vec![Step::AddTextLayer {
                    font_item_id: var_font,
                    fallback_font_item_ids: vec![fb_font],
                    params: json!({
                        "text": "日本語 Kura 2026 ★αβγ♠",
                        "fontSize": 24.0,
                        "writingMode": "horizontal",
                        "layout": "box",
                        "boxExtent": 200.0,
                        "variations": [{ "tag": "wght", "value": 760.0 }],
                        "fill": { "kind": "solid", "color": [248, 244, 232, 255] },
                        "stroke": { "color": [16, 20, 32, 255], "width": 1.5, "join": "round" }
                    }),
                    anchor: IPoint { x: 18, y: 24 },
                    target: ChainTarget::Root,
                    at: None,
                    name: Some("横書き".into()),
                }],
            )
            .created[0];
        env.ok_step(
            &sid,
            vec![Step::SetLayerEffects {
                layer: horiz_lid,
                params: fx_all4,
                commit_mode: HandleMode::Commit(CommitMode::Step),
            }],
        );

        // 3. 縦書き日英混在（TTF vs WOFF1 同一 SFNT）
        env.ok_step(
            &sid,
            vec![Step::AddTextLayer {
                font_item_id: primary_font,
                fallback_font_item_ids: Vec::new(),
                params: json!({
                    "text": "「縦書き（2026）」ーKura!",
                    "fontSize": 22.0,
                    "writingMode": "vertical",
                    "layout": "box",
                    "boxExtent": 180.0,
                    "fill": { "kind": "solid", "color": [255, 190, 120, 255] }
                }),
                anchor: IPoint { x: 260, y: 20 },
                target: ChainTarget::Root,
                at: None,
                name: Some("縦書き".into()),
            }],
        );

        let saved = save(&env.env(), &sid, SaveMode::Overwrite, None).unwrap();
        env.wait_done(saved.job);
        close(&env.engine, &sid);
        let bytes = env.head_blob_bytes(img_id);
        assert_consistent(&env.lib);
        bytes
    };

    let png_lib_a = run_in_library(false);
    let png_lib_b = run_in_library(true);
    assert!(!png_lib_a.is_empty());
    assert_eq!(
        png_lib_a, png_lib_b,
        "独立ライブラリ間（TTF vs WOFF1・OS フォント非参照）で保存 PNG が 1 バイト一致すること"
    );
}
