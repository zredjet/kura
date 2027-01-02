//! M22 段 3 コア結合・受け入れテスト（E74・E29・複数 `Primary` 保存／バージョンの復元／GC・初回 `dirty = false`）。
//!
//! - 多レイヤー PSD の初回展開（`layers_unfolded = true`・`dirty = false`・Display P3 自動選定・
//!   クリップチェーン・分離／通過グループ・空画素レイヤー・ユーザーマスク `-2`）→ レイヤー 0（`InputId(0)`）削除 →
//!   Undo（`InputId(0)` プール即応復活・`dirty = false` 復帰）→ Redo → `MergeDown` → 下書き保存＆再開 →
//!   `Overwrite`（複数 `Primary` 行記録）→ `FlattenLayers`（全元レイヤー置換＋1 `Primary` 保護）→ `Overwrite` →
//!   `SaveAs` → `gc::collect` 後の `Revert`（v1 多 `Primary` 再構築 & v0 復元）→ 全経路 `assert_consistent`
//! - 未対応要素付き PSD の構造警告 DTO と `flatten_layers: true` での合成済み 1 枚画像開き直し
//! - 1 コマ Aseprite（Indexed8 透明色・オフセット・グループ）の展開・平坦一致・保存／バージョンの復元と、
//!   2 コマアニメ Aseprite の `Frames` 維持
//! - E29：複数 `Primary` スロット＋異なる `DecodeOptions::layer` を持つ偽 `Platform` デコーダでの
//!   複数アンカー作成・アンカー経由再構築・破損アンカー時フォールバック・改変時 `Mismatch` 拒否
//! - `Recipe::from_doc`（展開済み複数 `Primary` 拒否 vs 全レイヤー削除後の正規化許可）

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use kura_engine::codec::{CodecEnv, CodecSet, Decoder, ReadSeek, Tier, anchor, zlib};
use kura_engine::doc::{DecodeOptions, FormatChoice, InputId, PortRef, WorkingColorSpace};
use kura_engine::geom::{FixedRect, IPoint};
use kura_engine::imaging::color::{ColorSpace, standard_icc};
use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
use kura_engine::ops::mask::shape::{FillRule, ShapeKind};
use kura_engine::paint::{Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool};
use kura_engine::recipe::{Recipe, RecipeKind};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use kura_engine::{Dim, EngineError, Graph, Limits, Monitor, Shape};
use rusqlite::params;
use serde_json::json;

use super::audio::handles::HandleMode;
use super::*;
use kura_core::edit::gc::GcHandler;
use kura_core::edit::versions::FileState;
use kura_core::edit::{ENGINE_WORK_DIR, EditHandler, EngineFactory, RuntimeConfig};
use kura_core::jobs::{EventSink, JobKind, JobRecord, JobState};
use kura_core::library::Library;
use kura_core_test_support::FakeEngineFactory;
use kura_core_test_support::{TestClock, assert_consistent, assert_done};

const WAIT: Duration = Duration::from_secs(60);
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

struct IoEnv {
    _dir: tempfile::TempDir,
    lib: Arc<Library>,
    jobs: JobManager,
    engine: Arc<EngineServices>,
    clock: TestClock,
}

impl IoEnv {
    fn new() -> Self {
        Self::with_factory(Arc::new(FakeEngineFactory::default()))
    }

    fn with_factory(factory: Arc<dyn EngineFactory>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let engine = Arc::new(EngineServices::new(
            factory,
            lib.layout().staging_dir().join(ENGINE_WORK_DIR),
        ));
        let clock = TestClock::default();
        let edit_handler = EditHandler::new(engine.clone()).with_gc(clock.gc());
        let gc_handler = GcHandler::new(engine.clone(), clock.gc());
        let sink: EventSink = Arc::new(|_| {});
        let jobs = JobManager::new(
            lib.clone(),
            vec![
                (JobKind::Edit, Arc::new(edit_handler)),
                (JobKind::Gc, Arc::new(gc_handler)),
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
            clock,
        }
    }

    fn env(&self) -> EditorEnv<'_> {
        EditorEnv {
            storage: self.lib.editor_storage(),
            jobs: &self.jobs,
            engine: &self.engine,
        }
    }

    fn add_item(&self, ext: &str, bytes: &[u8], w: i64, h: i64, title: &str) -> i64 {
        let hash = *blake3::hash(bytes).as_bytes();
        let path = self.lib.layout().content_path(&hash, ext);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let size = bytes.len() as i64;
        let ext_s = ext.to_string();
        let mime = kura_core::import::mime_for(ext)
            .unwrap_or("application/octet-stream")
            .to_string();
        let title_s = title.to_string();
        let orig_name = format!("{title}.{ext}");
        let orig_path = format!("/src/{title}.{ext}");
        self.lib
            .db()
            .write(move |tx| {
                kura_core::library::ledger::register(tx, &hash, &ext_s, size as u64, 1)?;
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

    fn wait_record(&self, job: JobId) -> JobRecord {
        assert!(
            self.jobs.wait_idle(WAIT),
            "ジョブ {job} が時間内に終わりませんでした"
        );
        self.jobs.get(job).unwrap()
    }

    fn wait_done(&self, job: JobId) {
        let rec = self.wait_record(job);
        assert_done(&rec);
    }

    fn gc_8days_later(&self) {
        self.clock.set(Some(kura_core::time::now_ms() + 8 * DAY_MS));
        let id = self.jobs.enqueue(JobKind::Gc, "{}".into()).unwrap();
        assert!(self.jobs.wait_idle(WAIT));
        self.clock.set(None);
        let rec = self.jobs.get(id).unwrap();
        assert_done(&rec);
    }

    fn open_opts(&self, item_id: i64, from_draft: bool, flatten_layers: bool) -> Opened {
        open(
            &self.env(),
            &OpenRequest {
                item_id,
                viewport: Viewport::whole(),
                from_draft,
                flatten_layers,
            },
        )
        .unwrap()
    }

    fn ok_step(&self, session: &str, steps: Vec<Step>) -> StepOutcome {
        let out = step(&self.env(), session, steps, &Viewport::whole()).unwrap();
        assert_eq!(
            out.rejected, None,
            "予期せず編集操作が拒否されました: {:?}",
            out.rejected
        );
        out
    }

    fn image_layers(outcome: &StepOutcome) -> LayerTree {
        let ViewOutcome::Shown(ViewInfo::Image(img)) = &outcome.view else {
            panic!("expected image view, got {:?}", outcome.view);
        };
        img.layers.clone().expect("layers tree should exist")
    }
}

// ------------------------------------------------------------------ 最小 PSD / Aseprite 生成ヘルパ

fn push_res(out: &mut Vec<u8>, id: u16, data: &[u8]) {
    out.extend_from_slice(b"8BIM");
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&[0u8, 0u8]);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    if !data.len().is_multiple_of(2) {
        out.push(0);
    }
}

fn push_addl(out: &mut Vec<u8>, key: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(b"8BIM");
    out.extend_from_slice(key);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    let pad = data.len().next_multiple_of(4) - data.len();
    out.extend(std::iter::repeat_n(0u8, pad));
}

struct PsdLayerSpec {
    name: &'static str,
    left: i32,
    top: i32,
    w: u32,
    h: u32,
    rgba: [u8; 4],
    blend_key: [u8; 4],
    opacity: u8,
    clipping: u8,
    flags: u8,
    lspf: Option<u32>,
    divider: Option<(u32, Option<[u8; 4]>)>,
    /// `(left, top, w, h, default_color, flags, val)`
    mask: Option<(i32, i32, u32, u32, u8, u8, u8)>,
    extra: Vec<([u8; 4], Vec<u8>)>,
}

impl PsdLayerSpec {
    fn solid(name: &'static str, left: i32, top: i32, w: u32, h: u32, rgba: [u8; 4]) -> Self {
        Self {
            name,
            left,
            top,
            w,
            h,
            rgba,
            blend_key: *b"norm",
            opacity: 255,
            clipping: 0,
            flags: 0,
            lspf: None,
            divider: None,
            mask: None,
            extra: Vec::new(),
        }
    }

    fn empty(name: &'static str) -> Self {
        Self::solid(name, 0, 0, 0, 0, [0, 0, 0, 0])
    }

    fn group_end() -> Self {
        let mut l = Self::empty("</Layer group>");
        l.flags = 0x02;
        l.divider = Some((3, None));
        l
    }

    fn group_start(name: &'static str, key: [u8; 4], opacity: u8) -> Self {
        let mut l = Self::empty(name);
        l.opacity = opacity;
        l.divider = Some((1, Some(key)));
        l
    }
}

fn build_psd(
    w: u32,
    h: u32,
    icc: Option<&[u8]>,
    merged_fill: [u8; 4],
    layers: &[PsdLayerSpec],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"8BPS");
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);
    out.extend_from_slice(&4u16.to_be_bytes()); // RGBA
    out.extend_from_slice(&h.to_be_bytes());
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&8u16.to_be_bytes());
    out.extend_from_slice(&3u16.to_be_bytes()); // RGB
    out.extend_from_slice(&0u32.to_be_bytes()); // Color Mode Data

    let mut res = Vec::new();
    if let Some(icc) = icc {
        push_res(&mut res, 1039, icc);
    }
    out.extend_from_slice(&(res.len() as u32).to_be_bytes());
    out.extend_from_slice(&res);

    let mut table = Vec::new();
    table.extend_from_slice(&(-(layers.len() as i16)).to_be_bytes());
    let mut ch_datas = Vec::new();
    for l in layers {
        let n = (l.w as usize) * (l.h as usize);
        let mut chs: Vec<(i16, Vec<u8>)> = Vec::new();
        for (cid, val) in [
            (0i16, l.rgba[0]),
            (1, l.rgba[1]),
            (2, l.rgba[2]),
            (-1, l.rgba[3]),
        ] {
            let mut d = Vec::new();
            d.extend_from_slice(&2u16.to_be_bytes()); // ZIP
            if n > 0 {
                d.extend_from_slice(&zlib::deflate_zlib(&vec![val; n], zlib::Level::Fast));
            }
            chs.push((cid, d));
        }
        if let Some((_, _, mw, mh, _, _, mval)) = l.mask {
            let mn = (mw as usize) * (mh as usize);
            let mut d = Vec::new();
            d.extend_from_slice(&2u16.to_be_bytes());
            if mn > 0 {
                d.extend_from_slice(&zlib::deflate_zlib(&vec![mval; mn], zlib::Level::Fast));
            }
            chs.push((-2, d));
        }
        table.extend_from_slice(&l.top.to_be_bytes());
        table.extend_from_slice(&l.left.to_be_bytes());
        table.extend_from_slice(&(l.top + l.h as i32).to_be_bytes());
        table.extend_from_slice(&(l.left + l.w as i32).to_be_bytes());
        table.extend_from_slice(&(chs.len() as u16).to_be_bytes());
        for (cid, d) in &chs {
            table.extend_from_slice(&cid.to_be_bytes());
            table.extend_from_slice(&(d.len() as u32).to_be_bytes());
        }
        table.extend_from_slice(b"8BIM");
        table.extend_from_slice(&l.blend_key);
        table.push(l.opacity);
        table.push(l.clipping);
        table.push(l.flags);
        table.push(0);

        let mut extra = Vec::new();
        if let Some((ml, mt, mw, mh, def, mflags, _)) = l.mask {
            extra.extend_from_slice(&20u32.to_be_bytes());
            extra.extend_from_slice(&mt.to_be_bytes());
            extra.extend_from_slice(&ml.to_be_bytes());
            extra.extend_from_slice(&(mt + mh as i32).to_be_bytes());
            extra.extend_from_slice(&(ml + mw as i32).to_be_bytes());
            extra.push(def);
            extra.push(mflags);
            extra.extend_from_slice(&[0u8; 2]);
        } else {
            extra.extend_from_slice(&0u32.to_be_bytes());
        }
        extra.extend_from_slice(&0u32.to_be_bytes()); // blending ranges
        extra.push(0u8); // Pascal empty name + 3B pad = 4B
        extra.extend_from_slice(&[0u8; 3]);

        // luni
        let units: Vec<u16> = l.name.encode_utf16().collect();
        let mut luni = Vec::with_capacity(4 + units.len() * 2);
        luni.extend_from_slice(&(units.len() as u32).to_be_bytes());
        for u in units {
            luni.extend_from_slice(&u.to_be_bytes());
        }
        push_addl(&mut extra, b"luni", &luni);
        if let Some(bits) = l.lspf {
            push_addl(&mut extra, b"lspf", &bits.to_be_bytes());
        }
        if let Some((dtype, mkey)) = l.divider {
            let mut d = Vec::new();
            d.extend_from_slice(&dtype.to_be_bytes());
            if let Some(mk) = mkey {
                d.extend_from_slice(b"8BIM");
                d.extend_from_slice(&mk);
            }
            push_addl(&mut extra, b"lsct", &d);
        }
        for (k, d) in &l.extra {
            push_addl(&mut extra, k, d);
        }
        table.extend_from_slice(&(extra.len() as u32).to_be_bytes());
        table.extend_from_slice(&extra);
        for (_, d) in chs {
            ch_datas.push(d);
        }
    }
    for d in ch_datas {
        table.extend_from_slice(&d);
    }
    if !table.len().is_multiple_of(2) {
        table.push(0);
    }
    let mut lm = Vec::new();
    lm.extend_from_slice(&(table.len() as u32).to_be_bytes());
    lm.extend_from_slice(&table);
    lm.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&(lm.len() as u32).to_be_bytes());
    out.extend_from_slice(&lm);

    // 合成済み平坦 Image Data（Raw）
    out.extend_from_slice(&0u16.to_be_bytes());
    let n = (w as usize) * (h as usize);
    for c in merged_fill {
        out.extend(std::iter::repeat_n(c, n));
    }
    out
}

fn build_ase(w: u16, h: u16, flags: u32, frames: &[Vec<(u16, Vec<u8>)>]) -> Vec<u8> {
    let mut body = Vec::new();
    for chunks in frames {
        let mut fbody = Vec::new();
        for (kind, data) in chunks {
            fbody.extend_from_slice(&((6 + data.len()) as u32).to_le_bytes());
            fbody.extend_from_slice(&kind.to_le_bytes());
            fbody.extend_from_slice(data);
        }
        body.extend_from_slice(&((16 + fbody.len()) as u32).to_le_bytes());
        body.extend_from_slice(&0xF1FAu16.to_le_bytes());
        body.extend_from_slice(&(chunks.len() as u16).to_le_bytes());
        body.extend_from_slice(&100u16.to_le_bytes());
        body.extend_from_slice(&[0u8; 2]);
        body.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
        body.extend_from_slice(&fbody);
    }
    let mut out = vec![0u8; 128];
    out[0..4].copy_from_slice(&((128 + body.len()) as u32).to_le_bytes());
    out[4..6].copy_from_slice(&0xA5E0u16.to_le_bytes());
    out[6..8].copy_from_slice(&(frames.len() as u16).to_le_bytes());
    out[8..10].copy_from_slice(&w.to_le_bytes());
    out[10..12].copy_from_slice(&h.to_le_bytes());
    out[12..14].copy_from_slice(&32u16.to_le_bytes()); // RGBA
    out[14..18].copy_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn ase_layer(
    flags: u16,
    kind: u16,
    level: u16,
    blend: u16,
    opacity: u8,
    name: &str,
) -> (u16, Vec<u8>) {
    let mut b = Vec::new();
    b.extend_from_slice(&flags.to_le_bytes());
    b.extend_from_slice(&kind.to_le_bytes());
    b.extend_from_slice(&level.to_le_bytes());
    b.extend_from_slice(&[0u8; 4]);
    b.extend_from_slice(&blend.to_le_bytes());
    b.push(opacity);
    b.extend_from_slice(&[0u8; 3]);
    b.extend_from_slice(&(name.len() as u16).to_le_bytes());
    b.extend_from_slice(name.as_bytes());
    (0x2004, b)
}

fn ase_cel(layer: u16, x: i16, y: i16, opacity: u8, w: u16, h: u16, px: &[u8]) -> (u16, Vec<u8>) {
    let mut b = Vec::new();
    b.extend_from_slice(&layer.to_le_bytes());
    b.extend_from_slice(&x.to_le_bytes());
    b.extend_from_slice(&y.to_le_bytes());
    b.push(opacity);
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&0i16.to_le_bytes());
    b.extend_from_slice(&[0u8; 5]);
    b.extend_from_slice(&w.to_le_bytes());
    b.extend_from_slice(&h.to_le_bytes());
    b.extend_from_slice(&zlib::deflate_zlib(px, zlib::Level::Fast));
    (0x2005, b)
}

// ------------------------------------------------------------------ 結合テスト

#[test]
fn psd_unfold_full_lifecycle_delete_layer0_undo_draft_save_flatten_revert_gc() {
    let env = IoEnv::new();
    let p3_icc = standard_icc(ColorSpace::DisplayP3);
    let mut l0 = PsdLayerSpec::solid("土台背景", 2, 2, 12, 10, [40, 80, 160, 255]);
    l0.mask = Some((4, 4, 8, 6, 0, 0x01, 255));
    let mut l1_clip = PsdLayerSpec::solid("乗算クリップ", 4, 4, 8, 6, [200, 100, 50, 255]);
    l1_clip.clipping = 1;
    l1_clip.blend_key = *b"mul ";
    l1_clip.opacity = 180;
    let l2_empty = PsdLayerSpec::empty("空の画素レイヤー");
    let l3_child = PsdLayerSpec::solid("グループ内の子", 6, 4, 6, 6, [20, 220, 100, 255]);
    let psd = build_psd(
        20,
        16,
        Some(&p3_icc),
        [0, 0, 0, 255],
        &[
            l0,
            l1_clip,
            l2_empty,
            PsdLayerSpec::group_end(),
            l3_child,
            PsdLayerSpec::group_start("通過フォルダ", *b"pass", 230),
        ],
    );
    let item_id = env.add_item("psd", &psd, 20, 16, "multi");

    // 1. 初回オープン：自動展開・dirty == false・キャンバス実寸・Display P3 自動選定
    let opened = env.open_opts(item_id, false, false);
    assert!(opened.layers_unfolded);
    assert!(opened.layer_import_warnings.is_empty());
    assert!(
        !opened.outcome.status.dirty,
        "初回展開直後は dirty == false"
    );
    assert_eq!((opened.source.width, opened.source.height), (20, 16));
    let tree = IoEnv::image_layers(&opened.outcome);
    assert_eq!(tree.canvas, (20, 16));
    let root_names: Vec<Option<&str>> = tree
        .layers
        .iter()
        .filter(|l| l.chain == ChainTarget::Root)
        .map(|l| l.name.as_deref())
        .collect();
    assert_eq!(
        root_names,
        vec![
            Some("土台背景"),
            Some("空の画素レイヤー"),
            Some("通過フォルダ")
        ]
    );
    let base_layer = tree
        .layers
        .iter()
        .find(|l| l.name.as_deref() == Some("土台背景"))
        .unwrap();
    assert!(base_layer.clipped_base);
    assert!(base_layer.has_mask);
    assert!(base_layer.mask_node.is_some());
    let empty_layer = tree
        .layers
        .iter()
        .find(|l| l.name.as_deref() == Some("空の画素レイヤー"))
        .unwrap();
    assert_eq!(empty_layer.kind, LayerKind::Pixel);
    let pt_group = tree
        .layers
        .iter()
        .find(|l| l.name.as_deref() == Some("通過フォルダ"))
        .unwrap();
    assert_eq!(pt_group.kind, LayerKind::PassThroughGroup);

    // Display P3 ICC から作業色空間が DisplayP3 に自動選定されている
    let ed = editor_of(&env.env(), &opened.session).unwrap();
    {
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        assert_eq!(
            st.session.current().working_color_space(),
            Some(WorkingColorSpace::DisplayP3)
        );
    }

    // 2. レイヤー 0（InputId(0) を持つ ClippedBase）を削除 → InputId(0) 剪定・dirty == true
    let base_id = base_layer.id;
    let out_del = env.ok_step(&opened.session, vec![Step::RemoveLayer { layer: base_id }]);
    assert!(out_del.status.dirty);
    {
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        assert!(
            st.session
                .current()
                .inputs()
                .iter()
                .all(|s| s.id != InputId(0)),
            "レイヤー 0 削除後に InputId(0) は剪定される"
        );
    }

    // 3. Undo → InputId(0) が primary_pool から無エラーで復活し dirty == false に戻る！
    let out_undo = env.ok_step(&opened.session, vec![Step::Undo]);
    assert!(
        !out_undo.status.dirty,
        "初期状態まで Undo すると dirty == false に戻る"
    );
    {
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        assert!(
            st.session
                .current()
                .inputs()
                .iter()
                .any(|s| s.id == InputId(0)),
            "Undo で InputId(0) が復活する"
        );
    }

    // 4. Redo（InputId(0) が不在の状態！）→ close（下書きフラッシュ）→ 下書きから再開 → 上書き保存 v1
    let _ = env.ok_step(&opened.session, vec![Step::Redo]);
    close(&env.engine, &opened.session);

    // 下書きから再開（InputId(0) なし・複数/追加 Primary スロットでも正常オープン）
    let resumed = env.open_opts(item_id, true, false);
    assert!(resumed.draft.opened);
    assert!(resumed.layers_unfolded);
    assert!(resumed.outcome.status.dirty);

    // 上書き保存（v1）
    let started1 = save(
        &env.env(),
        &resumed.session,
        SaveMode::Overwrite,
        Some(FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        }),
    )
    .unwrap();
    env.wait_done(started1.job);
    close(&env.engine, &resumed.session);
    assert_consistent(&env.lib);

    // v1 の出力ハッシュを控え、v1 を開いて FlattenLayers（全元レイヤーを Fixed PNG へ統合・Primary 1 件保護）→ v2 上書き
    let v1_hash: Vec<u8> = env
        .lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT output_hash FROM item_versions WHERE item_id = ?1 AND version = 1",
                params![item_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let re1 = env.open_opts(item_id, false, false);
    assert!(!re1.outcome.status.dirty);
    let _ = env.ok_step(&re1.session, vec![Step::FlattenLayers]);
    let started2 = save(
        &env.env(),
        &re1.session,
        SaveMode::Overwrite,
        Some(FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        }),
    )
    .unwrap();
    env.wait_done(started2.job);

    // 別名保存（SaveAs）
    let started_as = save(
        &env.env(),
        &re1.session,
        SaveMode::SaveAs {
            title: "コピー".into(),
            stem: "copy_psd".into(),
        },
        Some(FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        }),
    )
    .unwrap();
    env.wait_done(started_as.job);
    close(&env.engine, &re1.session);
    assert_consistent(&env.lib);

    // GC で v1 の猶予ファイルを回収（file_state = Released）させたうえで v1 へバージョンの復元（元 PSD から 1 パス再構築して一致確認！）
    env.gc_8days_later();
    assert_consistent(&env.lib);
    let v1_state: String = env
        .lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT file_state FROM item_versions WHERE item_id = ?1 AND version = 1",
                params![item_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(
        v1_state,
        FileState::Released.as_str(),
        "GC で v1 が回収済みになる"
    );

    let re2 = env.open_opts(item_id, false, false);
    let rev1 = save(&env.env(), &re2.session, SaveMode::Revert { to: 1 }, None).unwrap();
    env.wait_done(rev1.job);
    close(&env.engine, &re2.session);
    assert_consistent(&env.lib);

    let head_hash: Vec<u8> = env
        .lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT hash FROM items WHERE id = ?1",
                params![item_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(
        head_hash, v1_hash,
        "GC 後のバージョン 1 へのバージョンの復元再構築が 1 ビット一致"
    );

    // バージョン 0（元の PSD）へのバージョンの復元
    let re3 = env.open_opts(item_id, false, false);
    let rev0 = save(&env.env(), &re3.session, SaveMode::Revert { to: 0 }, None).unwrap();
    env.wait_done(rev0.job);
    close(&env.engine, &re3.session);
    assert_consistent(&env.lib);
}

#[test]
fn psd_unsupported_warnings_and_flatten_reopen() {
    let env = IoEnv::new();
    let mut txt = PsdLayerSpec::solid("タイトル文字", 0, 0, 8, 8, [255, 0, 0, 255]);
    txt.blend_key = *b"diss"; // 未対応合成モード
    txt.extra.push((*b"TySh", vec![1, 2, 3, 4]));
    txt.extra.push((*b"lfx2", vec![5, 6, 7, 8]));
    let psd = build_psd(8, 8, None, [10, 200, 30, 255], &[txt]);
    let item_id = env.add_item("psd", &psd, 8, 8, "warn");

    // 既定オープン：レイヤー展開＋未対応要素警告が構造化 DTO として返る
    let unfolded = env.open_opts(item_id, false, false);
    assert!(unfolded.layers_unfolded);
    assert!(!unfolded.outcome.status.dirty);
    let kinds: Vec<&str> = unfolded
        .layer_import_warnings
        .iter()
        .map(|w| w.kind.as_str())
        .collect();
    assert!(kinds.contains(&"textLayer"), "{kinds:?}");
    assert!(kinds.contains(&"layerEffects"), "{kinds:?}");
    assert!(kinds.contains(&"blendMode"), "{kinds:?}");
    close(&env.engine, &unfolded.session);

    // 「合成済み 1 枚画像として開き直す」（flatten_layers: true）
    let flat = env.open_opts(item_id, false, true);
    assert!(!flat.layers_unfolded);
    assert!(flat.layer_import_warnings.is_empty());
    assert!(!flat.outcome.status.dirty);
    assert!(
        flat.outcome.doc.nodes.is_empty(),
        "平坦開きは空グラフ（単一 Primary）"
    );
    let sampled = sample(&env.env(), &flat.session, 0, 2, 2).unwrap().unwrap();
    assert_eq!(
        sampled.rgba,
        [10, 200, 30, 255],
        "平坦 Image Data の画素を直接読む"
    );
    close(&env.engine, &flat.session);
}

#[test]
fn aseprite_1frame_unfold_and_2frame_stays_frames() {
    let env = IoEnv::new();

    // 1 コマ多レイヤー Aseprite
    let ase1 = build_ase(
        8,
        8,
        1 | 2,
        &[vec![
            ase_layer(1 | 2, 0, 0, 0, 255, "背景"),
            ase_layer(1 | 2, 1, 0, 0, 200, "前景グループ"),
            ase_layer(1 | 2, 0, 1, 0, 255, "ドット"),
            ase_cel(0, 0, 0, 255, 8, 8, &[30, 60, 90, 255].repeat(64)),
            ase_cel(2, 2, 2, 255, 4, 4, &[240, 120, 40, 255].repeat(16)),
        ]],
    );
    let id1 = env.add_item("aseprite", &ase1, 8, 8, "sprite1");
    let op1 = env.open_opts(id1, false, false);
    assert!(op1.layers_unfolded);
    assert!(!op1.outcome.status.dirty);
    let tree = IoEnv::image_layers(&op1.outcome);
    assert_eq!(tree.layers.len(), 3); // 背景 + 前景グループ + 子「ドット」

    // 編集 → 上書き保存 → GC 整合
    let bg_id = tree.layers[0].id;
    let _ = env.ok_step(
        &op1.session,
        vec![Step::SetLayerVisible {
            layer: bg_id,
            visible: false,
        }],
    );
    let s1 = save(
        &env.env(),
        &op1.session,
        SaveMode::Overwrite,
        Some(FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        }),
    )
    .unwrap();
    env.wait_done(s1.job);
    close(&env.engine, &op1.session);
    assert_consistent(&env.lib);

    // 2 コマアニメ Aseprite：Frames のまま維持
    let ase2 = build_ase(
        4,
        4,
        1,
        &[
            vec![
                ase_layer(1 | 2, 0, 0, 0, 255, "L0"),
                ase_cel(0, 0, 0, 255, 4, 4, &[255, 0, 0, 255].repeat(16)),
            ],
            vec![ase_cel(0, 0, 0, 255, 4, 4, &[0, 0, 255, 255].repeat(16))],
        ],
    );
    let id2 = env.add_item("aseprite", &ase2, 4, 4, "anim2");
    let op2 = env.open_opts(id2, false, false);
    assert!(!op2.layers_unfolded);
    assert_eq!(op2.source.kind, "frames");
    assert_eq!(op2.source.frames, Some(2));
    assert!(!op2.outcome.status.dirty);
    close(&env.engine, &op2.session);
}

/// E29 検証用：複数 `Primary` × 異なる `DecodeOptions::layer` に対応した偽 `Platform` デコーダ。
struct FakeLayeredPlatformDecoder {
    mutate: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
}

impl Decoder for FakeLayeredPlatformDecoder {
    fn id(&self) -> &'static str {
        "fake-layered-platform/1"
    }
    fn tier(&self) -> Tier {
        Tier::Platform
    }
    fn env(&self) -> Option<CodecEnv> {
        Some(CodecEnv::new("test", "1").with("component", "fake"))
    }
    fn can_decode(&self, format: &str) -> bool {
        format == "psd"
    }
    fn supports_layer_decode(&self, format: &str) -> bool {
        format == "psd"
    }
    fn shape(
        &self,
        _src: &mut dyn ReadSeek,
        _format: &str,
        _opts: &DecodeOptions,
        _limits: &Limits,
    ) -> Result<Shape, EngineError> {
        Ok(Shape::Image {
            w: Dim::Exact(8),
            h: Dim::Exact(8),
            fmt: PixelFormat::Rgba8,
        })
    }
    fn decode(
        &self,
        _src: &mut dyn ReadSeek,
        _format: &str,
        opts: &DecodeOptions,
        _limits: &Limits,
        _mon: &dyn Monitor,
    ) -> Result<Value, EngineError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let idx = opts.layer.map_or(0, |l| l.index) as u8;
        let bump = if self.mutate.load(Ordering::Relaxed) {
            1
        } else {
            0
        };
        let px = Raster::filled(
            8,
            8,
            PixelFormat::Rgba8,
            None,
            &[idx * 50 + 10 + bump, 80, 160, 255],
        )?;
        Ok(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        })))
    }
}

struct FakePlatformFactory {
    mutate: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
}

impl EngineFactory for FakePlatformFactory {
    fn runtime_config(&self) -> RuntimeConfig {
        FakeEngineFactory::default().runtime_config()
    }
    fn codecs(&self, _work_dir: &Path) -> CodecSet {
        // 既存の psd-kura-dec/1 を外した組に偽 Platform デコーダだけを投入してアンカー生成経路を通す
        let mut set = CodecSet::default();
        let base = CodecSet::pinned();
        for d in base.all_decoders_for("png") {
            let _ = set.add_decoder(d.clone());
        }
        for d in base.all_decoders_for(anchor::FORMAT) {
            let _ = set.add_decoder(d.clone());
        }
        if let Some(e) = base.encoder(
            "png",
            &Shape::Image {
                w: Dim::Exact(8),
                h: Dim::Exact(8),
                fmt: PixelFormat::Rgba8,
            },
        ) {
            let _ = set.add_encoder(e.clone());
        }
        set.add_decoder(Arc::new(FakeLayeredPlatformDecoder {
            mutate: self.mutate.clone(),
            calls: self.calls.clone(),
        }))
        .unwrap();
        set
    }
}

#[test]
fn e29_multi_primary_platform_anchors_and_rebuild() {
    let mutate = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let env = IoEnv::with_factory(Arc::new(FakePlatformFactory {
        mutate: mutate.clone(),
        calls: calls.clone(),
    }));
    let psd = build_psd(
        8,
        8,
        None,
        [0, 0, 0, 255],
        &[
            PsdLayerSpec::solid("層0", 0, 0, 8, 8, [10, 80, 160, 255]),
            PsdLayerSpec::solid("層1", 0, 0, 8, 8, [60, 80, 160, 255]),
        ],
    );
    let item_id = env.add_item("psd", &psd, 8, 8, "e29");
    let op = env.open_opts(item_id, false, false);
    assert!(op.layers_unfolded);

    // 上書き保存 v1 → 2 つの Primary スロット（異なる DecodeOptions::layer）に対し 2 個のアンカーが作られる
    let s1 = save(
        &env.env(),
        &op.session,
        SaveMode::Overwrite,
        Some(FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        }),
    )
    .unwrap();
    env.wait_done(s1.job);
    close(&env.engine, &op.session);
    assert_consistent(&env.lib);

    let anchor_count: i64 = env
        .lib
        .db()
        .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM edit_anchors", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(
        anchor_count, 2,
        "2 つの Primary(layer=0/1) に別々のアンカーが作成される"
    );

    // もう 1 回上書き（v2）したあと v1 を GC で回収し、アンカー経由で v1 を OS デコーダ呼び出し 0 回で再構築できる！
    let op2 = env.open_opts(item_id, false, false);
    let tree2 = IoEnv::image_layers(&op2.outcome);
    let _ = env.ok_step(
        &op2.session,
        vec![Step::SetLayerBlend {
            layer: tree2.layers[1].id,
            mode: None,
            opacity: Some(0.5),
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }],
    );
    let s2 = save(
        &env.env(),
        &op2.session,
        SaveMode::Overwrite,
        Some(FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        }),
    )
    .unwrap();
    env.wait_done(s2.job);
    close(&env.engine, &op2.session);

    env.gc_8days_later();
    assert_consistent(&env.lib);

    calls.store(0, Ordering::Relaxed);
    let op3 = env.open_opts(item_id, false, false);
    let rev1 = save(&env.env(), &op3.session, SaveMode::Revert { to: 1 }, None).unwrap();
    env.wait_done(rev1.job);
    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "2 個のアンカーから再構築するため OS デコーダは呼ばれない"
    );
    close(&env.engine, &op3.session);
    assert_consistent(&env.lib);

    // 再度 v2 へ戻して v1 を GC 回収済みにしたあと：
    // (a) アンカーファイルを 1 個壊しても OS デコーダが元の値と一致していればフォールバック再構築が成功する
    let op4 = env.open_opts(item_id, false, false);
    let rev2 = save(&env.env(), &op4.session, SaveMode::Revert { to: 2 }, None).unwrap();
    env.wait_done(rev2.job);
    close(&env.engine, &op4.session);
    env.gc_8days_later();
    assert_consistent(&env.lib);

    let (a_hash, a_ext): (Vec<u8>, String) = env
        .lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT b.hash, b.ext FROM edit_anchors a JOIN blobs b ON b.id = a.blob_id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    let mut h32 = [0u8; 32];
    h32.copy_from_slice(&a_hash);
    std::fs::write(env.lib.layout().content_path(&h32, &a_ext), b"corrupt").unwrap();

    calls.store(0, Ordering::Relaxed);
    let op_fb = env.open_opts(item_id, false, false);
    assert!(
        calls.load(Ordering::Relaxed) >= 1,
        "破損アンカー時は OS デコーダへフォールバックして検証成功する"
    );
    close(&env.engine, &op_fb.session);

    // (b) OS デコーダの出力も改変（E29）→ open は EditorError::Mismatch、Revert ジョブも Failed で安全拒否される
    mutate.store(true, Ordering::Relaxed);
    let open_err = open(
        &env.env(),
        &OpenRequest {
            item_id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap_err();
    assert!(
        matches!(open_err, EditorError::Mismatch(_)),
        "破損アンカー＋改変 OS デコーダでの open は E29 Mismatch: {open_err:?}"
    );

    let rev_job = kura_core::edit::save::start_save(
        env.lib.db(),
        &env.jobs,
        &kura_core::edit::save::SaveRequest {
            item_id,
            base: kura_core_test_support::base_of(&env.lib, item_id),
            action: kura_core::edit::save::SaveAction::Revert { to: 1 },
        },
    )
    .unwrap();
    let rec = env.wait_record(rev_job);
    assert_eq!(
        rec.state,
        JobState::Failed,
        "破損アンカー＋改変 OS デコーダからのバージョンの復元は E29 で安全拒否される: {rec:?}"
    );
}

#[test]
fn recipe_from_unfolded_psd_rejected_until_pruned() {
    let env = IoEnv::new();
    let psd = build_psd(
        8,
        8,
        None,
        [0, 0, 0, 255],
        &[
            PsdLayerSpec::solid("層0", 0, 0, 8, 8, [10, 20, 30, 255]),
            PsdLayerSpec::solid("層1", 0, 0, 8, 8, [40, 50, 60, 255]),
        ],
    );
    let item_id = env.add_item("psd", &psd, 8, 8, "rec");
    let op = env.open_opts(item_id, false, false);
    let tree = IoEnv::image_layers(&op.outcome);
    let ed = editor_of(&env.env(), &op.session).unwrap();
    {
        let g = ed
            .lock_state()
            .as_ref()
            .unwrap()
            .session
            .current()
            .to_graph();
        assert!(
            Recipe::from_doc("展開PSD".into(), "".into(), &g, &|_| true, false, vec![]).is_err(),
            "複数 Primary 展開 PSD はレシピ化を拒否する"
        );
    }
    // 全元レイヤーを削除（image.blank のみ）→ レシピ化は既定 InputId(0) へ正規化されて成功
    let _ = env.ok_step(
        &op.session,
        vec![
            Step::RemoveLayer {
                layer: tree.layers[0].id,
            },
            Step::RemoveLayer {
                layer: tree.layers[1].id,
            },
        ],
    );
    {
        let g = ed
            .lock_state()
            .as_ref()
            .unwrap()
            .session
            .current()
            .to_graph();
        let rec =
            Recipe::from_doc("白紙化後".into(), "".into(), &g, &|_| true, false, vec![]).unwrap();
        assert_eq!(rec.graph.inputs.len(), 1);
        assert_eq!(rec.graph.inputs[0].id, InputId(0));
        assert_eq!(rec.graph.inputs[0].decode, DecodeOptions::default());
    }
    close(&env.engine, &op.session);
}

/// C1・M4 回帰テスト：0 入力 `image.blank` 起点の展開済み PSD・1 コマ Aseprite 上で、
/// `view.image.nodes`・画素レイヤー描画・`-2` マスクブラシ修正＆選択読込・選択適用 3 種・
/// メインチェーン `AddNode(crop)`・`ApplyPreset`・`compare_view(Original)`（crop なし／あり／レイヤー 0 削除後）が
/// すべて正常動作することを検証する。
#[test]
fn psd_and_aseprite_unfolded_spine_tools_and_compare_original() {
    let env = IoEnv::new();

    // プリセットを 1 件登録
    let mut preset_g = Graph::new_single();
    preset_g
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.5 }), 1)
        .unwrap();
    let preset_recipe = Recipe {
        name: "明るさ+0.5".into(),
        description: String::new(),
        kind: RecipeKind::Each,
        graph: preset_g,
        bindings: Vec::new(),
        ml_inputs: Vec::new(),
        pre_steps: Vec::new(),
    };
    let preset_id = env
        .lib
        .db()
        .write(move |tx| kura_core::edit::recipes::insert(tx, &preset_recipe, 1))
        .unwrap();

    // PSD：部分矩形レイヤー 0（左上に 6×6）＋ユーザーマスク `-2` 付きレイヤー 1＋空画素レイヤー 2
    // 平坦 Image Data は全面 [10, 200, 30, 255]（20×16）
    let l0_partial = PsdLayerSpec::solid("部分層0", 0, 0, 6, 6, [180, 40, 40, 255]);
    let mut l1_masked = PsdLayerSpec::solid("マスク付き層1", 0, 0, 20, 16, [40, 80, 220, 255]);
    l1_masked.mask = Some((2, 2, 10, 8, 0, 0x01, 255));
    let l2_empty = PsdLayerSpec::empty("空画素層");
    let psd = build_psd(
        20,
        16,
        None,
        [10, 200, 30, 255],
        &[l0_partial, l1_masked, l2_empty],
    );
    let item_id = env.add_item("psd", &psd, 20, 16, "spine_psd");

    let opened = env.open_opts(item_id, false, false);
    assert!(opened.layers_unfolded);
    let s = &opened.session;

    // 1. `view.image.nodes` が空でないこと（C1）
    let ViewOutcome::Shown(ViewInfo::Image(ref img0)) = opened.outcome.view else {
        panic!("expected image view");
    };
    assert!(
        !img0.nodes.is_empty(),
        "展開済み PSD でも view.image.nodes が導出されること"
    );
    let tree0 = img0.layers.clone().unwrap();
    let l0_id = tree0
        .layers
        .iter()
        .find(|l| l.name.as_deref() == Some("部分層0"))
        .unwrap()
        .id;
    let l1_id = tree0
        .layers
        .iter()
        .find(|l| l.name.as_deref() == Some("マスク付き層1"))
        .unwrap()
        .id;
    let l2_empty_id = tree0
        .layers
        .iter()
        .find(|l| l.name.as_deref() == Some("空画素層"))
        .unwrap()
        .id;

    // 2. 空画素レイヤーおよび新規追加画素レイヤーへの Step::Paint { target_layer: Some(..) } が成功し画素が描かれる
    let pen = |pts: &[(i64, i64)], rgba: [u8; 4]| {
        serde_json::to_value(PaintAction::Stroke {
            tool: Tool::Pen,
            color: Some(PaintColor::Rgba(rgba)),
            blend: Blend::Replace,
            brush: Brush {
                shape: BrushShape::Square,
                size: 2,
            },
            pixel_perfect: false,
            frame: 0,
            points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
        })
        .unwrap()
    };
    let _ = env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen(&[(15, 12)], [250, 10, 240, 255])],
            target: PaintTarget::Layer(l2_empty_id),
        }],
    );
    assert_eq!(
        sample(&env.env(), s, 0, 15, 12).unwrap().unwrap().rgba,
        [250, 10, 240, 255],
        "空画素レイヤーへのブラシ描画がキャンバスへ反映される"
    );

    let add_px = env.ok_step(
        s,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("新規画素".into()),
        }],
    );
    let new_px_id = add_px.created[0];
    let _ = env.ok_step(
        s,
        vec![Step::Paint {
            actions: vec![pen(&[(18, 14)], [5, 255, 250, 255])],
            target: PaintTarget::Layer(new_px_id),
        }],
    );
    assert_eq!(
        sample(&env.env(), s, 0, 18, 14).unwrap().unwrap().rgba,
        [5, 255, 250, 255],
        "新規画素レイヤーへのブラシ描画がキャンバスへ反映される"
    );

    // 3. PSD `-2` レイヤーマスクへの Step::PaintNodeMask および SelectionOp::LoadFromNode が成功する
    let mask_stroke = serde_json::to_value(MaskPaintAction {
        mode: MaskPaintMode::Add,
        value: 255,
        brush: Brush {
            shape: BrushShape::Square,
            size: 2,
        },
        points: PointList(vec![IPoint { x: 14, y: 10 }]),
    })
    .unwrap();
    let _ = env.ok_step(
        s,
        vec![Step::PaintNodeMask {
            node: l1_id,
            actions: vec![mask_stroke],
        }],
    );
    let loaded_sel = selection_op(
        &env.env(),
        s,
        SelectionOp::LoadFromNode {
            node: l1_id,
            combine: SelectionCombineMode::Replace,
        },
        &ImageViewport::whole(),
    )
    .unwrap();
    let SelectionOpOutcome::Shown(sel_info) = loaded_sel else {
        panic!("LoadFromNode が失敗しました: {loaded_sel:?}");
    };
    assert!(sel_info.active, "PSD -2 マスクから選択範囲を読み込める");

    // 読み戻した PSD `-2` マスク由来の選択範囲（SelectionExpr::PrimaryMask）をそのまま別レイヤーへ非破壊適用できる
    let _ = env.ok_step(
        s,
        vec![Step::AddLayerMask {
            layer: new_px_id,
            init: LayerMaskInit::FromSelection,
        }],
    );
    let _ = env.ok_step(s, vec![Step::RemoveLayerMask { layer: new_px_id }]);

    // 4. 選択範囲からの AddLayerMask(FromSelection)・AddAdjustmentLayer(attach_selection)・ApplySelectionAdjust
    let make_rect_sel = || {
        let out = selection_op(
            &env.env(),
            s,
            SelectionOp::Shape {
                kind: ShapeKind::Rect,
                rect: FixedRect {
                    x: 2 * 256,
                    y: 2 * 256,
                    w: 6 * 256,
                    h: 6 * 256,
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
        assert!(matches!(out, SelectionOpOutcome::Shown(ref info) if info.active));
    };
    make_rect_sel();
    let _ = env.ok_step(
        s,
        vec![Step::AddLayerMask {
            layer: new_px_id,
            init: LayerMaskInit::FromSelection,
        }],
    );
    make_rect_sel();
    let _ = env.ok_step(
        s,
        vec![Step::AddAdjustmentLayer {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.3 }),
            target: ChainTarget::Root,
            at: None,
            name: Some("選択露出".into()),
            attach_selection: true,
        }],
    );
    make_rect_sel();
    let _ = env.ok_step(
        s,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.tone".into(),
            v: 1,
            params: json!({ "contrast": 10.0 }),
            at: None,
        }],
    );

    // 5. メインチェーン末尾への ApplyPreset および Edit::AddNode("image.crop") が成功する
    let ed = editor_of(&env.env(), s).unwrap();
    let cur_len = ed
        .lock_state()
        .as_ref()
        .unwrap()
        .session
        .head()
        .backbone_chain()
        .unwrap()
        .len();
    let preset_out = env.ok_step(
        s,
        vec![Step::ApplyPreset {
            recipe_id: preset_id,
            at: cur_len,
        }],
    );
    assert_eq!(preset_out.created.len(), 1);

    // 6. compare_view(Original)：(a) crop なし → 平坦合成キャンバス全体 20×16・rgba8・恒等 mapping・平坦画素一致
    let vp_cmp = ImageViewport::whole();
    let CompareViewOutcome::Shown(cmp_nocrop) =
        compare_view(&env.env(), s, &vp_cmp, ImageCompare::Original).unwrap()
    else {
        panic!("compare_view(Original) crop なしが失敗");
    };
    assert_eq!(
        cmp_nocrop.full,
        (20, 16),
        "部分層0 (6×6) ではなくキャンバス全体 20×16"
    );
    assert_eq!(cmp_nocrop.format.as_deref(), Some("rgba8"));
    assert_eq!(
        cmp_nocrop.mapping,
        Some(ImageCompareMapping {
            scale_x: 1.0,
            scale_y: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
        })
    );
    let cmp_val = ed
        .published_compare_tile(&cmp_nocrop.key, cmp_nocrop.level, 0, 0, 0)
        .expect("公開比較値が取得できる");
    let Value::Image(cmp_img) = cmp_val.exact().expect("平坦比較はレベル 0 等倍の exact 値")
    else {
        panic!("expected image");
    };
    assert_eq!(
        cmp_img.px.pixel(15, 12).unwrap(),
        &[10, 200, 30, 255],
        "平坦 Image Data の画素と一致すること"
    );

    // (b) メインチェーン末尾へ image.crop(4, 2, 10, 8) を AddNode で足した後も compare_view(Original) が正確な mapping を返す
    let cur_len2 = ed
        .lock_state()
        .as_ref()
        .unwrap()
        .session
        .head()
        .backbone_chain()
        .unwrap()
        .len();
    let _ = env.ok_step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: cur_len2,
                op: "image.crop".into(),
                v: 1,
                params: json!({ "rect": { "x": 4, "y": 2, "w": 10, "h": 8 } }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let CompareViewOutcome::Shown(cmp_crop) =
        compare_view(&env.env(), s, &vp_cmp, ImageCompare::Original).unwrap()
    else {
        panic!("compare_view(Original) crop ありが失敗");
    };
    assert_eq!(cmp_crop.full, (20, 16));
    assert_eq!(
        cmp_crop.mapping,
        Some(ImageCompareMapping {
            scale_x: 1.0,
            scale_y: 1.0,
            offset_x: -4.0,
            offset_y: -2.0,
        })
    );

    // (c) レイヤー 0（InputId(0)）を削除した後も compare_view(Original) が Gray8 マスクではなく平坦 20×16 rgba8 を返す
    let _ = env.ok_step(s, vec![Step::RemoveLayer { layer: l0_id }]);
    let CompareViewOutcome::Shown(cmp_after_del) =
        compare_view(&env.env(), s, &vp_cmp, ImageCompare::Original).unwrap()
    else {
        panic!("compare_view(Original) レイヤー 0 削除後が失敗");
    };
    assert_eq!(cmp_after_del.full, (20, 16));
    assert_eq!(cmp_after_del.format.as_deref(), Some("rgba8"));
    assert_eq!(
        cmp_after_del.mapping,
        Some(ImageCompareMapping {
            scale_x: 1.0,
            scale_y: 1.0,
            offset_x: -4.0,
            offset_y: -2.0,
        })
    );
    close(&env.engine, s);

    // 7. 1 コマ Aseprite でも同様に view.image.nodes 非空・画素描画・compare_view(Original) 平坦全体一致を確認
    let ase1 = build_ase(
        8,
        8,
        1 | 2,
        &[vec![
            ase_layer(1 | 2, 0, 0, 0, 255, "部分ドット"),
            ase_cel(0, 2, 2, 255, 4, 4, &[200, 100, 50, 255].repeat(16)),
        ]],
    );
    let ase_id = env.add_item("aseprite", &ase1, 8, 8, "spine_ase");
    let op_ase = env.open_opts(ase_id, false, false);
    assert!(op_ase.layers_unfolded);
    let ViewOutcome::Shown(ViewInfo::Image(ref ase_view)) = op_ase.outcome.view else {
        panic!("expected image view");
    };
    assert!(!ase_view.nodes.is_empty());
    let sa = &op_ase.session;
    let px_ase = env.ok_step(
        sa,
        vec![Step::AddPixelLayer {
            target: ChainTarget::Root,
            at: None,
            name: Some("追記".into()),
        }],
    );
    let _ = env.ok_step(
        sa,
        vec![Step::Paint {
            actions: vec![pen(&[(0, 0)], [1, 2, 3, 255])],
            target: PaintTarget::Layer(px_ase.created[0]),
        }],
    );
    assert_eq!(
        sample(&env.env(), sa, 0, 0, 0).unwrap().unwrap().rgba,
        [1, 2, 3, 255]
    );
    let CompareViewOutcome::Shown(cmp_ase) =
        compare_view(&env.env(), sa, &vp_cmp, ImageCompare::Original).unwrap()
    else {
        panic!("1 コマ Aseprite の compare_view(Original) が失敗");
    };
    assert_eq!(
        cmp_ase.full,
        (8, 8),
        "部分セル 4×4 ではなくキャンバス全体 8×8"
    );
    assert_eq!(cmp_ase.format.as_deref(), Some("rgba8"));
    assert_eq!(
        cmp_ase.mapping,
        Some(ImageCompareMapping {
            scale_x: 1.0,
            scale_y: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
        })
    );
    close(&env.engine, sa);
}

/// R2-M2・R2-M3 回帰テスト：
/// - 先頭レイヤーが `-2` マスク付き空画素レイヤー（`InputId(0)` が `LayerChannel::Mask`）の PSD で
///   `LoadFromNode` → `AddAdjustmentLayer(attach_selection: true)` が `InputId(0)` 衝突を起こさず成功する（R2-M2）。
/// - `-2` マスクを `LoadFromNode` したあと元レイヤーを削除して `Primary(Mask)` スロットを剪定してから
///   `ApplySelectionAdjust` を呼ぶと、`created.len() == 1`（`layer.blend` ID のみ）で成功し、
///   `UnifiedUndo` 1 回で文書と選択範囲が同時復元される（R2-M3）。
#[test]
fn r2_primary_mask_sentinel_and_pruned_reattach_created_and_undo() {
    let env = IoEnv::new();

    // 先頭レイヤーが「空画素＋ユーザーマスク -2」→ g.inputs[0] が InputId(0) = LayerChannel::Mask！
    let mut l0_empty_masked = PsdLayerSpec::empty("先頭空マスク層");
    l0_empty_masked.mask = Some((2, 2, 8, 6, 0, 0x01, 255));
    let l1_color = PsdLayerSpec::solid("下の色層", 0, 0, 16, 12, [60, 140, 220, 255]);
    let psd = build_psd(
        16,
        12,
        None,
        [60, 140, 220, 255],
        &[l0_empty_masked, l1_color],
    );
    let item_id = env.add_item("psd", &psd, 16, 12, "r2_mask_first");

    let opened = env.open_opts(item_id, false, false);
    assert!(opened.layers_unfolded);
    let s = &opened.session;
    let ed = editor_of(&env.env(), s).unwrap();
    {
        let g = ed.lock_state().as_ref().unwrap().session.head().to_graph();
        assert_eq!(g.inputs[0].id, InputId(0));
        assert_eq!(
            g.inputs[0].decode.layer.map(|l| l.channel),
            Some(kura_engine::doc::LayerChannel::Mask),
            "先頭スロット InputId(0) が LayerChannel::Mask になっている前提条件"
        );
    }
    let tree = IoEnv::image_layers(&opened.outcome);
    let l0_id = tree
        .layers
        .iter()
        .find(|l| l.name.as_deref() == Some("先頭空マスク層"))
        .unwrap()
        .id;

    // R2-M2：LoadFromNode → AddAdjustmentLayer(attach_selection: true) が InputId(0) 衝突なく成功する
    let loaded = selection_op(
        &env.env(),
        s,
        SelectionOp::LoadFromNode {
            node: l0_id,
            combine: SelectionCombineMode::Replace,
        },
        &ImageViewport::whole(),
    )
    .unwrap();
    assert!(matches!(loaded, SelectionOpOutcome::Shown(ref info) if info.active));

    let adj_out = env.ok_step(
        s,
        vec![Step::AddAdjustmentLayer {
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.4 }),
            target: ChainTarget::Root,
            at: None,
            name: Some("マスク引継ぎ調整".into()),
            attach_selection: true,
        }],
    );
    assert_eq!(adj_out.created.len(), 1);
    let adj_id = adj_out.created[0];
    {
        let g = head_graph(&env.env(), s).unwrap();
        let adj_blend = g.nodes.iter().find(|n| n.id == adj_id).unwrap();
        assert_eq!(adj_blend.op, "layer.blend");
        let PortRef::Node { id: mask_refine_id } = adj_blend.inputs[2] else {
            panic!("マスクポートは mask.refine ノードのはず");
        };
        let mask_refine = g.nodes.iter().find(|n| n.id == mask_refine_id).unwrap();
        assert_eq!(mask_refine.op, "mask.refine");
        assert_eq!(
            mask_refine.inputs,
            vec![PortRef::Input { id: InputId(0) }],
            "mask.refine の入力 0 がメインチェーンポートへ誤置換されず InputId(0) (Gray8 マスク) のまま保持される"
        );
    }

    // R2-M3：再度 -2 マスクを選択へ読み込み → 元レイヤーと調整層を消して Primary(Mask) スロットを剪定 →
    // ApplySelectionAdjust が created.len() == 1（layer.blend ID）で成功し、UnifiedUndo 1 回で文書と選択が同時復元される
    let loaded2 = selection_op(
        &env.env(),
        s,
        SelectionOp::LoadFromNode {
            node: l0_id,
            combine: SelectionCombineMode::Replace,
        },
        &ImageViewport::whole(),
    )
    .unwrap();
    assert!(matches!(loaded2, SelectionOpOutcome::Shown(ref info) if info.active));

    let _ = env.ok_step(
        s,
        vec![
            Step::RemoveLayer { layer: adj_id },
            Step::RemoveLayer { layer: l0_id },
        ],
    );
    {
        let g = head_graph(&env.env(), s).unwrap();
        assert!(
            g.inputs
                .iter()
                .all(|slot| slot.decode.layer.map(|l| l.channel)
                    != Some(kura_engine::doc::LayerChannel::Mask)),
            "元レイヤー削除後に Primary(Mask) スロットが剪定されている"
        );
    }

    let before_apply_graph = head_graph(&env.env(), s).unwrap();
    let applied = env.ok_step(
        s,
        vec![Step::ApplySelectionAdjust {
            op: "adjust.tone".into(),
            v: 1,
            params: json!({ "contrast": 12.0 }),
            at: None,
        }],
    );
    assert_eq!(
        applied.created.len(),
        1,
        "Edit::Replace 分岐でも created は代表 layer.blend の 1 件のみ返すこと: {:?}",
        applied.created
    );
    let blend_id = applied.created[0];
    let after_apply_graph = head_graph(&env.env(), s).unwrap();
    let blend_node = after_apply_graph
        .nodes
        .iter()
        .find(|n| n.id == blend_id)
        .unwrap();
    assert_eq!(blend_node.op, "layer.blend");
    assert!(
        !applied.selection.as_ref().unwrap().active,
        "適用直後は選択が解除される"
    );

    let undone = env.ok_step(s, vec![Step::UnifiedUndo]);
    assert_eq!(
        head_graph(&env.env(), s).unwrap(),
        before_apply_graph,
        "UnifiedUndo 1 回で適用前の文書へ完全復元する"
    );
    assert!(
        undone.selection.as_ref().unwrap().active,
        "UnifiedUndo 1 回で選択範囲も同時に復活する"
    );
    close(&env.engine, s);
}

/// R2-M1 回帰テスト：`compare_view(ImageCompare::Original)` のオンデマンド平坦デコード完了後、
/// `register_fixed_external`（`st.lease.settle`）が予算競合で失敗したとき、`st.cache` の外部登録が
/// 巻き戻され、`st.primary_pool` にも未計上エントリが残らず `CompareViewOutcome::Failed(Busy)` が返ること。
#[test]
fn r2_compare_view_original_rolls_back_on_budget_settle_failure() {
    use kura_engine::budget::Class;
    use std::sync::{Mutex, mpsc};
    type SyncHook = Arc<Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>>;

    /// 本物の `psd-kura-dec/1` を包み、平坦デコード（`opts.layer.is_none()`）中だけ
    /// チャネル経由で同期するプローブ。`source::read` が `_lease` を返却してから
    /// `register_fixed_external` が走る直前に、外部リースで残予算を確実に占有する。
    struct SyncFlatDecodeProbe {
        inner: Arc<dyn Decoder>,
        hook: SyncHook,
    }

    impl Decoder for SyncFlatDecodeProbe {
        fn id(&self) -> &'static str {
            self.inner.id()
        }
        fn tier(&self) -> Tier {
            self.inner.tier()
        }
        fn can_decode(&self, format: &str) -> bool {
            self.inner.can_decode(format)
        }
        fn supports_layer_decode(&self, format: &str) -> bool {
            self.inner.supports_layer_decode(format)
        }
        fn work_bytes(&self, format: &str, shape: &Shape) -> u64 {
            self.inner.work_bytes(format, shape)
        }
        fn file_work_bytes(&self, format: &str, shape: &Shape, len: u64) -> u64 {
            self.inner.file_work_bytes(format, shape, len)
        }
        fn shape(
            &self,
            src: &mut dyn ReadSeek,
            format: &str,
            opts: &DecodeOptions,
            limits: &Limits,
        ) -> Result<Shape, EngineError> {
            self.inner.shape(src, format, opts, limits)
        }
        fn decode(
            &self,
            src: &mut dyn ReadSeek,
            format: &str,
            opts: &DecodeOptions,
            limits: &Limits,
            mon: &dyn Monitor,
        ) -> Result<Value, EngineError> {
            let val = self.inner.decode(src, format, opts, limits, mon)?;
            if opts.layer.is_none()
                && let Some((tx, rx)) = self.hook.lock().unwrap().take()
            {
                let _ = tx.send(());
                let _ = rx.recv();
            }
            Ok(val)
        }
    }

    struct TightBudgetFactory {
        hook: SyncHook,
    }

    impl EngineFactory for TightBudgetFactory {
        fn runtime_config(&self) -> RuntimeConfig {
            let mut cfg = FakeEngineFactory::default().runtime_config();
            // total = 14 MiB（reserved = want = 7 MiB）
            cfg.budget = Some(14 * 1024 * 1024);
            cfg
        }
        fn codecs(&self, _work_dir: &Path) -> CodecSet {
            let base = CodecSet::pinned();
            let psd_dec = base.decoder_by_id("psd-kura-dec/1").unwrap().clone();
            let mut set = CodecSet::default();
            for fmt in ["png", anchor::FORMAT] {
                for d in base.all_decoders_for(fmt) {
                    let _ = set.add_decoder(d.clone());
                }
            }
            if let Some(e) = base.encoder(
                "png",
                &Shape::Image {
                    w: Dim::Exact(8),
                    h: Dim::Exact(8),
                    fmt: PixelFormat::Rgba8,
                },
            ) {
                let _ = set.add_encoder(e.clone());
            }
            set.add_decoder(Arc::new(SyncFlatDecodeProbe {
                inner: psd_dec,
                hook: self.hook.clone(),
            }))
            .unwrap();
            set
        }
    }

    let hook: SyncHook = Arc::new(Mutex::new(None));
    let env = IoEnv::with_factory(Arc::new(TightBudgetFactory { hook: hook.clone() }));

    // 640×512 RGBA8（1.25 MiB）の展開 PSD：
    // - open 後にキャッシュを空にし、ダミー外部値（6 MiB）を追加して
    //   `st.cache.bytes() = 7.25 MiB > want(7 MiB)` に揃える（キャッシュ追い出し可能分は 0 B）
    // - source::read（≈ 5 MiB）は 7.25 + 5 <= 14 MiB で確実に通る
    // - source::read 解放直後に残り予算全量（6.75 MiB）を占有すると、
    //   register_fixed_external の +1.25 MiB（計 8.5 MiB > 7.25 MiB）は
    //   キャッシュ追い出しでも捻出できず 100% 決定的に Busy 失敗→ロールバックする！
    let psd = build_psd(
        640,
        512,
        None,
        [10, 20, 30, 255],
        &[PsdLayerSpec::solid(
            "全面層",
            0,
            0,
            640,
            512,
            [200, 100, 50, 255],
        )],
    );
    let item_id = env.add_item("psd", &psd, 640, 512, "r2_budget");
    let opened = env.open_opts(item_id, false, false);
    assert!(opened.layers_unfolded);
    let s = &opened.session;
    let ed = editor_of(&env.env(), s).unwrap();

    // 追い出し可能な描画キャッシュを空にし、外部値だけで want(7 MiB) を超える状態（7.25 MiB）に揃える
    let dummy_ext = Value::Image(Arc::new(Image {
        px: Raster::filled(1536, 1024, PixelFormat::Rgba8, None, &[0, 0, 0, 255]).unwrap(),
        meta: ImageMeta::default(),
    }));
    let (pool_before, bytes_before) = {
        let mut g = ed.lock_state();
        let st = g.as_mut().unwrap();
        st.cache.clear();
        st.reregister_cache_externals();
        register_fixed_external(st, &ed.runtime, &dummy_ext).unwrap();
        assert!(
            st.cache.bytes() > st.lease.want(),
            "外部値だけで want を超えておりキャッシュ縮小で空きを作れない前提"
        );
        (st.primary_pool.len(), st.cache.bytes())
    };
    let baseline_interactive = ed.runtime.budget().usage().unwrap().interactive;

    let (tx_entered, rx_entered) = mpsc::channel();
    let (tx_resume, rx_resume) = mpsc::channel();
    *hook.lock().unwrap() = Some((tx_entered, rx_resume));

    let lib_c = env.lib.clone();
    let engine_c = env.engine.clone();
    let jobs_ref = &env.jobs;
    let s_owned = s.to_string();
    let outcome = std::thread::scope(|scope| {
        let handle = scope.spawn(move || {
            let eenv = EditorEnv {
                storage: lib_c.editor_storage(),
                jobs: jobs_ref,
                engine: &engine_c,
            };
            compare_view(
                &eenv,
                &s_owned,
                &ImageViewport::whole(),
                ImageCompare::Original,
            )
        });

        // 1. compare_view が 1 回目の lock_state() を解放し source::read へ入ったことを確認
        if let Err(e) = rx_entered.recv_timeout(Duration::from_secs(2)) {
            let res = handle.join();
            panic!("平坦デコードプローブが呼ばれませんでした ({e:?}): {res:?}");
        }

        // 2. 2 回目の lock_state() をブロックするためメイン側でロックを保持してから source::read を完走させる
        let main_guard = ed.lock_state();
        tx_resume.send(()).unwrap();

        // 3. source::read の一時リース解放（interactive == baseline）を待ってから残予算を全額占有
        let budget = ed.runtime.budget();
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            let u = budget.usage().unwrap();
            if u.interactive <= baseline_interactive {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "source::read のリース解放を待機中にタイムアウト: {u:?}"
            );
            std::thread::yield_now();
        }
        let u = budget.usage().unwrap();
        let free = u.total.saturating_sub(u.interactive.saturating_add(u.bulk));
        assert!(free > 0, "占有できる空きがある前提: {u:?}");
        let drain_lease = budget
            .try_acquire(free, Class::Interactive)
            .unwrap()
            .expect("残予算を全額占有できる");

        // 4. ロックを解放 → compare_view が register_fixed_external で settle 失敗→ロールバックする
        drop(main_guard);
        let res = handle.join().unwrap().unwrap();
        drop(drain_lease);
        res
    });

    let CompareViewOutcome::Failed(prob) = outcome else {
        panic!("settle 失敗時は Failed を返すべき: {outcome:?}");
    };
    assert_eq!(prob.code, ProblemCode::Busy, "{prob:?}");

    // ロールバック検証：primary_pool にも st.cache にも未計上エントリが一切残っていないこと！
    let (pool_after, bytes_after) = {
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        (st.primary_pool.len(), st.cache.bytes())
    };
    assert_eq!(
        pool_after, pool_before,
        "settle 失敗時は primary_pool に登録しない"
    );
    assert_eq!(
        bytes_after, bytes_before,
        "settle 失敗時は cache の外部登録も完全に巻き戻される（リーク 0 B）"
    );
    assert_eq!(
        ed.runtime.budget().usage().unwrap().interactive,
        baseline_interactive,
        "settle 失敗後の対話リース計上もロールバックされて元の水準に戻る"
    );

    // 競合リース解放後は同じ compare_view(Original) が正常成功し、primary_pool へ計上される
    let ok = compare_view(
        &env.env(),
        s,
        &ImageViewport::whole(),
        ImageCompare::Original,
    )
    .unwrap();
    assert!(matches!(ok, CompareViewOutcome::Shown(_)), "{ok:?}");
    let pool_ok = ed.lock_state().as_ref().unwrap().primary_pool.len();
    assert_eq!(pool_ok, pool_before + 1);
    close(&env.engine, s);
}
