//! M26 段 3 受け入れテスト（E92：`SelectionExpr::FixedMask`・非破壊「背景を削除」＆Display P3 ライブ／保存／
//! バージョン照合／バージョンの復元＆M22〜M25 後方互換・配置レイヤー `body_offset`/`L.prev` 埋込・各種拒否・ロック外ワーカー＆競合／中止／未検出・
//! `MemoryBudget` `TooLarge`/`Busy`・O(1) 鮮度検知＆`ml_regenerate_mask`・GC 3 経路・PSD `-2` 往復・レシピ拒否）。

use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use kura_engine::budget::Class;
use kura_engine::codec::{CodecSet, psd};
use kura_engine::doc::{DecodeOptions, InputRole, PortRef, WorkingColorSpace};
use kura_engine::geom::{FixedRect, IPoint, IRect};
use kura_engine::imaging::color::standard_icc;
use kura_engine::imaging::icc;
use kura_engine::imaging::warp::WarpFilter;
use kura_engine::ops::layer::effects::{DropShadowEffect, LayerEffectsParams};
use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
use kura_engine::ops::mask::shape::{FillRule, ShapeKind};
use kura_engine::ops::shape::render::{ShapeKind as VectorShapeKind, ShapeRenderParams};
use kura_engine::ops::text::render::TextRenderParams;
use kura_engine::paint::{
    Brush, BrushShape, FixedPointList, PaintAction, PaintColor, PointList, SoftBlendMode,
    SoftBrush, SoftTool,
};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::testing::font_gen::{FontPreset, preset_bytes};
use kura_engine::value::{
    Frame, Frames, Grid, Image, ImageMeta, PixelFormat, Raster, Slice, Value,
};
use kura_engine::{Monitor, NoMonitor};
use serde_json::json;

const FIXED_SCALE: i64 = 256;

use super::audio::handles::HandleMode;
use super::layers::tree::{inspect_single_ml_mask_root, parse_graph};
use super::ml::{
    MlRemoveBgTarget, MlSelectOutcome, MlStepOutcome, cancel_ml, cancel_ml_op, ml_inpaint,
    ml_inpaint_with_op, ml_regenerate_mask, ml_regenerate_patch, ml_remove_background,
    ml_remove_background_with_generator, ml_sam_end, ml_sam_select, ml_sam_select_with_op,
    ml_select, reset_test_sam2_render_count, set_test_after_register_png_hook,
    set_test_before_finish_render_hook, test_sam2_render_count,
};
use super::selection::{SelectionCombineMode, SelectionOp, SelectionOpOutcome, selection_op};
use super::tile::{TileFormat, TileRequest, serve as serve_tile};
use super::view::{DisplayColorSpace, ImageViewport, ViewInfo, Viewport};
use super::*;
use crate::edit::gc::{self, GcClock, GcHandler};
use crate::edit::ml_assets::{self, NewMlAsset, unreferenced_asset_count};
use crate::edit::recipes::{self, EditorPick};
use crate::edit::save_tests::{assert_consistent, assert_done};
use crate::edit::services::fake::FakeEngineFactory;
use crate::edit::versions::{self, VersionRecord};
use crate::edit::{ENGINE_WORK_DIR, EditHandler, EngineFactory, drafts, store};
use crate::import::MediaKind;
use crate::jobs::{EventSink, JobKind, JobManager};
use crate::library::{Library, ledger};
use crate::ml_worker::{
    MlGeneratedMask, MlGeneratedPatch, MlGenerator, MlMaskOutcome, MlMaskProvider, MlMaskRequest,
    MlPatchOutcome, MlPatchRequest, MlSamDecodeRequest, MlSamEncodeOutcome, MlSamEncodeRequest,
    MlWorkerError, inpaint as ml_inpaint_prep, sam2,
};
use crate::time::now_ms;

const WAIT: Duration = Duration::from_secs(30);

#[derive(Clone)]
enum FakeMode {
    /// `Foreground`: 中央 1/2 矩形、`Person`: 左寄り矩形（生成元ごとに異なるマスク PNG）。
    DistinctByGenerator,
    /// `Foreground` と `Person` で 1 バイト完全同一のマスク PNG を返す（同 `blob_id` 異 `generator` 試験用）。
    IdenticalAcrossGenerators,
    /// 先頭画素の R 値に応じてマスク矩形の横位置をずらす（上流変更後の再生成検証用）。
    ReactiveToFirstPixel,
    /// 常に未検出（`Empty`）。
    AlwaysEmpty,
}

struct BarrierControl {
    entered_tx: Mutex<Option<mpsc::Sender<()>>>,
    release_rx: Mutex<mpsc::Receiver<()>>,
}

struct FakeMlProvider {
    mode: Mutex<FakeMode>,
    calls: AtomicUsize,
    patch_calls: AtomicUsize,
    sam_encode_calls: AtomicUsize,
    sam_decode_calls: AtomicUsize,
    /// `Some((corrupt, message))` のときは `MlWorkerError::ModelUnavailable` を返す。
    patch_unavailable: Mutex<Option<(bool, String)>>,
    last_generator: Mutex<Option<MlGenerator>>,
    last_color_space: Mutex<Option<crate::ml_worker::MlColorSpace>>,
    last_patch_rgba: Mutex<Option<Vec<u8>>>,
    last_patch_color_space: Mutex<Option<crate::ml_worker::MlColorSpace>>,
    barrier: Mutex<Option<Arc<BarrierControl>>>,
    saw_cancel: AtomicBool,
}

impl FakeMlProvider {
    fn new(mode: FakeMode) -> Arc<Self> {
        Arc::new(Self {
            mode: Mutex::new(mode),
            calls: AtomicUsize::new(0),
            patch_calls: AtomicUsize::new(0),
            sam_encode_calls: AtomicUsize::new(0),
            sam_decode_calls: AtomicUsize::new(0),
            patch_unavailable: Mutex::new(None),
            last_generator: Mutex::new(None),
            last_color_space: Mutex::new(None),
            last_patch_rgba: Mutex::new(None),
            last_patch_color_space: Mutex::new(None),
            barrier: Mutex::new(None),
            saw_cancel: AtomicBool::new(false),
        })
    }

    fn patch_calls(&self) -> usize {
        self.patch_calls.load(Ordering::SeqCst)
    }

    fn sam_encode_calls(&self) -> usize {
        self.sam_encode_calls.load(Ordering::SeqCst)
    }

    fn sam_decode_calls(&self) -> usize {
        self.sam_decode_calls.load(Ordering::SeqCst)
    }

    fn set_patch_unavailable(&self, val: Option<(bool, String)>) {
        *self.patch_unavailable.lock().unwrap() = val;
    }

    fn set_mode(&self, mode: FakeMode) {
        *self.mode.lock().unwrap() = mode;
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn set_barrier(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *self.barrier.lock().unwrap() = Some(Arc::new(BarrierControl {
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(release_rx),
        }));
        (entered_rx, release_tx)
    }

    fn clear_barrier(&self) {
        *self.barrier.lock().unwrap() = None;
    }
}

impl MlMaskProvider for FakeMlProvider {
    fn generate_mask(
        &self,
        req: MlMaskRequest,
        mon: &dyn Monitor,
    ) -> Result<MlMaskOutcome, MlWorkerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_generator.lock().unwrap() = Some(req.generator);
        *self.last_color_space.lock().unwrap() = Some(req.color_space);

        if let Some(ctrl) = self.barrier.lock().unwrap().clone() {
            if let Some(tx) = ctrl.entered_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let deadline = Instant::now() + WAIT;
            loop {
                if mon.canceled() {
                    self.saw_cancel.store(true, Ordering::SeqCst);
                    return Err(MlWorkerError::Canceled);
                }
                match ctrl
                    .release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_millis(10))
                {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if Instant::now() >= deadline {
                            return Err(MlWorkerError::Timeout("テストバリア時間切れ".into()));
                        }
                    }
                }
            }
        }
        if mon.canceled() {
            self.saw_cancel.store(true, Ordering::SeqCst);
            return Err(MlWorkerError::Canceled);
        }

        let mode = self.mode.lock().unwrap().clone();
        if matches!(mode, FakeMode::AlwaysEmpty) {
            return Ok(MlMaskOutcome::Empty);
        }

        let w = req.width;
        let h = req.height;
        let (x0, x1, y0, y1) = match mode {
            FakeMode::DistinctByGenerator => match req.generator {
                MlGenerator::Foreground => (
                    w / 4,
                    (w * 3 / 4).max(w / 4 + 1),
                    h / 4,
                    (h * 3 / 4).max(h / 4 + 1),
                ),
                MlGenerator::Person => (0, (w / 2).max(1), 0, (h / 2).max(1)),
                MlGenerator::Lama | MlGenerator::Sam2 | MlGenerator::BiRefNet => (
                    w / 3,
                    (w * 2 / 3).max(w / 3 + 1),
                    h / 3,
                    (h * 2 / 3).max(h / 3 + 1),
                ),
            },
            FakeMode::IdenticalAcrossGenerators => (
                w / 4,
                (w * 3 / 4).max(w / 4 + 1),
                h / 4,
                (h * 3 / 4).max(h / 4 + 1),
            ),
            FakeMode::ReactiveToFirstPixel => {
                let first_r = req.rgba_premultiplied.first().copied().unwrap_or(0);
                if first_r >= 128 {
                    (w / 2, w, 0, h)
                } else {
                    (0, (w / 2).max(1), 0, h)
                }
            }
            FakeMode::AlwaysEmpty => unreachable!(),
        };

        let mut buf = vec![0u8; (w as usize) * (h as usize)];
        let mut non_zero = 0u64;
        for y in y0.min(h)..y1.min(h) {
            for x in x0.min(w)..x1.min(w) {
                buf[(y as usize) * (w as usize) + (x as usize)] = 255;
                non_zero += 1;
            }
        }
        if non_zero == 0 {
            return Ok(MlMaskOutcome::Empty);
        }
        let px = Raster::from_rows(w, h, PixelFormat::Gray8, None, &buf)
            .map_err(|e| MlWorkerError::Failed(e.to_string()))?;
        let val = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        let png_bytes = CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .map_err(|e| MlWorkerError::Failed(e.to_string()))?
            .0;
        Ok(MlMaskOutcome::Generated(MlGeneratedMask {
            png_bytes,
            width: w,
            height: h,
            non_zero_pixels: non_zero,
            os_version: "macOS 26.2 (Fake)".into(),
            compute_device: "FakeVision".into(),
            elapsed_ms: 1,
        }))
    }

    fn generate_patch(
        &self,
        req: MlPatchRequest,
        mon: &dyn Monitor,
    ) -> Result<MlPatchOutcome, MlWorkerError> {
        self.patch_calls.fetch_add(1, Ordering::SeqCst);
        *self.last_patch_rgba.lock().unwrap() = Some(req.rgba_straight.clone());
        *self.last_patch_color_space.lock().unwrap() = Some(req.color_space);
        if let Some(ctrl) = self.barrier.lock().unwrap().clone() {
            if let Some(tx) = ctrl.entered_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let _ = ctrl.release_rx.lock().unwrap().recv();
        }
        if mon.canceled() {
            self.saw_cancel.store(true, Ordering::SeqCst);
            return Err(MlWorkerError::Canceled);
        }
        if let Some((corrupt, message)) = self.patch_unavailable.lock().unwrap().clone() {
            return Err(MlWorkerError::ModelUnavailable {
                model_id: "coreml.lama/1".into(),
                corrupt,
                message,
            });
        }
        let Some(bbox) =
            ml_inpaint_prep::compute_inpaint_bbox(&req.mask_gray8, req.width, req.height)
        else {
            return Ok(MlPatchOutcome::Empty);
        };
        let [bx, by, bw, bh] = bbox;
        let first_r = req.rgba_straight.first().copied().unwrap_or(0);
        let fill = [first_r, 128u8, 200u8];
        let mut rgba = vec![0u8; (bw * bh * 4) as usize];
        let mut non_zero = 0u64;
        for py in 0..bh {
            for px in 0..bw {
                let m = req.mask_gray8[((by + py) * req.width + (bx + px)) as usize];
                let off = ((py * bw + px) * 4) as usize;
                if m > 0 {
                    rgba[off] = fill[0];
                    rgba[off + 1] = fill[1];
                    rgba[off + 2] = fill[2];
                    rgba[off + 3] = m;
                    non_zero += 1;
                }
            }
        }
        let px = Raster::from_rows(bw, bh, PixelFormat::Rgba8, None, &rgba)
            .map_err(|e| MlWorkerError::Failed(e.to_string()))?;
        let val = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        let png_bytes = CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .map_err(|e| MlWorkerError::Failed(e.to_string()))?
            .0;
        Ok(MlPatchOutcome::Generated(MlGeneratedPatch {
            png_bytes,
            bbox,
            width: bw,
            height: bh,
            non_zero_pixels: non_zero,
            os_version: "macOS 26.2 (Fake)".into(),
            compute_device: ml_inpaint_prep::LAMA_COMPUTE_DEVICE.to_string(),
            elapsed_ms: 2,
        }))
    }

    fn sam_encode(
        &self,
        req: MlSamEncodeRequest,
        mon: &dyn Monitor,
    ) -> Result<MlSamEncodeOutcome, MlWorkerError> {
        self.sam_encode_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(ctrl) = self.barrier.lock().unwrap().clone() {
            if let Some(tx) = ctrl.entered_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let _ = ctrl.release_rx.lock().unwrap().recv();
        }
        if mon.canceled() {
            self.saw_cancel.store(true, Ordering::SeqCst);
            return Err(MlWorkerError::Canceled);
        }
        let cache_root = sam2::embedding_cache_root(&req.staging_dir);
        let tmp_dir = cache_root.join(format!(
            ".tmp-fake-{}",
            self.sam_encode_calls.load(Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&tmp_dir)?;
        // 先頭画素の R 値を Float16 ビットに埋め込み、画像変更時にデコード出力も変わるようにする
        let first_r = req.rgba_straight.first().copied().unwrap_or(0);
        let bits: u16 = 0x3800 | u16::from(first_r & 0x3F);
        let le = bits.to_le_bytes();
        for (name, len) in [
            (sam2::FEATS_S0_FILE, sam2::FEATS_S0_BYTES as usize),
            (sam2::FEATS_S1_FILE, sam2::FEATS_S1_BYTES as usize),
            (sam2::IMAGE_EMB_FILE, sam2::IMAGE_EMB_BYTES as usize),
        ] {
            let mut buf = vec![0u8; len];
            for chunk in buf.as_chunks_mut::<2>().0 {
                *chunk = le;
            }
            std::fs::write(tmp_dir.join(name), &buf)?;
        }
        let emb_dir = sam2::publish_embedding_atomic(&cache_root, &tmp_dir, &req.cache_key)
            .map_err(MlWorkerError::Failed)?;
        Ok(MlSamEncodeOutcome {
            embedding_dir: emb_dir,
            os_version: "macOS 26.2 (Fake)".into(),
            compute_device: sam2::SAM2_COMPUTE_DEVICE.to_string(),
            elapsed_ms: 2,
        })
    }

    fn sam_decode(
        &self,
        req: MlSamDecodeRequest,
        mon: &dyn Monitor,
    ) -> Result<MlMaskOutcome, MlWorkerError> {
        self.sam_decode_calls.fetch_add(1, Ordering::SeqCst);
        if mon.canceled() {
            self.saw_cancel.store(true, Ordering::SeqCst);
            return Err(MlWorkerError::Canceled);
        }
        if matches!(*self.mode.lock().unwrap(), FakeMode::AlwaysEmpty) {
            return Ok(MlMaskOutcome::Empty);
        }
        // 埋め込み先頭 2 バイトからエンコード時の先頭の輝度の値を取得し、画像変更を再生成テストで反映する
        let emb_head = std::fs::read(req.embedding_dir.join(sam2::IMAGE_EMB_FILE))
            .map_err(|e| MlWorkerError::Failed(e.to_string()))?;
        let shift: i32 = if emb_head.len() >= 2 && (emb_head[0] & 0x3F) >= 32 {
            2
        } else {
            0
        };

        let w = req.width;
        let h = req.height;
        let mut buf = vec![0u8; (w as usize) * (h as usize)];
        let mut non_zero = 0u64;
        for y in 0..h {
            for x in 0..w {
                let mut inside = false;
                for p in &req.points {
                    let dx = (x as i32) - (p.x.round() as i32 + shift);
                    let dy = (y as i32) - (p.y.round() as i32);
                    if p.positive && dx * dx + dy * dy <= 25 {
                        inside = true;
                    }
                }
                if inside {
                    for p in &req.points {
                        if !p.positive {
                            let dx = (x as i32) - (p.x.round() as i32 + shift);
                            let dy = (y as i32) - (p.y.round() as i32);
                            if dx * dx + dy * dy <= 9 {
                                inside = false;
                                break;
                            }
                        }
                    }
                }
                if inside {
                    buf[(y as usize) * (w as usize) + (x as usize)] = 255;
                    non_zero += 1;
                }
            }
        }
        if non_zero == 0 {
            return Ok(MlMaskOutcome::Empty);
        }
        let px = Raster::from_rows(w, h, PixelFormat::Gray8, None, &buf)
            .map_err(|e| MlWorkerError::Failed(e.to_string()))?;
        let val = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        let png_bytes = CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .map_err(|e| MlWorkerError::Failed(e.to_string()))?
            .0;
        Ok(MlMaskOutcome::Generated(MlGeneratedMask {
            png_bytes,
            width: w,
            height: h,
            non_zero_pixels: non_zero,
            os_version: "macOS 26.2 (Fake)".into(),
            compute_device: sam2::SAM2_COMPUTE_DEVICE.to_string(),
            elapsed_ms: 1,
        }))
    }
}

struct M26Env {
    _dir: tempfile::TempDir,
    lib: Arc<Library>,
    jobs: Arc<JobManager>,
    engine: Arc<EngineServices>,
    provider: Arc<FakeMlProvider>,
    clock_offset_ms: Arc<AtomicI64>,
}

impl M26Env {
    fn new(mode: FakeMode) -> Self {
        Self::with_budget_and_start(mode, None, true)
    }

    fn new_unstarted(mode: FakeMode) -> Self {
        Self::with_budget_and_start(mode, None, false)
    }

    fn with_budget(mode: FakeMode, budget_bytes: Option<u64>) -> Self {
        Self::with_budget_and_start(mode, budget_bytes, true)
    }

    fn with_budget_and_start(mode: FakeMode, budget_bytes: Option<u64>, start_jobs: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let provider = FakeMlProvider::new(mode);
        let mut factory = FakeEngineFactory::default().with_ml_provider(provider.clone());
        if let Some(bytes) = budget_bytes {
            factory = factory.with_budget(bytes);
        }
        let factory: Arc<dyn EngineFactory> = Arc::new(factory);
        let engine = Arc::new(EngineServices::new(
            factory,
            lib.layout().staging_dir().join(ENGINE_WORK_DIR),
        ));
        let clock_offset_ms = Arc::new(AtomicI64::new(0));
        let off = clock_offset_ms.clone();
        let clock = GcClock::new(
            Arc::new(move || now_ms().saturating_add(off.load(Ordering::SeqCst))),
            Arc::new(|_| Ok(Vec::new())),
        );
        let sink: EventSink = Arc::new(|_| {});
        let jobs = Arc::new(
            JobManager::new(
                lib.clone(),
                vec![
                    (JobKind::Edit, Arc::new(EditHandler::new(engine.clone()))),
                    (JobKind::Gc, Arc::new(GcHandler::new(engine.clone(), clock))),
                ],
                sink,
            )
            .unwrap(),
        );
        if start_jobs {
            jobs.start().unwrap();
        }
        Self {
            _dir: dir,
            lib,
            jobs,
            engine,
            provider,
            clock_offset_ms,
        }
    }

    fn env(&self) -> EditorEnv<'_> {
        EditorEnv {
            library: &self.lib,
            jobs: &self.jobs,
            engine: &self.engine,
        }
    }

    fn add_blob_item(
        &self,
        bytes: &[u8],
        ext: &str,
        kind: MediaKind,
        title: &str,
    ) -> (i64, [u8; 32]) {
        let hash = *blake3::hash(bytes).as_bytes();
        let path = self.lib.layout().content_path(&hash, ext);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let size = bytes.len() as u64;
        let ext_s = ext.to_string();
        let title_s = title.to_string();
        let orig_name = format!("{title}.{ext}");
        let id = self
            .lib
            .db()
            .write(move |tx| {
                ledger::register(tx, &hash, &ext_s, size, 1_000)?;
                tx.execute(
                    "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name,
                                        source_site, imported_at, updated_at, proxy_state, analysis_state)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'local', 1000, 1000, 'not_needed', 'not_needed')",
                    rusqlite::params![&hash[..], &ext_s, kind.as_str(), size as i64, &title_s, &orig_name],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .unwrap();
        (id, hash)
    }

    fn add_solid_rgb_png(&self, w: u32, h: u32, rgb: [u8; 3], title: &str) -> (i64, [u8; 32]) {
        let mut rows = Vec::with_capacity((w * h * 3) as usize);
        for _ in 0..(w * h) {
            rows.extend_from_slice(&rgb);
        }
        let px = Raster::from_rows(w, h, PixelFormat::Rgb8, None, &rows).unwrap();
        let val = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        let bytes = CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0;
        self.add_blob_item(&bytes, "png", MediaKind::Image, title)
    }

    fn add_solid_rgba_png(&self, w: u32, h: u32, rgba: [u8; 4], title: &str) -> (i64, [u8; 32]) {
        let mut rows = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            rows.extend_from_slice(&rgba);
        }
        let px = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &rows).unwrap();
        let val = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        let bytes = CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0;
        self.add_blob_item(&bytes, "png", MediaKind::Image, title)
    }

    fn add_solid_rgb16_png(&self, w: u32, h: u32, rgb: [u16; 3], title: &str) -> (i64, [u8; 32]) {
        let mut rows = Vec::with_capacity((w * h * 6) as usize);
        for _ in 0..(w * h) {
            for c in rgb {
                rows.extend_from_slice(&c.to_le_bytes());
            }
        }
        let px = Raster::from_rows(w, h, PixelFormat::Rgb16, None, &rows).unwrap();
        let val = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        let bytes = CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0;
        self.add_blob_item(&bytes, "png", MediaKind::Image, title)
    }

    fn add_p3_exif_dpi_png(&self, w: u32, h: u32, title: &str) -> (i64, [u8; 32]) {
        self.add_p3_exif_dpi_png_rgb(w, h, [240, 40, 20], title)
    }

    fn add_p3_exif_dpi_png_rgb(
        &self,
        w: u32,
        h: u32,
        rgb: [u8; 3],
        title: &str,
    ) -> (i64, [u8; 32]) {
        let mut rows = Vec::with_capacity((w * h * 3) as usize);
        for _ in 0..(w * h) {
            rows.extend_from_slice(&rgb);
        }
        let px = Raster::from_rows(w, h, PixelFormat::Rgb8, None, &rows).unwrap();
        let exif = vec![b'M', b'M', 0x00, 0x2A, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00];
        let val = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta {
                icc: Some(standard_icc(WorkingColorSpace::DisplayP3.into())),
                dpi: Some((300, 300)),
                exif: Some(Arc::new(exif)),
                ..ImageMeta::default()
            },
        }));
        let bytes = CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0;
        self.add_blob_item(&bytes, "png", MediaKind::Image, title)
    }

    fn add_solid_gray8_png(&self, w: u32, h: u32, y: u8, title: &str) -> (i64, [u8; 32]) {
        let rows = vec![y; (w * h) as usize];
        let px = Raster::from_rows(w, h, PixelFormat::Gray8, None, &rows).unwrap();
        let val = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        let bytes = CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0;
        self.add_blob_item(&bytes, "png", MediaKind::Image, title)
    }

    fn open_img(&self, item_id: i64) -> Opened {
        open(
            &self.env(),
            &OpenRequest {
                item_id,
                viewport: Viewport::Image(full_ivp()),
                from_draft: false,
                flatten_layers: false,
            },
        )
        .unwrap()
    }

    fn save_overwrite(&self, session: &str) -> crate::jobs::JobRecord {
        let started = save(&self.env(), session, SaveMode::Overwrite, None).unwrap();
        assert!(self.jobs.wait_idle(WAIT));
        let rec = self.jobs.get(started.job).unwrap();
        assert_done(&rec);
        rec
    }
}

fn full_ivp() -> ImageViewport {
    ImageViewport {
        frame: 0,
        rect: None,
        scale: 1.0,
        interacting: false,
        focus: None,
    }
}

fn full_vp() -> Viewport {
    Viewport::Image(full_ivp())
}

fn image_view_of(out: &StepOutcome) -> &ImageViewInfo {
    match &out.view {
        ViewOutcome::Shown(ViewInfo::Image(info)) => info,
        other => panic!("expected Shown ImageViewInfo, got {other:?}"),
    }
}

fn image_meta_of(v: &Value) -> Option<&ImageMeta> {
    match v {
        Value::Image(img) => Some(&img.meta),
        _ => None,
    }
}

fn soft_dot_action(x: i64, y: i64, rgba: [u8; 4], size: u16) -> serde_json::Value {
    serde_json::to_value(PaintAction::SoftStroke {
        tool: SoftTool::Brush,
        color: Some(PaintColor::Rgba(rgba)),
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
        points: FixedPointList(vec![IPoint {
            x: x * FIXED_SCALE + 128,
            y: y * FIXED_SCALE + 128,
        }]),
    })
    .unwrap()
}

fn mask_dot_action(x: i64, y: i64, size: u8) -> serde_json::Value {
    serde_json::to_value(MaskPaintAction {
        mode: MaskPaintMode::Add,
        value: 255,
        brush: Brush {
            shape: BrushShape::Circle,
            size,
        },
        points: PointList(vec![IPoint { x, y }]),
    })
    .unwrap()
}

fn assert_clean_ml_ledger(lib: &Library) {
    assert_consistent(lib);
    let unref = lib.db().read(unreferenced_asset_count).unwrap();
    assert_eq!(unref, 0, "永続未参照 edit_ml_assets 行は 0 件であること");
}

/// E92-1：`SelectionExpr::FixedMask` の 4 結合モード・`Refine`・`Paint`・`Transform`・`ApplySelectionAdjust`・
/// `UnifiedUndo`/`Redo`・`LoadFromNode` 往復・`BlobPin` 保護とクローズ回収。
#[test]
fn e92_1_fixed_mask_selection_combine_refine_paint_transform_load_and_pin() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgb_png(32, 32, [180, 120, 90], "subject");
    let opened = env.open_img(item_id);
    let session = opened.session.clone();

    // 1. Replace で被写体選択 → FixedMask 活性・タイル配信可能・BlobPin 保護中
    let sel = match ml_select(
        &env.env(),
        &session,
        MlGenerator::Foreground,
        SelectionCombineMode::Replace,
        &full_ivp(),
    )
    .unwrap()
    {
        MlSelectOutcome::Applied(s) => s,
        other => panic!("expected Applied, got {other:?}"),
    };
    assert!(sel.active && !sel.empty);
    assert_eq!(sel.bounds.unwrap().w, 16);
    assert_eq!(sel.bounds.unwrap().h, 16);
    assert_eq!(env.provider.calls(), 1);
    let fg_hash: [u8; 32] = env
        .lib
        .db()
        .read(|c| {
            let v: Vec<u8> = c.query_row(
                "SELECT b.hash FROM edit_ml_assets a JOIN blobs b ON b.id = a.blob_id LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            let mut h = [0u8; 32];
            h.copy_from_slice(&v);
            Ok(h)
        })
        .unwrap();
    assert!(
        env.lib.is_blob_pinned(&fg_hash),
        "選択中の ML マスクは BlobPin 保護される"
    );

    // 2. Add / Subtract / Intersect の 3 結合モードすべて動作
    let sel_add = match ml_select(
        &env.env(),
        &session,
        MlGenerator::Person,
        SelectionCombineMode::Add,
        &full_ivp(),
    )
    .unwrap()
    {
        MlSelectOutcome::Applied(s) => s,
        other => panic!("expected Applied on Add, got {other:?}"),
    };
    assert!(sel_add.bounds.unwrap().w > 16);

    let sel_sub = match ml_select(
        &env.env(),
        &session,
        MlGenerator::Person,
        SelectionCombineMode::Subtract,
        &full_ivp(),
    )
    .unwrap()
    {
        MlSelectOutcome::Applied(s) => s,
        other => panic!("expected Applied on Subtract, got {other:?}"),
    };
    assert!(!sel_sub.empty);

    let sel_inter = match ml_select(
        &env.env(),
        &session,
        MlGenerator::Foreground,
        SelectionCombineMode::Intersect,
        &full_ivp(),
    )
    .unwrap()
    {
        MlSelectOutcome::Applied(s) => s,
        other => panic!("expected Applied on Intersect, got {other:?}"),
    };
    assert!(!sel_inter.empty);

    // 3. Refine・Paint・Transform がそのまま動く
    let refined = selection_op(
        &env.env(),
        &session,
        SelectionOp::Refine {
            morph: 1,
            feather: 1.5,
            invert: false,
            preview: false,
        },
        &full_ivp(),
    )
    .unwrap();
    assert!(matches!(refined, SelectionOpOutcome::Shown(_)));

    let painted = selection_op(
        &env.env(),
        &session,
        SelectionOp::Paint {
            actions: vec![mask_dot_action(4, 4, 4)],
        },
        &full_ivp(),
    )
    .unwrap();
    assert!(matches!(painted, SelectionOpOutcome::Shown(_)));

    let transformed = selection_op(
        &env.env(),
        &session,
        SelectionOp::Transform {
            corners: [[0.05, 0.05], [0.95, 0.05], [0.95, 0.95], [0.05, 0.95]],
            filter: WarpFilter::Bilinear,
            preview: false,
        },
        &full_ivp(),
    )
    .unwrap();
    assert!(matches!(transformed, SelectionOpOutcome::Shown(_)));

    // 4. 新規 Replace の単一 ML 選択を ApplySelectionAdjust で適用 → UnifiedUndo で選択復元 → Redo → LoadFromNode 往復
    let _ = ml_select(
        &env.env(),
        &session,
        MlGenerator::Foreground,
        SelectionCombineMode::Replace,
        &full_ivp(),
    )
    .unwrap();
    let applied = step(
        &env.env(),
        &session,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            at: None,
        }],
        &full_vp(),
    )
    .unwrap();
    assert!(applied.rejected.is_none());
    assert!(!applied.selection.as_ref().unwrap().active);
    let blend_id = *applied.created.last().unwrap();

    // UnifiedUndo で文書取り消し＋選択範囲復元
    let undone = step(&env.env(), &session, vec![Step::UnifiedUndo], &full_vp()).unwrap();
    assert!(undone.selection.as_ref().unwrap().active);
    let redone = step(&env.env(), &session, vec![Step::UnifiedRedo], &full_vp()).unwrap();
    assert!(!redone.selection.as_ref().unwrap().active);

    // LoadFromNode で確定済み FixedMask を選択範囲へ戻せる（reads_image_pixels == false）
    let loaded = selection_op(
        &env.env(),
        &session,
        SelectionOp::LoadFromNode {
            node: blend_id,
            combine: SelectionCombineMode::Replace,
        },
        &full_ivp(),
    )
    .unwrap();
    match loaded {
        SelectionOpOutcome::Shown(s) => {
            assert!(s.active && !s.empty);
            assert_eq!(s.bounds.unwrap().w, 16);
        }
        other => panic!("expected Shown on LoadFromNode, got {other:?}"),
    }

    // 閉じて下書きを破棄するとピンが外れ未参照 ML 素材 0 件になる
    close(&env.engine, &session);
    drafts::discard_in(&env.lib, item_id).unwrap();
    assert!(!env.lib.is_blob_pinned(&fg_hash));
    assert_clean_ml_ledger(&env.lib);
}

/// E92-2：背景への 1 操作非破壊「背景を削除」（平坦 8bit・既存単独操作あり・背景プリアンブル＋上層あり・
/// 16bit `rgba16` 昇格・1 回の Undo・透明下地再実行拒否）。
#[test]
fn e92_2_background_remove_bg_flat_standalone_preamble_8bit_and_16bit_undo() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);

    // A. 平坦 8bit 写真 → 1 操作昇格（image.blank rgba8 + 最下層「背景」LayerKind::Image + ML マスク）・1 回の Undo
    let (id8, _) = env.add_solid_rgb_png(32, 24, [200, 100, 50], "flat8");
    let opened = env.open_img(id8);
    let s = opened.session.clone();
    let res = match ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Background, &full_vp())
        .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied, got {other:?}"),
    };
    let iv = image_view_of(&res);
    let tree = iv.layers.as_ref().unwrap();
    assert!(matches!(tree.root_input, PortRef::Node { .. }));
    assert_eq!(tree.layers.len(), 1);
    assert_eq!(tree.layers[0].kind, LayerKind::Image);
    assert_eq!(tree.layers[0].name.as_deref(), Some("背景"));
    assert_eq!(
        tree.layers[0].ml_mask_generator.as_deref(),
        Some("vision.foreground/1")
    );
    assert!(!tree.layers[0].ml_mask_stale);

    // 外側 (0, 0) は透明、中央 (16, 12) は元画素が保たれる
    let corner = sample(&env.env(), &s, 0, 0, 0).unwrap().unwrap();
    let center = sample(&env.env(), &s, 0, 16, 12).unwrap().unwrap();
    assert_eq!(corner.rgba[3], 0);
    assert_eq!(center.rgba, [200, 100, 50, 255]);

    // 既に透明下地へ昇格済みなので、Background 再指定は理由付き拒否
    let again =
        ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Background, &full_vp()).unwrap();
    assert!(matches!(
        again,
        MlStepOutcome::Failed(p) if p.code == ProblemCode::Invalid
    ));

    // 1 回の Undo で元の平坦 Input(0) 文書へ完全復帰
    let undone = step(&env.env(), &s, vec![Step::Undo], &full_vp()).unwrap();
    let tree_after_undo = image_view_of(&undone).layers.as_ref().unwrap();
    assert_eq!(
        tree_after_undo.root_input,
        PortRef::Input { id: InputId(0) }
    );
    assert!(tree_after_undo.layers.is_empty());
    let corner_undo = sample(&env.env(), &s, 0, 0, 0).unwrap().unwrap();
    assert_eq!(corner_undo.rgba, [200, 100, 50, 255]);
    close(&env.engine, &s);
    drafts::discard_in(&env.lib, id8).unwrap();

    // B. 平坦文書上に単独操作（exposure + crop）がある場合も下流を維持して昇格
    let opened = env.open_img(id8);
    let s = opened.session.clone();
    let _ = step(
        &env.env(),
        &s,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "adjust.exposure".into(),
                    v: 1,
                    params: json!({ "ev": 0.25 }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 1,
                    op: "image.crop".into(),
                    v: 1,
                    params: json!({ "rect": { "x": 0, "y": 0, "w": 24, "h": 20 } }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
        ],
        &full_vp(),
    )
    .unwrap();
    let res = match ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Background, &full_vp())
        .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied with standalone ops, got {other:?}"),
    };
    let iv = image_view_of(&res);
    assert_eq!(iv.full, (24, 20), "下流 crop の寸法を維持");
    assert_eq!(iv.layers.as_ref().unwrap().layers.len(), 3);
    assert_eq!(sample(&env.env(), &s, 0, 0, 0).unwrap().unwrap().rgba[3], 0);
    assert_eq!(
        sample(&env.env(), &s, 0, 16, 12).unwrap().unwrap().rgba[3],
        255
    );
    close(&env.engine, &s);
    drafts::discard_in(&env.lib, id8).unwrap();

    // C. 背景プリアンブル（paint.actions）＋上層 Pixel レイヤーあり文書
    let opened = env.open_img(id8);
    let s = opened.session.clone();
    let _ = step(
        &env.env(),
        &s,
        vec![
            Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("上層".into()),
            },
            Step::Paint {
                target: PaintTarget::Background,
                actions: vec![soft_dot_action(16, 12, [10, 220, 30, 255], 4)],
            },
        ],
        &full_vp(),
    )
    .unwrap();
    let res = match ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Background, &full_vp())
        .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied with preamble+upper layer, got {other:?}"),
    };
    let tree = image_view_of(&res).layers.as_ref().unwrap();
    assert_eq!(tree.layers.len(), 2);
    assert_eq!(tree.layers[0].name.as_deref(), Some("背景"));
    assert_eq!(tree.layers[1].name.as_deref(), Some("上層"));
    assert!(
        tree.layers[0].paint_node.is_some(),
        "背景プリアンブルの描画ノードが背景レイヤーブランチへ引き継がれる"
    );
    close(&env.engine, &s);
    drafts::discard_in(&env.lib, id8).unwrap();

    // D. 16bit 写真 → canvas_blank が rgba16 になり 16bit 精度を維持
    let (id16, _) = env.add_solid_rgb16_png(24, 24, [50_000, 30_000, 10_000], "flat16");
    let opened = env.open_img(id16);
    let s = opened.session.clone();
    let res = match ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Background, &full_vp())
        .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied for 16bit, got {other:?}"),
    };
    assert_eq!(image_view_of(&res).format.as_deref(), Some("rgba16"));
    close(&env.engine, &s);
    drafts::discard_in(&env.lib, id16).unwrap();

    assert_clean_ml_ledger(&env.lib);
}

/// E92-3：Display P3 ライブ表示フォールバック（`ImageViewInfo`・`tile::serve` PNG `iCCP`）・
/// `save.rs` 出力メタ補完（`output_meta_resolved: true`）・`save::verify_version`・`Revert`・
/// M22〜M25 既存版（`output_meta_resolved: false`）の後方互換検証。
#[test]
fn e92_3_display_p3_live_fallback_and_save_verify_revert_meta_and_pre_m26_compat() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_p3_exif_dpi_png(32, 32, "p3-photo");
    let opened = env.open_img(item_id);
    let s = opened.session.clone();

    let res = match ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Background, &full_vp())
        .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied, got {other:?}"),
    };
    let iv = image_view_of(&res);
    assert_eq!(
        iv.color_space,
        DisplayColorSpace::DisplayP3,
        "背景昇格後もライブ表示が Display P3 を維持する"
    );
    assert_eq!(
        *env.provider.last_color_space.lock().unwrap(),
        Some(crate::ml_worker::MlColorSpace::DisplayP3)
    );

    // ライブ PNG タイル配信にも Display P3 の iCCP チャンクが載る
    let png_tile = serve_tile(
        &env.engine,
        &TileRequest {
            session: &s,
            rev: iv.rev,
            level: iv.level,
            frame: 0,
            tx: 0,
            ty: 0,
            format: TileFormat::Png,
        },
    )
    .unwrap();
    let (tile_val, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(&png_tile),
            "png",
            &DecodeOptions::default(),
            &kura_engine::Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let tile_icc = image_meta_of(&tile_val).and_then(|m| m.icc.as_deref());
    assert!(
        tile_icc.is_some_and(|b| icc::is_display_p3(b)),
        "Display P3 ライブ PNG タイルに iCCP が含まれる"
    );

    // 上書き保存（バージョン 1）：output_meta_resolved == true かつ保存ファイルに Display P3 ICC + EXIF + DPI が残る
    let _ = env.save_overwrite(&s);
    let vers = env.lib.db().read(|c| versions::list(c, item_id)).unwrap();
    assert_eq!(vers.len(), 2);
    let v1 = &vers[1];
    let v1_rec: VersionRecord = v1.record().unwrap();
    assert!(
        v1_rec.output_meta_resolved,
        "blank ルートのメタ補完保存で output_meta_resolved == true が記録される"
    );
    let v1_path = env.lib.layout().content_path(&v1.output_hash, &v1.ext);
    let (v1_val, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(std::fs::read(&v1_path).unwrap()),
            "png",
            &DecodeOptions::default(),
            &kura_engine::Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let v1_meta = image_meta_of(&v1_val).unwrap();
    assert!(
        v1_meta
            .icc
            .as_deref()
            .is_some_and(|b| icc::is_display_p3(b))
    );
    assert!(v1_meta.exif.is_some());
    assert!(v1_meta.dpi.is_some());

    // さらにバージョン 2 を保存し、バージョン 1 へ Revert（再構築・ダイジェスト一致・メタ復元を検証）
    let _ = step(
        &env.env(),
        &s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 1,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.4 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
        &full_vp(),
    )
    .unwrap();
    let _ = env.save_overwrite(&s);

    let revert_started = save(&env.env(), &s, SaveMode::Revert { to: 1 }, None).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    let revert_rec = env.jobs.get(revert_started.job).unwrap();
    assert_done(&revert_rec);
    let vers_after = env.lib.db().read(|c| versions::list(c, item_id)).unwrap();
    let v3 = vers_after.last().unwrap();
    assert_eq!(
        v3.output_hash, v1.output_hash,
        "バージョン 1 への Revert が Display P3/EXIF/DPI 込みで 1 バイト一致する"
    );
    assert!(v3.record().unwrap().output_meta_resolved);
    close(&env.engine, &s);

    // M22〜M25 後方互換（output_meta_resolved == false）：
    // blank ルートでも output_meta_resolved == false の旧バージョンレコードはメタ補完せず元バイト通り照合一致する
    let (legacy_item, _) = env.add_p3_exif_dpi_png_rgb(32, 32, [210, 60, 40], "legacy-p3");
    let opened_l = env.open_img(legacy_item);
    let sl = opened_l.session.clone();
    let _ =
        ml_remove_background(&env.env(), &sl, MlRemoveBgTarget::Background, &full_vp()).unwrap();
    let _ = env.save_overwrite(&sl);
    let _ = step(
        &env.env(),
        &sl,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 1,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": -0.3 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
        &full_vp(),
    )
    .unwrap();
    let _ = env.save_overwrite(&sl);
    close(&env.engine, &sl);

    let legacy_v1 = env
        .lib
        .db()
        .read(|c| Ok(versions::list(c, legacy_item)?[1].clone()))
        .unwrap();
    let old_file_bytes = {
        let raw_val = render_saved_version_raw(&env, &legacy_v1);
        CodecSet::pinned()
            .encode_bytes(&raw_val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0
    };
    let old_hash = *blake3::hash(&old_file_bytes).as_bytes();
    assert_ne!(
        old_hash, legacy_v1.output_hash,
        "メタ補完ありと無しで PNG バイト列は実際に異なる"
    );
    let mut legacy_rec = legacy_v1.record().unwrap();
    legacy_rec.output_meta_resolved = false;

    let legacy_path = env.lib.layout().content_path(&old_hash, "png");
    std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    std::fs::write(&legacy_path, &old_file_bytes).unwrap();
    let legacy_json = serde_json::to_string(&legacy_rec).unwrap();
    let old_len = old_file_bytes.len() as u64;
    let legacy_v1_id = legacy_v1.id;
    let orig_v1_hash = legacy_v1.output_hash;
    let released_orig = env
        .lib
        .db()
        .write(move |tx| {
            let new_blob_id = ledger::register(tx, &old_hash, "png", old_len, 1_000)?;
            tx.execute(
                "UPDATE item_versions
                    SET output_hash = ?1, file_blob_id = ?2, record = ?3, size_bytes = ?4
                  WHERE id = ?5",
                rusqlite::params![
                    &old_hash[..],
                    new_blob_id,
                    &legacy_json,
                    old_len as i64,
                    legacy_v1_id
                ],
            )?;
            ledger::release(tx, &[orig_v1_hash])
        })
        .unwrap();
    for b in released_orig {
        let _ = std::fs::remove_file(env.lib.layout().content_path(&b.hash, &b.ext));
    }
    // GC を 8 日後で走らせ、旧バージョン（output_meta_resolved = false）が Mismatch(Kept) にならず Match → Released になることを検証
    env.clock_offset_ms.store(8 * 86_400_000, Ordering::SeqCst);
    let gc_job = env.jobs.enqueue(JobKind::Gc, "{}".into()).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(gc_job).unwrap());
    env.clock_offset_ms.store(0, Ordering::SeqCst);
    let legacy_vers = env
        .lib
        .db()
        .read(|c| versions::list(c, legacy_item))
        .unwrap();
    assert_eq!(
        legacy_vers[1].file_state,
        versions::FileState::Released,
        "output_meta_resolved == false の M22〜M25 互換版は verify_version で Match し Released になる"
    );
    assert_clean_ml_ledger(&env.lib);
}

fn render_saved_version_raw(env: &M26Env, v: &versions::Version) -> Value {
    let inputs_rows = env.lib.db().read(|c| versions::inputs(c, v.id)).unwrap();
    let engine = kura_engine::Engine::new().unwrap();
    let doc_id = v.doc_id.unwrap();
    let graph = env
        .lib
        .db()
        .read(|c| store::load_doc(c, &engine, doc_id))
        .unwrap();
    let orig_hash = env
        .lib
        .db()
        .read(|c| Ok(versions::list(c, v.item_id)?[0].output_hash))
        .unwrap();
    let mut shapes = BTreeMap::new();
    let mut values = BTreeMap::new();
    for slot in &graph.inputs {
        let hash = match slot.role {
            InputRole::Primary => orig_hash,
            InputRole::Fixed { hash } => hash.0,
            InputRole::Selection => continue,
        };
        let ext = inputs_rows
            .iter()
            .find(|r| r.source_hash == hash)
            .and_then(|r| {
                env.lib
                    .db()
                    .read(|c| ledger::ext_of(c, &r.source_hash))
                    .ok()
                    .flatten()
            })
            .unwrap_or_else(|| "png".into());
        let p = env.lib.layout().content_path(&hash, &ext);
        let bytes = std::fs::read(&p).unwrap();
        let (val, _) = CodecSet::pinned()
            .decode(
                &mut Cursor::new(&bytes),
                "png",
                &slot.decode,
                engine.limits(),
                &NoMonitor,
            )
            .unwrap();
        shapes.insert(slot.id, val.shape());
        values.insert(
            slot.id,
            kura_engine::render::InputValue {
                value: val,
                source: kura_engine::Digest(hash),
            },
        );
    }
    let plan = engine.compile(&graph, &shapes).unwrap();
    let out = engine.render(&plan, &values, &NoMonitor).unwrap();
    out.outputs[0].value.clone()
}

/// E92-4：配置済み `Image`（オフセット＋`effects_pad` 補償）・`IsolatedGroup` 内 `Image`・`IsolatedGroup` 本体・
/// 完全画面外 `Empty`・全画面選択との 100% キャッシュ共有・既存マスク 1 操作置換＆1 回の Undo。
#[test]
fn e92_4_placed_layers_body_offset_effects_pad_group_out_of_bounds_cache_share_and_replace() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (bg_id, _) = env.add_solid_rgb_png(64, 64, [20, 20, 20], "bg64");
    let (sprite_id, _) = env.add_solid_rgba_png(20, 20, [220, 40, 40, 255], "sprite20");
    let opened = env.open_img(bg_id);
    let s = opened.session.clone();

    // 1. 全画面背景で ml_select → ml_remove_background(Background) の 100% キャッシュ共有
    let _ = ml_select(
        &env.env(),
        &s,
        MlGenerator::Foreground,
        SelectionCombineMode::Replace,
        &full_ivp(),
    )
    .unwrap();
    assert_eq!(env.provider.calls(), 1);
    let _ = ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Background, &full_vp()).unwrap();
    assert_eq!(
        env.provider.calls(),
        1,
        "全画面背景と選択範囲で params_json=\"{{}}\" キャッシュが 100% 共有される"
    );

    // 2. 配置済み Image レイヤー（offset=(10, 8)）＋ドロップシャドウ（非対称 effects_pad）へ背景削除
    let added = step(
        &env.env(),
        &s,
        vec![Step::AddImageLayer {
            item_id: sprite_id,
            target: ChainTarget::Root,
            at: None,
            name: Some("配置画像".into()),
            offset: Some(IPoint { x: 10, y: 8 }),
        }],
        &full_vp(),
    )
    .unwrap();
    let img_layer = added.created[0];
    let _ = step(
        &env.env(),
        &s,
        vec![Step::SetLayerEffects {
            layer: img_layer,
            params: serde_json::to_value(LayerEffectsParams {
                drop_shadow: Some(DropShadowEffect {
                    enabled: true,
                    color: [0, 0, 0, 200],
                    opacity: 255,
                    offset_x: 6,
                    offset_y: 4,
                    blur: 4,
                    spread: 0,
                }),
                ..LayerEffectsParams::default()
            })
            .unwrap(),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap();
    let before_calls = env.provider.calls();
    let placed_res = match ml_remove_background(
        &env.env(),
        &s,
        MlRemoveBgTarget::Layer(img_layer),
        &full_vp(),
    )
    .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied on placed image with effects, got {other:?}"),
    };
    assert_eq!(env.provider.calls(), before_calls + 1);
    let placed_summary = image_view_of(&placed_res)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == img_layer)
        .unwrap();
    assert_eq!(
        placed_summary.ml_mask_generator.as_deref(),
        Some("vision.foreground/1")
    );
    assert!(!placed_summary.ml_mask_stale);
    // sprite (20×20) の body_offset=(10, 8) の中央 (10+10, 8+10)=(20, 18) は赤画素残り、
    // sprite の左上角 (10, 8) はマスク外なので赤が見えない（effects_pad ズレ 0）
    let inside = sample(&env.env(), &s, 0, 20, 18).unwrap().unwrap();
    let corner = sample(&env.env(), &s, 0, 10, 8).unwrap().unwrap();
    assert_eq!(inside.rgba[0], 220);
    assert_ne!(corner.rgba[0], 220);

    // 3. 既存マスク付きレイヤーへの 1 操作置換＆1 回の Undo 復帰
    let px_res = step(
        &env.env(),
        &s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("画素".into()),
        }],
        &full_vp(),
    )
    .unwrap();
    let px_layer = px_res.created[0];
    let _ = step(
        &env.env(),
        &s,
        vec![Step::AddLayerMask {
            layer: px_layer,
            init: LayerMaskInit::RevealAll,
        }],
        &full_vp(),
    )
    .unwrap();
    let old_mask_node = image_view_of(&view(&env.env(), &s, &full_vp()).unwrap())
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == px_layer)
        .unwrap()
        .mask_node;
    let rep_res = match ml_remove_background(
        &env.env(),
        &s,
        MlRemoveBgTarget::Layer(px_layer),
        &full_vp(),
    )
    .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied replacing existing mask, got {other:?}"),
    };
    let rep_summary = image_view_of(&rep_res)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == px_layer)
        .unwrap();
    assert_eq!(
        rep_summary.ml_mask_generator.as_deref(),
        Some("vision.foreground/1")
    );
    let undo_rep = step(&env.env(), &s, vec![Step::Undo], &full_vp()).unwrap();
    let restored = image_view_of(&undo_rep)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == px_layer)
        .unwrap();
    assert_eq!(restored.mask_node, old_mask_node);
    assert!(restored.ml_mask_generator.is_none());

    // 4. 分離グループ本体および分離グループ内の子 Image レイヤー
    let grp_res = step(
        &env.env(),
        &s,
        vec![Step::AddGroupLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("分離G".into()),
            pass_through: false,
        }],
        &full_vp(),
    )
    .unwrap();
    let grp_id = grp_res.created[0];
    let child_res = step(
        &env.env(),
        &s,
        vec![Step::AddImageLayer {
            item_id: sprite_id,
            target: ChainTarget::Group(grp_id),
            at: None,
            name: Some("G子".into()),
            offset: Some(IPoint { x: 4, y: 4 }),
        }],
        &full_vp(),
    )
    .unwrap();
    let child_id = child_res.created[0];
    assert!(matches!(
        ml_remove_background(
            &env.env(),
            &s,
            MlRemoveBgTarget::Layer(child_id),
            &full_vp()
        )
        .unwrap(),
        MlStepOutcome::Applied(_)
    ));
    assert!(matches!(
        ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Layer(grp_id), &full_vp()).unwrap(),
        MlStepOutcome::Applied(_)
    ));

    // 5. キャンバス完全範囲外の配置レイヤー → ワーカー起動 0 回で Empty
    let oob_res = step(
        &env.env(),
        &s,
        vec![Step::AddImageLayer {
            item_id: sprite_id,
            target: ChainTarget::Root,
            at: None,
            name: Some("画面外".into()),
            offset: Some(IPoint { x: 200, y: 200 }),
        }],
        &full_vp(),
    )
    .unwrap();
    let oob_id = oob_res.created[0];
    let calls_before_oob = env.provider.calls();
    let oob_out =
        ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Layer(oob_id), &full_vp()).unwrap();
    assert!(matches!(oob_out, MlStepOutcome::Empty { .. }));
    assert_eq!(
        env.provider.calls(),
        calls_before_oob,
        "完全非交差時はワーカーを起動しない"
    );

    close(&env.engine, &s);
    drafts::discard_in(&env.lib, bg_id).unwrap();
    assert_clean_ml_ledger(&env.lib);
}

/// E92-5：拒否対象すべて（調整・通過グループ・文字・図形・SelectionTransform・直接ロック・
/// 祖先グループロック `is_effectively_locked`・複数フレームアニメ・音声）。
#[test]
fn e92_5_refusals_adjustment_passthrough_text_shape_seltransform_locked_ancestor_animated_audio() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (bg_id, _) = env.add_solid_rgb_png(32, 32, [100, 150, 200], "bg");
    let (font_id, _) = env.add_blob_item(
        &preset_bytes(FontPreset::Standard),
        "ttf",
        MediaKind::Font,
        "latin",
    );
    let opened = env.open_img(bg_id);
    let s = opened.session.clone();

    let adj = step(
        &env.env(),
        &s,
        vec![Step::AddAdjustmentLayer {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.2 }),
            target: ChainTarget::Root,
            at: None,
            name: Some("調整".into()),
            attach_selection: false,
        }],
        &full_vp(),
    )
    .unwrap()
    .created[0];

    let pt = step(
        &env.env(),
        &s,
        vec![Step::AddGroupLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("通過G".into()),
            pass_through: true,
        }],
        &full_vp(),
    )
    .unwrap()
    .created[0];

    let txt = step(
        &env.env(),
        &s,
        vec![Step::AddTextLayer {
            font_item_id: font_id,
            fallback_font_item_ids: Vec::new(),
            params: serde_json::to_value(TextRenderParams {
                text: "A".into(),
                font_size: 16.0,
                ..TextRenderParams::default()
            })
            .unwrap(),
            anchor: IPoint { x: 0, y: 0 },
            target: ChainTarget::Root,
            at: None,
            name: Some("文字".into()),
        }],
        &full_vp(),
    )
    .unwrap()
    .created[0];

    let shp = step(
        &env.env(),
        &s,
        vec![Step::AddShapeLayer {
            params: serde_json::to_value(ShapeRenderParams {
                shape: VectorShapeKind::Rect {
                    width: 10.0,
                    height: 10.0,
                },
                ..ShapeRenderParams::default()
            })
            .unwrap(),
            anchor: IPoint { x: 0, y: 0 },
            target: ChainTarget::Root,
            at: None,
            name: Some("図形".into()),
        }],
        &full_vp(),
    )
    .unwrap()
    .created[0];

    let locked_px = step(
        &env.env(),
        &s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("直接ロック".into()),
        }],
        &full_vp(),
    )
    .unwrap()
    .created[0];
    let _ = step(
        &env.env(),
        &s,
        vec![Step::SetLayerMeta {
            layer: locked_px,
            name: None,
            locked: Some(true),
        }],
        &full_vp(),
    )
    .unwrap();

    let locked_grp = step(
        &env.env(),
        &s,
        vec![Step::AddGroupLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("ロック親G".into()),
            pass_through: false,
        }],
        &full_vp(),
    )
    .unwrap()
    .created[0];
    let child_in_locked = step(
        &env.env(),
        &s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Group(locked_grp),
            at: None,
            name: Some("子".into()),
        }],
        &full_vp(),
    )
    .unwrap()
    .created[0];
    let _ = step(
        &env.env(),
        &s,
        vec![Step::SetLayerMeta {
            layer: locked_grp,
            name: None,
            locked: Some(true),
        }],
        &full_vp(),
    )
    .unwrap();

    // SelectionTransform レイヤーを生成
    let _ = selection_op(
        &env.env(),
        &s,
        SelectionOp::Shape {
            kind: ShapeKind::Rect,
            rect: FixedRect {
                x: 4 * 256,
                y: 4 * 256,
                w: 8 * 256,
                h: 8 * 256,
            },
            path: Vec::new(),
            fill_rule: FillRule::Nonzero,
            antialias: false,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
        &full_ivp(),
    )
    .unwrap();
    let sel_tf = step(
        &env.env(),
        &s,
        vec![Step::TransformSelectedPixels {
            target: PaintTarget::Background,
            corners: [[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]],
            filter: WarpFilter::Bilinear,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap()
    .created[0];

    for refused in [adj, pt, txt, shp, locked_px, child_in_locked, sel_tf] {
        let out =
            ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Layer(refused), &full_vp())
                .unwrap();
        assert!(
            matches!(out, MlStepOutcome::Failed(ref p) if p.code == ProblemCode::Invalid),
            "対象 {refused:?} は Invalid 拒否されること: {out:?}"
        );
    }
    assert_eq!(
        env.provider.calls(),
        0,
        "拒否対象はワーカーを一切起動しない"
    );
    close(&env.engine, &s);
    drafts::discard_in(&env.lib, bg_id).unwrap();

    // 複数フレーム画像（GIF 2 コマ）→ ml_select・ml_remove_background とも拒否
    let f1 = Raster::from_rows(8, 8, PixelFormat::Rgba8, None, &vec![255u8; 8 * 8 * 4]).unwrap();
    let f2 = Raster::from_rows(8, 8, PixelFormat::Rgba8, None, &vec![128u8; 8 * 8 * 4]).unwrap();
    let anim = Value::Frames(Arc::new(
        Frames::new(
            vec![
                Frame {
                    px: f1,
                    offset: IPoint { x: 0, y: 0 },
                    duration_ms: 100,
                },
                Frame {
                    px: f2,
                    offset: IPoint { x: 0, y: 0 },
                    duration_ms: 100,
                },
            ],
            kura_engine::geom::Size { w: 8, h: 8 },
            ImageMeta::default(),
            0,
        )
        .unwrap(),
    ));
    let gif_bytes = CodecSet::pinned()
        .encode_bytes(&anim, "gif", &json!({}), &NoMonitor)
        .unwrap()
        .0;
    let (gif_id, _) = env.add_blob_item(&gif_bytes, "gif", MediaKind::Image, "anim");
    let opened_gif = env.open_img(gif_id);
    assert!(matches!(
        ml_select(
            &env.env(),
            &opened_gif.session,
            MlGenerator::Foreground,
            SelectionCombineMode::Replace,
            &full_ivp()
        )
        .unwrap(),
        MlSelectOutcome::Failed(p) if p.code == ProblemCode::Invalid
    ));
    assert!(matches!(
        ml_remove_background(
            &env.env(),
            &opened_gif.session,
            MlRemoveBgTarget::Background,
            &full_vp()
        )
        .unwrap(),
        MlStepOutcome::Failed(p) if p.code == ProblemCode::Invalid
    ));
    close(&env.engine, &opened_gif.session);

    // 音声エディタ（WAV）→ ml_select・ml_remove_background とも拒否
    let audio_val = kura_engine::testgen::InputGen::Sine {
        rate: 48_000,
        channels: 1,
        frames: 1024,
        freq: 440,
        loop_range: None,
    }
    .generate()
    .unwrap();
    let wav_bytes = CodecSet::pinned()
        .encode_bytes(&audio_val, "wav", &json!({}), &NoMonitor)
        .unwrap()
        .0;
    let (wav_id, _) = env.add_blob_item(&wav_bytes, "wav", MediaKind::Audio, "snd");
    let opened_wav = open(
        &env.env(),
        &OpenRequest {
            item_id: wav_id,
            viewport: Viewport::Audio(AudioViewport::idle()),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    assert!(matches!(
        ml_select(
            &env.env(),
            &opened_wav.session,
            MlGenerator::Foreground,
            SelectionCombineMode::Replace,
            &full_ivp()
        )
        .unwrap(),
        MlSelectOutcome::Failed(p) if p.code == ProblemCode::Invalid
    ));
    assert!(matches!(
        ml_remove_background(
            &env.env(),
            &opened_wav.session,
            MlRemoveBgTarget::Background,
            &full_vp()
        )
        .unwrap(),
        MlStepOutcome::Failed(p) if p.code == ProblemCode::Invalid
    ));
    close(&env.engine, &opened_wav.session);
    assert_eq!(env.provider.calls(), 0);
    assert_clean_ml_ledger(&env.lib);
}

/// E92-6：セッションロック外でのワーカー実行（待機中に `sample`/`view` 可能）・同時実行 `Busy`・
/// `Superseded`（選択変化／文書変化）・`Canceled`（`cancel_ml`）・`Empty` すべてで DB／blobs 0 書き込み。
#[test]
fn e92_6_lock_free_worker_superseded_canceled_empty_zero_writes() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgb_png(32, 32, [80, 120, 200], "race");
    let opened = env.open_img(item_id);
    let s = opened.session.clone();

    // 1. 待機中に State ロックが解放されている確認 + 重複呼び出し Busy + 選択変更による Superseded（DB 0 件）
    let (entered_rx, release_tx) = env.provider.set_barrier();
    let s_bg = s.clone();
    let lib_bg = env.lib.clone();
    let jobs_bg = env.jobs.clone();
    let eng_bg = env.engine.clone();
    let handle = std::thread::spawn(move || {
        let e = EditorEnv {
            library: &lib_bg,
            jobs: &jobs_bg,
            engine: &eng_bg,
        };
        ml_select(
            &e,
            &s_bg,
            MlGenerator::Foreground,
            SelectionCombineMode::Replace,
            &full_ivp(),
        )
    });
    entered_rx.recv_timeout(WAIT).unwrap();

    // ワーカー待機中に sample（State ロック取得）がブロックされず即返る
    assert!(sample(&env.env(), &s, 0, 4, 4).unwrap().is_some());
    // 2 本目の ML 要求は即 Busy
    assert!(matches!(
        ml_select(
            &env.env(),
            &s,
            MlGenerator::Person,
            SelectionCombineMode::Replace,
            &full_ivp()
        )
        .unwrap(),
        MlSelectOutcome::Failed(p) if p.code == ProblemCode::Busy
    ));
    // 待機中に選択範囲を変更 → 戻ってきた結果は Superseded で未登録破棄
    let _ = selection_op(&env.env(), &s, SelectionOp::SelectAll, &full_ivp()).unwrap();
    let _ = release_tx.send(());
    let out1 = handle.join().unwrap().unwrap();
    assert!(matches!(out1, MlSelectOutcome::Superseded));
    assert_eq!(
        env.lib
            .db()
            .read(|c| Ok(c.query_row::<i64, _, _>(
                "SELECT count(*) FROM edit_ml_assets",
                [],
                |r| r.get(0)
            )?))
            .unwrap(),
        0,
        "Superseded 時は edit_ml_assets へ 1 行も書かない"
    );

    // 2. ml_remove_background 待機中の文書変更 → Superseded（DB 0 件）
    let (entered_rx, release_tx) = env.provider.set_barrier();
    let s_bg = s.clone();
    let lib_bg = env.lib.clone();
    let jobs_bg = env.jobs.clone();
    let eng_bg = env.engine.clone();
    let handle = std::thread::spawn(move || {
        let e = EditorEnv {
            library: &lib_bg,
            jobs: &jobs_bg,
            engine: &eng_bg,
        };
        ml_remove_background(&e, &s_bg, MlRemoveBgTarget::Background, &full_vp())
    });
    entered_rx.recv_timeout(WAIT).unwrap();
    let _ = step(
        &env.env(),
        &s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("割り込み".into()),
        }],
        &full_vp(),
    )
    .unwrap();
    let _ = release_tx.send(());
    let out2 = handle.join().unwrap().unwrap();
    assert!(matches!(out2, MlStepOutcome::Superseded));
    assert_eq!(
        env.lib
            .db()
            .read(|c| Ok(c.query_row::<i64, _, _>(
                "SELECT count(*) FROM edit_ml_assets",
                [],
                |r| r.get(0)
            )?))
            .unwrap(),
        0
    );

    // 3. cancel_ml による即時中止 → Canceled（DB 0 件）
    let (entered_rx, _release_tx) = env.provider.set_barrier();
    let s_bg = s.clone();
    let lib_bg = env.lib.clone();
    let jobs_bg = env.jobs.clone();
    let eng_bg = env.engine.clone();
    let handle = std::thread::spawn(move || {
        let e = EditorEnv {
            library: &lib_bg,
            jobs: &jobs_bg,
            engine: &eng_bg,
        };
        ml_select(
            &e,
            &s_bg,
            MlGenerator::Person,
            SelectionCombineMode::Replace,
            &full_ivp(),
        )
    });
    entered_rx.recv_timeout(WAIT).unwrap();
    assert!(cancel_ml(&env.env(), &s));
    let out3 = handle.join().unwrap().unwrap();
    assert!(matches!(out3, MlSelectOutcome::Canceled));
    assert!(env.provider.saw_cancel.load(Ordering::SeqCst));
    assert!(!cancel_ml(&env.env(), &s));
    env.provider.clear_barrier();

    // 4. Empty（未検出）→ 日本語案内、DB 0 件
    env.provider.set_mode(FakeMode::AlwaysEmpty);
    let empty_fg = ml_select(
        &env.env(),
        &s,
        MlGenerator::Foreground,
        SelectionCombineMode::Replace,
        &full_ivp(),
    )
    .unwrap();
    assert!(matches!(
        empty_fg,
        MlSelectOutcome::Empty { ref message } if message.contains("被写体")
    ));
    let empty_person = ml_select(
        &env.env(),
        &s,
        MlGenerator::Person,
        SelectionCombineMode::Replace,
        &full_ivp(),
    )
    .unwrap();
    assert!(matches!(
        empty_person,
        MlSelectOutcome::Empty { ref message } if message.contains("人物")
    ));
    assert_eq!(
        env.lib
            .db()
            .read(|c| Ok(c.query_row::<i64, _, _>(
                "SELECT count(*) FROM edit_ml_assets",
                [],
                |r| r.get(0)
            )?))
            .unwrap(),
        0
    );

    close(&env.engine, &s);
    drafts::discard_in(&env.lib, item_id).unwrap();
    assert_clean_ml_ledger(&env.lib);
}

/// E92-7：狭予算（`TooLarge`）および他ジョブ占有（`Busy`）時にワーカーを起動せず安全拒否し、予算漏れ 0。
#[test]
fn e92_7_memory_budget_too_large_and_busy() {
    // A. TooLarge：Gray8 512×512（開く見積もり 512 KiB < 1 MiB、ML ピーク 512*512*5 = 1.25 MiB > 1 MiB）
    let env_small = M26Env::with_budget(FakeMode::DistinctByGenerator, Some(1024 * 1024));
    let (id, _) = env_small.add_solid_gray8_png(512, 512, 120, "budget-tl");
    let opened = env_small.open_img(id);
    let s = opened.session.clone();
    let out_tl = ml_select(
        &env_small.env(),
        &s,
        MlGenerator::Foreground,
        SelectionCombineMode::Replace,
        &full_ivp(),
    )
    .unwrap();
    assert!(
        matches!(out_tl, MlSelectOutcome::Failed(ref p) if p.code == ProblemCode::TooLarge),
        "総予算超過は TooLarge: {out_tl:?}"
    );
    assert_eq!(env_small.provider.calls(), 0);
    close(&env_small.engine, &s);
    assert_eq!(
        env_small.engine.runtime().unwrap().budget().used().unwrap(),
        0
    );

    // B. Busy：全体 2 MiB・Gray8 512×512（ピーク 1.25 MiB < 2 MiB）で他者が 900 KiB 占有 → キャッシュ解放後も Busy・ワーカー起動 0 回
    let env_busy = M26Env::with_budget(FakeMode::DistinctByGenerator, Some(2 << 20));
    let (id2, _) = env_busy.add_solid_gray8_png(512, 512, 120, "budget-busy");
    let opened2 = env_busy.open_img(id2);
    let s2 = opened2.session.clone();
    let budget = env_busy.engine.runtime().unwrap().budget().clone();
    let usage = budget.usage().unwrap();
    let free = budget
        .total()
        .saturating_sub(usage.interactive + usage.bulk);
    // エディタキャッシュを実使用 256 KiB まで縮めても残りが ML ピーク (1.25 MiB) に届かない量を占有する
    let hog_bytes = free.min(900 << 10);
    let hog = budget
        .try_acquire(hog_bytes, Class::Interactive)
        .unwrap()
        .unwrap();
    let out_busy = ml_remove_background(
        &env_busy.env(),
        &s2,
        MlRemoveBgTarget::Background,
        &full_vp(),
    )
    .unwrap();
    assert!(
        matches!(out_busy, MlStepOutcome::Failed(ref p) if p.code == ProblemCode::Busy),
        "空き不足は Busy: {out_busy:?}"
    );
    assert_eq!(env_busy.provider.calls(), 0);
    drop(hog);
    close(&env_busy.engine, &s2);
    assert_eq!(budget.used().unwrap(), 0);
    assert_clean_ml_ledger(&env_busy.lib);
}

/// E92-8：O(1) `ml_mask_stale`（多文書キャッシュヒット非偽陽性・再オープン維持・マスク調整は stale 化せず・
/// 上流変更で stale 化＆自動再推論ゼロ・`ml_regenerate_mask` 下流 `mask.paint`+`mask.refine` 保持＆1 回の Undo・
/// 同一 `blob_id` 異 `generator` 解決・複合マスクチェーンの単一 ML 根外拒否）。
#[test]
fn e92_8_o1_staleness_multi_doc_reopen_same_blob_diff_generator_complex_chain_and_regenerate() {
    let env = M26Env::new(FakeMode::ReactiveToFirstPixel);
    let (id_a, _) = env.add_solid_rgb_png(32, 32, [40, 80, 120], "doc-a");
    let (id_b, _) = env.add_solid_rgb_png(32, 32, [10, 15, 20], "doc-b");

    // 1. doc-a で背景削除 → fresh（別名保存で id_a 元画像を残しつつ下書きでも永続化）
    let oa = env.open_img(id_a);
    let sa = oa.session.clone();
    let res_a =
        match ml_remove_background(&env.env(), &sa, MlRemoveBgTarget::Background, &full_vp())
            .unwrap()
        {
            MlStepOutcome::Applied(r) => r,
            other => panic!("expected Applied, got {other:?}"),
        };
    let bg_layer_a = image_view_of(&res_a).layers.as_ref().unwrap().layers[0].id;
    assert_eq!(env.provider.calls(), 1);
    close(&env.engine, &sa);

    // 2. doc-b（別文書）へ id_a と同じ画素の画像を画像レイヤー配置して背景削除 → 異 input_key でキャッシュヒット（calls == 1）＆ fresh
    let ob = env.open_img(id_b);
    let sb = ob.session.clone();
    let placed_on_b = step(
        &env.env(),
        &sb,
        vec![Step::AddImageLayer {
            item_id: id_a,
            target: ChainTarget::Root,
            at: None,
            name: Some("複製配置".into()),
            offset: Some(IPoint { x: 0, y: 0 }),
        }],
        &full_vp(),
    )
    .unwrap()
    .created[0];
    let res_b = match ml_remove_background(
        &env.env(),
        &sb,
        MlRemoveBgTarget::Layer(placed_on_b),
        &full_vp(),
    )
    .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied, got {other:?}"),
    };
    assert_eq!(
        env.provider.calls(),
        1,
        "別文書でも同一 input_digest でキャッシュヒット"
    );
    assert!(
        !image_view_of(&res_b)
            .layers
            .as_ref()
            .unwrap()
            .layers
            .iter()
            .find(|l| l.id == placed_on_b)
            .unwrap()
            .ml_mask_stale
    );
    let _ = env.save_overwrite(&sb);
    close(&env.engine, &sb);

    // 3. doc-a を下書きから再オープンして保存→再オープン → 両方の input_key が edit_ml_asset_keys にあり非偽陽性 fresh のまま
    let oa_draft = open(
        &env.env(),
        &OpenRequest {
            item_id: id_a,
            viewport: full_vp(),
            from_draft: true,
            flatten_layers: false,
        },
    )
    .unwrap();
    let _ = env.save_overwrite(&oa_draft.session);
    close(&env.engine, &oa_draft.session);

    let oa2 = env.open_img(id_a);
    let sa2 = oa2.session.clone();
    let l0 = &image_view_of(&oa2.outcome).layers.as_ref().unwrap().layers[0];
    assert_eq!(l0.id, bg_layer_a);
    assert_eq!(l0.ml_mask_generator.as_deref(), Some("vision.foreground/1"));
    assert!(
        !l0.ml_mask_stale,
        "多文書キャッシュヒット＆再オープン後も fresh を維持"
    );

    // 4. マスクへの mask.refine 編集＋mask.paint 追記では stale にならない
    let refine_id = l0.mask_node.unwrap();
    let _ = step(
        &env.env(),
        &sa2,
        vec![
            Step::Commit {
                edit: Edit::SetParams {
                    node: refine_id,
                    params: json!({ "morph": 2, "feather": 3.0, "invert": false }),
                },
                mode: CommitMode::Step,
            },
            Step::PaintNodeMask {
                node: bg_layer_a,
                actions: vec![mask_dot_action(2, 2, 2)],
            },
        ],
        &full_vp(),
    )
    .unwrap();
    let after_mask_edit = view(&env.env(), &sa2, &full_vp()).unwrap();
    let l_mask = &image_view_of(&after_mask_edit)
        .layers
        .as_ref()
        .unwrap()
        .layers[0];
    assert!(
        !l_mask.ml_mask_stale,
        "マスクの整え・ブラシ加筆では stale 化しない"
    );
    let mask_tail_before = l_mask.mask_node.unwrap();

    // 5. 上流の「背景」ブランチへ描画して先頭画素の R を 220 へ変更 → stale == true・自動再推論 0 回
    let calls_before_upstream = env.provider.calls();
    let after_paint = step(
        &env.env(),
        &sa2,
        vec![Step::Paint {
            target: PaintTarget::Layer(bg_layer_a),
            actions: vec![soft_dot_action(0, 0, [220, 220, 220, 255], 16)],
        }],
        &full_vp(),
    )
    .unwrap();
    assert_eq!(
        env.provider.calls(),
        calls_before_upstream,
        "上流変更で自動再推論しない"
    );
    let l_stale = &image_view_of(&after_paint).layers.as_ref().unwrap().layers[0];
    assert_eq!(
        l_stale.ml_mask_generator.as_deref(),
        Some("vision.foreground/1")
    );
    assert!(
        l_stale.ml_mask_stale,
        "上流変更で O(1) ml_mask_stale == true になる"
    );

    // 6. 明示 ml_regenerate_mask → 下流 mask.paint + mask.refine を保ったままルート Fixed のみ 1 操作で差し替え
    let regen = match ml_regenerate_mask(&env.env(), &sa2, bg_layer_a, &full_vp()).unwrap() {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied on regenerate, got {other:?}"),
    };
    assert_eq!(env.provider.calls(), calls_before_upstream + 1);
    let l_fresh = &image_view_of(&regen).layers.as_ref().unwrap().layers[0];
    assert!(!l_fresh.ml_mask_stale, "作り直し後は fresh に戻る");
    assert_eq!(
        l_fresh.mask_node.unwrap(),
        mask_tail_before,
        "下流 mask.refine ノード ID がそのまま保持される"
    );
    // 1 回の Undo で旧マスク＆stale == true に完全復帰
    let undone_regen = step(&env.env(), &sa2, vec![Step::Undo], &full_vp()).unwrap();
    assert!(image_view_of(&undone_regen).layers.as_ref().unwrap().layers[0].ml_mask_stale);

    // 7. 複合マスクチェーン（image.transform をマスクへ追加）→ 単一 ML 根外になり ml_mask_generator = None / 作り直し拒否
    let after_tf_mask = step(
        &env.env(),
        &sa2,
        vec![Step::TransformNodeMask {
            node: bg_layer_a,
            corners: [[0.1, 0.0], [1.0, 0.0], [1.0, 1.0], [0.1, 1.0]],
            filter: WarpFilter::Bilinear,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap();
    let l_complex = &image_view_of(&after_tf_mask)
        .layers
        .as_ref()
        .unwrap()
        .layers[0];
    assert!(l_complex.ml_mask_generator.is_none());
    assert!(!l_complex.ml_mask_stale);
    let refuse_complex = ml_regenerate_mask(&env.env(), &sa2, bg_layer_a, &full_vp()).unwrap();
    assert!(matches!(
        refuse_complex,
        MlStepOutcome::Failed(p) if p.code == ProblemCode::Invalid
    ));
    close(&env.engine, &sa2);
    drafts::discard_in(&env.lib, id_a).unwrap();

    // 8. 同一 blob_id・異なる generator の決定的解決（セッション記憶優先 → 再オープン後 created_at/id DESC）
    let env_same = M26Env::new(FakeMode::IdenticalAcrossGenerators);
    let (id_same, _) = env_same.add_solid_rgb_png(32, 32, [90, 90, 90], "same-blob");
    let os = env_same.open_img(id_same);
    let ss = os.session.clone();
    let _ = ml_select(
        &env_same.env(),
        &ss,
        MlGenerator::Foreground,
        SelectionCombineMode::Replace,
        &full_ivp(),
    )
    .unwrap();
    let _ = ml_select(
        &env_same.env(),
        &ss,
        MlGenerator::Person,
        SelectionCombineMode::Replace,
        &full_ivp(),
    )
    .unwrap();
    let added_adj = step(
        &env_same.env(),
        &ss,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.2 }),
            at: None,
        }],
        &full_vp(),
    )
    .unwrap();
    let adj_layer = image_view_of(&added_adj).layers.as_ref().unwrap().layers[0].clone();
    assert_eq!(
        adj_layer.ml_mask_generator.as_deref(),
        Some("vision.person/1"),
        "同一 blob_id でもセッション内で最後に適用した vision.person/1 を解決"
    );
    assert!(!adj_layer.ml_mask_stale);
    let _ = env_same.save_overwrite(&ss);
    close(&env_same.engine, &ss);
    let os2 = env_same.open_img(id_same);
    let adj_reopen = &image_view_of(&os2.outcome).layers.as_ref().unwrap().layers[0];
    assert_eq!(
        adj_reopen.ml_mask_generator.as_deref(),
        Some("vision.person/1")
    );
    close(&env_same.engine, &os2.session);

    assert_clean_ml_ledger(&env.lib);
    assert_clean_ml_ledger(&env_same.lib);
}

/// E92-9：3 経路 GC（`Editor::close`・`prune_fixed_pool`＋`discard_draft`・`empty_trash`・`JobKind::Gc`＋`BlobPin` スキップ）で
/// `missing == orphan == unreferenced == 0` かつ `unreferenced_asset_count == 0`。
#[test]
fn e92_9_gc_all_three_paths_close_discard_prune_empty_trash_and_gc_job_with_pin_guard() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (id1, _) = env.add_solid_rgb_png(32, 32, [10, 20, 30], "gc-1");
    let (id2, _) = env.add_solid_rgb_png(32, 32, [40, 50, 60], "gc-2");

    // 経路 1a：未保存 ml_select → Editor::close で即時 0 件回収
    let o1 = env.open_img(id1);
    let _ = ml_select(
        &env.env(),
        &o1.session,
        MlGenerator::Foreground,
        SelectionCombineMode::Replace,
        &full_ivp(),
    )
    .unwrap();
    close(&env.engine, &o1.session);
    assert_clean_ml_ledger(&env.lib);

    // 経路 1b：ml_remove_background（下書き保存）→ Undo＋別の編集操作で履歴から脱落 → prune_fixed_pool → discard_in
    let o2 = env.open_img(id1);
    let _ = ml_remove_background(
        &env.env(),
        &o2.session,
        MlRemoveBgTarget::Background,
        &full_vp(),
    )
    .unwrap();
    let _ = step(
        &env.env(),
        &o2.session,
        vec![
            Step::Undo,
            Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("別枝".into()),
            },
        ],
        &full_vp(),
    )
    .unwrap();
    let _ = prune_fixed_pool(&env.env(), &o2.session).unwrap();
    close(&env.engine, &o2.session);
    drafts::discard_in(&env.lib, id1).unwrap();
    assert_clean_ml_ledger(&env.lib);

    // 経路 2：ML マスクをバージョン保存 → ゴミ箱へ移動 → Library::empty_trash で ledger::release 前削除＆完全回収
    let o3 = env.open_img(id2);
    let _ = ml_remove_background(
        &env.env(),
        &o3.session,
        MlRemoveBgTarget::Background,
        &full_vp(),
    )
    .unwrap();
    let _ = env.save_overwrite(&o3.session);
    close(&env.engine, &o3.session);
    env.lib
        .db()
        .write(move |tx| crate::items::trash(tx, &[id2], 2_000).map(|_| ()))
        .unwrap();
    let _ = env.lib.empty_trash().unwrap();
    assert_clean_ml_ledger(&env.lib);

    // 経路 3：JobKind::Gc で BlobPin 保持中はスキップ＆gc.ml_assets 非消去、ピン解放後の再 GC で 0 件化
    let dummy_png = {
        let px = Raster::from_rows(4, 4, PixelFormat::Gray8, None, &[255u8; 16]).unwrap();
        CodecSet::pinned()
            .encode_bytes(
                &Value::Image(Arc::new(Image {
                    px,
                    meta: ImageMeta::default(),
                })),
                "png",
                &json!({}),
                &NoMonitor,
            )
            .unwrap()
            .0
    };
    let hit = ml_assets::register_png(
        &env.lib,
        &dummy_png,
        &NewMlAsset {
            generator: "vision.foreground/1",
            params_json: "{}",
            input_digest: [0xAB; 32],
            input_key: [0xCD; 32],
            os_version: "macOS 26.2",
            compute_device: "FakeVision",
        },
    )
    .unwrap();
    let j1 = env.jobs.enqueue(JobKind::Gc, "{}".into()).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(j1).unwrap());
    assert!(
        env.lib.db().read(gc::ml_assets_marked).unwrap(),
        "BlobPin スキップ残存時は gc.ml_assets を消さない"
    );
    drop(hit);
    let j2 = env.jobs.enqueue(JobKind::Gc, "{}".into()).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(j2).unwrap());
    assert!(!env.lib.db().read(gc::ml_assets_marked).unwrap());
    assert_clean_ml_ledger(&env.lib);
}

/// E92-10：ML マスク付き文書の PSD `-2` ユーザーマスク書き出し＆再インポート 1 ビット一致、
/// および `RECIPE_SCHEMA 1` 固定素材レシピ拒否。
#[test]
fn e92_10_psd_user_mask_roundtrip_and_recipe_schema_1_refusal() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgb_png(32, 24, [180, 70, 210], "psd-ml");
    let opened = env.open_img(item_id);
    let s = opened.session.clone();

    let _ = match ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Background, &full_vp())
        .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied, got {other:?}"),
    };
    let center_before = sample(&env.env(), &s, 0, 16, 12).unwrap().unwrap().rgba;
    let corner_before = sample(&env.env(), &s, 0, 0, 0).unwrap().unwrap().rgba;
    assert_eq!(corner_before[3], 0);
    assert_eq!(center_before, [180, 70, 210, 255]);

    // 1. M32a（ADR-287。ADR-272 D4 を置換）：ML 固定素材を含む背景削除文書は記号 MlInputSlot を自動抽出し、
    //    サイズ非依存の mask.refine(invert:true) → mask.erase へ書き換えて schema 2 レシピとして保存できる。
    let g_head = head_graph(&env.env(), &s).unwrap();
    let keep_ids: Vec<NodeId> = g_head.nodes.iter().map(|n| n.id).collect();
    let runtime = env.engine.runtime().unwrap();
    let recipe_id = recipes::create_from_editor(
        env.lib.db(),
        runtime,
        "ML入りレシピ",
        "",
        EditorPick {
            graph: &g_head,
            keep: &keep_ids,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .expect("M32a: ML 固定素材を含む文書は記号 MlInputSlot を抽出してレシピ化できる");
    let saved_ml_recipe = recipes::get(env.lib.db(), runtime, recipe_id).unwrap();
    assert_eq!(saved_ml_recipe.recipe.ml_inputs.len(), 1);
    assert_eq!(
        saved_ml_recipe.recipe.ml_inputs[0].generator,
        "vision.foreground/1"
    );
    let saved_json = String::from_utf8(saved_ml_recipe.recipe.to_file().unwrap()).unwrap();
    assert!(saved_json.contains(r#""schema":2"#), "{saved_json}");
    assert!(
        !saved_json.contains("image.blank"),
        "サイズ固定の image.blank を残さず mask.refine(invert:true) → mask.erase へ書き換える: {saved_json}"
    );

    // 2. PSD 書き出し → -2 ユーザーマスク格納確認 → 再取り込み＆展開表示で画素 1 ビット一致
    let out_dir = tempfile::tempdir().unwrap();
    let psd_path = out_dir.path().join("ml-cutout.psd");
    let exported = export_psd(&env.env(), &s, &psd_path).unwrap();
    assert_eq!((exported.width, exported.height), (32, 24));
    let psd_bytes = std::fs::read(&psd_path).unwrap();
    let info = psd::inspect_layers(
        &mut Cursor::new(&psd_bytes),
        &kura_engine::Limits::default(),
    )
    .unwrap()
    .expect("書き出した PSD はレイヤー文書");
    let has_user_mask = info.nodes.iter().any(|n| match n {
        psd::PsdTreeNode::Layer(l) => l.mask.is_some(),
        psd::PsdTreeNode::Group(g) => g.mask.is_some(),
    });
    assert!(
        has_user_mask,
        "書き出した PSD に -2 ユーザーマスクが含まれる"
    );
    close(&env.engine, &s);
    drafts::discard_in(&env.lib, item_id).unwrap();

    let (psd_item_id, _) = env.add_blob_item(&psd_bytes, "psd", MediaKind::Image, "reimported");
    let re = env.open_img(psd_item_id);
    assert!(re.layers_unfolded);
    assert_eq!(
        sample(&env.env(), &re.session, 0, 16, 12)
            .unwrap()
            .unwrap()
            .rgba,
        center_before
    );
    assert_eq!(
        sample(&env.env(), &re.session, 0, 0, 0)
            .unwrap()
            .unwrap()
            .rgba,
        corner_before
    );
    close(&env.engine, &re.session);

    // inspect_single_ml_mask_root が空文書・非 ML 文書を誤認しないことも念押し確認
    let g_check = kura_engine::Graph::new_single();
    let parsed_empty = parse_graph(&g_check, OutputId(0)).unwrap();
    for l in &parsed_empty.layers {
        assert!(inspect_single_ml_mask_root(&g_check, l).is_none());
    }
    assert_clean_ml_ledger(&env.lib);
}

/// 回帰テスト（Major 1）：`resolve_save_output_meta` が同寸幾何変換（`image.transform(canvas="keep")`・
/// `image.flip`・背景レイヤー移動・背景削除前の `image.transform`）の後に `grid`/`pivot`/`slices` を
/// 過剰復活させないこと（`dpi`/`exif`/`icc` は保持）、かつ無変換の背景削除のみでは `grid`/`pivot`/`slices` も保持されること。
#[test]
fn e92_reg_m1_resolve_save_output_meta_never_revives_spatial_meta_after_geometry_or_offset() {
    let engine = kura_engine::Engine::new().unwrap();
    let grid = Grid {
        cell_w: 8,
        cell_h: 8,
        offset_x: 0,
        offset_y: 0,
        gap_x: 0,
        gap_y: 0,
    };
    let pivot = IPoint { x: 16, y: 24 };
    let slice = Slice {
        name: "body".into(),
        rect: IRect::new(4, 4, 24, 24),
        center: None,
        pivot: Some(IPoint { x: 12, y: 12 }),
    };
    let exif = Arc::new(vec![
        b'M', b'M', 0x00, 0x2A, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00,
    ]);
    let p3_icc = standard_icc(WorkingColorSpace::DisplayP3.into());
    let primary_meta = ImageMeta {
        grid: Some(grid),
        pivot: Some(pivot),
        slices: vec![slice.clone()],
        dpi: Some((300, 300)),
        icc: Some(p3_icc.clone()),
        exif: Some(exif.clone()),
        ..ImageMeta::default()
    };

    let resolve_for_graph = |env: &M26Env, g: &kura_engine::Graph| -> ImageMeta {
        let mut shapes = BTreeMap::new();
        let mut inputs = BTreeMap::new();
        let primary_px =
            Raster::from_rows(32, 32, PixelFormat::Rgb8, None, &[180u8; 32 * 32 * 3]).unwrap();
        let primary_val = Value::Image(Arc::new(Image {
            px: primary_px,
            meta: primary_meta.clone(),
        }));
        for slot in &g.inputs {
            let (val, src_digest) = match slot.role {
                InputRole::Primary => (primary_val.clone(), kura_engine::Digest([1; 32])),
                InputRole::Fixed { hash } => {
                    let ext = env
                        .lib
                        .db()
                        .read(|c| ledger::ext_of(c, &hash.0))
                        .unwrap()
                        .unwrap();
                    let bytes =
                        std::fs::read(env.lib.layout().content_path(&hash.0, &ext)).unwrap();
                    let v = CodecSet::pinned()
                        .decode(
                            &mut Cursor::new(&bytes),
                            &ext,
                            &slot.decode,
                            engine.limits(),
                            &NoMonitor,
                        )
                        .unwrap()
                        .0;
                    (v, hash)
                }
                InputRole::Selection => continue,
            };
            shapes.insert(slot.id, val.shape());
            inputs.insert(
                slot.id,
                kura_engine::render::InputValue {
                    value: val,
                    source: src_digest,
                },
            );
        }
        let plan = engine.compile(g, &shapes).unwrap();
        let rendered = engine.render(&plan, &inputs, &NoMonitor).unwrap();
        let out_val = rendered.outputs[0].value.clone();
        let resolved = crate::edit::export_psd::resolve_save_output_meta(
            g,
            &plan,
            OutputId(0),
            &inputs,
            &out_val,
        )
        .expect("DPI/EXIF/ICC 補完で Some が返るはず");
        image_meta_of(&resolved).unwrap().clone()
    };

    // 1. 幾何変換なしの背景削除：grid / pivot / slices + dpi / exif / Display P3 ICC すべて継承される
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_p3_exif_dpi_png(32, 32, "spatial-meta-base");
    let opened = env.open_img(item_id);
    let s = opened.session.clone();
    let _ = match ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Background, &full_vp())
        .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied, got {other:?}"),
    };
    let g_identity = head_graph(&env.env(), &s).unwrap();
    let m_identity = resolve_for_graph(&env, &g_identity);
    assert_eq!(m_identity.grid, Some(grid));
    assert_eq!(m_identity.pivot, Some(pivot));
    assert_eq!(m_identity.slices, vec![slice.clone()]);
    assert_eq!(m_identity.dpi, Some((300, 300)));
    assert!(m_identity.exif.is_some());
    assert!(
        m_identity
            .icc
            .as_deref()
            .is_some_and(|b| icc::is_display_p3(b))
    );

    // 2. 背景削除 + 同寸 image.transform(canvas="keep")（親メインチェーン SpaceMap::Reset）：
    //    grid / pivot / slices は復活せず None / 空、dpi / exif / Display P3 ICC は維持される
    let mut g_transform = g_identity.clone();
    let next_id = NodeId(g_transform.next_id);
    g_transform.next_id += 1;
    let prev_out = g_transform.outputs[0].from;
    g_transform.nodes.push(kura_engine::doc::Node {
        id: next_id,
        op: "image.transform".into(),
        v: 1,
        params: json!({
            "corners": [[0.06, 0.0], [1.0, 0.06], [0.94, 1.0], [0.0, 0.94]],
            "filter": "bilinear",
            "outside": "transparent",
            "canvas": "keep",
        }),
        inputs: vec![prev_out],
        seed: 1,
        enabled: true,
        meta: None,
    });
    g_transform.outputs[0].from = PortRef::Node { id: next_id };
    let m_transform = resolve_for_graph(&env, &g_transform);
    assert_eq!(
        m_transform.grid, None,
        "同寸 transform 後に grid を復活させない"
    );
    assert_eq!(
        m_transform.pivot, None,
        "同寸 transform 後に pivot を復活させない"
    );
    assert!(
        m_transform.slices.is_empty(),
        "同寸 transform 後に slices を復活させない"
    );
    assert_eq!(m_transform.dpi, Some((300, 300)));
    assert!(m_transform.exif.is_some());
    assert!(
        m_transform
            .icc
            .as_deref()
            .is_some_and(|b| icc::is_display_p3(b))
    );

    // 3. 背景削除 + 同寸 image.flip（親メインチェーン非 Identity）：grid / pivot / slices は復活しない
    let mut g_flip = g_identity.clone();
    let flip_id = NodeId(g_flip.next_id);
    g_flip.next_id += 1;
    let prev_out = g_flip.outputs[0].from;
    g_flip.nodes.push(kura_engine::doc::Node {
        id: flip_id,
        op: "image.flip".into(),
        v: 1,
        params: json!({ "axis": "horizontal" }),
        inputs: vec![prev_out],
        seed: 2,
        enabled: true,
        meta: None,
    });
    g_flip.outputs[0].from = PortRef::Node { id: flip_id };
    let m_flip = resolve_for_graph(&env, &g_flip);
    assert_eq!(m_flip.grid, None);
    assert_eq!(m_flip.pivot, None);
    assert!(m_flip.slices.is_empty());
    assert_eq!(m_flip.dpi, Some((300, 300)));
    assert!(m_flip.exif.is_some());

    // 4. 昇格済み「背景」レイヤーを移動（offset != (0, 0)）：grid / pivot / slices は復活しない
    let bg_id = parse_graph(&g_identity, OutputId(0)).unwrap().layers[0].id;
    let _ = step(
        &env.env(),
        &s,
        vec![Step::SetLayerTransform {
            layer: bg_id,
            offset: Some(IPoint { x: 4, y: 0 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap();
    let g_moved = head_graph(&env.env(), &s).unwrap();
    let m_moved = resolve_for_graph(&env, &g_moved);
    assert_eq!(m_moved.grid, None);
    assert_eq!(m_moved.pivot, None);
    assert!(m_moved.slices.is_empty());
    assert_eq!(m_moved.dpi, Some((300, 300)));
    assert!(m_moved.exif.is_some());
    close(&env.engine, &s);
    drafts::discard_in(&env.lib, item_id).unwrap();

    // 5. 背景削除前に image.transform(canvas="keep") が背景プリアンブルに入っている場合も復活しない
    let (item2, _) = env.add_p3_exif_dpi_png_rgb(32, 32, [30, 120, 210], "pre-transform-bg");
    let o2 = env.open_img(item2);
    let _ = step(
        &env.env(),
        &o2.session,
        vec![Step::SetLayerFreeTransform {
            target: PaintTarget::Background,
            corners: [[0.05, 0.0], [1.0, 0.05], [0.95, 1.0], [0.0, 0.95]],
            canvas: kura_engine::imaging::warp::TransformCanvas::Keep,
            outside: kura_engine::imaging::warp::OutsideFill::Transparent,
            filter: WarpFilter::Bilinear,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap();
    let _ = match ml_remove_background(
        &env.env(),
        &o2.session,
        MlRemoveBgTarget::Background,
        &full_vp(),
    )
    .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied, got {other:?}"),
    };
    let g_pre_tf = head_graph(&env.env(), &o2.session).unwrap();
    let m_pre_tf = resolve_for_graph(&env, &g_pre_tf);
    assert_eq!(m_pre_tf.grid, None);
    assert_eq!(m_pre_tf.pivot, None);
    assert!(m_pre_tf.slices.is_empty());
    assert_eq!(m_pre_tf.dpi, Some((300, 300)));
    assert!(m_pre_tf.exif.is_some());
    assert!(
        m_pre_tf
            .icc
            .as_deref()
            .is_some_and(|b| icc::is_display_p3(b))
    );
    // 実保存経路（save_overwrite）でも Display P3 ICC + EXIF + DPI が残ることを確認
    let _ = env.save_overwrite(&o2.session);
    let saved_v = env
        .lib
        .db()
        .read(|c| Ok(versions::list(c, item2)?.pop().unwrap()))
        .unwrap();
    let saved_path = env
        .lib
        .layout()
        .content_path(&saved_v.output_hash, &saved_v.ext);
    let (saved_val, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(std::fs::read(&saved_path).unwrap()),
            "png",
            &DecodeOptions::default(),
            engine.limits(),
            &NoMonitor,
        )
        .unwrap();
    let saved_meta = image_meta_of(&saved_val).unwrap();
    assert!(
        saved_meta
            .icc
            .as_deref()
            .is_some_and(|b| icc::is_display_p3(b))
    );
    assert!(saved_meta.exif.is_some());
    assert_eq!(saved_meta.dpi, Some((300, 300)));
    close(&env.engine, &o2.session);
    assert_clean_ml_ledger(&env.lib);
}

/// 回帰テスト（Major 2）：
/// (a) コミット・下書きスケジュール完了後の `editor.render` で `EditorError::Canceled` が発生したとき、
///     「無変更」を示す `Ok(MlStepOutcome::Canceled)` に丸めず `Err(EditorError::Canceled)` を伝播すること。
/// (b) `ml_regenerate_mask` の同一ハッシュ分岐でも未確定仮プレビュー（`provisional`）が確実に解除されること。
#[test]
fn e92_reg_m2_post_commit_cancel_propagates_err_and_identical_hash_regenerate_cancels_provisional()
{
    // (a) コミット完了後の描画キャンセルは Err(EditorError::Canceled) で伝播する
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgb_png(32, 32, [90, 140, 200], "post-commit-cancel");
    let opened = env.open_img(item_id);
    let s = opened.session.clone();
    let rev_before = opened.outcome.status.rev;
    let ed = env.engine.editor_for(&s).unwrap();
    set_test_before_finish_render_hook(Some(Box::new(move || {
        ed.cancel.cancel();
    })));
    let res = ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Background, &full_vp());
    set_test_before_finish_render_hook(None);
    assert!(
        matches!(res, Err(EditorError::Canceled)),
        "コミット後の描画キャンセルは Ok(Canceled) ではなく Err(EditorError::Canceled) を返す: {res:?}"
    );
    // 実際にセッション上の文書はコミット済み（rev が進んでいる）
    let rev_after = env
        .engine
        .editor_for(&s)
        .unwrap()
        .lock_state()
        .as_ref()
        .unwrap()
        .session
        .rev()
        .0;
    assert!(rev_after > rev_before);
    close(&env.engine, &s);
    drafts::discard_in(&env.lib, item_id).unwrap();
    assert_clean_ml_ledger(&env.lib);

    // (b) ml_regenerate_mask 同一ハッシュ分岐での仮プレビュー（provisional）解除対称化
    //     背景削除 → 背景レイヤーへ恒等ペイント（input_key 変化・画素同一→同一ハッシュ帰着）→
    //     未確定プレビュー（Step::Preview）を立てた状態で ml_regenerate_mask → provisional が false へ解除される
    let env2 = M26Env::new(FakeMode::IdenticalAcrossGenerators);
    let (id2, _) = env2.add_solid_rgb_png(32, 32, [100, 110, 120], "regen-provisional");
    let o2 = env2.open_img(id2);
    let s2 = o2.session.clone();
    let r_bg =
        match ml_remove_background(&env2.env(), &s2, MlRemoveBgTarget::Background, &full_vp())
            .unwrap()
        {
            MlStepOutcome::Applied(r) => r,
            other => panic!("expected Applied, got {other:?}"),
        };
    let bg_layer = image_view_of(&r_bg).layers.as_ref().unwrap().layers[0].id;
    // 背景レイヤーへオフセット変更をせず、無害な背景色と同一色で 1 点ペイントして input_key だけ変える
    // （FakeMode::IdenticalAcrossGenerators は任意の入力に対し同一マスク PNG を返すため new_hash == verify.root.hash になる）
    let after_paint = step(
        &env2.env(),
        &s2,
        vec![Step::Paint {
            actions: vec![soft_dot_action(16, 16, [100, 110, 120, 255], 1)],
            target: PaintTarget::Layer(bg_layer),
        }],
        &full_vp(),
    )
    .unwrap();
    assert!(
        image_view_of(&after_paint).layers.as_ref().unwrap().layers[0].ml_mask_stale,
        "上流ペイントで input_key が変わり stale == true になる"
    );
    // ここで未確定の仮プレビューを立てる
    let prov = step(
        &env2.env(),
        &s2,
        vec![Step::Preview {
            edit: Edit::AddNode {
                at: 1,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 1.0 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
        }],
        &full_vp(),
    )
    .unwrap();
    assert!(prov.status.provisional, "仮プレビューが立っていること");

    // 同一ハッシュ帰着の ml_regenerate_mask を実行
    let regen = match ml_regenerate_mask(&env2.env(), &s2, bg_layer, &full_vp()).unwrap() {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied, got {other:?}"),
    };
    assert!(
        !regen.status.provisional,
        "同一ハッシュ分岐でも仮プレビューが確実に解除される"
    );
    assert!(
        !image_view_of(&regen).layers.as_ref().unwrap().layers[0].ml_mask_stale,
        "同一ハッシュ帰着後も stale が false へ更新される"
    );
    close(&env2.engine, &s2);
    drafts::discard_in(&env2.lib, id2).unwrap();
    assert_clean_ml_ledger(&env2.lib);
}

/// 回帰テスト（Major 3）：`SaveAs` の既存アイテム一致（`Tx1::Existing` → `finish_existing`）において、
/// `edit_job_blobs` のみが最後の永続参照であり `gc.ml_assets` が既に消去済みの状態でも、
/// `finish_existing` が `ml_assets::delete_unreferenced_in_tx` → `ledger::release` で ML マスクを完全回収すること。
#[test]
fn e92_reg_m3_save_as_existing_finish_existing_releases_ml_asset_and_blob() {
    let env = M26Env::new_unstarted(FakeMode::DistinctByGenerator);
    let (id_a, _) = env.add_solid_rgb_png(32, 32, [55, 66, 77], "src-a");
    // `ml_remove_background(Background)` と 1 バイト同一の出力 PNG を持つ既存アイテムを ML 参照なしで登録
    let expected_png = {
        let mut rgba = vec![0u8; 32 * 32 * 4];
        for y in 8..24 {
            for x in 8..24 {
                let i = (y * 32 + x) * 4;
                rgba[i] = 55;
                rgba[i + 1] = 66;
                rgba[i + 2] = 77;
                rgba[i + 3] = 255;
            }
        }
        let px = Raster::from_rows(32, 32, PixelFormat::Rgba8, None, &rgba).unwrap();
        let val = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0
    };
    let (id_existing, _) = env.add_blob_item(&expected_png, "png", MediaKind::Image, "existing");

    // id_a で背景削除し、ワーカー未起動の JobManager へ SaveAs を投入する（edit_job_blobs が登録される）
    let opened = env.open_img(id_a);
    let s = opened.session.clone();
    let _ = match ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Background, &full_vp())
        .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied, got {other:?}"),
    };
    let started = save(
        &env.env(),
        &s,
        SaveMode::SaveAs {
            title: "既存と一致".into(),
            stem: "existing-dup".into(),
        },
        None,
    )
    .unwrap();
    // エディタを閉じて下書きも破棄し、さらに sweep_unreferenced で gc.ml_assets を消去
    // → edit_job_blobs のみが ML マスクの最後の永続参照となる状態を作る
    close(&env.engine, &s);
    drafts::discard_in(&env.lib, id_a).unwrap();
    let sweep_before = ml_assets::sweep_unreferenced(&env.lib).unwrap();
    assert_eq!(
        sweep_before.removed_rows, 0,
        "edit_job_blobs が保護しているため削除されない"
    );
    assert!(
        !env.lib.db().read(gc::ml_assets_marked).unwrap(),
        "gc.ml_assets は既に消去済み"
    );
    let (job_blob_cnt, ml_cnt): (i64, i64) = env
        .lib
        .db()
        .read(|c| {
            Ok((
                c.query_row("SELECT count(*) FROM edit_job_blobs", [], |r| r.get(0))?,
                c.query_row("SELECT count(*) FROM edit_ml_assets", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
    assert_eq!(job_blob_cnt, 1);
    assert_eq!(ml_cnt, 1);

    // ワーカーを起動して SaveAs を完走させる → Tx1::Existing → finish_existing
    env.jobs.start().unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    let rec = env.jobs.get(started.job).unwrap();
    assert_done(&rec);
    let result: serde_json::Value =
        serde_json::from_str(rec.result_json.as_deref().unwrap()).unwrap();
    assert_eq!(result["outcome"], json!("existing"));
    assert_eq!(result["itemId"], json!(id_existing));

    let (job_blob_after, ml_after): (i64, i64) = env
        .lib
        .db()
        .read(|c| {
            Ok((
                c.query_row("SELECT count(*) FROM edit_job_blobs", [], |r| r.get(0))?,
                c.query_row("SELECT count(*) FROM edit_ml_assets", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
    assert_eq!(job_blob_after, 0);
    assert_eq!(
        ml_after, 0,
        "finish_existing が edit_ml_assets とブロブを完全回収する"
    );
    assert_clean_ml_ledger(&env.lib);
}

/// 回帰テスト（Minor 3a）：一度もバージョン保存せず下書き（`edit_draft_blobs`＋`edit_ml_assets`）のみに
/// ML マスクを持つアイテムをゴミ箱へ入れて `empty_trash` したとき完全回収されること。
#[test]
fn e92_reg_minor_draft_only_trash_and_empty_trash_collects_ml_asset() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgb_png(32, 32, [12, 34, 56], "draft-only-trash");
    let opened = env.open_img(item_id);
    let _ = match ml_remove_background(
        &env.env(),
        &opened.session,
        MlRemoveBgTarget::Background,
        &full_vp(),
    )
    .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied, got {other:?}"),
    };
    // バージョン保存せず閉じて下書きのみを残す
    close(&env.engine, &opened.session);
    let (draft_cnt, ml_cnt): (i64, i64) = env
        .lib
        .db()
        .read(|c| {
            Ok((
                c.query_row("SELECT count(*) FROM edit_draft_blobs", [], |r| r.get(0))?,
                c.query_row("SELECT count(*) FROM edit_ml_assets", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
    assert_eq!(draft_cnt, 1);
    assert_eq!(ml_cnt, 1);

    // ゴミ箱へ移動して empty_trash → 下書き由来 ML 素材も完全回収される
    env.lib
        .db()
        .write(move |tx| crate::items::trash(tx, &[item_id], 3_000).map(|_| ()))
        .unwrap();
    let _ = env.lib.empty_trash().unwrap();
    let ml_after: i64 = env
        .lib
        .db()
        .read(|c| Ok(c.query_row("SELECT count(*) FROM edit_ml_assets", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(ml_after, 0);
    assert_clean_ml_ledger(&env.lib);
}

/// 回帰テスト（Minor 3b）：Phase 3（`ml_assets::register_png` 完了）直後〜Phase 4 `State` ロック再取得の隙間に
/// `Superseded` が割り込んだ場合、`discard_unused_pin` が `edit_ml_assets`・`blobs`・`files/` 実ファイルを
/// すべて 0 件まで巻き戻すことを決定的に検証する。
#[test]
fn e92_reg_minor_phase3_to_phase4_gap_superseded_rolls_back_registered_ml_asset() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgb_png(32, 32, [77, 88, 99], "gap-superseded");
    let opened = env.open_img(item_id);
    let s = opened.session.clone();

    let lib_for_hook = env.lib.clone();
    let jobs_for_hook = env.jobs.clone();
    let engine_for_hook = env.engine.clone();
    let s_for_hook = s.clone();
    set_test_after_register_png_hook(Some(Box::new(move || {
        // Phase 3 完了直後：まだ Phase 4 未到達なので edit_ml_assets == 1 かつ blobs 登録済み
        let ml_mid: i64 = lib_for_hook
            .db()
            .read(|c| Ok(c.query_row("SELECT count(*) FROM edit_ml_assets", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(ml_mid, 1, "フック時点で register_png は完了している");
        // Phase 4 の State ロック再取得より前に文書 rev を進めて Superseded を強制誘発する
        let eenv = EditorEnv {
            library: &lib_for_hook,
            jobs: &jobs_for_hook,
            engine: &engine_for_hook,
        };
        let _ = step(
            &eenv,
            &s_for_hook,
            vec![Step::AddPixelLayer {
                target: ChainTarget::Root,
                at: None,
                name: Some("割り込み".into()),
            }],
            &full_vp(),
        )
        .unwrap();
    })));
    let out =
        ml_remove_background(&env.env(), &s, MlRemoveBgTarget::Background, &full_vp()).unwrap();
    set_test_after_register_png_hook(None);
    assert!(
        matches!(out, MlStepOutcome::Superseded),
        "Phase 3→4 隙間の割り込みで Superseded が返る: {out:?}"
    );

    // discard_unused_pin が edit_ml_assets・blobs・files/ 実ファイルを即座に巻き戻していること
    let ml_after: i64 = env
        .lib
        .db()
        .read(|c| Ok(c.query_row("SELECT count(*) FROM edit_ml_assets", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(ml_after, 0, "未適用 ML 素材が即座に巻き戻される");
    close(&env.engine, &s);
    drafts::discard_in(&env.lib, item_id).unwrap();
    assert_clean_ml_ledger(&env.lib);
}

/// 呼ばれた瞬間にパニックする無効化プロバイダ（Linux CI・別 Mac・OS 更新後で Vision が
/// 1 度も呼ばれないことを厳密に証明する。M26 段 5・E94）。
struct PanicIfCalledMlProvider {
    calls: AtomicUsize,
}

impl PanicIfCalledMlProvider {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl MlMaskProvider for PanicIfCalledMlProvider {
    fn generate_mask(
        &self,
        req: MlMaskRequest,
        _mon: &dyn Monitor,
    ) -> Result<MlMaskOutcome, MlWorkerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        panic!(
            "Vision/ML プロバイダは再描画・バージョンの復元・独立ライブラリ再現中に一切呼ばれてはなりません ({:?})",
            req.generator
        );
    }
}

/// E94（M26 段 5）：別環境／OS 非依存 1 ビット完全一致テスト。
///
/// 1. ライブラリ A で Display P3＋EXIF＋DPI 写真に `ml_remove_background`（背景昇格＋ML 固定マスク）→
///    `mask.refine`（ぼかし＋拡縮）→上層調整レイヤーを追加してバージョン 1 保存・バージョン 2 保存・PSD 書き出し。
/// 2. 保存文書 JSON に OS 版・計算装置名・生成器名等の環境依存文字列が 1 バイトも含まれないことを検証。
/// 3. Vision を呼ぶと即パニックする [`PanicIfCalledMlProvider`] を差し込んだ別 `EngineServices`（`calls == 0`）で
///    同一ライブラリを再オープン→再描画→`SaveMode::Revert { to: 1 }`→PSD 再書き出しを行い、
///    出力 PNG・PSD が 1 バイト完全一致することを確認。
/// 4. 完全に独立した別ライブラリ B（別 tempdir・別 SQLite・`PanicIfCalledMlProvider`）および
///    1 / 3 / 16 スレッドの独立 `Engine` で同じ文書 JSON＋元画像＋固定 ML マスク PNG を再構成・保存し、
///    保存 PNG がライブラリ A と **1 バイト完全一致** かつ `missing == orphan == unreferenced == 0` を実証する。
#[test]
fn e94_cross_env_os_independent_1bit_determinism_without_vision() {
    use kura_engine::render::Engine;

    // --- 1. ライブラリ A で ML マスク生成・編集・バージョン保存・PSD 書き出し ---
    let env_a = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, orig_hash) = env_a.add_p3_exif_dpi_png_rgb(48, 36, [220, 90, 50], "e94-p3-ml");
    let orig_bytes = std::fs::read(env_a.lib.layout().content_path(&orig_hash, "png")).unwrap();

    let opened = env_a.open_img(item_id);
    let s = opened.session.clone();

    let applied =
        match ml_remove_background(&env_a.env(), &s, MlRemoveBgTarget::Background, &full_vp())
            .unwrap()
        {
            MlStepOutcome::Applied(r) => r,
            other => panic!("expected Applied, got {other:?}"),
        };
    assert_eq!(env_a.provider.calls(), 1);
    let bg_layer = image_view_of(&applied)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.ml_mask_generator.as_deref() == Some("vision.foreground/1"))
        .expect("ML 背景削除レイヤーがある");
    let refine_id = bg_layer.mask_node.expect("mask.refine がある");

    // mask.refine のぼかし・拡縮＋上層露光調整を加えてバージョン 1 を保存
    let _ = step(
        &env_a.env(),
        &s,
        vec![
            Step::Commit {
                edit: Edit::SetParams {
                    node: refine_id,
                    params: json!({ "feather": 4.0, "morph": 2, "invert": false }),
                },
                mode: CommitMode::Step,
            },
            Step::AddAdjustmentLayer {
                target: ChainTarget::Root,
                at: None,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.35 }),
                name: Some("露出".into()),
                attach_selection: false,
            },
        ],
        &full_vp(),
    )
    .unwrap();
    let _ = env_a.save_overwrite(&s);

    // ライブラリ A バージョン 1 の PSD 書き出し・保存 PNG・文書 JSON を採取
    let psd_dir = tempfile::tempdir().unwrap();
    let psd_a_path = psd_dir.path().join("lib-a-v1.psd");
    let _ = export_psd(&env_a.env(), &s, &psd_a_path).unwrap();
    let psd_a_bytes = std::fs::read(&psd_a_path).unwrap();

    let vers_a = env_a.lib.db().read(|c| versions::list(c, item_id)).unwrap();
    let v1_a = &vers_a[1];
    let v1_doc_id = v1_a.doc_id.expect("バージョン 1 文書がある");
    let v1_doc_bytes = env_a
        .lib
        .db()
        .read(|c| store::load_doc_bytes(c, v1_doc_id))
        .unwrap();
    let v1_doc_json = String::from_utf8(v1_doc_bytes).unwrap();
    let v1_png_a =
        std::fs::read(env_a.lib.layout().content_path(&v1_a.output_hash, "png")).unwrap();

    // 2. 文書 JSON に OS・計算装置・ML 生成器名等の環境依存文字列が 1 バイトも含まれないこと
    for forbidden in [
        "macOS",
        "26.2",
        "FakeVision",
        "Apple Vision",
        "vision.foreground",
        "vision.person",
        "os_version",
        "compute_device",
    ] {
        assert!(
            !v1_doc_json.contains(forbidden),
            "文書 JSON に環境依存文字列 `{forbidden}` が混入しています"
        );
    }

    // ライブラリ A で固定 ML マスク PNG の実バイトを取り出しておく
    let v1_inputs = env_a
        .lib
        .db()
        .read(|c| versions::inputs(c, v1_a.id))
        .unwrap();
    let fixed_input = v1_inputs
        .iter()
        .find(|i| i.role == versions::InputRole::Fixed)
        .expect("固定 ML マスク入力がある");
    let fixed_mask_bytes = std::fs::read(
        env_a
            .lib
            .layout()
            .content_path(&fixed_input.source_hash, "png"),
    )
    .unwrap();

    // さらにバージョン 2 を作成してエディタを閉じる（Revert 検証の土台）
    let _ = step(
        &env_a.env(),
        &s,
        vec![Step::AddAdjustmentLayer {
            target: ChainTarget::Root,
            at: None,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": -0.5 }),
            name: Some("露出2".into()),
            attach_selection: false,
        }],
        &full_vp(),
    )
    .unwrap();
    let _ = env_a.save_overwrite(&s);
    close(&env_a.engine, &s);

    // --- 3. ライブラリ A をまるごと別場所（独立ライブラリ B）へ複製し、Vision 禁止環境で開く ---
    fn copy_tree(src: &std::path::Path, dst: &std::path::Path) {
        std::fs::create_dir_all(dst).unwrap();
        for entry in std::fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name == ".lock" || name == "staging" {
                continue;
            }
            let from = entry.path();
            let to = dst.join(&name);
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&from, &to);
            } else {
                std::fs::copy(&from, &to).unwrap();
            }
        }
    }

    // WAL を確実にチェックポイントしてから別ライブラリ B へ複製（別 Mac／OS 更新後の模擬）
    env_a
        .lib
        .db()
        .write(|tx| {
            let _ = tx.pragma_update(None, "wal_checkpoint", "TRUNCATE");
            Ok(())
        })
        .unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let lib_b_path = dir_b.path().join("L_OTHER_ENV");
    copy_tree(env_a.lib.layout().root(), &lib_b_path);
    let lib_b = Arc::new(Library::open(&lib_b_path).unwrap());

    let no_vision_b = PanicIfCalledMlProvider::new();
    let factory_b: Arc<dyn EngineFactory> =
        Arc::new(FakeEngineFactory::default().with_ml_provider(no_vision_b.clone()));
    let engine_b = Arc::new(EngineServices::new(
        factory_b,
        lib_b.layout().staging_dir().join(ENGINE_WORK_DIR),
    ));
    let clock_offset_b = Arc::new(std::sync::atomic::AtomicI64::new(8 * 86_400_000));
    let clock_b = {
        let off = clock_offset_b.clone();
        GcClock::new(
            Arc::new(move || now_ms() + off.load(Ordering::SeqCst)),
            Arc::new(|_| Ok(Vec::new())),
        )
    };
    let sink_b: EventSink = Arc::new(|_| {});
    let jobs_b = Arc::new(
        JobManager::new(
            lib_b.clone(),
            vec![
                (JobKind::Edit, Arc::new(EditHandler::new(engine_b.clone()))),
                (
                    JobKind::Gc,
                    Arc::new(GcHandler::new(engine_b.clone(), clock_b)),
                ),
            ],
            sink_b,
        )
        .unwrap(),
    );
    jobs_b.start().unwrap();
    let eenv_b = EditorEnv {
        library: &lib_b,
        jobs: &jobs_b,
        engine: &engine_b,
    };

    // 3a. 8 日後 GC でバージョン 1 を `save::verify_version` により文書＋固定 ML マスクからゼロ再描画照合し
    //     `Released` へ落とす（Vision 0 回呼出で 1 バイト一致 → バージョン 1 実ファイルを解放）。
    let gc_job_b = jobs_b.enqueue(JobKind::Gc, "{}".into()).unwrap();
    assert!(jobs_b.wait_idle(WAIT));
    assert_done(&jobs_b.get(gc_job_b).unwrap());
    let vers_b_after_gc = lib_b.db().read(|c| versions::list(c, item_id)).unwrap();
    assert_eq!(
        vers_b_after_gc[1].file_state,
        versions::FileState::Released,
        "別ライブラリ B（Vision 非呼出）の GC verify_version が 1 バイト一致してバージョン 1 を Released にできる"
    );
    assert_eq!(no_vision_b.calls(), 0);

    // 3b. バージョン 1 実ファイル解放後の状態で再オープン・バージョン 1 へ Revert（強制フル再構築で PNG 出力）
    let reopened = open(
        &eenv_b,
        &OpenRequest {
            item_id,
            viewport: Viewport::Image(full_ivp()),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let s2 = reopened.session.clone();

    let rev_job = save(&eenv_b, &s2, SaveMode::Revert { to: 1 }, None).unwrap();
    assert!(jobs_b.wait_idle(WAIT));
    assert_done(&jobs_b.get(rev_job.job).unwrap());
    let vers_b = lib_b.db().read(|c| versions::list(c, item_id)).unwrap();
    let v3_b = vers_b.last().unwrap();
    assert_eq!(
        v3_b.output_hash, v1_a.output_hash,
        "別ライブラリ B（Vision 非呼出）の Revert がライブラリ A バージョン 1 と 1 バイト一致する"
    );
    let png_b = std::fs::read(lib_b.layout().content_path(&v3_b.output_hash, "png")).unwrap();
    assert_eq!(png_b, v1_png_a);
    close(&engine_b, &s2);

    // 3c. Revert 後のヘッド（バージョン 3 == バージョン 1 相当）を開き直し、Vision 0 回呼出で PSD 再書き出しも 1 バイト完全一致
    let reopened_v3 = open(
        &eenv_b,
        &OpenRequest {
            item_id,
            viewport: Viewport::Image(full_ivp()),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let s3 = reopened_v3.session.clone();
    let psd_b_path = psd_dir.path().join("lib-b-novis.psd");
    let _ = export_psd(&eenv_b, &s3, &psd_b_path).unwrap();
    assert_eq!(
        std::fs::read(&psd_b_path).unwrap(),
        psd_a_bytes,
        "別ライブラリ B（Vision 非呼出）での PSD 書き出しも 1 バイト一致する"
    );
    close(&engine_b, &s3);
    assert_eq!(no_vision_b.calls(), 0);
    assert_clean_ml_ledger(&lib_b);
    assert_clean_ml_ledger(&env_a.lib);

    // --- 4. 1 / 3 / 16 スレッドの完全独立エンジン直接描画＆PNG 符号化が 1 ビット／1 バイト一致 ---
    let codecs = CodecSet::pinned();
    let (v_orig, _) = codecs
        .decode(
            &mut Cursor::new(&orig_bytes),
            "png",
            &DecodeOptions::default(),
            &kura_engine::Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let (v_mask, _) = codecs
        .decode(
            &mut Cursor::new(&fixed_mask_bytes),
            "png",
            &DecodeOptions::default(),
            &kura_engine::Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let graph_parsed = lib_b
        .db()
        .read(|c| {
            let eng = Engine::new().unwrap();
            store::load_doc(c, &eng, v1_doc_id)
        })
        .unwrap();
    let fixed_slot =
        kura_engine::doc::InputId(u16::try_from(fixed_input.input).expect("入力番号が u16 範囲"));
    let mut thread_digests = Vec::new();
    let mut thread_pngs = Vec::new();
    for threads in [1usize, 3, 16] {
        let rt = crate::edit::EngineRuntime::new(&crate::edit::RuntimeConfig {
            preview_threads: Some(threads),
            bulk_threads: Some(threads),
            ..crate::edit::RuntimeConfig::default()
        })
        .unwrap();
        let shapes = std::collections::BTreeMap::from([
            (kura_engine::doc::InputId(0), v_orig.shape()),
            (fixed_slot, v_mask.shape()),
        ]);
        let inputs = std::collections::BTreeMap::from([
            (
                kura_engine::doc::InputId(0),
                kura_engine::render::InputValue {
                    value: v_orig.clone(),
                    source: kura_engine::Digest(orig_hash),
                },
            ),
            (
                fixed_slot,
                kura_engine::render::InputValue {
                    value: v_mask.clone(),
                    source: kura_engine::Digest(fixed_input.source_hash),
                },
            ),
        ]);
        let rendered = rt
            .bulk(|e: &Engine| {
                let plan = e.compile(&graph_parsed, &shapes)?;
                e.render(&plan, &inputs, &NoMonitor)
            })
            .unwrap();
        let png = codecs
            .encode_bytes(&rendered.outputs[0].value, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0;
        thread_digests.push(rendered.outputs[0].digest);
        thread_pngs.push(png);
    }
    assert_eq!(thread_digests[0], thread_digests[1], "1T == 3T digest");
    assert_eq!(thread_digests[0], thread_digests[2], "1T == 16T digest");
    assert_eq!(thread_pngs[0], thread_pngs[1], "1T == 3T PNG bytes");
    assert_eq!(thread_pngs[0], thread_pngs[2], "1T == 16T PNG bytes");
}

#[test]
fn m27_2_wrap_masked_ml_layer_preserves_provenance_and_freshness() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (bg_id, _) = env.add_solid_rgba_png(80, 60, [0, 0, 0, 0], "bg");
    let (fg_id, _) = env.add_solid_rgba_png(80, 60, [200, 50, 50, 255], "fg");
    let opened = env.open_img(bg_id);
    let sid = opened.session.clone();

    let add_out = step(
        &env.env(),
        &sid,
        vec![Step::AddImageLayer {
            item_id: fg_id,
            target: ChainTarget::Root,
            at: None,
            name: Some("被写体".into()),
            offset: Some(IPoint { x: 6, y: 4 }),
        }],
        &full_vp(),
    )
    .unwrap();
    assert_eq!(add_out.rejected, None);
    let lid = add_out.created[0];

    let ml_out =
        match ml_remove_background(&env.env(), &sid, MlRemoveBgTarget::Layer(lid), &full_vp())
            .unwrap()
        {
            MlStepOutcome::Applied(r) => r,
            other => panic!("expected Applied, got {other:?}"),
        };
    let pre_tree = image_view_of(&ml_out).layers.as_ref().unwrap();
    let pre_layer = pre_tree.layers.iter().find(|l| l.id == lid).unwrap();
    assert_eq!(
        pre_layer.ml_mask_generator.as_deref(),
        Some("vision.foreground/1")
    );
    assert!(!pre_layer.ml_mask_stale);

    // 1. 効果付きでラップしても内側 ML マスク由来・鮮度（non-stale）が維持される
    let fx_params = json!({
        "stroke": {
            "enabled": true,
            "width": 3,
            "position": "outside",
            "color": [20, 40, 220, 255],
            "opacity": 100
        },
        "dropShadow": {
            "enabled": true,
            "color": [0, 0, 0, 255],
            "opacity": 70,
            "offsetX": 3,
            "offsetY": 4,
            "blur": 4,
            "spread": 0
        },
        "outerGlow": null,
        "innerGlow": null
    });
    let _ = step(
        &env.env(),
        &sid,
        vec![Step::SetLayerEffects {
            layer: lid,
            params: fx_params,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap();

    let wrap_out = step(
        &env.env(),
        &sid,
        vec![Step::WrapMaskedLayerForEffects { layer: lid }],
        &full_vp(),
    )
    .unwrap();
    assert_eq!(wrap_out.rejected, None);
    let gid = wrap_out.created[0];
    let post_tree = image_view_of(&wrap_out).layers.as_ref().unwrap();
    let inner = post_tree.layers.iter().find(|l| l.id == lid).unwrap();
    let group = post_tree.layers.iter().find(|l| l.id == gid).unwrap();
    assert_eq!(group.kind, LayerKind::IsolatedGroup);
    assert_eq!(inner.parent, Some(gid));
    assert_eq!(
        inner.ml_mask_generator.as_deref(),
        Some("vision.foreground/1")
    );
    assert!(
        !inner.ml_mask_stale,
        "effects_pad を外殻へ移設しても本体 input_key が不変のため fresh を維持すること"
    );

    // 2. Undo でも由来・鮮度がそのまま戻る
    let undo_out = step(&env.env(), &sid, vec![Step::Undo], &full_vp()).unwrap();
    let undo_layer = image_view_of(&undo_out)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == lid)
        .unwrap();
    assert_eq!(
        undo_layer.ml_mask_generator.as_deref(),
        Some("vision.foreground/1")
    );
    assert!(!undo_layer.ml_mask_stale);

    close(&env.engine, &sid);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn m27_2_wrap_masked_text_layer_preserves_freshness_and_regenerates() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (bg_id, _) = env.add_solid_rgb_png(64, 64, [100, 150, 200], "bg");
    let (font_id, _) = env.add_blob_item(
        &preset_bytes(FontPreset::Standard),
        "ttf",
        MediaKind::Font,
        "latin",
    );
    let opened = env.open_img(bg_id);
    let sid = opened.session.clone();

    // 文字レイヤー追加前に背景全体で ml_select することで、文字レイヤーの初期 prev（背景）と一致する fresh マスクを作る
    let _ = ml_select(
        &env.env(),
        &sid,
        MlGenerator::Foreground,
        SelectionCombineMode::Replace,
        &full_ivp(),
    )
    .unwrap();
    let text_lid = step(
        &env.env(),
        &sid,
        vec![Step::AddTextLayer {
            font_item_id: font_id,
            fallback_font_item_ids: Vec::new(),
            params: serde_json::to_value(TextRenderParams {
                text: "A".into(),
                font_size: 20.0,
                ..TextRenderParams::default()
            })
            .unwrap(),
            anchor: IPoint { x: 8, y: 8 },
            target: ChainTarget::Root,
            at: None,
            name: Some("文字".into()),
        }],
        &full_vp(),
    )
    .unwrap()
    .created[0];
    let attached = step(
        &env.env(),
        &sid,
        vec![Step::AddLayerMask {
            layer: text_lid,
            init: LayerMaskInit::FromSelection,
        }],
        &full_vp(),
    )
    .unwrap();
    let pre = image_view_of(&attached)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == text_lid)
        .unwrap();
    assert_eq!(
        pre.ml_mask_generator.as_deref(),
        Some("vision.foreground/1")
    );
    assert!(!pre.ml_mask_stale);

    let wrap_out = step(
        &env.env(),
        &sid,
        vec![Step::WrapMaskedLayerForEffects { layer: text_lid }],
        &full_vp(),
    )
    .unwrap();
    assert_eq!(wrap_out.rejected, None);
    let gid = wrap_out.created[0];
    let inner = image_view_of(&wrap_out)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == text_lid)
        .unwrap();
    assert_eq!(inner.parent, Some(gid));
    assert_eq!(
        inner.ml_mask_generator.as_deref(),
        Some("vision.foreground/1")
    );
    assert!(
        !inner.ml_mask_stale,
        "恒等分離グループに包んだ文字レイヤーは親越しの下地 prev で fresh を維持する"
    );

    // 外側グループへ効果を追加して outer offset != (0, 0)（body_offset == (0, 0)）にしても fresh を維持
    let fx_out = step(
        &env.env(),
        &sid,
        vec![Step::SetLayerEffects {
            layer: gid,
            params: json!({
                "stroke": {
                    "enabled": true,
                    "width": 2,
                    "position": "outside",
                    "color": [20, 40, 220, 255],
                    "opacity": 100
                },
                "dropShadow": {
                    "enabled": true,
                    "color": [0, 0, 0, 255],
                    "opacity": 60,
                    "offsetX": 2,
                    "offsetY": 3,
                    "blur": 4,
                    "spread": 0
                },
                "outerGlow": null,
                "innerGlow": null
            }),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap();
    assert_eq!(fx_out.rejected, None);
    let inner_after_fx = image_view_of(&fx_out)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == text_lid)
        .unwrap();
    assert!(!inner_after_fx.ml_mask_stale);

    // 作り直し（ml_regenerate_mask）が透明 g0 上で Empty にならず Applied で成功すること
    let regen = ml_regenerate_mask(&env.env(), &sid, text_lid, &full_vp()).unwrap();
    match regen {
        MlStepOutcome::Applied(r) => {
            let after_regen = image_view_of(&r)
                .layers
                .as_ref()
                .unwrap()
                .layers
                .iter()
                .find(|l| l.id == text_lid)
                .unwrap();
            assert_eq!(
                after_regen.ml_mask_generator.as_deref(),
                Some("vision.foreground/1")
            );
            assert!(!after_regen.ml_mask_stale);
        }
        other => panic!("expected Applied on wrapped text layer regenerate, got {other:?}"),
    }

    close(&env.engine, &sid);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn m27_2_regenerate_mask_refuses_moved_group_around_wrapped_text() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (bg_id, _) = env.add_solid_rgb_png(64, 64, [100, 150, 200], "bg");
    let (font_id, _) = env.add_blob_item(
        &preset_bytes(FontPreset::Standard),
        "ttf",
        MediaKind::Font,
        "latin",
    );
    let opened = env.open_img(bg_id);
    let sid = opened.session.clone();

    let _ = ml_select(
        &env.env(),
        &sid,
        MlGenerator::Foreground,
        SelectionCombineMode::Replace,
        &full_ivp(),
    )
    .unwrap();
    let text_lid = step(
        &env.env(),
        &sid,
        vec![Step::AddTextLayer {
            font_item_id: font_id,
            fallback_font_item_ids: Vec::new(),
            params: serde_json::to_value(TextRenderParams {
                text: "A".into(),
                font_size: 20.0,
                ..TextRenderParams::default()
            })
            .unwrap(),
            anchor: IPoint { x: 8, y: 8 },
            target: ChainTarget::Root,
            at: None,
            name: Some("文字".into()),
        }],
        &full_vp(),
    )
    .unwrap()
    .created[0];
    let _ = step(
        &env.env(),
        &sid,
        vec![Step::AddLayerMask {
            layer: text_lid,
            init: LayerMaskInit::FromSelection,
        }],
        &full_vp(),
    )
    .unwrap();
    let gid = step(
        &env.env(),
        &sid,
        vec![Step::WrapMaskedLayerForEffects { layer: text_lid }],
        &full_vp(),
    )
    .unwrap()
    .created[0];

    // 親分離グループを移動して恒等条件を崩すと、in_port が透明 g0 へ落ちるため ML 推論前に拒否する
    let moved = step(
        &env.env(),
        &sid,
        vec![Step::SetLayerTransform {
            layer: gid,
            offset: None,
            delta: Some(IPoint { x: 4, y: 2 }),
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap();
    assert_eq!(moved.rejected, None);

    let calls_before = env.provider.calls.load(Ordering::SeqCst);
    let regen = ml_regenerate_mask(&env.env(), &sid, text_lid, &full_vp()).unwrap();
    assert_eq!(
        env.provider.calls.load(Ordering::SeqCst),
        calls_before,
        "透明 g0 に対して ML ワーカーを呼んではならない"
    );
    match regen {
        MlStepOutcome::Failed(p) => {
            assert!(
                p.message.contains("親の分離グループ"),
                "unexpected message: {}",
                p.message
            );
        }
        other => panic!("expected Failed on moved wrapped text regenerate, got {other:?}"),
    }

    close(&env.engine, &sid);
    discard_draft(&env.env(), bg_id).unwrap();
    assert_consistent(&env.lib);
}

fn select_rect(env: &M26Env, sid: &str, x: i64, y: i64, w: u64, h: u64) {
    let out = selection_op(
        &env.env(),
        sid,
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
        },
        &full_ivp(),
    )
    .unwrap();
    assert!(matches!(out, SelectionOpOutcome::Shown(_)), "{out:?}");
}

#[test]
fn ml_inpaint_patch_undo_cache_key_stale_regenerate_and_recipe_rejection() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgba_png(64, 48, [40, 80, 120, 255], "inpaint-base");
    let opened = env.open_img(item_id);
    let sid = opened.session;

    // 1. 選択範囲 A で ml_inpaint → 「修復」パッチレイヤー追加＋選択自動解除
    select_rect(&env, &sid, 8, 8, 12, 10);
    let MlStepOutcome::Applied(step_a) = ml_inpaint(&env.env(), &sid, &full_vp()).unwrap() else {
        panic!("expected Applied for inpaint A");
    };
    assert_eq!(env.provider.patch_calls(), 1);
    assert_eq!(step_a.created.len(), 1);
    let patch_layer_id = step_a.created[0];
    assert!(
        step_a.selection.is_none() || !step_a.selection.as_ref().unwrap().active,
        "修復後に選択範囲が自動解除されるはず"
    );
    let patch_summary = image_view_of(&step_a)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == patch_layer_id)
        .unwrap();
    assert_eq!(patch_summary.name.as_deref(), Some("修復"));
    assert_eq!(
        patch_summary.ml_patch_generator.as_deref(),
        Some("coreml.lama/1")
    );
    assert!(!patch_summary.ml_patch_stale);
    assert_eq!(patch_summary.ml_mask_generator, None);
    assert!(!patch_summary.ml_mask_stale);

    // 2. 単一 Undo でレイヤー削除＋直前の選択範囲 A を同時復元
    let undone = step(&env.env(), &sid, vec![Step::UnifiedUndo], &full_vp()).unwrap();
    assert!(undone.selection.as_ref().is_some_and(|s| s.active));
    assert!(
        !image_view_of(&undone)
            .layers
            .as_ref()
            .unwrap()
            .layers
            .iter()
            .any(|l| l.id == patch_layer_id)
    );

    // 3. 同一選択範囲 A で再実行 → 0019_ml_assets キャッシュヒット（provider 未呼出！）
    let MlStepOutcome::Applied(_step_a_cached) = ml_inpaint(&env.env(), &sid, &full_vp()).unwrap()
    else {
        panic!("expected Applied for cached inpaint A");
    };
    assert_eq!(
        env.provider.patch_calls(),
        1,
        "同一マスク・同一入力はキャッシュヒットしてワーカーを呼ばないはず"
    );

    // 4. Undo → 別選択範囲 B で実行 → 同一 input_digest でも params_json(maskDigest/bbox) が異なるため
    //    キャッシュ衝突せず再推論される（provider 呼出 = 2）。なお A は Redo ブランチから落ちて GC 済みになるため
    //    A・B 両方を同時に重ねた状態では 2 件の edit_ml_assets 行が共存することも確認する。
    let _ = step(&env.env(), &sid, vec![Step::UnifiedUndo], &full_vp()).unwrap();
    select_rect(&env, &sid, 32, 20, 14, 12);
    let MlStepOutcome::Applied(step_b) = ml_inpaint(&env.env(), &sid, &full_vp()).unwrap() else {
        panic!("expected Applied for inpaint B");
    };
    assert_eq!(
        env.provider.patch_calls(),
        2,
        "別マスクは params_json(maskDigest/bbox) が異なるため別エントリで推論されるはず"
    );
    // 同じ文書上へ選択範囲 A も重ねると 2 件の coreml.lama/1 行が共存する
    select_rect(&env, &sid, 8, 8, 12, 10);
    let MlStepOutcome::Applied(_step_ab) = ml_inpaint(&env.env(), &sid, &full_vp()).unwrap() else {
        panic!("expected Applied for inpaint A on top of B");
    };
    let lama_rows: i64 = env
        .lib
        .db()
        .read(|tx| {
            tx.query_row(
                "SELECT COUNT(*) FROM edit_ml_assets WHERE generator = 'coreml.lama/1'",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(lama_rows, 2);
    // A を取り消して B 単体状態へ戻す（後続のレシピ拒否・stale 検知テスト用）
    let _ = step(&env.env(), &sid, vec![Step::UnifiedUndo], &full_vp()).unwrap();
    let patch_b_id = step_b.created[0];
    let calls_before_stale = env.provider.patch_calls();
    let g_head = head_graph(&env.env(), &sid).unwrap();
    let keep_ids: Vec<NodeId> = g_head.nodes.iter().map(|n| n.id).collect();
    let runtime = env.engine.runtime().unwrap();
    let rec_err = recipes::create_from_editor(
        env.lib.db(),
        runtime,
        "LaMa不可",
        "",
        EditorPick {
            graph: &g_head,
            keep: &keep_ids,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    );
    assert!(
        rec_err.is_err(),
        "LaMa 固定パッチレイヤーはレシピ化できないはず"
    );

    // 6. パッチレイヤーの名前・不透明度を変更し、上流（ベース）に露出調整を追加 → ml_patch_stale = true
    let _ = step(
        &env.env(),
        &sid,
        vec![
            Step::SetLayerMeta {
                layer: patch_b_id,
                name: Some(Some("電線消し".into())),
                locked: None,
            },
            Step::SetLayerBlend {
                layer: patch_b_id,
                mode: None,
                opacity: Some(0.8),
                commit_mode: HandleMode::Commit(CommitMode::Step),
            },
        ],
        &full_vp(),
    )
    .unwrap();
    let exposure_step = step(
        &env.env(),
        &sid,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 1.5 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
        &full_vp(),
    )
    .unwrap();
    let patch_after_upstream = image_view_of(&exposure_step)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == patch_b_id)
        .unwrap();
    assert_eq!(
        patch_after_upstream.ml_patch_generator.as_deref(),
        Some("coreml.lama/1")
    );
    assert!(
        patch_after_upstream.ml_patch_stale,
        "上流露出変更で ml_patch_stale が true になるはず"
    );
    assert!(!patch_after_upstream.ml_mask_stale);

    // 7. ml_regenerate_patch → 1 操作で再生成、ml_patch_stale クリア、名前・不透明度を維持
    let MlStepOutcome::Applied(regen_out) =
        ml_regenerate_patch(&env.env(), &sid, patch_b_id, &full_vp()).unwrap()
    else {
        panic!("expected Applied for regenerate patch");
    };
    assert_eq!(env.provider.patch_calls(), calls_before_stale + 1);
    let regen_patch = image_view_of(&regen_out)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == patch_b_id)
        .unwrap();
    assert_eq!(regen_patch.name.as_deref(), Some("電線消し"));
    assert!((regen_patch.opacity - 0.8).abs() < 1e-6);
    assert!(!regen_patch.ml_patch_stale);

    // 1 回の Undo で stale 状態へ戻る
    let undone_regen = step(&env.env(), &sid, vec![Step::UnifiedUndo], &full_vp()).unwrap();
    assert!(
        image_view_of(&undone_regen)
            .layers
            .as_ref()
            .unwrap()
            .layers
            .iter()
            .find(|l| l.id == patch_b_id)
            .unwrap()
            .ml_patch_stale
    );

    close(&env.engine, &sid);
    discard_draft(&env.env(), item_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn ml_inpaint_maps_model_unavailable_to_problem_code() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgba_png(32, 24, [40, 80, 120, 255], "unavail");
    let opened = env.open_img(item_id);
    let sid = opened.session;
    select_rect(&env, &sid, 4, 4, 8, 8);

    for corrupt in [false, true] {
        env.provider.set_patch_unavailable(Some((
            corrupt,
            if corrupt {
                "破損".into()
            } else {
                "未導入".into()
            },
        )));
        let out = ml_inpaint(&env.env(), &sid, &full_vp()).unwrap();
        match out {
            MlStepOutcome::Failed(p) => {
                assert_eq!(p.code, ProblemCode::ModelUnavailable);
            }
            other => panic!("expected ModelUnavailable Failed, got {other:?}"),
        }
    }

    close(&env.engine, &sid);
    discard_draft(&env.env(), item_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn ml_inpaint_timeline_single_entry_and_move_patch_stale_roundtrip() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgba_png(64, 48, [40, 80, 120, 255], "move-stale");
    let opened = env.open_img(item_id);
    let sid = opened.session;

    select_rect(&env, &sid, 10, 10, 12, 10);
    let editor = env.engine.editor_for(&sid).unwrap();
    let before_len = editor
        .lock_state()
        .as_ref()
        .unwrap()
        .selection
        .timeline_undo_len();

    let MlStepOutcome::Applied(applied) = ml_inpaint(&env.env(), &sid, &full_vp()).unwrap() else {
        panic!("expected Applied");
    };
    let after_len = editor
        .lock_state()
        .as_ref()
        .unwrap()
        .selection
        .timeline_undo_len();
    assert_eq!(
        after_len,
        before_len + 1,
        "ml_inpaint は統合タイムラインへ TimelineEntry::Apply 1 件だけ投入するはず"
    );
    let patch_id = applied.created[0];

    // 正方向へ移動 → 即座に ml_patch_stale = true
    let moved_pos = step(
        &env.env(),
        &sid,
        vec![Step::SetLayerTransform {
            layer: patch_id,
            offset: Some(IPoint { x: 4, y: 3 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap();
    assert!(
        image_view_of(&moved_pos)
            .layers
            .as_ref()
            .unwrap()
            .layers
            .iter()
            .find(|l| l.id == patch_id)
            .unwrap()
            .ml_patch_stale
    );

    // 元位置 (0, 0) へ戻す → ml_patch_stale = false
    let moved_back = step(
        &env.env(),
        &sid,
        vec![Step::SetLayerTransform {
            layer: patch_id,
            offset: Some(IPoint { x: 0, y: 0 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap();
    assert!(
        !image_view_of(&moved_back)
            .layers
            .as_ref()
            .unwrap()
            .layers
            .iter()
            .find(|l| l.id == patch_id)
            .unwrap()
            .ml_patch_stale
    );

    // 負方向へ移動 → stale → 再生成でクリア
    let moved_neg = step(
        &env.env(),
        &sid,
        vec![Step::SetLayerTransform {
            layer: patch_id,
            offset: Some(IPoint { x: -2, y: -1 }),
            delta: None,
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap();
    assert!(
        image_view_of(&moved_neg)
            .layers
            .as_ref()
            .unwrap()
            .layers
            .iter()
            .find(|l| l.id == patch_id)
            .unwrap()
            .ml_patch_stale
    );
    let MlStepOutcome::Applied(regen) =
        ml_regenerate_patch(&env.env(), &sid, patch_id, &full_vp()).unwrap()
    else {
        panic!("expected Applied after move regenerate");
    };
    assert!(
        !image_view_of(&regen)
            .layers
            .as_ref()
            .unwrap()
            .layers
            .iter()
            .find(|l| l.id == patch_id)
            .unwrap()
            .ml_patch_stale
    );

    close(&env.engine, &sid);
    discard_draft(&env.env(), item_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn ml_inpaint_isolated_group_identity_and_moved_rejection() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgba_png(64, 48, [40, 80, 120, 255], "iso-patch");
    let opened = env.open_img(item_id);
    let sid = opened.session;

    select_rect(&env, &sid, 8, 8, 12, 10);
    let MlStepOutcome::Applied(applied) = ml_inpaint(&env.env(), &sid, &full_vp()).unwrap() else {
        panic!("expected Applied");
    };
    let patch_id = applied.created[0];

    // 修復パッチをグループ化（既定 PassThrough → IsolatedGroup へ切替）
    let grouped = step(
        &env.env(),
        &sid,
        vec![Step::GroupLayers {
            layers: vec![patch_id],
            name: Some("修復グループ".into()),
            pass_through: true,
        }],
        &full_vp(),
    )
    .unwrap();
    let gid = grouped.created[0];
    let iso = step(
        &env.env(),
        &sid,
        vec![Step::SetLayerBlend {
            layer: gid,
            mode: Some(super::layers::LayerMode::Blend(
                kura_engine::ops::layer::blend::LayerBlendMode::Normal,
            )),
            opacity: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap();
    let patch_in_iso = image_view_of(&iso)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == patch_id)
        .unwrap();
    assert_eq!(
        patch_in_iso.ml_patch_generator.as_deref(),
        Some("coreml.lama/1")
    );
    assert!(!patch_in_iso.ml_patch_stale);

    // 恒等 IsolatedGroup 内での再生成：ルート露出変更でキャッシュミスを起こし、
    // 透明黒 [0,0,0,0] ではなく実 RGB（露出後の明るい非透明色）が渡ることを検証！
    let _ = step(
        &env.env(),
        &sid,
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
        &full_vp(),
    )
    .unwrap();
    let _ = env.provider.last_patch_rgba.lock().unwrap().take();
    let MlStepOutcome::Applied(_) =
        ml_regenerate_patch(&env.env(), &sid, patch_id, &full_vp()).unwrap()
    else {
        panic!("expected Applied inside identity IsolatedGroup");
    };
    let rgba = env
        .provider
        .last_patch_rgba
        .lock()
        .unwrap()
        .clone()
        .unwrap();
    assert_eq!(rgba[3], 255);
    assert!(
        rgba[0] > 40 && rgba[1] > 80 && rgba[2] > 120,
        "恒等 IsolatedGroup 内で露出後の実 RGB が渡っていません: {:?}",
        &rgba[..4]
    );

    // グループを移動（非恒等）→ 再生成は透明 g0 へ誤推論せず明示拒否
    let _ = step(
        &env.env(),
        &sid,
        vec![Step::SetLayerTransform {
            layer: gid,
            offset: None,
            delta: Some(IPoint { x: 4, y: 2 }),
            resize: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
        &full_vp(),
    )
    .unwrap();
    let calls_before = env.provider.patch_calls();
    match ml_regenerate_patch(&env.env(), &sid, patch_id, &full_vp()).unwrap() {
        MlStepOutcome::Failed(p) => {
            assert!(
                p.message.contains("分離グループ"),
                "unexpected: {}",
                p.message
            );
        }
        other => panic!("expected Failed on moved IsolatedGroup, got {other:?}"),
    }
    assert_eq!(env.provider.patch_calls(), calls_before);

    close(&env.engine, &sid);
    discard_draft(&env.env(), item_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn ml_inpaint_dim_at_most_trim_alpha_and_provisional_rejection() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (w, h) = (320u32, 240u32);
    let mut rows = vec![0u8; (w * h * 4) as usize];
    for y in 16..224 {
        for x in 16..304 {
            let off = ((y * w + x) * 4) as usize;
            rows[off] = 80;
            rows[off + 1] = 160;
            rows[off + 2] = 220;
            rows[off + 3] = 255;
        }
    }
    let px = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &rows).unwrap();
    let val = Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }));
    let png = CodecSet::pinned()
        .encode_bytes(&val, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0;
    let (item_id, _) = env.add_blob_item(&png, "png", MediaKind::Image, "trim-alpha");
    let opened = env.open_img(item_id);
    let sid = opened.session;

    // image.trim_alpha を入れて Dim::AtMost 文書にする
    let trim_out = step(
        &env.env(),
        &sid,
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
        &full_vp(),
    )
    .unwrap();
    assert_eq!(trim_out.rejected, None);
    assert_eq!(image_view_of(&trim_out).canvas, (288, 208));

    // provisional 中は ml_inpaint / ml_regenerate_patch ともに Conflict 拒否
    select_rect(&env, &sid, 4, 4, 8, 8);
    let _ = step(
        &env.env(),
        &sid,
        vec![Step::Preview {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.5 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
        }],
        &full_vp(),
    )
    .unwrap();
    match ml_inpaint(&env.env(), &sid, &full_vp()).unwrap() {
        MlStepOutcome::Failed(p) => assert_eq!(p.code, ProblemCode::Conflict),
        other => panic!("expected Conflict during provisional, got {other:?}"),
    }
    let _ = step(&env.env(), &sid, vec![Step::CancelPreview], &full_vp()).unwrap();

    // Dim::AtMost 確定文書での ml_inpaint → 縮小表示 (level > 0) でも ml_patch_generator 保持
    let downscaled_vp = Viewport::Image(ImageViewport {
        frame: 0,
        rect: None,
        scale: 0.25,
        interacting: true,
        focus: None,
    });
    select_rect(&env, &sid, 4, 4, 10, 8);
    let MlStepOutcome::Applied(inpainted) = ml_inpaint(&env.env(), &sid, &downscaled_vp).unwrap()
    else {
        panic!("expected Applied on Dim::AtMost");
    };
    let patch_id = inpainted.created[0];
    let inpainted_view = image_view_of(&inpainted);
    let p_summary = inpainted_view
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == patch_id)
        .unwrap();
    assert_eq!(
        p_summary.ml_patch_generator.as_deref(),
        Some("coreml.lama/1")
    );
    assert!(!p_summary.ml_patch_stale);
    // `view_level` は `Dim::AtMost` を常に level 0 として扱う（`view.rs` 規約）ため、
    // `step.rs` が描画後・`build_layer_tree` 前に `remember_resolved_size` していることで
    // 新規 `rev` 初回表示でも `ml_patch_generator`／`ml_patch_stale` が欠落しないことを下で検証する。
    assert_eq!(inpainted_view.level, 0);

    // さらに `resolved_sizes` が空の状態から `st.remember_resolved_size` を経由しても保持されることを確認するため、
    // 上流 adjust.exposure 追加（新規 `rev`）直後の初回表示で `ml_patch_generator` 保持＋`ml_patch_stale == true` を検証
    let exposed = step(
        &env.env(),
        &sid,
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
        &downscaled_vp,
    )
    .unwrap();
    let exposed_layer = image_view_of(&exposed)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == patch_id)
        .unwrap();
    assert_eq!(
        exposed_layer.ml_patch_generator.as_deref(),
        Some("coreml.lama/1")
    );
    assert!(exposed_layer.ml_patch_stale);

    let MlStepOutcome::Applied(regen_dim) =
        ml_regenerate_patch(&env.env(), &sid, patch_id, &downscaled_vp).unwrap()
    else {
        panic!("expected Applied regenerate on Dim::AtMost");
    };
    let regen_layer = image_view_of(&regen_dim)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == patch_id)
        .unwrap();
    assert_eq!(
        regen_layer.ml_patch_generator.as_deref(),
        Some("coreml.lama/1")
    );
    assert!(!regen_layer.ml_patch_stale);

    // provisional 中の ml_regenerate_patch も Conflict 拒否
    let _ = step(
        &env.env(),
        &sid,
        vec![Step::Preview {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.25 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
        }],
        &full_vp(),
    )
    .unwrap();
    match ml_regenerate_patch(&env.env(), &sid, patch_id, &full_vp()).unwrap() {
        MlStepOutcome::Failed(p) => assert_eq!(p.code, ProblemCode::Conflict),
        other => panic!("expected Conflict on provisional regenerate, got {other:?}"),
    }

    close(&env.engine, &sid);
    discard_draft(&env.env(), item_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn ml_inpaint_supports_rgba16_indexed8_and_display_p3_icc() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (w, h) = (24u32, 16u32);

    // 1. Rgba16
    let mut rows16 = Vec::with_capacity((w * h * 8) as usize);
    for _ in 0..(w * h) {
        for c in [16_384u16, 32_768, 49_152, 65_535] {
            rows16.extend_from_slice(&c.to_le_bytes());
        }
    }
    let px16 = Raster::from_rows(w, h, PixelFormat::Rgba16, None, &rows16).unwrap();
    let png16 = CodecSet::pinned()
        .encode_bytes(
            &Value::Image(Arc::new(Image {
                px: px16,
                meta: ImageMeta::default(),
            })),
            "png",
            &json!({}),
            &NoMonitor,
        )
        .unwrap()
        .0;
    let (id16, _) = env.add_blob_item(&png16, "png", MediaKind::Image, "rgba16");
    let s16 = env.open_img(id16).session;
    select_rect(&env, &s16, 4, 4, 8, 8);
    assert!(matches!(
        ml_inpaint(&env.env(), &s16, &full_vp()).unwrap(),
        MlStepOutcome::Applied(_)
    ));
    close(&env.engine, &s16);
    discard_draft(&env.env(), id16).unwrap();

    // 2. Indexed8
    let palette = kura_engine::value::Palette {
        colors: vec![[30, 60, 90, 255], [200, 100, 50, 255]],
    };
    let idx_rows = vec![0u8; (w * h) as usize];
    let px_idx = Raster::from_rows(w, h, PixelFormat::Indexed8, Some(palette), &idx_rows).unwrap();
    let png_idx = CodecSet::pinned()
        .encode_bytes(
            &Value::Image(Arc::new(Image {
                px: px_idx,
                meta: ImageMeta::default(),
            })),
            "png",
            &json!({}),
            &NoMonitor,
        )
        .unwrap()
        .0;
    let (id_idx, _) = env.add_blob_item(&png_idx, "png", MediaKind::Image, "indexed8");
    let s_idx = env.open_img(id_idx).session;
    select_rect(&env, &s_idx, 4, 4, 8, 8);
    assert!(matches!(
        ml_inpaint(&env.env(), &s_idx, &full_vp()).unwrap(),
        MlStepOutcome::Applied(_)
    ));
    close(&env.engine, &s_idx);
    discard_draft(&env.env(), id_idx).unwrap();

    // 3. DisplayP3（ICC 保持＋MlColorSpace::DisplayP3 伝達）
    let (id_p3, _) = env.add_p3_exif_dpi_png(w, h, "p3-inpaint");
    let s_p3 = env.open_img(id_p3).session;
    select_rect(&env, &s_p3, 4, 4, 8, 8);
    let MlStepOutcome::Applied(p3_step) = ml_inpaint(&env.env(), &s_p3, &full_vp()).unwrap() else {
        panic!("expected Applied on DisplayP3");
    };
    assert_eq!(
        *env.provider.last_patch_color_space.lock().unwrap(),
        Some(crate::ml_worker::MlColorSpace::DisplayP3)
    );
    assert_eq!(
        image_view_of(&p3_step).color_space,
        DisplayColorSpace::DisplayP3
    );
    close(&env.engine, &s_p3);
    discard_draft(&env.env(), id_p3).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn ml_inpaint_budget_and_arbiter_lock_order() {
    // 1. 厳しい予算上限で初回 ml_inpaint（およびキャッシュヒット／再生成）が TooLarge 拒否される
    let env_tight = M26Env::with_budget(FakeMode::DistinctByGenerator, Some(512 * 1024));
    let (id_tl, _) = env_tight.add_solid_rgba_png(256, 256, [50, 100, 150, 255], "inpaint-tl");
    let s_tl = env_tight.open_img(id_tl).session;
    select_rect(&env_tight, &s_tl, 16, 16, 32, 32);
    let tight_before = env_tight.engine.runtime().unwrap().budget().used().unwrap();
    match ml_inpaint(&env_tight.env(), &s_tl, &full_vp()).unwrap() {
        MlStepOutcome::Failed(p) => assert_eq!(p.code, ProblemCode::TooLarge),
        other => panic!("expected TooLarge on tight budget, got {other:?}"),
    }
    assert!(
        env_tight.engine.runtime().unwrap().budget().used().unwrap() <= tight_before,
        "予算超過拒否後に ml_inpaint のリースが残ってはいけません"
    );
    close(&env_tight.engine, &s_tl);
    discard_draft(&env_tight.env(), id_tl).unwrap();

    // 2. MlArbiter 待機中は MemoryBudget リースを一切保持していないこと
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (id, _) = env.add_solid_rgba_png(64, 48, [40, 80, 120, 255], "arbiter-order");
    let sid = env.open_img(id).session;
    select_rect(&env, &sid, 8, 8, 12, 10);
    let wait_before = env.engine.runtime().unwrap().budget().used().unwrap();

    let arbiter_slot = env
        .engine
        .ml_arbiter()
        .acquire(crate::edit::services::MlPriority::Interactive, &NoMonitor)
        .unwrap();
    let lib = Arc::clone(&env.lib);
    let jobs = Arc::clone(&env.jobs);
    let engine = Arc::clone(&env.engine);
    let sid_bg = sid.clone();
    let h = std::thread::spawn(move || {
        let e = EditorEnv {
            library: &lib,
            jobs: &jobs,
            engine: &engine,
        };
        ml_inpaint(&e, &sid_bg, &full_vp())
    });
    std::thread::sleep(Duration::from_millis(80));
    assert!(
        env.engine.runtime().unwrap().budget().used().unwrap() <= wait_before,
        "MlArbiter 待機中は ml_inpaint の MemoryBudget リースを保持してはならない"
    );
    drop(arbiter_slot);
    assert!(matches!(
        h.join().unwrap().unwrap(),
        MlStepOutcome::Applied(_)
    ));
    close(&env.engine, &sid);
    discard_draft(&env.env(), id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn ml_inpaint_op_id_cancel_isolation() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgba_png(32, 24, [40, 80, 120, 255], "op-cancel");
    let sid = env.open_img(item_id).session;
    select_rect(&env, &sid, 4, 4, 8, 8);

    // 1. 事前キャンセル記録された op_id=101 は起動直後に即座に Canceled になる
    assert!(!cancel_ml_op(&env.env(), &sid, Some(101)));
    let early = ml_inpaint_with_op(&env.env(), &sid, &full_vp(), Some(101)).unwrap();
    assert!(matches!(early, MlStepOutcome::Canceled), "{early:?}");
    assert_eq!(env.provider.patch_calls(), 0);

    // 2. 実行中の op_id=202 に対して古い op_id=101 の遅延キャンセルが届いても中止されない
    let (entered_rx, release_tx) = env.provider.set_barrier();
    let lib = Arc::clone(&env.lib);
    let jobs = Arc::clone(&env.jobs);
    let engine = Arc::clone(&env.engine);
    let sid_bg = sid.clone();
    let h = std::thread::spawn(move || {
        let e = EditorEnv {
            library: &lib,
            jobs: &jobs,
            engine: &engine,
        };
        ml_inpaint_with_op(&e, &sid_bg, &full_vp(), Some(202))
    });
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!cancel_ml_op(&env.env(), &sid, Some(101)));
    release_tx.send(()).unwrap();
    env.provider.clear_barrier();
    assert!(matches!(
        h.join().unwrap().unwrap(),
        MlStepOutcome::Applied(_)
    ));

    close(&env.engine, &sid);
    discard_draft(&env.env(), item_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn ml_inpaint_and_regenerate_patch_rejected_in_recipe_mode() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgba_png(32, 24, [40, 80, 120, 255], "recipe-guard");
    let opened = env.open_img(item_id);
    let sid = opened.session;
    let _ = step(
        &env.env(),
        &sid,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.25 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
        &full_vp(),
    )
    .unwrap();
    let g = head_graph(&env.env(), &sid).unwrap();
    let keep: Vec<NodeId> = g.nodes.iter().map(|n| n.id).collect();
    let runtime = env.engine.runtime().unwrap();
    let recipe_id = recipes::create_from_editor(
        env.lib.db(),
        runtime,
        "修復拒否テスト",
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
    close(&env.engine, &sid);
    discard_draft(&env.env(), item_id).unwrap();

    let sample = open_recipe(
        &env.env(),
        &OpenRequest {
            item_id,
            viewport: full_vp(),
            from_draft: false,
            flatten_layers: false,
        },
        recipe_id,
    )
    .unwrap();
    let calls_before = env.provider.patch_calls();
    select_rect(&env, &sample.session, 4, 4, 8, 8);
    match ml_inpaint(&env.env(), &sample.session, &full_vp()).unwrap() {
        MlStepOutcome::Failed(p) => assert!(
            p.message.contains("レシピ見本モード"),
            "unexpected: {}",
            p.message
        ),
        other => panic!("expected recipe mode rejection for inpaint, got {other:?}"),
    }
    match ml_regenerate_patch(&env.env(), &sample.session, NodeId(10), &full_vp()).unwrap() {
        MlStepOutcome::Failed(p) => assert!(
            p.message.contains("レシピ見本モード"),
            "unexpected: {}",
            p.message
        ),
        other => panic!("expected recipe mode rejection for regenerate, got {other:?}"),
    }
    assert_eq!(env.provider.patch_calls(), calls_before);

    close(&env.engine, &sample.session);
    assert_consistent(&env.lib);
}

// ===== M32b-3: SAM 2.1 クリック選択（`coreml.sam2/1`）受け入れテスト =====

#[test]
fn ml_sam_select_caches_embedding_and_assets_supports_modes_undo_and_feeds_lama_inpaint() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgba_png(64, 48, [40, 80, 120, 255], "sam-click");
    let sid = env.open_img(item_id).session;

    let p1 = [sam2::SamPoint {
        x: 20.0,
        y: 24.0,
        positive: true,
    }];
    let p2 = [
        sam2::SamPoint {
            x: 20.0,
            y: 24.0,
            positive: true,
        },
        sam2::SamPoint {
            x: 22.0,
            y: 24.0,
            positive: false,
        },
    ];

    // 1. 初回クリック：Stage 1 エンコード + Stage 2 デコードが各 1 回実行され、FixedMask 選択が 1 回の Undo で投入される
    let ivp = full_vp().image();
    let s1 =
        match ml_sam_select(&env.env(), &sid, &p1, SelectionCombineMode::Replace, &ivp).unwrap() {
            MlSelectOutcome::Applied(sum) => sum,
            other => panic!("expected Applied on 1st SAM click, got {other:?}"),
        };
    assert!(s1.active && !s1.empty);
    assert!(s1.can_undo);
    assert_eq!(env.provider.sam_encode_calls(), 1);
    assert_eq!(env.provider.sam_decode_calls(), 1);
    assert!(sam2::embedding_cache_root(&env.lib.layout().staging_dir()).is_dir());

    // 2. 2 回目クリック（別点列）：8 MiB 埋め込みキャッシュを再利用（encode_calls == 1, decode_calls == 2）
    let s2 =
        match ml_sam_select(&env.env(), &sid, &p2, SelectionCombineMode::Replace, &ivp).unwrap() {
            MlSelectOutcome::Applied(sum) => sum,
            other => panic!("expected Applied on 2nd SAM click, got {other:?}"),
        };
    assert!(s2.active && !s2.empty);
    assert_eq!(env.provider.sam_encode_calls(), 1);
    assert_eq!(env.provider.sam_decode_calls(), 2);

    // 3. 同一クリック点列の再実行：edit_ml_assets キャッシュにヒットし encode も decode も増えない
    let _s2_cached =
        match ml_sam_select(&env.env(), &sid, &p2, SelectionCombineMode::Replace, &ivp).unwrap() {
            MlSelectOutcome::Applied(sum) => sum,
            other => panic!("expected cached Applied on repeated SAM points, got {other:?}"),
        };
    assert_eq!(env.provider.sam_encode_calls(), 1);
    assert_eq!(env.provider.sam_decode_calls(), 2);

    // 4. Add / Subtract / Intersect 合成モードが動作すること
    let p_right = [sam2::SamPoint {
        x: 44.0,
        y: 24.0,
        positive: true,
    }];
    let s_add =
        match ml_sam_select(&env.env(), &sid, &p_right, SelectionCombineMode::Add, &ivp).unwrap() {
            MlSelectOutcome::Applied(sum) => sum,
            other => panic!("expected Applied for Add mode, got {other:?}"),
        };
    assert!(s_add.bounds.unwrap().w > s2.bounds.unwrap().w);
    let _s_sub = match ml_sam_select(
        &env.env(),
        &sid,
        &p_right,
        SelectionCombineMode::Subtract,
        &ivp,
    )
    .unwrap()
    {
        MlSelectOutcome::Applied(sum) => sum,
        other => panic!("expected Applied for Subtract mode, got {other:?}"),
    };
    let _s_inter = match ml_sam_select(&env.env(), &sid, &p1, SelectionCombineMode::Intersect, &ivp)
        .unwrap()
    {
        MlSelectOutcome::Applied(sum) => sum,
        other => panic!("expected Applied for Intersect mode, got {other:?}"),
    };

    // 5. Undo で 1 つ前へ戻せる
    let undone = match selection_op(&env.env(), &sid, SelectionOp::Undo, &ivp).unwrap() {
        SelectionOpOutcome::Shown(sum) => sum,
        other => panic!("expected Shown on selection undo, got {other:?}"),
    };
    assert!(undone.active);

    // 6. SAM 2.1 の選択範囲からそのまま LaMa 内容に応じた修復（ml_inpaint）へ連結できること
    let inpaint_out = match ml_inpaint(&env.env(), &sid, &full_vp()).unwrap() {
        MlStepOutcome::Applied(out) => out,
        other => panic!("expected Applied for LaMa inpaint after SAM2 select, got {other:?}"),
    };
    assert_eq!(env.provider.patch_calls(), 1);
    let layers = image_view_of(&inpaint_out).layers.as_ref().unwrap();
    assert!(
        layers
            .layers
            .iter()
            .any(|l| l.ml_patch_generator.as_deref() == Some("coreml.lama/1"))
    );

    // 7. エディタ閉鎖時に staging/sam2-emb/ が自動掃除されること
    close(&env.engine, &sid);
    assert!(!sam2::embedding_cache_root(&env.lib.layout().staging_dir()).exists());
    discard_draft(&env.env(), item_id).unwrap();
    assert_consistent(&env.lib);
}

#[test]
fn ml_sam_select_handles_dim_at_most_and_rejects_provisional_recipe_and_bad_points() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (w, h) = (120u32, 80u32);
    let mut rows = vec![0u8; (w * h * 4) as usize];
    for y in 10..70 {
        for x in 10..110 {
            let off = ((y * w + x) * 4) as usize;
            rows[off] = 60;
            rows[off + 1] = 140;
            rows[off + 2] = 200;
            rows[off + 3] = 255;
        }
    }
    let px = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &rows).unwrap();
    let val = Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }));
    let png = CodecSet::pinned()
        .encode_bytes(&val, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0;
    let (item_id, _) = env.add_blob_item(&png, "png", MediaKind::Image, "sam-trim");
    let sid = env.open_img(item_id).session;

    // 1. image.trim_alpha で Dim::AtMost（実寸 100×60）にする
    let trim_out = step(
        &env.env(),
        &sid,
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
        &full_vp(),
    )
    .unwrap();
    assert_eq!(image_view_of(&trim_out).canvas, (100, 60));

    // 2. provisional 中は Conflict で拒否
    let _ = step(
        &env.env(),
        &sid,
        vec![Step::Preview {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.4 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
        }],
        &full_vp(),
    )
    .unwrap();
    let ivp = full_vp().image();
    match ml_sam_select(
        &env.env(),
        &sid,
        &[sam2::SamPoint {
            x: 50.0,
            y: 30.0,
            positive: true,
        }],
        SelectionCombineMode::Replace,
        &ivp,
    )
    .unwrap()
    {
        MlSelectOutcome::Failed(p) => assert_eq!(p.code, ProblemCode::Conflict),
        other => panic!("expected Conflict during provisional, got {other:?}"),
    }
    let _ = step(&env.env(), &sid, vec![Step::CancelPreview], &full_vp()).unwrap();

    // 3. Dim::AtMost 上で SAM 2.1 が成功し、範囲外・点数 0・15 点・NaN は Invalid で拒否される
    let ok = ml_sam_select(
        &env.env(),
        &sid,
        &[sam2::SamPoint {
            x: 50.0,
            y: 30.0,
            positive: true,
        }],
        SelectionCombineMode::Replace,
        &ivp,
    )
    .unwrap();
    assert!(matches!(ok, MlSelectOutcome::Applied(_)), "{ok:?}");

    let bad_cases: Vec<Vec<sam2::SamPoint>> = vec![
        vec![],
        (0..15)
            .map(|i| sam2::SamPoint {
                x: i as f32,
                y: 10.0,
                positive: true,
            })
            .collect(),
        vec![sam2::SamPoint {
            x: f32::NAN,
            y: 10.0,
            positive: true,
        }],
        vec![sam2::SamPoint {
            x: 110.0, // 実寸 100×60 の外
            y: 30.0,
            positive: true,
        }],
    ];
    for pts in bad_cases {
        match ml_sam_select(&env.env(), &sid, &pts, SelectionCombineMode::Replace, &ivp).unwrap() {
            MlSelectOutcome::Failed(p) => assert_eq!(p.code, ProblemCode::Invalid),
            other => panic!("expected Invalid for bad points, got {other:?}"),
        }
    }

    // 4. op_id 事前キャンセルが即 Canceled を返すこと
    assert!(!cancel_ml_op(&env.env(), &sid, Some(777)));
    let canceled = ml_sam_select_with_op(
        &env.env(),
        &sid,
        &[sam2::SamPoint {
            x: 40.0,
            y: 30.0,
            positive: true,
        }],
        SelectionCombineMode::Replace,
        &ivp,
        Some(777),
    )
    .unwrap();
    assert!(
        matches!(canceled, MlSelectOutcome::Canceled),
        "{canceled:?}"
    );

    // 5. レシピ見本モードでは Invalid で拒否
    let g = head_graph(&env.env(), &sid).unwrap();
    let keep: Vec<NodeId> = g.nodes.iter().map(|n| n.id).collect();
    let recipe_id = recipes::create_from_editor(
        env.lib.db(),
        env.engine.runtime().unwrap(),
        "SAM拒否レシピ",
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
    close(&env.engine, &sid);
    discard_draft(&env.env(), item_id).unwrap();

    let sample = open_recipe(
        &env.env(),
        &OpenRequest {
            item_id,
            viewport: full_vp(),
            from_draft: false,
            flatten_layers: false,
        },
        recipe_id,
    )
    .unwrap();
    match ml_sam_select(
        &env.env(),
        &sample.session,
        &[sam2::SamPoint {
            x: 50.0,
            y: 30.0,
            positive: true,
        }],
        SelectionCombineMode::Replace,
        &ivp,
    )
    .unwrap()
    {
        MlSelectOutcome::Failed(p) => assert_eq!(p.code, ProblemCode::Invalid),
        other => panic!("expected recipe mode rejection for SAM2, got {other:?}"),
    }
    close(&env.engine, &sample.session);
    assert_consistent(&env.lib);
}

#[test]
fn ml_sam_mask_layer_origin_regenerate_and_recipe_rejection() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgba_png(64, 48, [40, 80, 120, 255], "sam-mask-layer");
    let sid = env.open_img(item_id).session;

    // 1. SAM 2.1 で選択範囲を作成
    let ivp = full_vp().image();
    let sel = ml_sam_select(
        &env.env(),
        &sid,
        &[sam2::SamPoint {
            x: 32.0,
            y: 24.0,
            positive: true,
        }],
        SelectionCombineMode::Replace,
        &ivp,
    )
    .unwrap();
    assert!(matches!(sel, MlSelectOutcome::Applied(_)));

    // 2. 調整レイヤーを追加して SAM 選択からマスクを付与 → origin が coreml.sam2/1 になること
    let adj_out = step(
        &env.env(),
        &sid,
        vec![Step::AddAdjustmentLayer {
            target: ChainTarget::Root,
            at: None,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            name: Some("露出".into()),
            attach_selection: false,
        }],
        &full_vp(),
    )
    .unwrap();
    let layer_id = adj_out.created[0];
    let masked_out = step(
        &env.env(),
        &sid,
        vec![Step::AddLayerMask {
            layer: layer_id,
            init: LayerMaskInit::FromSelection,
        }],
        &full_vp(),
    )
    .unwrap();
    let layer_info = image_view_of(&masked_out)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == layer_id)
        .unwrap()
        .clone();
    assert_eq!(
        layer_info.ml_mask_generator.as_deref(),
        Some("coreml.sam2/1")
    );
    assert!(!layer_info.ml_mask_stale);

    // 3. recipes::create_from_editor は SAM 2.1 マスク（一括非対応・画像固有座標）をクリーンに拒否すること
    let g_with_sam = head_graph(&env.env(), &sid).unwrap();
    let keep_all: Vec<NodeId> = g_with_sam.nodes.iter().map(|n| n.id).collect();
    let rec_err = recipes::create_from_editor(
        env.lib.db(),
        env.engine.runtime().unwrap(),
        "SAMマスクは保存不可",
        "",
        EditorPick {
            graph: &g_with_sam,
            keep: &keep_all,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap_err();
    assert!(
        matches!(rec_err, CoreError::Invalid(_)),
        "expected Invalid rejecting SAM2 mask in recipe, got {rec_err:?}"
    );

    // 4. 下地を変更して stale 化 → ml_regenerate_mask が保存済みクリック座標で再推論し新鮮化すること
    let _ = step(
        &env.env(),
        &sid,
        vec![Step::AddAdjustmentLayer {
            target: ChainTarget::Root,
            at: Some(0),
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 2.0 }),
            name: Some("下地明化".into()),
            attach_selection: false,
        }],
        &full_vp(),
    )
    .unwrap();
    let dec_before = env.provider.sam_decode_calls();
    let regen = match ml_regenerate_mask(&env.env(), &sid, layer_id, &full_vp()).unwrap() {
        MlStepOutcome::Applied(out) => out,
        other => panic!("expected Applied on SAM2 ml_regenerate_mask, got {other:?}"),
    };
    assert_eq!(env.provider.sam_decode_calls(), dec_before + 1);
    let refreshed = image_view_of(&regen)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == layer_id)
        .unwrap();
    assert_eq!(
        refreshed.ml_mask_generator.as_deref(),
        Some("coreml.sam2/1")
    );
    assert!(!refreshed.ml_mask_stale);

    close(&env.engine, &sid);
    discard_draft(&env.env(), item_id).unwrap();
    assert_consistent(&env.lib);
}

fn selection_pixel_at(engine: &EngineServices, sid: &str, x: u32, y: u32) -> u8 {
    let ed = engine.editor_for(sid).unwrap();
    let pub_guard = ed.lock_published();
    let Some(sel) = pub_guard.selection_now.as_ref() else {
        return 0;
    };
    let Some(rect) = sel.value.frame_rect(0) else {
        return 0;
    };
    if x >= rect.w || y >= rect.h || sel.value.is_zero_tile(0, 0, 0) {
        return 0;
    }
    let bytes = sel.value.tile(0, 0, 0).unwrap();
    if sel.value.format() == Some(PixelFormat::Gray16) {
        let off = ((y as usize) * (rect.w as usize) + (x as usize)) * 2;
        if off + 1 >= bytes.len() {
            return 0;
        }
        let v16 = u16::from_le_bytes([bytes[off], bytes[off + 1]]);
        ((u32::from(v16) * 255 + 32768) / 65535) as u8
    } else {
        let idx = (y as usize) * (rect.w as usize) + (x as usize);
        bytes.get(idx).copied().unwrap_or(0)
    }
}

fn set_rect_selection(
    env: &M26Env,
    sid: &str,
    x: i64,
    y: i64,
    w: u64,
    h: u64,
    ivp: &ImageViewport,
) {
    let res = selection_op(
        &env.env(),
        sid,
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
            antialias: false,
            combine: SelectionCombineMode::Replace,
            preview: false,
        },
        ivp,
    )
    .unwrap();
    assert!(matches!(res, SelectionOpOutcome::Shown(_)), "{res:?}");
}

/// H1 回帰：
/// - 空選択（`S0 == None`）での `Subtract` / `Intersect` はワーカー起動前に `Invalid` で拒否されること。
/// - `Replace` / `Add` / `Subtract` / `Intersect` 全 4 モードで、毎クリックが直前 SAM 結果の累積ではなく
///   常に `combine(S0, SAM(allPoints))` で評価され、負例クリック・ピン削除で画素厳密に絞り込めること。
/// - `ml_sam_end(restore_base = true)` で開始前 `S0` へ画素厳密に復元でき、Undo/Redo も整合すること。
#[test]
fn ml_sam_h1_all_four_modes_combine_against_s0_and_restore_base_pixel_exact() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    // R=10 (< 32) でフェイクデコーダの shift == 0（点中心ど中央：+ 半径 5、- 半径 3）
    let (item_id, _) = env.add_solid_rgba_png(64, 48, [10, 80, 120, 255], "sam-h1-modes");
    let sid = env.open_img(item_id).session;
    let ivp = full_vp().image();

    let p1 = sam2::SamPoint {
        x: 32.0,
        y: 24.0,
        positive: true,
    };
    let p2_neg = sam2::SamPoint {
        x: 35.0,
        y: 24.0,
        positive: false,
    };
    let p3_pos = sam2::SamPoint {
        x: 42.0,
        y: 24.0,
        positive: true,
    };

    // 1. 空選択 S0 == None での Subtract / Intersect は推論前に即時拒否（encode/decode 0 回）
    for mode in [
        SelectionCombineMode::Subtract,
        SelectionCombineMode::Intersect,
    ] {
        match ml_sam_select(&env.env(), &sid, &[p1], mode, &ivp).unwrap() {
            MlSelectOutcome::Failed(p) => assert_eq!(p.code, ProblemCode::Invalid),
            other => panic!("expected Invalid on empty S0 for {mode:?}, got {other:?}"),
        }
    }
    assert_eq!(env.provider.sam_encode_calls(), 0);
    assert_eq!(env.provider.sam_decode_calls(), 0);

    // 2. Add モード（S0 = 左端矩形 [0..16, 0..48]）：
    //    [p1+] → (35,24)=255、[p1+, p2-] → (35,24)=0（M1 のはみ出しが削れる！）かつ S0 画素 (8,24)=255 保持、
    //    ピン削除 [p1+] → (35,24)=255 復帰、ml_sam_end(true) → S0 へ厳密復元
    set_rect_selection(&env, &sid, 0, 0, 16, 48, &ivp);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 8, 24), 255);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 32, 24), 0);

    assert!(matches!(
        ml_sam_select(&env.env(), &sid, &[p1], SelectionCombineMode::Add, &ivp).unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    assert_eq!(selection_pixel_at(&env.engine, &sid, 8, 24), 255);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 32, 24), 255);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 35, 24), 255);

    assert!(matches!(
        ml_sam_select(
            &env.env(),
            &sid,
            &[p1, p2_neg],
            SelectionCombineMode::Add,
            &ivp
        )
        .unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    assert_eq!(selection_pixel_at(&env.engine, &sid, 8, 24), 255);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 29, 24), 255);
    assert_eq!(
        selection_pixel_at(&env.engine, &sid, 35, 24),
        0,
        "Add モードで負例クリック p2- が M1 のはみ出しを削ること"
    );

    // ピン p2- を削除して [p1+] へ戻す
    assert!(matches!(
        ml_sam_select(&env.env(), &sid, &[p1], SelectionCombineMode::Add, &ivp).unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    assert_eq!(selection_pixel_at(&env.engine, &sid, 35, 24), 255);

    // ml_sam_end(restore_base = true) で S0 へ復元（S0 が消えない！）
    let restored_add = ml_sam_end(&env.env(), &sid, true, &ivp).unwrap();
    assert!(restored_add.active);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 8, 24), 255);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 32, 24), 0);

    // Undo / Redo で ml_sam_end 復元前へ戻し再度復元できること
    let _ = step(&env.env(), &sid, vec![Step::UnifiedUndo], &full_vp()).unwrap();
    assert_eq!(selection_pixel_at(&env.engine, &sid, 32, 24), 255);
    let _ = step(&env.env(), &sid, vec![Step::UnifiedRedo], &full_vp()).unwrap();
    assert_eq!(selection_pixel_at(&env.engine, &sid, 32, 24), 0);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 8, 24), 255);

    // 3. Subtract モード（S0 = 全画面 [0..64, 0..48]）：
    //    [p1+] → (35,24)=0、[p1+, p2-] → (35,24)=255 へ回復（旧累積方式では回復不能だった）
    set_rect_selection(&env, &sid, 0, 0, 64, 48, &ivp);
    assert!(matches!(
        ml_sam_select(
            &env.env(),
            &sid,
            &[p1],
            SelectionCombineMode::Subtract,
            &ivp
        )
        .unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    assert_eq!(selection_pixel_at(&env.engine, &sid, 35, 24), 0);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 29, 24), 0);

    assert!(matches!(
        ml_sam_select(
            &env.env(),
            &sid,
            &[p1, p2_neg],
            SelectionCombineMode::Subtract,
            &ivp
        )
        .unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    assert_eq!(
        selection_pixel_at(&env.engine, &sid, 35, 24),
        255,
        "Subtract モードで負例クリック p2- が除外領域を S0 へ戻すこと"
    );
    assert_eq!(selection_pixel_at(&env.engine, &sid, 29, 24), 0);
    let restored_sub = ml_sam_end(&env.env(), &sid, true, &ivp).unwrap();
    assert!(restored_sub.active);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 29, 24), 255);

    // 4. Intersect モード（S0 = 中央帯 [24..50, 0..48]）：
    //    [p1+] → (42,24)=0、[p1+, p3+] → (42,24)=255 へ拡張（旧累積方式では拡張不能だった）
    set_rect_selection(&env, &sid, 24, 0, 26, 48, &ivp);
    assert!(matches!(
        ml_sam_select(
            &env.env(),
            &sid,
            &[p1],
            SelectionCombineMode::Intersect,
            &ivp
        )
        .unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    assert_eq!(selection_pixel_at(&env.engine, &sid, 32, 24), 255);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 42, 24), 0);

    assert!(matches!(
        ml_sam_select(
            &env.env(),
            &sid,
            &[p1, p3_pos],
            SelectionCombineMode::Intersect,
            &ivp
        )
        .unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    assert_eq!(
        selection_pixel_at(&env.engine, &sid, 42, 24),
        255,
        "Intersect モードで追加正例 p3+ が S0 内の交差領域を広げられること"
    );
    let restored_inter = ml_sam_end(&env.env(), &sid, true, &ivp).unwrap();
    assert!(restored_inter.active);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 25, 24), 255);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 10, 24), 0);

    // 5. Replace モード（S0 = 中央帯）：置換後に ml_sam_end(true) で S0 復元、ml_sam_end(false) で置換結果を確定保持
    assert!(matches!(
        ml_sam_select(&env.env(), &sid, &[p1], SelectionCombineMode::Replace, &ivp).unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    assert_eq!(selection_pixel_at(&env.engine, &sid, 25, 24), 0);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 32, 24), 255);
    let _ = ml_sam_end(&env.env(), &sid, true, &ivp).unwrap();
    assert_eq!(selection_pixel_at(&env.engine, &sid, 25, 24), 255);

    assert!(matches!(
        ml_sam_select(&env.env(), &sid, &[p1], SelectionCombineMode::Replace, &ivp).unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    let kept = ml_sam_end(&env.env(), &sid, false, &ivp).unwrap();
    assert!(kept.active);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 32, 24), 255);
    assert_eq!(selection_pixel_at(&env.engine, &sid, 25, 24), 0);

    close(&env.engine, &sid);
    discard_draft(&env.env(), item_id).unwrap();
    assert_consistent(&env.lib);
}

/// H3 回帰：複数エディタ切替や進行中 SAM キャッシュ利用中は `Editor::shutdown()` が
/// `staging/sam2-emb/` を誤削除せず、最後のエディタ終了かつ進行中操作 0 で片付くこと。
#[test]
fn ml_sam_h3_embedding_cache_survives_concurrent_session_and_in_flight_use() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item1, _) = env.add_solid_rgba_png(48, 48, [10, 80, 120, 255], "sam-h3-a");
    let (item2, _) = env.add_solid_rgba_png(48, 48, [20, 90, 130, 255], "sam-h3-b");
    let sid1 = env.open_img(item1).session;
    let ivp = full_vp().image();

    let p = [sam2::SamPoint {
        x: 24.0,
        y: 24.0,
        positive: true,
    }];
    assert!(matches!(
        ml_sam_select(&env.env(), &sid1, &p, SelectionCombineMode::Replace, &ivp).unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    let cache_root = sam2::embedding_cache_root(&env.lib.layout().staging_dir());
    assert!(cache_root.is_dir());

    // 1. 別アイテムを開く（install_editor が旧 sid1.shutdown() を呼ぶ）→ sid2 が活性のためキャッシュは消えない
    let sid2 = env.open_img(item2).session;
    assert!(
        cache_root.is_dir(),
        "別セッションが開いている間の旧セッション終了で sam2-emb を消してはならない"
    );

    // 2. 進行中 SAM 利用ガード（Sam2CacheUseGuard）保持中に最後のエディタを閉じても、ガード解放まで消えない
    let use_guard = env
        .engine
        .acquire_sam2_cache_use(env.lib.layout().staging_dir());
    close(&env.engine, &sid2);
    assert!(
        cache_root.is_dir(),
        "進行中 SAM 操作のガード保持中はキャッシュを削除してはならない"
    );
    drop(use_guard);
    assert!(
        !cache_root.exists(),
        "最後のエディタ終了かつ進行中操作 0 で sam2-emb が片付くこと"
    );

    discard_draft(&env.env(), item1).unwrap();
    discard_draft(&env.env(), item2).unwrap();
    assert_consistent(&env.lib);
}

/// M3 回帰：未変更文書での 2 回目以降クリックは O(1) 指紋メモ化で `render_port_level0` が 0 回、
/// かつ埋め込みキャッシュが外部掃除された場合はオンデマンド再描画へ安全フォールバックすること。
#[test]
fn ml_sam_m3_second_click_zero_render_memoization_and_eviction_fallback() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgba_png(64, 48, [10, 80, 120, 255], "sam-m3-memo");
    let sid = env.open_img(item_id).session;
    let ivp = full_vp().image();

    reset_test_sam2_render_count();
    let p1 = [sam2::SamPoint {
        x: 20.0,
        y: 24.0,
        positive: true,
    }];
    let p2 = [
        p1[0],
        sam2::SamPoint {
            x: 24.0,
            y: 24.0,
            positive: false,
        },
    ];
    let p3 = [
        p1[0],
        sam2::SamPoint {
            x: 40.0,
            y: 24.0,
            positive: true,
        },
    ];

    // 1 回目：初回描画 1 回・エンコード 1 回・デコード 1 回
    assert!(matches!(
        ml_sam_select(&env.env(), &sid, &p1, SelectionCombineMode::Replace, &ivp).unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    assert_eq!(test_sam2_render_count(), 1);
    assert_eq!(env.provider.sam_encode_calls(), 1);
    assert_eq!(env.provider.sam_decode_calls(), 1);

    // 2 回目（別点列）：ゼロ描画・ゼロ再エンコードで Stage 2 デコードのみ実行
    assert!(matches!(
        ml_sam_select(&env.env(), &sid, &p2, SelectionCombineMode::Replace, &ivp).unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    assert_eq!(
        test_sam2_render_count(),
        1,
        "2 回目クリックで画素描画を行ってはならない"
    );
    assert_eq!(env.provider.sam_encode_calls(), 1);
    assert_eq!(env.provider.sam_decode_calls(), 2);

    // 3 回目（同一点列・edit_ml_assets ヒット）：ゼロ描画・ゼロエンコード・ゼロデコード
    assert!(matches!(
        ml_sam_select(&env.env(), &sid, &p2, SelectionCombineMode::Replace, &ivp).unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    assert_eq!(test_sam2_render_count(), 1);
    assert_eq!(env.provider.sam_encode_calls(), 1);
    assert_eq!(env.provider.sam_decode_calls(), 2);

    // 4 回目：外部で sam2-emb を消去した状態で新規点列 → オンデマンド再描画＋再エンコードへ自動回復
    sam2::clear_embedding_cache(&env.lib.layout().staging_dir());
    assert!(matches!(
        ml_sam_select(&env.env(), &sid, &p3, SelectionCombineMode::Replace, &ivp).unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    assert_eq!(test_sam2_render_count(), 2);
    assert_eq!(env.provider.sam_encode_calls(), 2);
    assert_eq!(env.provider.sam_decode_calls(), 3);

    close(&env.engine, &sid);
    discard_draft(&env.env(), item_id).unwrap();
    assert_consistent(&env.lib);
}

/// H4＋M4 回帰：
/// - `ml_regenerate_mask`（SAM 2.1）が仮プレビュー（`provisional`）・レシピ見本モード・
///   元寸法不一致（点が範囲内に収まる縮小切り抜き後）・曖昧プロンプト由来をすべて明示拒否すること。
/// - `recipes::create_from_editor` が `coreml.sam2/1` と `vision.foreground/1` の同一 PNG 共有時に
///   `vision.foreground/1` へすり替えず曖昧由来エラーで拒否すること。
#[test]
fn ml_sam_h4_m4_regenerate_guards_and_ambiguous_recipe_provenance_rejection() {
    let env = M26Env::new(FakeMode::DistinctByGenerator);
    let (item_id, _) = env.add_solid_rgba_png(64, 48, [10, 80, 120, 255], "sam-h4-m4");
    let sid = env.open_img(item_id).session;
    let ivp = full_vp().image();

    // 1. (16, 16) に SAM 選択を作成して調整レイヤーマスクへ適用
    let p_in = [sam2::SamPoint {
        x: 16.0,
        y: 16.0,
        positive: true,
    }];
    assert!(matches!(
        ml_sam_select(&env.env(), &sid, &p_in, SelectionCombineMode::Replace, &ivp).unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    let adj_out = step(
        &env.env(),
        &sid,
        vec![Step::AddAdjustmentLayer {
            target: ChainTarget::Root,
            at: None,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            name: Some("露出".into()),
            attach_selection: false,
        }],
        &full_vp(),
    )
    .unwrap();
    let layer_id = adj_out.created[0];
    let _ = step(
        &env.env(),
        &sid,
        vec![Step::AddLayerMask {
            layer: layer_id,
            init: LayerMaskInit::FromSelection,
        }],
        &full_vp(),
    )
    .unwrap();

    // 2. provisional 中は Conflict で拒否（SAM 2.1）
    let _ = step(
        &env.env(),
        &sid,
        vec![Step::Preview {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.2 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
        }],
        &full_vp(),
    )
    .unwrap();
    match ml_regenerate_mask(&env.env(), &sid, layer_id, &full_vp()).unwrap() {
        MlStepOutcome::Failed(p) => assert_eq!(p.code, ProblemCode::Conflict),
        other => {
            panic!("expected Conflict on SAM2 ml_regenerate_mask during provisional, got {other:?}")
        }
    }
    let _ = step(&env.env(), &sid, vec![Step::CancelPreview], &full_vp()).unwrap();

    // 3. キャンバスを 48×40 へ切り抜き（保存点 (16,16) は依然 48×40 の範囲内だが元寸法 64×48 と不一致）→ Invalid 拒否
    let crop_out = step(
        &env.env(),
        &sid,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "image.crop".into(),
                v: 1,
                params: json!({ "rect": { "x": 0, "y": 0, "w": 48, "h": 40 } }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
        &full_vp(),
    )
    .unwrap();
    assert!(crop_out.rejected.is_none(), "{:?}", crop_out.rejected);
    assert_eq!(image_view_of(&crop_out).canvas, (48, 40));
    match ml_regenerate_mask(&env.env(), &sid, layer_id, &full_vp()).unwrap() {
        MlStepOutcome::Failed(p) => assert_eq!(p.code, ProblemCode::Invalid),
        other => {
            panic!("expected Invalid on SAM2 ml_regenerate_mask after canvas shrink, got {other:?}")
        }
    }
    // 切り抜きを戻して 64×48 に復帰
    let _ = step(&env.env(), &sid, vec![Step::UnifiedUndo], &full_vp()).unwrap();

    // 4. 同一マスク PNG に対して別クリック点列の edit_ml_assets 行を追加登録 → 曖昧由来として Invalid 拒否
    let g_now = head_graph(&env.env(), &sid).unwrap();
    let mask_hash = g_now
        .inputs
        .iter()
        .find_map(|s| match s.role {
            kura_engine::doc::InputRole::Fixed { hash } => Some(hash.0),
            _ => None,
        })
        .expect("SAM mask fixed hash");
    let mask_png = std::fs::read(env.lib.layout().content_path(&mask_hash, "png")).unwrap();
    let model_sha =
        crate::ml_models::manifest::manifest(crate::ml_models::MlModelId::Sam2).manifest_digest();
    let alt_params = sam2::sam2_params_json(
        &[sam2::SamPoint {
            x: 20.0,
            y: 20.0,
            positive: true,
        }],
        64,
        48,
        &model_sha,
    )
    .unwrap();
    let alt_hit = crate::edit::ml_assets::register_png_with_dims(
        &env.lib,
        &mask_png,
        &crate::edit::ml_assets::NewMlAsset {
            generator: MlGenerator::Sam2.as_str(),
            params_json: &alt_params,
            input_digest: [0x99; 32],
            input_key: [0x88; 32],
            os_version: "macOS 26.2 (Fake)",
            compute_device: sam2::SAM2_COMPUTE_DEVICE,
        },
        Some((64, 48)),
    )
    .unwrap();
    assert_eq!(alt_hit.record.hash, mask_hash);
    drop(alt_hit.pin);

    match ml_regenerate_mask(&env.env(), &sid, layer_id, &full_vp()).unwrap() {
        MlStepOutcome::Failed(p) => {
            assert_eq!(p.code, ProblemCode::Invalid);
            assert!(
                p.message.contains("複数のクリック選択条件"),
                "unexpected message: {}",
                p.message
            );
        }
        other => panic!("expected Invalid on ambiguous SAM2 params_json, got {other:?}"),
    }

    // 5. M4: 同じマスク PNG を vision.foreground/1 でも登録し、recipes::create_from_editor が
    //    SUPPORTED_ML_GENERATORS フィルタ前の曖昧由来エラーで拒否すること（vision.foreground/1 へすり替わらない）
    let fg_hit = crate::edit::ml_assets::register_png_with_dims(
        &env.lib,
        &mask_png,
        &crate::edit::ml_assets::NewMlAsset {
            generator: MlGenerator::Foreground.as_str(),
            params_json: "{}",
            input_digest: [0x77; 32],
            input_key: [0x66; 32],
            os_version: "macOS 26.2 (Fake)",
            compute_device: "Apple Vision",
        },
        Some((64, 48)),
    )
    .unwrap();
    assert_eq!(fg_hit.record.hash, mask_hash);
    drop(fg_hit.pin);

    let keep_all: Vec<NodeId> = g_now.nodes.iter().map(|n| n.id).collect();
    let rec_err = recipes::create_from_editor(
        env.lib.db(),
        env.engine.runtime().unwrap(),
        "曖昧マスクすり替わり防止",
        "",
        EditorPick {
            graph: &g_now,
            keep: &keep_all,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap_err();
    match rec_err {
        CoreError::Invalid(msg) => {
            assert!(
                msg.contains("複数の ML 生成器"),
                "expected multi-generator ambiguity error, got: {msg}"
            );
        }
        other => {
            panic!("expected CoreError::Invalid for shared SAM2/Foreground PNG, got {other:?}")
        }
    }

    close(&env.engine, &sid);
    discard_draft(&env.env(), item_id).unwrap();

    // 6. H4: レシピ見本モードでの SAM 2.1 ml_regenerate_mask 拒否
    let (item_rec, _) = env.add_solid_rgba_png(64, 48, [30, 90, 140, 255], "sam-h4-recipe");
    let sid_rec = env.open_img(item_rec).session;
    let _ = step(
        &env.env(),
        &sid_rec,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.3 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
        &full_vp(),
    )
    .unwrap();
    let g_plain = head_graph(&env.env(), &sid_rec).unwrap();
    let keep_plain: Vec<NodeId> = g_plain.nodes.iter().map(|n| n.id).collect();
    let rec_id = recipes::create_from_editor(
        env.lib.db(),
        env.engine.runtime().unwrap(),
        "SAM再生成レシピ見本拒否",
        "",
        EditorPick {
            graph: &g_plain,
            keep: &keep_plain,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();
    close(&env.engine, &sid_rec);
    discard_draft(&env.env(), item_rec).unwrap();

    let sample = open_recipe(
        &env.env(),
        &OpenRequest {
            item_id: item_rec,
            viewport: full_vp(),
            from_draft: false,
            flatten_layers: false,
        },
        rec_id,
    )
    .unwrap();
    // 見本エディタ内に単一 ML ルートレイヤーを作成し由来を coreml.sam2/1 へ設定してレシピ見本ガードを検証
    assert!(matches!(
        ml_select(
            &env.env(),
            &sample.session,
            MlGenerator::Foreground,
            SelectionCombineMode::Replace,
            &ivp,
        )
        .unwrap(),
        MlSelectOutcome::Applied(_)
    ));
    let sample_adj = step(
        &env.env(),
        &sample.session,
        vec![Step::AddAdjustmentLayer {
            target: ChainTarget::Root,
            at: None,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.4 }),
            name: Some("見本露出".into()),
            attach_selection: false,
        }],
        &full_vp(),
    )
    .unwrap();
    let sample_layer = sample_adj.created[0];
    let _ = step(
        &env.env(),
        &sample.session,
        vec![Step::AddLayerMask {
            layer: sample_layer,
            init: LayerMaskInit::FromSelection,
        }],
        &full_vp(),
    )
    .unwrap();
    let sample_ed = env.engine.editor_for(&sample.session).unwrap();
    let sample_mask_hash = head_graph(&env.env(), &sample.session)
        .unwrap()
        .inputs
        .iter()
        .find_map(|s| match s.role {
            kura_engine::doc::InputRole::Fixed { hash } => Some(hash.0),
            _ => None,
        })
        .expect("sample mask fixed hash");
    let sample_mask_png =
        std::fs::read(env.lib.layout().content_path(&sample_mask_hash, "png")).unwrap();
    let sam_hit = crate::edit::ml_assets::register_png_with_dims(
        &env.lib,
        &sample_mask_png,
        &crate::edit::ml_assets::NewMlAsset {
            generator: MlGenerator::Sam2.as_str(),
            params_json: &alt_params,
            input_digest: [0x55; 32],
            input_key: [0x44; 32],
            os_version: "macOS 26.2 (Fake)",
            compute_device: sam2::SAM2_COMPUTE_DEVICE,
        },
        Some((64, 48)),
    )
    .unwrap();
    drop(sam_hit.pin);
    env.lib
        .db()
        .write(move |tx| {
            tx.execute(
                "DELETE FROM edit_ml_assets
                  WHERE generator = 'vision.foreground/1'
                    AND blob_id = (SELECT id FROM blobs WHERE hash = ?1)",
                [&sample_mask_hash[..]],
            )?;
            Ok(())
        })
        .unwrap();
    {
        let mut g = sample_ed.lock_state();
        g.as_mut()
            .unwrap()
            .ml_remembered_generators
            .insert(sample_layer, MlGenerator::Sam2.as_str().to_string());
    }
    match ml_regenerate_mask(&env.env(), &sample.session, sample_layer, &full_vp()).unwrap() {
        MlStepOutcome::Failed(p) => {
            assert_eq!(p.code, ProblemCode::Invalid);
            assert!(
                p.message.contains("レシピ見本モード"),
                "unexpected message: {}",
                p.message
            );
        }
        other => panic!(
            "expected Invalid on SAM2 ml_regenerate_mask in recipe sample mode, got {other:?}"
        ),
    }
    close(&env.engine, &sample.session);
    assert_consistent(&env.lib);
}

/// M32b-4: `coreml.birefnet/1` の `ml_select`・`ml_remove_background_with_generator`（背景＋配置レイヤー）・
/// キャッシュ共有・`ml_regenerate_mask`（鮮度検知＋クリア）・レシピ保存（全画面は `schema:2` / `paramsJson:"{}"`、
/// 配置レイヤーは拒否）を検証する。
#[test]
fn m32b4_birefnet_select_remove_bg_regenerate_and_recipe_portability() {
    let env = M26Env::new(FakeMode::ReactiveToFirstPixel);
    let (bg_id, _) = env.add_solid_rgba_png(64, 48, [220, 80, 60, 255], "birefnet-bg");
    let (sprite_id, _) = env.add_solid_rgba_png(24, 20, [200, 120, 40, 255], "birefnet-sprite");
    let opened = env.open_img(bg_id);
    let sid = opened.session.clone();

    // 1. ml_select(BiRefNet) → edit_ml_assets に {"modelSha256":"<64-hex>"} で登録される
    match ml_select(
        &env.env(),
        &sid,
        MlGenerator::BiRefNet,
        SelectionCombineMode::Replace,
        &full_ivp(),
    )
    .unwrap()
    {
        MlSelectOutcome::Applied(selection) => assert!(selection.active && !selection.empty),
        other => panic!("expected Applied on BiRefNet ml_select, got {other:?}"),
    }
    assert_eq!(env.provider.calls(), 1);
    assert_eq!(
        *env.provider.last_generator.lock().unwrap(),
        Some(MlGenerator::BiRefNet)
    );
    let expected_sha = crate::ml_models::manifest::manifest(crate::ml_models::MlModelId::BiRefNet)
        .manifest_digest();
    let expected_params = format!(r#"{{"modelSha256":"{expected_sha}"}}"#);
    let saved_params: String = env
        .lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT params_json FROM edit_ml_assets WHERE generator = 'coreml.birefnet/1' LIMIT 1",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(saved_params, expected_params);

    // 2. 全画面背景への ml_remove_background_with_generator(BiRefNet) は 100% キャッシュヒット（呼出 0 回）
    let bg_res = match ml_remove_background_with_generator(
        &env.env(),
        &sid,
        MlRemoveBgTarget::Background,
        MlGenerator::BiRefNet,
        &full_vp(),
    )
    .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied on BiRefNet bg removal, got {other:?}"),
    };
    assert_eq!(env.provider.calls(), 1);
    let bg_layer = image_view_of(&bg_res)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .first()
        .unwrap()
        .clone();
    assert_eq!(
        bg_layer.ml_mask_generator.as_deref(),
        Some("coreml.birefnet/1")
    );
    assert!(!bg_layer.ml_mask_stale);

    // 3. 全画面 BiRefNet 背景削除からレシピ保存 → schema:2 / ml_inputs[0].generator == "coreml.birefnet/1" / params_json == {}
    let g_bg = head_graph(&env.env(), &sid).unwrap();
    let keep_bg: Vec<NodeId> = g_bg.nodes.iter().map(|n| n.id).collect();
    let rec_id = recipes::create_from_editor(
        env.lib.db(),
        env.engine.runtime().unwrap(),
        "BiRefNet 全画面切り抜き",
        "",
        EditorPick {
            graph: &g_bg,
            keep: &keep_bg,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();
    let loaded = recipes::get(env.lib.db(), env.engine.runtime().unwrap(), rec_id).unwrap();
    assert_eq!(loaded.recipe.ml_inputs.len(), 1);
    assert_eq!(loaded.recipe.ml_inputs[0].generator, "coreml.birefnet/1");
    assert_eq!(loaded.recipe.ml_inputs[0].params_json, json!({}));

    // 4. 上流の「背景」ブランチへ描画して先頭画素を変更 → stale 検知 → ml_regenerate_mask(BiRefNet) で新鮮化
    let adj_out = step(
        &env.env(),
        &sid,
        vec![Step::Paint {
            target: PaintTarget::Layer(bg_layer.id),
            actions: vec![soft_dot_action(0, 0, [10, 20, 30, 255], 16)],
        }],
        &full_vp(),
    )
    .unwrap();
    let bg_after_adj = image_view_of(&adj_out)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == bg_layer.id)
        .unwrap();
    assert!(bg_after_adj.ml_mask_stale);

    let regen_res = match ml_regenerate_mask(&env.env(), &sid, bg_layer.id, &full_vp()).unwrap() {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied on BiRefNet regenerate_mask, got {other:?}"),
    };
    assert_eq!(env.provider.calls(), 2);
    let regen_layer = image_view_of(&regen_res)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == bg_layer.id)
        .unwrap();
    assert_eq!(
        regen_layer.ml_mask_generator.as_deref(),
        Some("coreml.birefnet/1")
    );
    assert!(!regen_layer.ml_mask_stale);

    // 5. 配置レイヤーの BiRefNet 背景削除は canvas/offset 入り params_json を保存し、レシピ保存は拒否される
    let added = step(
        &env.env(),
        &sid,
        vec![Step::AddImageLayer {
            item_id: sprite_id,
            target: ChainTarget::Root,
            at: None,
            name: Some("配置スプライト".into()),
            offset: Some(IPoint { x: 8, y: 6 }),
        }],
        &full_vp(),
    )
    .unwrap();
    let sprite_layer_id = added.created[0];
    let placed_res = match ml_remove_background_with_generator(
        &env.env(),
        &sid,
        MlRemoveBgTarget::Layer(sprite_layer_id),
        MlGenerator::BiRefNet,
        &full_vp(),
    )
    .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied on placed BiRefNet layer, got {other:?}"),
    };
    let placed_layer = image_view_of(&placed_res)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == sprite_layer_id)
        .unwrap();
    assert_eq!(
        placed_layer.ml_mask_generator.as_deref(),
        Some("coreml.birefnet/1")
    );

    let g_placed = head_graph(&env.env(), &sid).unwrap();
    let keep_placed: Vec<NodeId> = g_placed.nodes.iter().map(|n| n.id).collect();
    let err = recipes::create_from_editor(
        env.lib.db(),
        env.engine.runtime().unwrap(),
        "配置 BiRefNet は保存不可",
        "",
        EditorPick {
            graph: &g_placed,
            keep: &keep_placed,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, CoreError::Invalid(_)),
        "expected Invalid rejecting placed BiRefNet mask, got {err:?}"
    );

    close(&env.engine, &sid);
    assert_consistent(&env.lib);
}

/// M32b-4 /tri-review 回帰（H1・H2・H4・H5・M1・M2）：
/// - H1: 背景削除レイヤーの実 DTO `fixed_input` が `Some(InputId(0))`。
/// - H2: エディタ BiRefNet 背景削除 → レシピ保存（`mask.refine` が 1 段に折り畳まれる）→
///   別アイテムへ実 `batch` 上書き適用 → `editor::open` で `ml_mask_generator == Some("coreml.birefnet/1")`・
///   新鮮 → 上流 `Step::Paint` で `ml_mask_stale == true` → `ml_regenerate_mask` で新鮮化。
///   加えて旧保存済み 2 段 `mask.refine`（外側純反転）の読込互換も検証。
/// - H4: タイト予算下で `Rgba16` BiRefNet が元画像サイズ不足で拒否される。
/// - H5: `image.trim_alpha` 縮小ビューポート（`scale < 0.5`）での BiRefNet `ml_select` が
///   `Superseded` でなく `Applied` になる。
/// - M1: 同一マスク PNG に異なる 2 種のポータブル BiRefNet digest が登録されていても保存でき、
///   配置パラメータ（`canvas`/`offset`）混在は拒否される。
/// - M2: 事前到達 `cancel_ml_op(Some(id))` が一致する BiRefNet 操作のみを中止し、他操作を誤中止しない。
#[test]
fn m32b4_tri_review_editor_regressions() {
    use crate::edit::batch::{BatchHandler, BatchMode, BatchRequest, RecipeSource, start_batch};
    use crate::ml_models::{MlModelId, MlModelManager, NoopModelCompiler, NoopModelDownloader};

    struct ModelsFactory {
        inner: FakeEngineFactory,
        mgr: Arc<MlModelManager>,
    }
    impl EngineFactory for ModelsFactory {
        fn runtime_config(&self) -> crate::edit::RuntimeConfig {
            self.inner.runtime_config()
        }
        fn codecs(&self, work_dir: &std::path::Path) -> CodecSet {
            self.inner.codecs(work_dir)
        }
        fn ml_mask_provider(&self) -> Option<Arc<dyn MlMaskProvider>> {
            self.inner.ml_mask_provider()
        }
        fn ml_model_manager(&self) -> Option<Arc<MlModelManager>> {
            Some(self.mgr.clone())
        }
    }

    // --- H1 & H2: 実 E2E エディタ → レシピ保存 → バッチ上書き → 開く → stale → 再生成 ---
    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("LE")).unwrap());
    let provider = FakeMlProvider::new(FakeMode::DistinctByGenerator);
    let mgr = Arc::new(MlModelManager::new(
        dir.path().join("models"),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ));
    mgr.install_fake_ready_for_test(MlModelId::BiRefNet);
    let factory: Arc<dyn EngineFactory> = Arc::new(ModelsFactory {
        inner: FakeEngineFactory::default().with_ml_provider(provider.clone()),
        mgr,
    });
    let engine = Arc::new(EngineServices::new(
        factory,
        lib.layout().staging_dir().join(ENGINE_WORK_DIR),
    ));
    let jobs = Arc::new(
        JobManager::new(
            lib.clone(),
            vec![
                (JobKind::Edit, Arc::new(EditHandler::new(engine.clone()))),
                (JobKind::Batch, Arc::new(BatchHandler::new(engine.clone()))),
            ],
            Arc::new(|_| {}),
        )
        .unwrap(),
    );
    jobs.start().unwrap();
    let eenv = EditorEnv {
        library: &lib,
        jobs: &jobs,
        engine: &engine,
    };

    let make_png = |w: u32, h: u32, rgb: [u8; 3]| -> Vec<u8> {
        let mut buf = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            buf.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        CodecSet::pinned()
            .encode_bytes(
                &Value::Image(Arc::new(Image {
                    px: Raster::from_rows(w, h, PixelFormat::Rgba8, None, &buf).unwrap(),
                    meta: ImageMeta::default(),
                })),
                "png",
                &json!({}),
                &NoMonitor,
            )
            .unwrap()
            .0
    };
    let add_png_item = |bytes: &[u8], title: &str| -> i64 {
        let blob_hash = *blake3::hash(bytes).as_bytes();
        let path = lib.layout().content_path(&blob_hash, "png");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let size = bytes.len() as u64;
        let t = title.to_string();
        let orig = format!("{title}.png");
        lib.db()
            .write(move |tx| {
                ledger::register(tx, &blob_hash, "png", size, 1_000)?;
                tx.execute(
                    "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name,
                                        source_site, imported_at, updated_at, proxy_state, analysis_state)
                     VALUES (?1, 'png', 'image', ?2, ?3, ?4, 'local', 1000, 1000, 'not_needed', 'not_needed')",
                    rusqlite::params![&blob_hash[..], size as i64, &t, &orig],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .unwrap()
    };

    let open_item = |item_id: i64, vp: Viewport| -> Opened {
        open(
            &eenv,
            &OpenRequest {
                item_id,
                viewport: vp,
                from_draft: false,
                flatten_layers: false,
            },
        )
        .unwrap()
    };

    let item1 = add_png_item(&make_png(32, 32, [100, 120, 140]), "src1");
    let item2 = add_png_item(&make_png(32, 32, [140, 100, 90]), "src2");

    let opened1 = open_item(item1, full_vp());
    let s1 = opened1.session.clone();
    let rm_res = match ml_remove_background_with_generator(
        &eenv,
        &s1,
        MlRemoveBgTarget::Background,
        MlGenerator::BiRefNet,
        &full_vp(),
    )
    .unwrap()
    {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied, got {other:?}"),
    };
    let bg_l = &image_view_of(&rm_res).layers.as_ref().unwrap().layers[0];
    // H1: 実エディタ DTO の fixed_input は Some(InputId(0))
    assert_eq!(bg_l.fixed_input, Some(InputId(0)));
    assert_eq!(bg_l.ml_mask_generator.as_deref(), Some("coreml.birefnet/1"));

    // H2: レシピ保存で mask.refine が 1 段に折り畳まれる
    let g1 = head_graph(&eenv, &s1).unwrap();
    let keep1: Vec<NodeId> = g1.nodes.iter().map(|n| n.id).collect();
    let rec_id = recipes::create_from_editor(
        lib.db(),
        engine.runtime().unwrap(),
        "BiRefNet H2",
        "",
        EditorPick {
            graph: &g1,
            keep: &keep1,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();
    close(&engine, &s1);
    let rec_dto = recipes::get(lib.db(), engine.runtime().unwrap(), rec_id).unwrap();
    let refine_nodes: Vec<_> = rec_dto
        .recipe
        .graph
        .nodes
        .iter()
        .filter(|n| n.op == "mask.refine")
        .collect();
    assert_eq!(
        refine_nodes.len(),
        1,
        "rewrite_ml_background_cutouts must fold invert into existing mask.refine: {:?}",
        rec_dto.recipe.graph.nodes
    );
    assert_eq!(refine_nodes[0].params.get("invert"), Some(&json!(true)));

    // 別アイテム item2 へバッチ上書き適用 → editor::open で由来・鮮度・再生成が維持される
    let batch_job = start_batch(
        lib.db(),
        &jobs,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(rec_id),
            items: vec![item2],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
    )
    .unwrap();
    assert!(jobs.wait_idle(WAIT));
    let b_state: String = lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT state FROM batch_items WHERE job_id = ?1 AND item_id = ?2",
                rusqlite::params![batch_job, item2],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(b_state, "saved");

    let opened2 = open_item(item2, full_vp());
    let s2 = opened2.session.clone();
    let l2 = image_view_of(&opened2.outcome)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.has_mask)
        .expect("applied batch item must expose ML mask layer");
    let l2_id = l2.id;
    assert_eq!(l2.ml_mask_generator.as_deref(), Some("coreml.birefnet/1"));
    assert!(!l2.ml_mask_stale);

    // 上流描画（背景）→ stale == true → ml_regenerate_mask → stale == false
    let painted = step(
        &eenv,
        &s2,
        vec![Step::Paint {
            target: PaintTarget::Background,
            actions: vec![soft_dot_action(0, 0, [5, 10, 15, 255], 12)],
        }],
        &full_vp(),
    )
    .unwrap();
    assert_eq!(painted.rejected, None);
    let l2_stale = image_view_of(&painted)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == l2_id)
        .unwrap();
    assert!(l2_stale.ml_mask_stale);

    let regen = match ml_regenerate_mask_with_op(&eenv, &s2, l2_id, &full_vp(), Some(42)).unwrap() {
        MlStepOutcome::Applied(r) => r,
        other => panic!("expected Applied on regen after batch, got {other:?}"),
    };
    let l2_fresh = image_view_of(&regen)
        .layers
        .as_ref()
        .unwrap()
        .layers
        .iter()
        .find(|l| l.id == l2_id)
        .unwrap();
    assert_eq!(
        l2_fresh.ml_mask_generator.as_deref(),
        Some("coreml.birefnet/1")
    );
    assert!(!l2_fresh.ml_mask_stale);
    close(&engine, &s2);

    // H2 後方互換：既存の 2 段 mask.refine（外側が純反転）でも由来を認識する
    let compat_g = {
        let o = open_item(item2, full_vp());
        let mut g = head_graph(&eenv, &o.session).unwrap();
        close(&engine, &o.session);
        let erase_node_idx = g.nodes.iter().position(|n| n.op == "mask.erase").unwrap();
        let old_mask = g.nodes[erase_node_idx].inputs[1];
        let extra_id = NodeId(g.next_id);
        g.next_id += 1;
        g.nodes.push(kura_engine::doc::Node {
            id: extra_id,
            op: "mask.refine".into(),
            v: 1,
            params: json!({ "morph": 0, "feather": 0.0, "invert": true }),
            inputs: vec![old_mask],
            seed: 0,
            enabled: true,
            meta: None,
        });
        g.nodes[erase_node_idx].inputs[1] = PortRef::Node { id: extra_id };
        g
    };
    let parsed_compat = parse_graph(&compat_g, OutputId(0)).unwrap();
    let compat_layer = parsed_compat
        .layers
        .iter()
        .find(|l| l.mask_port.is_some())
        .expect("double-refine compat graph must have masked layer");
    let compat_root = inspect_single_ml_mask_root(&compat_g, compat_layer)
        .expect("outer pure-invert double mask.refine must still resolve ML root");
    let compat_gen: Option<String> = lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT a.generator FROM edit_ml_assets a
                 JOIN blobs b ON b.id = a.blob_id
                 WHERE b.hash = ?1 LIMIT 1",
                [&compat_root.hash.0[..]],
                |r| r.get(0),
            )?)
        })
        .ok();
    assert_eq!(compat_gen.as_deref(), Some("coreml.birefnet/1"));

    // --- M2: 事前到達 cancel_ml_op(Some(id)) の相関キャンセル ---
    let opened_c = open_item(item1, full_vp());
    let sc = opened_c.session.clone();
    assert!(!cancel_ml_op(&eenv, &sc, Some(999)));
    let canceled = ml_select_with_op(
        &eenv,
        &sc,
        MlGenerator::BiRefNet,
        SelectionCombineMode::Replace,
        &full_ivp(),
        Some(999),
    )
    .unwrap();
    assert!(
        matches!(canceled, MlSelectOutcome::Canceled),
        "{canceled:?}"
    );
    let applied_other = ml_select_with_op(
        &eenv,
        &sc,
        MlGenerator::BiRefNet,
        SelectionCombineMode::Replace,
        &full_ivp(),
        Some(1000),
    )
    .unwrap();
    assert!(
        matches!(applied_other, MlSelectOutcome::Applied(_)),
        "{applied_other:?}"
    );
    close(&engine, &sc);

    // --- M1: 同一マスク PNG に 2 種のポータブル BiRefNet digest は保存可、配置パラメータ混在は拒否 ---
    let mask_row: (i64, Vec<u8>) = lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT blob_id, input_digest FROM edit_ml_assets WHERE generator = 'coreml.birefnet/1' LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    let digest_b = "b".repeat(64);
    let digest_c = "c".repeat(64);
    let input_digest_b = mask_row.1.clone();
    lib.db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO edit_ml_assets (blob_id, generator, params_json, input_digest, os_version, compute_device, created_at)
                 VALUES (?1, 'coreml.birefnet/1', ?2, ?3, 't', 't', 2)",
                rusqlite::params![
                    mask_row.0,
                    format!(r#"{{"modelSha256":"{digest_b}"}}"#),
                    &input_digest_b[..]
                ],
            )?;
            Ok(())
        })
        .unwrap();
    let rec_two_digests = recipes::create_from_editor(
        lib.db(),
        engine.runtime().unwrap(),
        "BiRefNet 2 digest",
        "",
        EditorPick {
            graph: &g1,
            keep: &keep1,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();
    let loaded_two = recipes::get(lib.db(), engine.runtime().unwrap(), rec_two_digests).unwrap();
    assert_eq!(loaded_two.recipe.ml_inputs[0].params_json, json!({}));

    let input_digest_c = mask_row.1;
    lib.db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO edit_ml_assets (blob_id, generator, params_json, input_digest, os_version, compute_device, created_at)
                 VALUES (?1, 'coreml.birefnet/1', ?2, ?3, 't', 't', 3)",
                rusqlite::params![
                    mask_row.0,
                    format!(r#"{{"canvas":[32,32],"modelSha256":"{digest_c}","offset":[1,2]}}"#),
                    &input_digest_c[..]
                ],
            )?;
            Ok(())
        })
        .unwrap();
    let mixed_err = recipes::create_from_editor(
        lib.db(),
        engine.runtime().unwrap(),
        "BiRefNet mixed placed",
        "",
        EditorPick {
            graph: &g1,
            keep: &keep1,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap_err();
    assert!(matches!(mixed_err, CoreError::Invalid(_)), "{mixed_err:?}");

    // --- H4: タイト予算下で Rgba16 BiRefNet が拒否される ---
    let mut r16 = Vec::with_capacity(64 * 64 * 8);
    for _ in 0..(64 * 64) {
        for v in [30_000u16, 40_000, 50_000, 65_535] {
            r16.extend_from_slice(&v.to_le_bytes());
        }
    }
    let png16 = CodecSet::pinned()
        .encode_bytes(
            &Value::Image(Arc::new(Image {
                px: Raster::from_rows(64, 64, PixelFormat::Rgba16, None, &r16).unwrap(),
                meta: ImageMeta::default(),
            })),
            "png",
            &json!({}),
            &NoMonitor,
        )
        .unwrap()
        .0;
    // 64x64=4096px; open の見積り 65,536B は通過し、元画像常駐(32,768B)後の残余は ~33,232B。
    // 旧見積り(20,480B)は通ってしまうが、新見積り Rgba16(32,768B)+Rgba8(16,384B)=49,152B は拒否される！
    let env_tight = M26Env::with_budget(FakeMode::DistinctByGenerator, Some(66_000));
    let (id16, _) = env_tight.add_blob_item(&png16, "png", MediaKind::Image, "rgba16-tight");
    let op16 = env_tight.open_img(id16);
    let out16 = ml_select_with_op(
        &env_tight.env(),
        &op16.session,
        MlGenerator::BiRefNet,
        SelectionCombineMode::Replace,
        &full_ivp(),
        None,
    )
    .unwrap();
    assert!(
        matches!(out16, MlSelectOutcome::Failed(_)),
        "expected Failed (budget exceeded) for Rgba16 BiRefNet, got {out16:?}"
    );
    close(&env_tight.engine, &op16.session);

    // --- H5: image.trim_alpha 縮小ビューポート (scale < 0.5) での BiRefNet ml_select ---
    let env_trim = M26Env::new(FakeMode::DistinctByGenerator);
    let mut border_rgba = vec![0u8; 64 * 64 * 4];
    for y in 16..48 {
        for x in 16..48 {
            let i = (y * 64 + x) * 4;
            border_rgba[i] = 200;
            border_rgba[i + 1] = 100;
            border_rgba[i + 2] = 50;
            border_rgba[i + 3] = 255;
        }
    }
    let trim_png = CodecSet::pinned()
        .encode_bytes(
            &Value::Image(Arc::new(Image {
                px: Raster::from_rows(64, 64, PixelFormat::Rgba8, None, &border_rgba).unwrap(),
                meta: ImageMeta::default(),
            })),
            "png",
            &json!({}),
            &NoMonitor,
        )
        .unwrap()
        .0;
    let (trim_id, _) = env_trim.add_blob_item(&trim_png, "png", MediaKind::Image, "trim-birefnet");
    let op_trim = env_trim.open_img(trim_id);
    // 先に trim_alpha 適用済みの文書を閉じて縮小ビューポートで開き直す
    let _ = step(
        &env_trim.env(),
        &op_trim.session,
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
        &full_vp(),
    )
    .unwrap();
    let _ = save(&env_trim.env(), &op_trim.session, SaveMode::Overwrite, None).unwrap();
    assert!(env_trim.jobs.wait_idle(WAIT));
    close(&env_trim.engine, &op_trim.session);
    let shrunk_ivp = ImageViewport {
        scale: 0.25,
        ..ImageViewport::whole()
    };
    let op_trim2 = open(
        &env_trim.env(),
        &OpenRequest {
            item_id: trim_id,
            viewport: Viewport::Image(shrunk_ivp.clone()),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let trim_sel = ml_select_with_op(
        &env_trim.env(),
        &op_trim2.session,
        MlGenerator::BiRefNet,
        SelectionCombineMode::Replace,
        &shrunk_ivp,
        None,
    )
    .unwrap();
    assert!(
        matches!(trim_sel, MlSelectOutcome::Applied(_)),
        "expected Applied on shrunk trim_alpha BiRefNet ml_select (not Superseded), got {trim_sel:?}"
    );
    close(&env_trim.engine, &op_trim2.session);
}
