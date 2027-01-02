//! エディタのセッションのテスト（ダミーのエンジンの部品・固定の段のコーデックで、Linux でも回る）：開く・編集操作・取り消し・表示・
//! スポイト・タイルの配信・閉じると予算が 0・下書き・保存の連携。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kura_engine::budget::Class;
use kura_engine::codec::CodecSet;
use kura_engine::doc::{FormatChoice, InputId};
use kura_engine::render::InputValue;
use kura_engine::render::region::PartialValue;
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_engine::{Digest, Dim, Engine, Graph, NoMonitor, Value};
use rusqlite::params;
use serde_json::json;

use super::tests_support::stroke;
use super::*;
use kura_core::edit::{
    ENGINE_WORK_DIR, EditHandler, EngineFactory, RuntimeConfig, recipes, starter_recipes, versions,
};
use kura_core::jobs::{EventSink, JobKind};
use kura_core::library::{Library, LibrarySession, Services};
use kura_core_test_support::{FakeBackend, FakeEngineFactory};

const WAIT: Duration = Duration::from_secs(60);

fn png_of(value: &Value) -> Vec<u8> {
    CodecSet::pinned()
        .encode_bytes(value, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0
}

fn sprite_png(w: u32, h: u32, seed: u64) -> Vec<u8> {
    png_of(
        &InputGen::PixelSprite {
            w,
            h,
            fmt: PixelFormat::Rgba8,
            seed,
        }
        .generate()
        .unwrap(),
    )
}

fn noise_png(w: u32, h: u32, seed: u64) -> Vec<u8> {
    png_of(
        &InputGen::Noise {
            w,
            h,
            fmt: PixelFormat::Rgba8,
            seed,
        }
        .generate()
        .unwrap(),
    )
}

/// アイテムのファイル（PNG）を置いて行を入れる。
fn add_item(lib: &Library, bytes: &[u8], w: i64, h: i64) -> i64 {
    add_item_as(lib, bytes, "png", w, h)
}

/// アイテムのファイル（拡張子 `ext` の画像）を置いて行を入れる。
fn add_item_as(lib: &Library, bytes: &[u8], ext: &'static str, w: i64, h: i64) -> i64 {
    let hash = *blake3::hash(bytes).as_bytes();
    let path = lib.layout().content_path(&hash, ext);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    let size = bytes.len() as i64;
    lib.db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO items (hash, ext, kind, mime, size_bytes, width, height, title, original_name, original_path,
                                    source_site, imported_at, updated_at, thumb_state, proxy_state, analysis_state)
                 VALUES (?1, ?5, 'image', 'image/' || ?5, ?2, ?3, ?4, '絵', '絵.' || ?5, '/src/絵.' || ?5, 'local', 1, 1,
                         'ready', 'not_needed', 'ready')",
                params![&hash[..], size, w, h, ext],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
}

/// 予算を決められるダミーのファクトリ（固定の段だけのコーデックセット）。
struct Budgeted(u64);

impl EngineFactory for Budgeted {
    fn runtime_config(&self) -> RuntimeConfig {
        RuntimeConfig {
            cores: Some(2),
            budget: Some(self.0),
            ..RuntimeConfig::default()
        }
    }

    fn codecs(&self, _work_dir: &Path) -> CodecSet {
        CodecSet::pinned()
    }
}

/// 保存のジョブだけを動かすライブラリ（ジョブは [`Env::start_jobs`] まで動かさない）。
struct Env {
    _dir: tempfile::TempDir,
    lib: Arc<Library>,
    jobs: JobManager,
    engine: Arc<EngineServices>,
}

impl Env {
    fn new() -> Self {
        Self::with(Arc::new(FakeEngineFactory::default()))
    }

    fn with(factory: Arc<dyn EngineFactory>) -> Self {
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

    fn start_jobs(&self) {
        self.jobs.start().unwrap();
        assert!(self.jobs.wait_idle(WAIT));
    }

    fn open(&self, item_id: i64) -> Opened {
        self.open_with(item_id, Viewport::whole(), false)
    }

    fn open_with(&self, item_id: i64, viewport: Viewport, from_draft: bool) -> Opened {
        open(
            &self.env(),
            &OpenRequest {
                item_id,
                viewport,
                from_draft,
                flatten_layers: false,
            },
        )
        .unwrap()
    }

    fn step(&self, session: &str, steps: Vec<Step>) -> StepOutcome {
        step(&self.env(), session, steps, &Viewport::whole()).unwrap()
    }

    fn usage(&self) -> kura_engine::budget::Usage {
        self.engine.runtime().unwrap().budget().usage().unwrap()
    }
}

fn flip(axis: &str) -> Step {
    Step::Commit {
        edit: Edit::AddNode {
            at: 0,
            op: "image.flip".into(),
            v: 1,
            params: json!({ "axis": axis }),
            seed: None,
            extra_inputs: Vec::new(),
        },
        mode: CommitMode::Step,
    }
}

fn shown(v: &ViewOutcome) -> &ImageViewInfo {
    match v {
        ViewOutcome::Shown(ViewInfo::Image(info)) => info,
        other => panic!("表示できませんでした: {other:?}"),
    }
}

/// 元（PNG）に文書を適用した全体の値（キャッシュなしの正）。
fn rendered(png: &[u8], g: &Graph) -> Value {
    rendered_as(png, "png", g)
}

/// 元（形式 `format`）に文書を適用した全体の値（キャッシュなしの正）。
fn rendered_as(bytes: &[u8], format: &str, g: &Graph) -> Value {
    let engine = Engine::new().unwrap();
    let (value, _) = CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(bytes),
            format,
            &Default::default(),
            engine.limits(),
            &NoMonitor,
        )
        .unwrap();
    let plan = engine
        .compile(g, &BTreeMap::from([(InputId(0), value.shape())]))
        .unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value,
            source: Digest(*blake3::hash(bytes).as_bytes()),
        },
    )]);
    engine
        .render(&plan, &inputs, &NoMonitor)
        .unwrap()
        .outputs
        .remove(0)
        .value
}

/// 全体の値 `full` のフレーム `frame` のタイル `tx, ty` の RGBA8 と大きさ（配信の経路 `tile_rgba` とは別に作る：`read_rect` で行を
/// 詰めて読み、`for_each_rgba8_key` で色にする。各画素はスポイトの値（`sample`。16 ビットの四捨五入・パレットの色）とも照合する）。
fn expected_tile(full: &PartialValue, frame: u32, tx: u32, ty: u32) -> (u32, u32, Vec<u8>) {
    let r = full.frame_rect(frame).unwrap();
    let (x, y) = (tx * TILE, ty * TILE);
    let (w, h) = (TILE.min(r.w - x), TILE.min(r.h - y));
    let fmt = full.format().unwrap();
    let mut raw = vec![0u8; (w * h) as usize * fmt.bytes_per_pixel()];
    full.read_rect(
        frame,
        kura_engine::geom::IRect::new(i64::from(x), i64::from(y), w, h),
        &mut raw,
    )
    .unwrap();
    let palette = full.palette().map(|p| p.colors.as_slice());
    let mut out = Vec::new();
    kura_engine::imaging::convert::for_each_rgba8_key(fmt, palette, &raw, |k| {
        out.extend_from_slice(&k.to_be_bytes());
        true
    })
    .unwrap();
    for j in 0..h {
        for i in 0..w {
            let (cx, cy) = (r.x + i64::from(x + i), r.y + i64::from(y + j));
            let s = full.sample(frame, cx, cy).unwrap().unwrap();
            let at = ((j * w + i) * 4) as usize;
            assert_eq!(
                &out[at..at + 4],
                &s.rgba,
                "{fmt:?} フレーム {frame} の {cx},{cy}"
            );
        }
    }
    (w, h, out)
}

/// 配信したタイル（RGBA8 と PNG）が、全体の値のフレーム `frame` の同じタイル（[`expected_tile`]。右端・下端は小さい）と同じ。
/// PNG は読み直して大きさと画素を照合する。
fn assert_tiles_match(env: &Env, session: &str, rev: u64, level: u8, frame: u32, expected: &Value) {
    let full = PartialValue::full(expected.clone());
    let rect = full.frame_rect(frame).unwrap();
    let (nx, ny) = (rect.w.div_ceil(TILE), rect.h.div_ceil(TILE));
    let get = |tx: u32, ty: u32, format: TileFormat| {
        tile::serve(
            &env.engine,
            &TileRequest {
                session,
                rev,
                level,
                frame,
                tx,
                ty,
                format,
            },
        )
    };
    for ty in 0..ny {
        for tx in 0..nx {
            let (w, h, want) = expected_tile(&full, frame, tx, ty);
            let got = get(tx, ty, TileFormat::Rgba).unwrap();
            assert_eq!(got, want, "フレーム {frame} のタイル {tx},{ty}（RGBA8）");
            let png = get(tx, ty, TileFormat::Png).unwrap();
            let (decoded, _) = CodecSet::pinned()
                .decode(
                    &mut std::io::Cursor::new(png),
                    "png",
                    &Default::default(),
                    Engine::new().unwrap().limits(),
                    &NoMonitor,
                )
                .unwrap();
            let decoded = PartialValue::full(decoded);
            assert_eq!(decoded.format(), Some(PixelFormat::Rgba8));
            let r = decoded.frame_rect(0).unwrap();
            assert_eq!(
                (r.w, r.h),
                (w, h),
                "フレーム {frame} のタイル {tx},{ty}（PNG）"
            );
            let mut px = vec![0u8; want.len()];
            decoded.read_rect(0, r, &mut px).unwrap();
            assert_eq!(px, want, "フレーム {frame} のタイル {tx},{ty}（PNG）");
        }
    }
    // 範囲の外のタイルはない
    assert_eq!(get(nx, 0, TileFormat::Rgba).unwrap_err().status(), 404);
    assert_eq!(get(0, ny, TileFormat::Rgba).unwrap_err().status(), 404);
}

/// 開くと対話の使用量と予約枠が 0 より大きく、閉じると 0（NFR-17・ADR-154）。閉じたセッションには応答しない。
#[test]
fn open_reserves_the_budget_and_close_returns_it() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(40, 30, 1), 40, 30);
    let opened = env.open(id);
    let u = env.usage();
    assert!(u.interactive > 0 && u.reserved > 0, "{u:?}");
    assert_eq!(u.reserved, kura_engine::budget::default_reserved(u.total));
    assert_eq!(opened.item_id, id);
    assert_eq!(opened.base_version, 0);
    assert_eq!(opened.source.kind, "image");
    assert_eq!((opened.source.width, opened.source.height), (40, 30));
    assert!(!opened.draft.exists);
    assert!(!opened.outcome.status.dirty);
    let info = shown(&opened.outcome.view);
    assert_eq!(
        (info.level, info.full, info.canvas),
        (0, (40, 30), (40, 30))
    );
    assert_eq!(info.changed, ChangedTiles::All);
    assert_eq!(opened.outcome.doc.base, None);
    assert!(opened.outcome.doc.nodes.is_empty());

    close(&env.engine, &opened.session);
    let u = env.usage();
    assert_eq!((u.interactive, u.reserved, u.standing), (0, 0, 0), "{u:?}");
    assert!(matches!(
        step(&env.env(), &opened.session, Vec::new(), &Viewport::whole()),
        Err(EditorError::NoSession)
    ));
    // 2 回閉じても、未知のセッションを閉じても何もしない
    close(&env.engine, &opened.session);
    close(&env.engine, "abc");
}

/// ライブラリを閉じると、開いていたエディタも閉じる（予約枠が 0 に戻る）。
#[test]
fn closing_the_library_closes_the_editor() {
    let dir = tempfile::tempdir().unwrap();
    let services = Services::new(Arc::new(FakeBackend))
        .with_engine(Arc::new(FakeEngineFactory::default()) as Arc<dyn EngineFactory>);
    let session =
        LibrarySession::create(&dir.path().join("L"), Arc::new(|_| {}), services).unwrap();
    session.wait_ready();
    let id = add_item(session.library(), &sprite_png(16, 16, 2), 16, 16);
    let env = EditorEnv::of(&session).unwrap();
    let opened = open(
        &env,
        &OpenRequest {
            item_id: id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let engine = session.engine().unwrap().clone();
    assert!(engine.editor_for(&opened.session).is_some());
    assert!(engine.runtime().unwrap().budget().usage().unwrap().reserved > 0);
    session.close();
    let u = engine.runtime().unwrap().budget().usage().unwrap();
    assert_eq!((u.interactive, u.reserved), (0, 0), "{u:?}");
    assert!(engine.current_editor().is_none());
}

/// 編集操作を適用すると表示の経路で描き、配信するタイルはキャッシュなしの描画と同じ。取り消し・やり直しは戻った先の番号を返し、
/// 文書の差分は変わったノードだけ。
#[test]
fn steps_render_like_the_bulk_path_and_undo_returns_to_earlier_revs() {
    let env = Env::new();
    let png = sprite_png(300, 280, 3);
    let id = add_item(&env.lib, &png, 300, 280);
    let opened = env.open(id);
    let s = &opened.session;
    let rev0 = opened.outcome.status.rev;

    let out = env.step(s, vec![flip("horizontal")]);
    assert_eq!(out.rejected, None);
    assert_eq!(out.created, vec![NodeId(1)]);
    assert!(out.status.dirty && out.status.can_undo && !out.status.can_redo);
    assert_eq!(out.doc.base, Some(rev0));
    assert_eq!(out.doc.order, vec![NodeId(1)]);
    assert_eq!(out.doc.nodes[0].op, "image.flip");
    let info = shown(&out.view);
    let rev1 = info.rev;
    assert_eq!(rev1, out.status.rev);
    assert!(
        matches!(&info.changed, ChangedTiles::Tiles(t) if !t.is_empty()),
        "{:?}",
        info.changed
    );
    let mut g = Graph::new_single();
    g.push_linear("image.flip", 1, json!({ "axis": "horizontal" }), 0)
        .unwrap();
    assert_tiles_match(&env, s, rev1, 0, 0, &rendered(&png, &g));

    // 2 操作をまとめて適用して、描くのは 1 回
    let out = env.step(
        s,
        vec![
            Step::Commit {
                edit: Edit::SetParam {
                    node: NodeId(1),
                    key: "axis".into(),
                    value: json!("vertical"),
                },
                mode: CommitMode::Step,
            },
            flip("horizontal"),
        ],
    );
    assert_eq!(out.created, vec![NodeId(2)]);
    assert_eq!(out.doc.order, vec![NodeId(2), NodeId(1)]);
    assert_eq!(out.doc.nodes.len(), 2, "足したノードと引数を変えたノード");
    let rev3 = shown(&out.view).rev;
    let mut g = Graph::new_single();
    g.push_linear("image.flip", 1, json!({ "axis": "horizontal" }), 0)
        .unwrap();
    g.push_linear("image.flip", 1, json!({ "axis": "vertical" }), 0)
        .unwrap();
    assert_tiles_match(&env, s, rev3, 0, 0, &rendered(&png, &g));

    // 取り消し：戻った先の編集操作の番号（1 操作目のあと）。やり直しは同じ番号
    let back = env.step(s, vec![Step::Undo, Step::Undo]);
    assert_eq!(back.status.rev, rev1);
    assert!(back.status.can_redo);
    assert_eq!(back.doc.order, vec![NodeId(1)]);
    let again = env.step(s, vec![Step::Redo]);
    assert_ne!(
        again.status.rev, rev3,
        "2 操作目のあとの番号（1 操作目と 2 操作目は別の編集操作）"
    );
    let again = env.step(s, vec![Step::Redo]);
    assert_eq!(again.status.rev, rev3);
    // 表示だけ：変わったタイルはない
    let same = view(&env.env(), s, &Viewport::whole()).unwrap();
    assert!(same.doc.is_empty());
    assert_eq!(shown(&same.view).changed, ChangedTiles::Tiles(Vec::new()));
}

/// 計画を作れない編集操作は拒否し、状態を変えない（それより前の編集操作は残る）。仮の値は確定・取り消しができる。
#[test]
fn invalid_steps_are_rejected_and_previews_commit_or_cancel() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(32, 32, 4), 32, 32);
    let opened = env.open(id);
    let s = &opened.session;
    let out = env.step(
        s,
        vec![
            flip("vertical"),
            Step::Commit {
                edit: Edit::SetParam {
                    node: NodeId(1),
                    key: "axis".into(),
                    value: json!("diagonal"),
                },
                mode: CommitMode::Step,
            },
            flip("horizontal"),
        ],
    );
    let rejected = out.rejected.clone().unwrap();
    assert_eq!(rejected.index, 1);
    assert_eq!(rejected.problem.code, ProblemCode::Invalid);
    assert!(!rejected.problem.issues.is_empty(), "{rejected:?}");
    assert_eq!(
        out.doc.order,
        vec![NodeId(1)],
        "拒否した編集操作のあとの編集操作は適用しない"
    );
    let before = out.status.rev;
    shown(&out.view);

    // 仮の値：履歴に入らない。捨てるとヘッドに戻り、確定すると 1 操作になる
    let set = |axis: &str| Edit::SetParam {
        node: NodeId(1),
        key: "axis".into(),
        value: json!(axis),
    };
    let p = env.step(
        s,
        vec![Step::Preview {
            edit: set("horizontal"),
        }],
    );
    assert!(p.status.provisional);
    assert_eq!(p.status.head, before);
    assert_ne!(p.status.rev, before);
    let c = env.step(s, vec![Step::CancelPreview]);
    assert_eq!((c.status.rev, c.status.provisional), (before, false));
    let p = env.step(
        s,
        vec![Step::Preview {
            edit: set("horizontal"),
        }],
    );
    let c = env.step(
        s,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    assert_eq!(c.status.rev, p.status.rev, "確定は仮の値の番号を引き継ぐ");
    assert_eq!(c.status.head, c.status.rev);
    // 拒否する仮の値は前の状態のまま
    let r = env.step(
        s,
        vec![Step::Preview {
            edit: set("diagonal"),
        }],
    );
    assert!(r.rejected.is_some());
    assert!(!r.status.provisional);
}

/// 描画：最初の 1 本は末尾に `paint.actions` を足す 1 操作、次からはそのノードへ追記。文書の差分は数だけ。スポイトは等倍の値。
#[test]
fn paint_steps_append_to_the_last_paint_node_and_sample_reads_them() {
    let env = Env::new();
    let png = noise_png(64, 48, 5);
    let id = add_item(&env.lib, &png, 64, 48);
    let opened = env.open(id);
    let s = &opened.session;
    let red = [255, 0, 0, 255];
    let out = env.step(
        s,
        vec![Step::Paint {
            actions: vec![stroke(&[(2, 3), (10, 3)], red)],
            target: PaintTarget::BackboneTail,
        }],
    );
    assert_eq!(out.rejected, None);
    assert_eq!(out.created, vec![NodeId(1)]);
    assert_eq!(out.doc.nodes[0].op, "paint.actions");
    assert_eq!(out.doc.nodes[0].log.as_ref().map(|l| l.count), Some(1));
    let out = env.step(
        s,
        vec![Step::Paint {
            actions: vec![stroke(&[(5, 20)], [0, 0, 255, 255])],
            target: PaintTarget::BackboneTail,
        }],
    );
    assert!(out.created.is_empty(), "追記");
    assert_eq!(out.doc.nodes.len(), 1);
    assert_eq!(out.doc.nodes[0].log.as_ref().map(|l| l.count), Some(2));
    assert_eq!(out.doc.nodes[0].params, json!({ "actions": [] }));
    let undo_point = out.status.rev;
    // 末尾がほかの操作なら、新しい paint.actions を末尾に足す
    let out = env.step(
        s,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 1,
                    op: "image.flip".into(),
                    v: 1,
                    params: json!({ "axis": "vertical" }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Paint {
                actions: vec![stroke(&[(0, 0)], red)],
                target: PaintTarget::BackboneTail,
            },
        ],
    );
    assert_eq!(out.created, vec![NodeId(2), NodeId(3)]);
    assert_eq!(out.doc.order, vec![NodeId(1), NodeId(2), NodeId(3)]);
    let back = env.step(s, vec![Step::Undo, Step::Undo]);
    assert_eq!(back.status.rev, undo_point);

    assert_eq!(
        sample(&env.env(), s, 0, 4, 3).unwrap(),
        Some(Sampled {
            rgba: red,
            index: None
        })
    );
    assert_eq!(
        sample(&env.env(), s, 0, 5, 20).unwrap().map(|p| p.rgba),
        Some([0, 0, 255, 255])
    );
    assert_eq!(sample(&env.env(), s, 0, 64, 0).unwrap(), None, "画像の外");
    assert_eq!(sample(&env.env(), s, 0, -1, 0).unwrap(), None);
}

/// タイルは表示した今か直前の rev・レベルにだけ応答する（ほかは 404）。PNG は RGBA8 と同じ画素。
#[test]
fn tiles_answer_only_the_published_views() {
    let env = Env::new();
    let png = sprite_png(300, 260, 6);
    let id = add_item(&env.lib, &png, 300, 260);
    let opened = env.open(id);
    let s = opened.session.clone();
    let rev0 = shown(&opened.outcome.view).rev;
    let rev1 = shown(&env.step(&s, vec![flip("horizontal")]).view).rev;
    let req = |rev: u64, level: u8, tx: u32, ty: u32, format: TileFormat| {
        tile::serve(
            &env.engine,
            &TileRequest {
                session: &s,
                rev,
                level,
                frame: 0,
                tx,
                ty,
                format,
            },
        )
    };
    // 今と直前の表示
    assert_eq!(
        req(rev1, 0, 1, 1, TileFormat::Rgba).unwrap().len(),
        44 * 4 * 4
    );
    assert_eq!(
        req(rev0, 0, 0, 0, TileFormat::Rgba).unwrap().len(),
        256 * 256 * 4
    );
    let rev2 = shown(&env.step(&s, vec![flip("vertical")]).view).rev;
    // 2 つ前の表示・違うレベル・範囲の外・違うセッションは 404
    for (what, r) in [
        ("2 つ前", req(rev0, 0, 0, 0, TileFormat::Rgba)),
        ("レベル", req(rev2, 1, 0, 0, TileFormat::Rgba)),
        ("範囲の外", req(rev2, 0, 2, 0, TileFormat::Rgba)),
        ("フレーム", {
            tile::serve(
                &env.engine,
                &TileRequest {
                    session: &s,
                    rev: rev2,
                    level: 0,
                    frame: 1,
                    tx: 0,
                    ty: 0,
                    format: TileFormat::Rgba,
                },
            )
        }),
    ] {
        assert_eq!(r.unwrap_err().status(), 404, "{what}");
    }
    let other = tile::serve(
        &env.engine,
        &TileRequest {
            session: "abc",
            rev: rev2,
            level: 0,
            frame: 0,
            tx: 0,
            ty: 0,
            format: TileFormat::Rgba,
        },
    );
    assert_eq!(other.unwrap_err().status(), 404);
    // PNG は同じ画素
    let raw = req(rev2, 0, 1, 0, TileFormat::Rgba).unwrap();
    let png_tile = req(rev2, 0, 1, 0, TileFormat::Png).unwrap();
    let (decoded, _) = CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(png_tile),
            "png",
            &Default::default(),
            Engine::new().unwrap().limits(),
            &NoMonitor,
        )
        .unwrap();
    let (_, _, again) = tile::tile_rgba(&PartialValue::full(decoded), 0, 0, 0).unwrap();
    assert_eq!(again, raw);
    close(&env.engine, &s);
    assert_eq!(
        req(rev2, 0, 0, 0, TileFormat::Rgba).unwrap_err().status(),
        404
    );
}

/// 縮小して見るとレベルの計画で描き（レベルのタイル）、操作中は 1 段階粗い。範囲を指すと範囲のタイルが有効になる。
#[test]
fn zoomed_out_views_use_coarser_levels() {
    let env = Env::new();
    let png = noise_png(1024, 768, 7);
    let id = add_item(&env.lib, &png, 1024, 768);
    let vp = Viewport::from(ImageViewport {
        scale: 0.25,
        ..ImageViewport::whole()
    });
    let opened = env.open_with(id, vp.clone(), false);
    let info = shown(&opened.outcome.view);
    assert_eq!(
        (info.level, info.canvas, info.full),
        (2, (256, 192), (1024, 768))
    );
    let s = &opened.session;
    let moving = Viewport::from(ImageViewport {
        interacting: true,
        ..vp.image()
    });
    let out = step(&env.env(), s, Vec::new(), &moving).unwrap();
    assert_eq!(shown(&out.view).level, 3);
    assert_eq!(
        shown(&out.view).changed,
        ChangedTiles::All,
        "レベルを替えると全体"
    );
    // 等倍で一部だけを見る
    let part = Viewport::from(ImageViewport {
        rect: Some(kura_engine::geom::IRect::new(300, 300, 100, 100)),
        ..ImageViewport::whole()
    });
    let out = step(&env.env(), s, vec![flip("horizontal")], &part).unwrap();
    let info = shown(&out.view);
    assert_eq!(info.level, 0);
    let tile = tile::serve(
        &env.engine,
        &TileRequest {
            session: s,
            rev: info.rev,
            level: 0,
            frame: 0,
            tx: 1,
            ty: 1,
            format: TileFormat::Rgba,
        },
    );
    assert!(tile.is_ok());
    // 見ていないタイルは描いていない
    let far = tile::serve(
        &env.engine,
        &TileRequest {
            session: s,
            rev: info.rev,
            level: 0,
            frame: 0,
            tx: 3,
            ty: 2,
            format: TileFormat::Rgba,
        },
    );
    assert_eq!(far.unwrap_err().status(), 404);
}

/// 予算：元を読む見積もりが予算の全体を超えれば TooLarge、空いていなければ Busy（どちらもエディタを残さない）。
#[test]
fn opening_respects_the_budget() {
    let env = Env::with(Arc::new(Budgeted(1 << 20)));
    let id = add_item(&env.lib, &noise_png(1024, 1024, 8), 1024, 1024);
    let r = open(
        &env.env(),
        &OpenRequest {
            item_id: id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    );
    assert!(matches!(r, Err(EditorError::TooLarge(_))), "{r:?}");
    assert!(env.engine.current_editor().is_none());
    let u = env.usage();
    assert_eq!((u.interactive, u.reserved), (0, 0));

    let env = Env::with(Arc::new(Budgeted(64 << 20)));
    let id = add_item(&env.lib, &noise_png(256, 256, 9), 256, 256);
    let budget = env.engine.runtime().unwrap().budget().clone();
    let hog = budget
        .try_acquire(budget.total(), Class::Bulk)
        .unwrap()
        .unwrap();
    let r = open(
        &env.env(),
        &OpenRequest {
            item_id: id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    );
    assert!(matches!(r, Err(EditorError::Busy(_))), "{r:?}");
    assert!(env.engine.current_editor().is_none());
    drop(hog);
    let opened = env.open(id);
    shown(&opened.outcome.view);
}

/// 画像でないもの・ゴミ箱のもの・ないものは開かない。前のエディタは別のアイテムを開くと閉じる。
#[test]
fn open_refuses_other_kinds_and_replaces_the_previous_editor() {
    let env = Env::new();
    let a = add_item(&env.lib, &sprite_png(8, 8, 10), 8, 8);
    let b = add_item(&env.lib, &sprite_png(8, 8, 11), 8, 8);
    let first = env.open(a);
    let second = env.open(b);
    assert_ne!(first.session, second.session);
    assert!(env.engine.editor_for(&first.session).is_none());
    assert!(env.engine.editor_for(&second.session).is_some());
    assert!(is_session_id(&second.session), "{}", second.session);
    let r = open(
        &env.env(),
        &OpenRequest {
            item_id: 999,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    );
    assert!(matches!(r, Err(EditorError::NotFound(_))), "{r:?}");
    env.lib
        .db()
        .write(move |tx| {
            tx.execute("UPDATE items SET trashed_at = 1 WHERE id = ?1", [a])?;
            tx.execute("UPDATE items SET kind = 'video' WHERE id = ?1", [b])?;
            Ok(())
        })
        .unwrap();
    for id in [a, b] {
        let r = open(
            &env.env(),
            &OpenRequest {
                item_id: id,
                viewport: Viewport::whole(),
                from_draft: false,
                flatten_layers: false,
            },
        );
        assert!(
            matches!(
                r,
                Err(EditorError::Conflict(_) | EditorError::Invalid { .. })
            ),
            "{r:?}"
        );
    }
}

/// 下書き：ヘッドが変わると置き、閉じても残る（S17）。下書きから開くと同じ文書で dirty、保存したヘッドに戻ると捨てる。
#[test]
fn drafts_follow_the_head_and_reopen_as_unsaved() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(20, 20, 12), 20, 20);
    let opened = env.open(id);
    let s = &opened.session;
    env.step(s, vec![flip("horizontal")]);
    super::current_editor(&env.engine).unwrap().autosave.flush();
    let draft = env.lib.db().read(|c| drafts::get(c, id)).unwrap().unwrap();
    assert_eq!(draft.base.version, 0);
    assert_eq!(draft.after_job, None);
    // 保存したヘッド（開いた文書）に戻ると捨てる
    env.step(s, vec![Step::Undo]);
    super::current_editor(&env.engine).unwrap().autosave.flush();
    assert!(env.lib.db().read(|c| drafts::get(c, id)).unwrap().is_none());
    env.step(s, vec![Step::Redo, flip("vertical")]);
    close(&env.engine, s);
    let draft = env.lib.db().read(|c| drafts::get(c, id)).unwrap().unwrap();

    // 開き直す：下書きがあることを通知する（ヘッドの文書で開く）
    let plain = env.open(id);
    assert!(plain.draft.exists && plain.draft.fresh && !plain.draft.opened);
    assert!(plain.outcome.doc.nodes.is_empty());
    // 下書きから開く：同じ文書で、保存していない
    let restored = env.open_with(id, Viewport::whole(), true);
    assert!(restored.draft.opened);
    assert_eq!(restored.outcome.doc.order.len(), 2);
    assert!(restored.outcome.status.dirty);
    let editor = super::current_editor(&env.engine).unwrap();
    let head_digest = {
        let st = editor.lock_state();
        let st = st.as_ref().unwrap();
        kura_engine::doc_parts::split(&st.session.head().to_graph())
            .unwrap()
            .root
    };
    assert_eq!(head_digest, draft.doc);
    // 捨てる
    assert!(discard_draft(&env.env(), id).unwrap());
    assert!(!discard_draft(&env.env(), id).unwrap());
}

/// 保存：投入したあとも編集を続けられ、終わるまで次の保存は Busy。終わると土台が新しいヘッドになり、投入時の編集操作に保存のフラグが
/// 付く（その編集操作に戻ると dirty でない）。保存のあとに続けた編集の下書きは、新しいヘッドを土台にする。
#[test]
fn saving_continues_editing_and_marks_the_saved_rev() {
    let env = Env::new();
    let png = sprite_png(24, 20, 13);
    let id = add_item(&env.lib, &png, 24, 20);
    let opened = env.open(id);
    let s = &opened.session;
    let saved_rev = env.step(s, vec![flip("horizontal")]).status.rev;
    let started = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    assert_eq!(started.status.saving, Some(started.job));
    assert!(started.doc.is_empty());
    // 保存の間も編集を続ける
    let more = env.step(s, vec![flip("vertical")]);
    assert_eq!(more.status.saving, Some(started.job));
    let busy = save(&env.env(), s, SaveMode::Overwrite, None);
    assert!(matches!(busy, Err(EditorError::Busy(_))), "{busy:?}");

    env.start_jobs();
    let after = view(&env.env(), s, &Viewport::whole()).unwrap();
    assert_eq!(after.status.saving, None);
    assert!(after.status.dirty, "ヘッドは保存した編集操作より後");
    assert!(
        after.notices.iter().any(|n| n == "保存しました"),
        "{:?}",
        after.notices
    );
    let head = env
        .lib
        .db()
        .read(|c| versions::head(c, id))
        .unwrap()
        .unwrap();
    assert_eq!(head.version, 1);
    {
        let editor = super::current_editor(&env.engine).unwrap();
        let st = editor.lock_state();
        let st = st.as_ref().unwrap();
        assert_eq!(
            st.base,
            Base {
                hash: head.hash,
                version: 1
            }
        );
    }
    let back = env.step(s, vec![Step::Undo]);
    assert_eq!(back.status.rev, saved_rev);
    assert!(!back.status.dirty, "保存した編集操作に戻った");
    // 続けた編集の下書きは新しいヘッドを土台にする
    env.step(s, vec![Step::Redo]);
    super::current_editor(&env.engine).unwrap().autosave.flush();
    let draft = env.lib.db().read(|c| drafts::get(c, id)).unwrap().unwrap();
    assert_eq!((draft.base.version, draft.after_job), (1, None));
    assert!(env.lib.db().read(|c| drafts::is_fresh(c, &draft)).unwrap());

    // 出力の形式を変えて保存：形式を変える編集操作を確定してから投入する
    let started = save(
        &env.env(),
        s,
        SaveMode::Overwrite,
        Some(FormatChoice::To {
            format: "webp".into(),
            options: json!({}),
        }),
    )
    .unwrap();
    assert!(started.doc.outputs.is_some());
    assert!(started.status.can_undo);
    assert!(env.jobs.wait_idle(WAIT));
    let after = view(&env.env(), s, &Viewport::whole()).unwrap();
    assert!(!after.status.dirty);
    let head = env
        .lib
        .db()
        .read(|c| versions::head(c, id))
        .unwrap()
        .unwrap();
    assert_eq!((head.version, head.ext.as_str()), (2, "webp"));
    // バージョンの一覧
    let list = version_list(&env.lib.editor_storage(), id).unwrap();
    assert_eq!(
        list.iter().map(|v| (v.version, v.kind)).collect::<Vec<_>>(),
        vec![(0, "original"), (1, "edit"), (2, "edit")]
    );
    assert_eq!(list[1].file_state, "waiting");
}

/// 別名で保存は保存のフラグだけ付け（土台は元のアイテムのまま）、バージョンに戻したら開き直す（編集操作・保存は Conflict）。
#[test]
fn save_as_marks_saved_and_revert_requires_reopening() {
    let env = Env::new();
    env.start_jobs();
    let id = add_item(&env.lib, &sprite_png(24, 20, 14), 24, 20);
    let opened = env.open(id);
    let s = &opened.session;
    env.step(s, vec![flip("horizontal")]);
    save(
        &env.env(),
        s,
        SaveMode::SaveAs {
            title: "写し".into(),
            stem: "copy".into(),
        },
        None,
    )
    .unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    let after = view(&env.env(), s, &Viewport::whole()).unwrap();
    assert!(!after.status.dirty);
    {
        let editor = super::current_editor(&env.engine).unwrap();
        let st = editor.lock_state();
        assert_eq!(
            st.as_ref().unwrap().base.version,
            0,
            "元のアイテムは変わらない"
        );
    }
    // 上書きしてから元に戻す（別名で作ったアイテムの今と同じ内容の上書きは Conflict なので、もう 1 操作を適用してから）
    env.step(s, vec![flip("vertical")]);
    save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    let after = view(&env.env(), s, &Viewport::whole()).unwrap();
    assert!(!after.status.dirty, "{:?}", after.notices);
    save(&env.env(), s, SaveMode::Revert { to: 0 }, None).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    let after = view(&env.env(), s, &Viewport::whole()).unwrap();
    assert!(after.status.needs_reopen);
    let r = step(&env.env(), s, vec![flip("vertical")], &Viewport::whole());
    assert!(matches!(r, Err(EditorError::Conflict(_))), "{r:?}");
    let r = save(&env.env(), s, SaveMode::Overwrite, None);
    assert!(matches!(r, Err(EditorError::Conflict(_))), "{r:?}");
}

/// 音声のアイテム（雑音の WAV）のファイルを置いて行を入れる。
fn add_wav(lib: &Library, rate: u32, frames: u64) -> i64 {
    let value = InputGen::AudioNoise {
        rate,
        channels: 1,
        frames,
        seed: 7,
    }
    .generate()
    .unwrap();
    let bytes = CodecSet::pinned()
        .encode_bytes(&value, "wav", &json!({}), &NoMonitor)
        .unwrap()
        .0;
    let hash = *blake3::hash(&bytes).as_bytes();
    let path = lib.layout().content_path(&hash, "wav");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let size = bytes.len() as i64;
    lib.db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO items (hash, ext, kind, mime, size_bytes, title, original_name, original_path,
                                    source_site, imported_at, updated_at, thumb_state, proxy_state, analysis_state)
                 VALUES (?1, 'wav', 'audio', 'audio/wav', ?2, '音', '音.wav', '/src/音.wav', 'local', 1, 1,
                         'ready', 'not_needed', 'ready')",
                params![&hash[..], size],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
}

/// 音声の操作を足す編集操作。
fn audio_op(at: usize, op: &str, params: serde_json::Value) -> Step {
    Step::Commit {
        edit: Edit::AddNode {
            at,
            op: op.into(),
            v: 1,
            params,
            seed: None,
            extra_inputs: Vec::new(),
        },
        mode: CommitMode::Step,
    }
}

/// 音声の保存は、上書き・バージョンに戻すの前（今）と後の長さをフレームとレートで返す（「長さが変わりました」の比べ。ms では 1 ms 未満の
/// 切り詰めもレート変換も同じになる）。前は確定したヘッドではなく今（土台のバージョン）で、保存を終えると新しい今になる。
#[test]
fn audio_saves_report_the_lengths_before_and_after() {
    let length = |frames, rate| AudioLength { frames, rate };
    let env = Env::new();
    let id = add_wav(&env.lib, 48_000, 96_000);
    let opened = env.open_with(id, Viewport::audio_idle(), false);
    let s = &opened.session;
    let vp = Viewport::audio_idle();

    // 1 ms 未満の切り詰め（どちらも 2000 ms）
    step(
        &env.env(),
        s,
        vec![audio_op(
            0,
            "audio.trim",
            json!({ "start": 0, "end": 95_990 }),
        )],
        &vp,
    )
    .unwrap();
    let trimmed = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    assert_eq!(
        trimmed.lengths,
        Some(AudioLengths {
            before: length(96_000, 48_000),
            after: length(95_990, 48_000),
        })
    );
    env.start_jobs();
    let after = view(&env.env(), s, &vp).unwrap();
    assert!(!after.status.dirty, "{:?}", after.notices);

    // レート変換（今は切り詰めたあとの長さ。ms はほとんど変わらない）
    step(
        &env.env(),
        s,
        vec![audio_op(1, "audio.resample", json!({ "rate": 44_100 }))],
        &vp,
    )
    .unwrap();
    let resampled = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    assert_eq!(
        resampled.lengths,
        Some(AudioLengths {
            before: length(95_990, 48_000),
            after: length(88_191, 44_100),
        })
    );
    assert!(env.jobs.wait_idle(WAIT));
    let after = view(&env.env(), s, &vp).unwrap();
    assert!(!after.status.dirty, "{:?}", after.notices);

    // 別名は前後を比べない（新しいアイテム）
    let copy = save(
        &env.env(),
        s,
        SaveMode::SaveAs {
            title: "写し".into(),
            stem: "写し".into(),
        },
        None,
    )
    .unwrap();
    assert_eq!(copy.lengths, None);
    assert!(env.jobs.wait_idle(WAIT));
    view(&env.env(), s, &vp).unwrap();

    // バージョンに戻す：後は戻す先のバージョンの長さ（途中のバージョンも、元も）
    let reverted = save(&env.env(), s, SaveMode::Revert { to: 1 }, None).unwrap();
    assert_eq!(
        reverted.lengths,
        Some(AudioLengths {
            before: length(88_191, 44_100),
            after: length(95_990, 48_000),
        })
    );
    assert!(env.jobs.wait_idle(WAIT));
    let opened = env.open_with(id, Viewport::audio_idle(), false);
    let to_original = save(
        &env.env(),
        &opened.session,
        SaveMode::Revert { to: 0 },
        None,
    )
    .unwrap();
    assert_eq!(
        to_original.lengths,
        Some(AudioLengths {
            before: length(95_990, 48_000),
            after: length(96_000, 48_000),
        })
    );
}

/// 画像の保存は長さを返さない（大きさはアイテムの概要で比べる）。
#[test]
fn image_saves_do_not_report_lengths() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(24, 20, 13), 24, 20);
    let opened = env.open(id);
    env.step(&opened.session, vec![flip("horizontal")]);
    let started = save(&env.env(), &opened.session, SaveMode::Overwrite, None).unwrap();
    assert_eq!(started.lengths, None);
}

/// 新しい要求に取って代わられた描画は Superseded（適用した編集操作は残る）。
#[test]
fn superseded_renders_are_reported() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(64, 64, 15), 64, 64);
    let opened = env.open(id);
    let editor = super::editor_for(&env.engine, &opened.session).unwrap();
    let stale = editor.latest.issue(editor.cancel.clone());
    let newer = editor.latest.issue(editor.cancel.clone());
    editor.latest.supersede(newer.generation());
    let mut guard = editor.lock_state();
    let st = guard.as_mut().unwrap();
    let applied = editor
        .apply_steps(
            &env.env(),
            st,
            vec![flip("horizontal")],
            &ImageViewport::whole(),
        )
        .unwrap();
    assert_eq!(applied.1, None);
    // 前回の表示があると継ぎはぎで描くので、確実に描くところを通すよう前回の表示を捨てる
    st.view = None;
    let r = editor.render(st, &Viewport::whole(), &stale).unwrap();
    assert_eq!(r, ViewOutcome::Superseded);
    assert_eq!(st.session.head().node_count(), 1, "適用した編集操作は残る");
    let r = editor.render(st, &Viewport::whole(), &newer).unwrap();
    shown(&r);
}

/// 保存が予算を待って待機していれば、エディタのキャッシュを空にする（入力は数え直し、予約枠は外さない）。固定した値で
/// キャッシュの確保が予約枠を超えていた部分が戻り、待機が解けて一括が通る（エディタは開いたまま）。
#[test]
fn a_parked_save_empties_the_editor_cache() {
    // 予算 16 MiB・予約枠 8 MiB。入力 4.5 MiB と、編集中のノード（反転）の出力 4.5 MiB を固定すると、持ち続ける確保は
    // 9 MiB（予約枠を超える）
    let env = Env::with(Arc::new(Budgeted(16 << 20)));
    let (w, h) = (1024u32, 1152u32);
    let input_bytes = u64::from(w) * u64::from(h) * 4;
    let id = add_item(&env.lib, &noise_png(w, h, 16), i64::from(w), i64::from(h));
    let opened = env.open(id);
    let s = opened.session.clone();
    let focused = Viewport::from(ImageViewport {
        focus: Some(NodeId(1)),
        ..ImageViewport::whole()
    });
    let out = step(&env.env(), &s, vec![flip("horizontal")], &focused).unwrap();
    shown(&out.view);
    let editor = super::editor_for(&env.engine, &s).unwrap();
    let budget = env.engine.runtime().unwrap().budget().clone();
    let u = budget.usage().unwrap();
    assert_eq!(
        (u.reserved, u.standing),
        (8 << 20, 2 * input_bytes),
        "{u:?}"
    );
    // 「予算 − 持ち続ける確保」（7 MiB）を超える一括の要求（7.5 MiB）は待機する
    let need = 7_864_320;
    let got = Arc::new(Mutex::new(None));
    let waiter = {
        let (budget, got) = (budget.clone(), got.clone());
        std::thread::spawn(move || {
            let lease = budget.acquire(need, Class::Bulk, &NoMonitor).unwrap();
            *got.lock().unwrap() = Some(lease.bytes());
            lease
        })
    };
    let deadline = std::time::Instant::now() + WAIT;
    while budget.usage().unwrap().parked == 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut notices = Vec::new();
    {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().unwrap();
        editor.relieve(st, &mut notices);
        assert_eq!(st.cache.bytes(), input_bytes, "入力だけ数える");
        // 入力だけになっていれば、もう空にしない
        editor.relieve(st, &mut notices);
    }
    assert_eq!(notices.len(), 1);
    // 待機が解けて一括が通る（エディタは開いたまま、予約枠は外さない）
    while got.lock().unwrap().is_none() {
        assert!(std::time::Instant::now() < deadline, "待機が解けません");
        std::thread::sleep(Duration::from_millis(5));
    }
    let lease = waiter.join().unwrap();
    assert_eq!(lease.bytes(), need);
    let u = budget.usage().unwrap();
    assert_eq!(
        (u.reserved, u.standing, u.parked),
        (8 << 20, 8 << 20, 0),
        "{u:?}"
    );
    assert!(env.engine.editor_for(&s).is_some());
    drop(lease);
    close(&env.engine, &s);
}

/// 描画の編集操作を作る規則（末尾が有効な paint.actions なら追記、外したノードや別の操作なら足す）。
#[test]
fn paint_edit_follows_the_tail() {
    let engine = Engine::new().unwrap();
    let mut g = Graph::new_single();
    let snap = |g: &Graph| {
        EditSession::open(&engine, g, Digest::default(), HistoryLimits::default())
            .unwrap()
            .head()
            .clone()
    };
    let a = vec![stroke(&[(0, 0)], [1, 2, 3, 255])];
    assert!(matches!(
        paint_edit(&engine, &snap(&g), a.clone()).unwrap(),
        Edit::AddNode { at: 0, ref op, .. } if op == "paint.actions"
    ));
    g.push_linear("paint.actions", 1, json!({ "actions": [] }), 0)
        .unwrap();
    assert!(matches!(
        paint_edit(&engine, &snap(&g), a.clone()).unwrap(),
        Edit::AppendItems {
            node: NodeId(1),
            ..
        }
    ));
    g.nodes[0].enabled = false;
    assert!(matches!(
        paint_edit(&engine, &snap(&g), a.clone()).unwrap(),
        Edit::AddNode { at: 1, .. }
    ));
}

/// 画素の形式（パレット・16 ビット・グレーとアルファ）によらず、配るタイルは全体の値と同じ RGBA8（16 ビットは四捨五入、パレット
/// は色に）。右端・下端の小さいタイルも、PNG も同じ画素。
#[test]
fn tiles_convert_every_pixel_format() {
    let env = Env::new();
    for (fmt, w, h, seed) in [
        (PixelFormat::Indexed8, 300, 280, 21),
        (PixelFormat::Rgba16, 260, 300, 22),
        (PixelFormat::GrayA8, 270, 257, 23),
    ] {
        let png = png_of(&InputGen::Noise { w, h, fmt, seed }.generate().unwrap());
        let id = add_item(&env.lib, &png, i64::from(w), i64::from(h));
        let opened = env.open(id);
        let info = shown(&opened.outcome.view);
        let expected = rendered(&png, &Graph::new_single());
        assert_eq!(
            PartialValue::full(expected.clone()).format(),
            Some(fmt),
            "元の形式のまま表示する"
        );
        assert_tiles_match(&env, &opened.session, info.rev, 0, 0, &expected);
        close(&env.engine, &opened.session);
    }
}

/// フレームの列（GIF）：開いたまま（操作なし。入力をそのまま配る）と、反転したあとの、見ているフレームのタイルは全体の値の
/// そのフレームと同じ（右端・下端も）。編集操作のあと、見ていないフレームは描かないので 404。表示だけの要求でフレームを替えると、
/// そのフレームのタイルを配る。
#[test]
fn tiles_follow_the_viewed_frame() {
    let env = Env::new();
    let (w, h) = (300u32, 270u32);
    let frames = InputGen::NoiseFrames {
        w,
        h,
        fmt: PixelFormat::Indexed8,
        count: 3,
        seed: 24,
    }
    .generate()
    .unwrap();
    let gif = CodecSet::pinned()
        .encode_bytes(&frames, "gif", &json!({}), &NoMonitor)
        .unwrap()
        .0;
    let id = add_item_as(&env.lib, &gif, "gif", i64::from(w), i64::from(h));
    let expected = rendered_as(&gif, "gif", &Graph::new_single());
    assert_eq!(PartialValue::full(expected.clone()).frame_count(), 3);
    let at = |frame: u32| {
        Viewport::from(ImageViewport {
            frame,
            ..ImageViewport::whole()
        })
    };
    let opened = env.open_with(id, at(1), false);
    assert_eq!(opened.source.frames, Some(3));
    let s = &opened.session;
    let info = shown(&opened.outcome.view);
    assert_tiles_match(&env, s, info.rev, 0, 1, &expected);
    // 反転する（フレームごと）。描くのは見ているフレームだけ
    let out = step(&env.env(), s, vec![flip("horizontal")], &at(1)).unwrap();
    let info = shown(&out.view);
    let mut g = Graph::new_single();
    g.push_linear("image.flip", 1, json!({ "axis": "horizontal" }), 0)
        .unwrap();
    let expected = rendered_as(&gif, "gif", &g);
    assert_tiles_match(&env, s, info.rev, 0, 1, &expected);
    let frame0 = tile::serve(
        &env.engine,
        &TileRequest {
            session: s,
            rev: info.rev,
            level: 0,
            frame: 0,
            tx: 0,
            ty: 0,
            format: TileFormat::Rgba,
        },
    );
    assert_eq!(
        frame0.unwrap_err().status(),
        404,
        "見ていないフレームは描かない"
    );
    let out = step(&env.env(), s, Vec::new(), &at(2)).unwrap();
    let info = shown(&out.view);
    assert_tiles_match(&env, s, info.rev, 0, 2, &expected);
    close(&env.engine, s);
}

/// 仮の値がある間に、計画を作れない仮の値・確定の編集操作を拒否しても、前の仮の値・番号・表示はそのまま（拒否した編集操作は状態を変えない）。
/// そのまま表示・スポイト・仮の値の確定ができる。
#[test]
fn rejected_steps_keep_the_previous_provisional() {
    let env = Env::new();
    let png = sprite_png(32, 32, 4);
    let id = add_item(&env.lib, &png, 32, 32);
    let opened = env.open(id);
    let s = &opened.session;
    let crop = Step::Commit {
        edit: Edit::AddNode {
            at: 0,
            op: "image.crop".into(),
            v: 1,
            params: json!({ "rect": { "x": 0, "y": 0, "w": 16, "h": 16 } }),
            seed: None,
            extra_inputs: Vec::new(),
        },
        mode: CommitMode::Step,
    };
    let out = env.step(s, vec![crop]);
    assert_eq!(out.rejected, None);
    let set = |w: u32| Edit::SetParam {
        node: NodeId(1),
        key: "rect".into(),
        value: json!({ "x": 0, "y": 0, "w": w, "h": w }),
    };
    let p = env.step(s, vec![Step::Preview { edit: set(20) }]);
    assert!(p.status.provisional);
    assert_eq!(shown(&p.view).canvas, (20, 20));
    // 画像の外へ切り抜く編集操作は計画を作れない（仮の値・確定のどちらで送っても）
    for step in [
        Step::Preview { edit: set(40) },
        Step::Commit {
            edit: set(50),
            mode: CommitMode::Step,
        },
    ] {
        let r = env.step(s, vec![step.clone()]);
        let rejected = r.rejected.clone().unwrap();
        assert_eq!(
            (rejected.index, rejected.problem.code),
            (0, ProblemCode::Invalid),
            "{step:?}"
        );
        assert_eq!(r.status, p.status, "{step:?}：仮の値・番号はそのまま");
        let info = shown(&r.view);
        assert_eq!(
            (info.rev, info.canvas),
            (p.status.rev, (20, 20)),
            "{step:?}"
        );
        let v = view(&env.env(), s, &Viewport::whole()).unwrap();
        assert_eq!(shown(&v.view).rev, p.status.rev, "{step:?}");
        assert!(sample(&env.env(), s, 0, 19, 19).unwrap().is_some());
    }
    // 仮の値は確定できる
    let c = env.step(
        s,
        vec![Step::CommitPreview {
            mode: CommitMode::Step,
        }],
    );
    assert_eq!((c.status.rev, c.status.provisional), (p.status.rev, false));
    let mut g = Graph::new_single();
    g.push_linear(
        "image.crop",
        1,
        json!({ "rect": { "x": 0, "y": 0, "w": 20, "h": 20 } }),
        0,
    )
    .unwrap();
    assert_tiles_match(&env, s, c.status.rev, 0, 0, &rendered(&png, &g));
}

/// 利用者が保存を中止した（一時停止の間に中止した）：失敗の言葉を出さず、中止したと通知し、保存していない変更のまま次の保存を
/// 投入できる（ADR-189）。
#[test]
fn canceling_a_save_tells_it_was_canceled_and_allows_the_next_save() {
    let env = Env::new();
    let png = sprite_png(24, 20, 13);
    let id = add_item(&env.lib, &png, 24, 20);
    let opened = env.open(id);
    let s = &opened.session;
    env.step(s, vec![flip("horizontal")]);
    let started = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    env.jobs.pause(started.job).unwrap();
    assert_eq!(env.jobs.get(started.job).unwrap().state, JobState::Paused);
    let paused = view(&env.env(), s, &Viewport::whole()).unwrap();
    assert_eq!(
        paused.status.saving,
        Some(started.job),
        "一時停止の間も保存は待っている"
    );
    assert!(paused.notices.is_empty(), "{:?}", paused.notices);
    let busy = save(&env.env(), s, SaveMode::Overwrite, None);
    assert!(matches!(busy, Err(EditorError::Busy(_))), "{busy:?}");

    env.jobs.cancel(started.job).unwrap();
    let after = view(&env.env(), s, &Viewport::whole()).unwrap();
    assert_eq!(after.status.saving, None);
    assert!(after.status.dirty);
    assert_eq!(after.notices, vec!["保存を中止しました".to_string()]);
    assert!(save(&env.env(), s, SaveMode::Overwrite, None).is_ok());
}

/// 開いているエディタの外で投入した同じアイテムの保存が待っている間は、エディタの次の保存を Busy で拒否する（DB のジョブで見る。土台が
/// ずれて Conflict になるため）。形式を変える編集操作も確定しない。保存の API（`start_save`）も同じで、拒否するときは文書の部品も置かない。
/// ほかのアイテムは投入できる。
#[test]
fn a_pending_save_blocks_the_next_save_of_an_open_editor() {
    let env = Env::new();
    let png = sprite_png(24, 20, 13);
    let id = add_item(&env.lib, &png, 24, 20);
    let other = add_item(&env.lib, &sprite_png(8, 8, 18), 8, 8);
    let opened = env.open(id);
    let s = &opened.session;
    assert_eq!(opened.base_version, 0);
    let edited = env.step(s, vec![flip("vertical")]);
    let hash = *blake3::hash(&png).as_bytes();
    let doc = |axes: &[&str]| {
        let mut graph = Graph::new_single();
        for axis in axes {
            graph
                .push_linear("image.flip", 1, json!({ "axis": axis }), 0)
                .unwrap();
        }
        graph
    };
    let req = |item_id: i64, base_hash: [u8; 32], graph: Graph| SaveRequest {
        item_id,
        base: Base {
            hash: base_hash,
            version: 0,
        },
        action: SaveAction::Overwrite { graph },
    };
    let first = start_save(
        env.lib.db(),
        &env.jobs,
        &req(id, hash, doc(&["horizontal"])),
    )
    .unwrap();
    for format in [
        None,
        Some(FormatChoice::To {
            format: "webp".into(),
            options: json!({}),
        }),
    ] {
        let busy = save(&env.env(), s, SaveMode::Overwrite, format);
        assert!(matches!(busy, Err(EditorError::Busy(_))), "{busy:?}");
    }
    let still = view(&env.env(), s, &Viewport::whole()).unwrap();
    assert_eq!(
        still.status, edited.status,
        "形式を変える編集操作も確定しない"
    );
    // 保存の API も同じ（部品も置かない）
    let refused = doc(&["vertical", "vertical"]);
    let r = start_save(env.lib.db(), &env.jobs, &req(id, hash, refused.clone()));
    assert!(matches!(r, Err(CoreError::Busy(_))), "{r:?}");
    let root = kura_engine::doc_parts::split(&refused).unwrap().root;
    assert!(
        env.lib
            .db()
            .read(|c| store::doc_id_by_digest(c, &root))
            .unwrap()
            .is_none(),
        "拒否した保存の文書の部品は置かない"
    );
    // ほかのアイテムは投入できる
    let other_hash: [u8; 32] = env
        .lib
        .db()
        .read(|c| {
            Ok(
                c.query_row("SELECT hash FROM items WHERE id = ?1", [other], |r| {
                    r.get::<_, Vec<u8>>(0)
                })?,
            )
        })
        .unwrap()
        .try_into()
        .unwrap();
    let other_job = start_save(
        env.lib.db(),
        &env.jobs,
        &req(other, other_hash, doc(&["vertical"])),
    )
    .unwrap();
    env.start_jobs();
    for job in [first, other_job] {
        assert_eq!(env.jobs.get(job).unwrap().state, JobState::Done);
    }
    close(&env.engine, s);
}

/// 開こうとして拒否されたエラー（`Opened` は比べられないので、開けたら止める）。
fn refused_open(env: &EditorEnv<'_>, item_id: i64, from_draft: bool) -> EditorError {
    match open(
        env,
        &OpenRequest {
            item_id,
            viewport: Viewport::whole(),
            from_draft,
            flatten_layers: false,
        },
    ) {
        Ok(_) => panic!("前の保存が終わっていないのに開けた"),
        Err(err) => err,
    }
}

/// `job` が終わるまで、開いても下書きから開いても `SavePending` で拒否され、セッションを作らない。
fn assert_held_by(env: &EditorEnv<'_>, item_id: i64, job: JobId) {
    for from_draft in [false, true] {
        let err = refused_open(env, item_id, from_draft);
        assert!(
            matches!(err, EditorError::SavePending { job: j } if j == job),
            "{err:?}"
        );
        assert!(
            env.engine.current_editor().is_none(),
            "セッションを作らない"
        );
    }
}

/// 上書きを投入し、編集操作を足して閉じる（下書きは保存のあとの編集操作まで。土台を待つジョブ付き）。
fn saved_then_edited_and_closed(env: &Env, item_id: i64) -> JobId {
    let opened = env.open(item_id);
    let s = &opened.session;
    env.step(s, vec![flip("horizontal")]);
    let job = save(&env.env(), s, SaveMode::Overwrite, None).unwrap().job;
    env.step(s, vec![flip("vertical")]);
    close(&env.engine, s);
    job
}

/// 保存のジョブが正しく終わったことを確認し（Conflict で失敗していない）、アイテムのヘッドのバージョンを返す。
fn assert_saved(env: &Env, item_id: i64, job: JobId) -> i64 {
    let record = env.jobs.get(job).unwrap();
    assert_eq!(record.state, JobState::Done, "{:?}", record.message);
    env.lib
        .db()
        .read(|c| versions::head(c, item_id))
        .unwrap()
        .unwrap()
        .version
}

/// 同じアイテムの保存が終わっていなければ開かない（待ち・一時停止。開いても下書きから開いても。ADR-189）：セッションがないので
/// 編集操作は Rust に届かず、下書きは置き換わらない・消えない。ほかのアイテムは開ける。
#[test]
fn a_pending_save_refuses_opening_and_keeps_the_draft() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(24, 20, 21), 24, 20);
    let other = add_item(&env.lib, &sprite_png(8, 8, 22), 8, 8);
    let opened = env.open(id);
    let s = opened.session.clone();
    env.step(&s, vec![flip("horizontal")]);
    let job = save(&env.env(), &s, SaveMode::Overwrite, None).unwrap().job;
    env.step(&s, vec![flip("vertical")]);
    close(&env.engine, &s);
    let draft = || env.lib.db().read(|c| drafts::get(c, id)).unwrap();
    let kept = draft().unwrap();
    assert_eq!(kept.after_job, Some(job));

    assert_held_by(&env.env(), id, job);
    env.jobs.pause(job).unwrap();
    assert_eq!(env.jobs.get(job).unwrap().state, JobState::Paused);
    assert_held_by(&env.env(), id, job);

    // 前のセッションの API にも編集操作は届かない（前の問題：編集操作で下書きが置き換わり、取り消すと消えた）
    let late = step(&env.env(), &s, vec![flip("horizontal")], &Viewport::whole());
    assert!(matches!(late, Err(EditorError::NoSession)), "{late:?}");
    assert_eq!(draft(), Some(kept), "下書きは置き換わらない・消えない");

    // ほかのアイテムは開いて編集できる。そのあとも同じアイテムは拒否する
    let o = env.open(other);
    env.step(&o.session, vec![flip("horizontal")]);
    close(&env.engine, &o.session);
    assert_held_by(&env.env(), id, job);
}

/// 再開して終わったら開ける：下書きは新しいヘッドの上で開け、続きの保存は Conflict にならずバージョンが増える（結果まで確認する。下書きから
/// でも、下書きを使わずにヘッドから編集しても。上書きでも別名で保存でも）。
#[test]
fn resuming_the_pending_save_lets_the_next_save_succeed() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(24, 20, 23), 24, 20);
    let job = saved_then_edited_and_closed(&env, id);
    env.jobs.pause(job).unwrap();
    assert_held_by(&env.env(), id, job);
    env.jobs.resume(job).unwrap();
    env.start_jobs();
    assert_eq!(assert_saved(&env, id, job), 1);

    // 下書きは新しいヘッドに付け替わって開ける
    let plain = env.open(id);
    assert_eq!(plain.base_version, 1);
    assert!(plain.draft.exists && plain.draft.fresh && !plain.draft.opened);
    let restored = env.open_with(id, Viewport::whole(), true);
    assert!(restored.draft.opened);
    assert_eq!(restored.base_version, 1);
    assert_eq!(
        restored.outcome.doc.order.len(),
        2,
        "保存のあとの編集操作まで"
    );
    assert!(restored.outcome.status.dirty);
    let s = &restored.session;
    let second = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_eq!(assert_saved(&env, id, second.job), 2, "Conflict にならない");
    let after = view(&env.env(), s, &Viewport::whole()).unwrap();
    assert_eq!(after.status.saving, None);
    assert!(!after.status.dirty);
    close(&env.engine, s);

    // 下書きを使わずに開いても、ヘッドの上で編集して保存できる（別名で保存も）
    let fresh = env.open(id);
    assert!(!fresh.draft.exists, "保存した文書と同じ下書きは消える");
    assert_eq!(fresh.base_version, 2);
    let s = &fresh.session;
    env.step(s, vec![flip("horizontal")]);
    let third = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_eq!(assert_saved(&env, id, third.job), 3);
    view(&env.env(), s, &Viewport::whole()).unwrap();
    env.step(s, vec![flip("vertical")]);
    let copy = save(
        &env.env(),
        s,
        SaveMode::SaveAs {
            title: "写し".into(),
            stem: "copy".into(),
        },
        None,
    )
    .unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_eq!(
        assert_saved(&env, id, copy.job),
        3,
        "別名はこのアイテムのバージョンを増やさない"
    );
    close(&env.engine, s);
}

/// 保存のあとに編集操作がなければ、終わると下書きは消えていて（同じ文書）、シートなしで開ける。
#[test]
fn a_draft_of_the_same_doc_is_gone_after_the_pending_save() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(24, 20, 24), 24, 20);
    let opened = env.open(id);
    let s = &opened.session;
    env.step(s, vec![flip("horizontal")]);
    let job = save(&env.env(), s, SaveMode::Overwrite, None).unwrap().job;
    close(&env.engine, s);
    assert!(env.lib.db().read(|c| drafts::get(c, id)).unwrap().is_some());
    assert_held_by(&env.env(), id, job);
    env.start_jobs();
    assert_eq!(assert_saved(&env, id, job), 1);
    let again = env.open(id);
    assert!(!again.draft.exists);
    assert!(!again.outcome.status.dirty);
    assert_eq!(again.outcome.doc.order.len(), 1, "保存したバージョンの文書");
    close(&env.engine, &again.session);
}

/// 中止したら開ける：ヘッドは変わらず、下書きは同じ土台のまま開けて、保存のあとの編集操作まで保存できる（前の問題：中止すると編集が失われた）。
#[test]
fn canceling_the_pending_save_opens_from_the_draft() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(24, 20, 25), 24, 20);
    let job = saved_then_edited_and_closed(&env, id);
    let kept = env.lib.db().read(|c| drafts::get(c, id)).unwrap().unwrap();
    env.jobs.pause(job).unwrap();
    assert_held_by(&env.env(), id, job);
    env.jobs.cancel(job).unwrap();
    assert_eq!(env.jobs.get(job).unwrap().state, JobState::Canceled);

    let plain = env.open(id);
    assert_eq!(plain.base_version, 0);
    assert!(plain.draft.exists && plain.draft.fresh);
    let restored = env.open_with(id, Viewport::whole(), true);
    assert_eq!(restored.outcome.doc.order.len(), 2);
    assert!(restored.outcome.status.dirty);
    let editor = super::current_editor(&env.engine).unwrap();
    let digest = {
        let st = editor.lock_state();
        let st = st.as_ref().unwrap();
        kura_engine::doc_parts::split(&st.session.head().to_graph())
            .unwrap()
            .root
    };
    assert_eq!(digest, kept.doc, "下書きの文書");
    let s = &restored.session;
    let second = save(&env.env(), s, SaveMode::Overwrite, None).unwrap();
    env.start_jobs();
    assert_eq!(assert_saved(&env, id, second.job), 1);
    close(&env.engine, s);
}

/// アプリを開き直す（ジョブの管理を止め、同じライブラリに新しいジョブの管理・エンジンを作る。動かし始めるのは呼び出し側）。
fn restart(env: &Env) -> (Arc<EngineServices>, JobManager) {
    env.jobs.shutdown();
    let engine = Arc::new(EngineServices::new(
        Arc::new(FakeEngineFactory::default()),
        env.lib.layout().staging_dir().join(ENGINE_WORK_DIR),
    ));
    let sink: EventSink = Arc::new(|_| {});
    let jobs = JobManager::new(
        env.lib.clone(),
        vec![(JobKind::Edit, Arc::new(EditHandler::new(engine.clone())))],
        sink,
    )
    .unwrap();
    (engine, jobs)
}

/// アプリを開き直したあと（新しいジョブの管理・エンジン。DB の一時停止のジョブは残る）も開かない。再開して終われば開ける。
#[test]
fn a_paused_save_still_refuses_opening_after_a_restart() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(24, 20, 26), 24, 20);
    let job = saved_then_edited_and_closed(&env, id);
    env.jobs.pause(job).unwrap();

    let (engine, jobs) = restart(&env);
    let restarted = EditorEnv {
        storage: env.lib.editor_storage(),
        jobs: &jobs,
        engine: &engine,
    };
    assert_held_by(&restarted, id, job);
    jobs.resume(job).unwrap();
    jobs.start().unwrap();
    assert!(jobs.wait_idle(WAIT));
    assert_eq!(jobs.get(job).unwrap().state, JobState::Done);
    let opened = open(
        &restarted,
        &OpenRequest {
            item_id: id,
            viewport: Viewport::whole(),
            from_draft: true,
            flatten_layers: false,
        },
    )
    .unwrap();
    assert_eq!(opened.base_version, 1);
    let second = save(&restarted, &opened.session, SaveMode::Overwrite, None).unwrap();
    assert!(jobs.wait_idle(WAIT));
    assert_eq!(jobs.get(second.job).unwrap().state, JobState::Done);
    close(&engine, &opened.session);
}

/// 迷う形も `save::pending_save` の見方に揃える：別名で保存（ジョブの入力のアイテムは元のアイテム）・バージョンに戻すが待っている間も、
/// 元のアイテムは開かない（次の保存を Busy で拒否するのと同じ条件）。別名で保存が終われば元のアイテムの土台は変わらず、バージョンに戻すが
/// 終わればヘッドが進む。
#[test]
fn save_as_and_revert_hold_the_item_they_came_from() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(24, 20, 27), 24, 20);
    let opened = env.open(id);
    let s = &opened.session;
    env.step(s, vec![flip("horizontal")]);
    let copy = save(
        &env.env(),
        s,
        SaveMode::SaveAs {
            title: "写し".into(),
            stem: "copy".into(),
        },
        None,
    )
    .unwrap()
    .job;
    close(&env.engine, s);
    assert_held_by(&env.env(), id, copy);
    env.start_jobs();
    assert_eq!(
        assert_saved(&env, id, copy),
        0,
        "別名はこのアイテムのバージョンを増やさない"
    );

    let opened = env.open(id);
    assert_eq!(opened.base_version, 0);
    let s = &opened.session;
    env.step(s, vec![flip("vertical")]);
    let first = save(&env.env(), s, SaveMode::Overwrite, None).unwrap().job;
    assert!(env.jobs.wait_idle(WAIT));
    assert_eq!(assert_saved(&env, id, first), 1);
    close(&env.engine, s);

    // バージョンに戻す（動かし始める前のジョブの管理で投入する）
    let (engine, jobs) = restart(&env);
    let held = EditorEnv {
        storage: env.lib.editor_storage(),
        jobs: &jobs,
        engine: &engine,
    };
    let opened = open(
        &held,
        &OpenRequest {
            item_id: id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let revert = save(&held, &opened.session, SaveMode::Revert { to: 0 }, None)
        .unwrap()
        .job;
    close(&engine, &opened.session);
    assert_held_by(&held, id, revert);
    jobs.start().unwrap();
    assert!(jobs.wait_idle(WAIT));
    assert_eq!(jobs.get(revert).unwrap().state, JobState::Done);
    let again = open(
        &held,
        &OpenRequest {
            item_id: id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    assert_eq!(again.base_version, 2);
    close(&engine, &again.session);
}

/// 閉じている途中（前の要求がエディタのロックを持っている間）に別のアイテムを開いても、閉じ終わりが新しいエディタの予約枠を
/// 消さない（予約枠を外すのは持ち主のエディタだけ。§12.10・ADR-154）。新しいエディタを閉じると 0 に戻る。
#[test]
fn closing_while_another_item_opens_keeps_the_new_reservation() {
    let env = Env::new();
    let a = add_item(&env.lib, &sprite_png(16, 16, 1), 16, 16);
    let b = add_item(&env.lib, &sprite_png(16, 16, 2), 16, 16);
    let first = env.open(a);
    let editor_a = super::editor_for(&env.engine, &first.session).unwrap();
    let guard = editor_a.lock_state();
    let closing = {
        let (engine, session) = (env.engine.clone(), first.session.clone());
        std::thread::spawn(move || close(&engine, &session))
    };
    // ストアから外れた（閉じ終わりはロックを待っている）
    while env.engine.current_editor().is_some() {
        std::thread::sleep(Duration::from_millis(1));
    }
    let second = env.open(b);
    let reserved = env.usage().reserved;
    assert!(reserved > 0);
    drop(guard);
    closing.join().unwrap();
    let u = env.usage();
    assert_eq!(u.reserved, reserved, "{u:?}");
    assert!(env.engine.editor_for(&second.session).is_some());
    close(&env.engine, &second.session);
    let u = env.usage();
    assert_eq!((u.interactive, u.reserved), (0, 0), "{u:?}");
}

/// スポイトは描いている途中の表示を止めない（止めると、止めた要求の代わりの表示がどこからも返らない）：編集操作の要求がロックを待って
/// いる間にスポイトを要求しても、編集操作の表示は描かれて公開される。
#[test]
fn sampling_does_not_supersede_a_render() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(16, 16, 3), 16, 16);
    let opened = env.open(id);
    let s = opened.session.clone();
    let editor = super::editor_for(&env.engine, &s).unwrap();
    let guard = editor.lock_state();
    let issued = editor.latest.latest();
    std::thread::scope(|scope| {
        let stepping = scope.spawn(|| {
            step(
                &env.env(),
                &s,
                vec![Step::Paint {
                    actions: vec![stroke(&[(1, 0), (1, 1)], [255, 0, 0, 255])],
                    target: PaintTarget::BackboneTail,
                }],
                &Viewport::whole(),
            )
            .unwrap()
        });
        while editor.latest.latest() < issued + 1 {
            std::thread::yield_now();
        }
        let sampling = scope.spawn(|| sample(&env.env(), &s, 0, 1, 1).unwrap());
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(
            editor.latest.latest(),
            issued + 1,
            "スポイトは世代を払い出さない"
        );
        drop(guard);
        let stepped = stepping.join().unwrap();
        let picked = sampling.join().unwrap();
        let info = shown(&stepped.view);
        assert_eq!(info.rev, stepped.status.rev);
        assert!(picked.is_some());
        let p = editor.lock_published();
        assert_eq!(p.now.as_ref().map(|n| n.rev), Some(stepped.status.rev));
    });
    close(&env.engine, &s);
}

/// 実行コンテキストの大きさをこの機械に任せたファクトリ（予算 2 GiB）。
struct Machine;

impl EngineFactory for Machine {
    fn runtime_config(&self) -> RuntimeConfig {
        RuntimeConfig {
            budget: Some(2 << 30),
            ..RuntimeConfig::default()
        }
    }

    fn codecs(&self, _work_dir: &Path) -> CodecSet {
        CodecSet::pinned()
    }
}

/// 書ける形式が読む確定したヘッドの出力の形は、全体を compile した形と同じ：編集操作のあと（今の計画）・取り消しのあと・プレビューの途中
/// （バージョンごとの計画）・バージョンごとの計画からヘッドが追い出されたあと（今の計画からの差分）。
#[test]
fn formats_read_the_head_shape_without_a_whole_compile() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(16, 12, 31), 16, 12);
    let opened = env.open(id);
    let s = &opened.session;
    let editor = super::current_editor(&env.engine).unwrap();
    let check = |what: &str, want: (u64, u64)| {
        let guard = editor.lock_state();
        let st = guard.as_ref().unwrap();
        let shape = formats::head_shape(&editor, st).unwrap();
        let graph = st.session.head().to_graph();
        let whole = editor
            .runtime
            .preview(|e| e.compile(&graph, &st.shapes))
            .unwrap();
        assert_eq!(shape, whole.output_shapes()[0].1, "{what}");
        let Shape::Image { w, h, .. } = shape else {
            panic!("{what}：{shape:?}");
        };
        assert_eq!((w, h), (Dim::Exact(want.0), Dim::Exact(want.1)), "{what}");
    };
    let crop = |at: usize, w: u32, h: u32| Edit::AddNode {
        at,
        op: "image.crop".into(),
        v: 1,
        params: json!({ "rect": { "x": 0, "y": 0, "w": w, "h": h } }),
        seed: None,
        extra_inputs: Vec::new(),
    };
    check("開いた直後", (16, 12));
    env.step(
        s,
        vec![Step::Commit {
            edit: crop(0, 8, 6),
            mode: CommitMode::Step,
        }],
    );
    check("編集操作のあと", (8, 6));
    env.step(s, vec![Step::Undo]);
    check("取り消しのあと", (16, 12));
    env.step(s, vec![Step::Redo]);
    check("やり直しのあと", (8, 6));

    // プレビューの途中は確定したヘッドの形（仮の値の形ではない）
    let preview = |edit: Edit| Step::Preview { edit };
    let out = env.step(s, vec![preview(crop(1, 4, 4))]);
    assert_eq!(out.rejected, None);
    check("プレビューの途中", (8, 6));
    // バージョンごとの計画からヘッドが追い出されても（仮の値を 8 つより多く替えた）、今の計画からの差分で作る
    for i in 0..10 {
        let out = env.step(s, vec![preview(crop(1, 1 + i % 8, 1 + i % 6))]);
        assert_eq!(out.rejected, None);
    }
    {
        let guard = editor.lock_state();
        let st = guard.as_ref().unwrap();
        let rev = st.session.head_rev();
        assert_ne!(st.plan_rev, rev);
        assert!(
            st.plans.iter().all(|(r, _)| *r != rev),
            "ヘッドの計画はもうない"
        );
    }
    check("ヘッドの計画を保持していないプレビューの途中", (8, 6));
    let f = formats::formats(&env.env(), s).unwrap();
    assert_eq!(f.current, "png");
    env.step(s, vec![Step::CancelPreview]);
    check("プレビューをやめたあと", (8, 6));
    close(&env.engine, s);
}

/// 編集操作のあとの書ける形式の読み（`edit_formats`）が編集操作を待たせないことの計測：ストローク 5 万本の文書で、ブラシを 1 本描くたびに読む時間（全体を
/// compile する経路と比べる）と、読み続けている間の編集操作の時間（読まないときと比べる）。release で
/// `cargo test --release -p kura-core --lib formats_with_many_strokes -- --ignored --nocapture`。
#[test]
#[ignore]
fn formats_with_many_strokes() {
    use kura_test_support::testing::bench::{pen, walk_stroke};
    const SIDE: u32 = 1024;
    let summary = |what: &str, mut ms: Vec<f64>| {
        ms.sort_by(f64::total_cmp);
        let at = |q: f64| ms[((ms.len() - 1) as f64 * q).round() as usize];
        println!(
            "{what}：p50 {:.3} ms・p95 {:.3} ms・最大 {:.3} ms（{} 回）",
            at(0.5),
            at(0.95),
            at(1.0),
            ms.len()
        );
    };
    let env = Env::with(Arc::new(Machine));
    let png = noise_png(SIDE, SIDE, 31);
    let id = add_item(&env.lib, &png, i64::from(SIDE), i64::from(SIDE));
    let action = |seed: u64, points: usize| {
        serde_json::to_value(pen(
            walk_stroke(seed, points, SIDE, SIDE, 12),
            4,
            false,
            [(seed % 251) as u8, 40, 200, 255],
        ))
        .unwrap()
    };
    let prior: Vec<Json> = (0..50_000u64).map(|i| action(1_000 + i, 50)).collect();
    let mut graph = Graph::new_single();
    graph
        .push_linear("paint.actions", 1, json!({ "actions": prior }), 0)
        .unwrap();
    let base = Base {
        hash: *blake3::hash(&png).as_bytes(),
        version: 0,
    };
    drafts::save(env.lib.db(), id, &graph, base, None).unwrap();
    let vp = Viewport::from(ImageViewport {
        scale: 0.25,
        ..ImageViewport::whole()
    });
    let opened = env.open_with(id, vp.clone(), true);
    let s = opened.session.clone();
    let paint = |i: u64| {
        let started = std::time::Instant::now();
        let steps = vec![Step::Paint {
            actions: vec![action(100_000 + i, 40)],
            target: PaintTarget::BackboneTail,
        }];
        step(&env.env(), &s, steps, &vp).unwrap();
        started.elapsed().as_secs_f64() * 1000.0
    };
    // 1 本描くたびに読む
    let mut reads = Vec::new();
    for i in 0..30 {
        paint(i);
        let started = std::time::Instant::now();
        formats::formats(&env.env(), &s).unwrap();
        reads.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    summary("ストローク 5 万本：編集操作のあとの読み", reads);
    // 比べ：全体を compile する経路（今のヘッドの to_graph と compile。ロックを持つ間）
    let editor = super::current_editor(&env.engine).unwrap();
    let whole: Vec<f64> = (0..5)
        .map(|_| {
            let guard = editor.lock_state();
            let st = guard.as_ref().unwrap();
            let started = std::time::Instant::now();
            let graph = st.session.head().to_graph();
            editor
                .runtime
                .preview(|e| e.compile(&graph, &st.shapes))
                .unwrap();
            started.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    summary("比べ：全体を compile する経路", whole);
    // 編集操作と競るか：読まない間の編集操作と、別のスレッドで読み続けている間の編集操作
    let quiet: Vec<f64> = (100..130).map(paint).collect();
    summary("編集操作（読まない間）", quiet);
    let done = AtomicBool::new(false);
    let contended = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                formats::formats(&env.env(), &s).unwrap();
            }
        });
        let ms: Vec<f64> = (200..230).map(paint).collect();
        done.store(true, Ordering::Relaxed);
        ms
    });
    summary("編集操作（別のスレッドで読み続けている間）", contended);
    close(&env.engine, &s);
}

/// 1 操作の往復の目安（Rust の中だけ：編集操作を適用する → 計画 → 確保 → 表示の経路 → 文書の差分。IPC・タイルの配信・WebKit は
/// 含めない。NFR-11 の全体は段 6 で測る）。2048² の写真に 8px のブラシ（40 点）を 1 本ずつ足す：等倍の全体の表示と、縮小
/// （scale 0.25 → レベル 2）の表示。release で
/// `cargo test --release -p kura-core --lib editor_step_latency -- --ignored --nocapture`。
#[test]
#[ignore]
fn editor_step_latency() {
    let env = Env::with(Arc::new(Machine));
    let id = add_item(&env.lib, &noise_png(2048, 2048, 17), 2048, 2048);
    for (what, vp) in [
        ("等倍の全体", Viewport::whole()),
        (
            "縮小（レベル 2）",
            Viewport::from(ImageViewport {
                scale: 0.25,
                ..ImageViewport::whole()
            }),
        ),
    ] {
        let opened = env.open_with(id, vp.clone(), false);
        let s = opened.session.clone();
        let mut ms = Vec::new();
        for i in 0..60i64 {
            let y = 20 + i * 30;
            let points: Vec<(i64, i64)> = (0..40).map(|k| (100 + k * 40, y + (k % 3))).collect();
            let action = serde_json::to_value(kura_engine::paint::PaintAction::Stroke {
                tool: kura_engine::paint::Tool::Pen,
                color: Some(kura_engine::paint::PaintColor::Rgba([255, 0, 0, 255])),
                blend: kura_engine::paint::Blend::Replace,
                brush: kura_engine::paint::stroke::Brush {
                    shape: kura_engine::paint::stroke::BrushShape::Square,
                    size: 8,
                },
                pixel_perfect: false,
                frame: 0,
                points: kura_engine::paint::PointList(
                    points
                        .iter()
                        .map(|&(x, y)| kura_engine::geom::IPoint { x, y })
                        .collect(),
                ),
            })
            .unwrap();
            let started = std::time::Instant::now();
            let out = step(
                &env.env(),
                &s,
                vec![Step::Paint {
                    actions: vec![action],
                    target: PaintTarget::BackboneTail,
                }],
                &vp,
            )
            .unwrap();
            ms.push(started.elapsed().as_secs_f64() * 1000.0);
            shown(&out.view);
        }
        ms.sort_by(f64::total_cmp);
        let at = |q: f64| ms[((ms.len() - 1) as f64 * q).round() as usize];
        println!(
            "{what}：1 操作 p50 {:.2} ms・p95 {:.2} ms・最大 {:.2} ms（{} 編集操作。プレビューのスレッド {}）",
            at(0.5),
            at(0.95),
            at(1.0),
            ms.len(),
            env.engine.runtime().unwrap().preview_threads()
        );
        close(&env.engine, &s);
    }
}

/// 格子を書く編集操作（`meta.set_grid`。位置 `at`）。
fn set_grid(at: usize) -> Step {
    Step::Commit {
        edit: Edit::AddNode {
            at,
            op: "meta.set_grid".into(),
            v: 1,
            params: json!({ "grid": { "cellW": 10, "cellH": 10, "gapX": 0, "gapY": 0, "offsetX": 0, "offsetY": 0 } }),
            seed: None,
            extra_inputs: Vec::new(),
        },
        mode: CommitMode::Step,
    }
}

/// レシピの見本のモード（M14 段 7）：見本の元（バージョン 0 の空の文書）にレシピを末尾に連結して開き、結び付けはエディタの文書の ID に
/// 付け替える。見本の下書きは開かず・置かず・消さず、アイテムへの保存（上書き・別名・バージョンに戻す）は拒否する。ヘッドの文書からレシピへ
/// 戻す（見本で編集の保存）と同じレシピになる。ないレシピは NotFound。
#[test]
fn recipe_sample_opens_the_original_and_never_touches_the_item() {
    use kura_engine::recipe::{Binding, SettingKey, Source as BindFrom};

    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(20, 20, 12), 20, 20);
    let runtime = env.engine.runtime().unwrap().clone();
    // レシピを作る：裏返す → 格子（素材の格子に結ぶ）
    let opened = env.open(id);
    let s = opened.session.clone();
    env.step(&s, vec![flip("horizontal"), set_grid(1)]);
    let graph = head_graph(&env.env(), &s).unwrap();
    let keep: Vec<NodeId> = graph.nodes.iter().map(|n| n.id).collect();
    let grid_node = graph
        .nodes
        .iter()
        .find(|n| n.op == "meta.set_grid")
        .unwrap()
        .id;
    let recipe = recipes::create_from_editor(
        env.lib.db(),
        &runtime,
        "裏返して格子",
        "説明",
        recipes::EditorPick {
            graph: &graph,
            keep: &keep,
            with_format: false,
            bindings: vec![Binding {
                node: grid_node,
                param: "grid".into(),
                part: None,
                from: BindFrom::Setting {
                    key: SettingKey::Grid,
                },
            }],
            pre_steps: Vec::new(),
        },
    )
    .unwrap();
    let before = recipes::get(env.lib.db(), &runtime, recipe).unwrap();
    // 見本の下書き（今の編集操作）を置いて閉じる
    super::current_editor(&env.engine).unwrap().autosave.flush();
    close(&env.engine, &s);
    let draft = env.lib.db().read(|c| drafts::get(c, id)).unwrap().unwrap();

    let sample = open_recipe(
        &env.env(),
        &OpenRequest {
            item_id: id,
            viewport: Viewport::whole(),
            from_draft: true,
            flatten_layers: false,
        },
        recipe,
    )
    .unwrap();
    let info = sample.recipe.clone().unwrap();
    assert_eq!(info.id, recipe);
    assert_eq!(info.name, "裏返して格子");
    assert_eq!(info.description, "説明");
    assert!(!info.with_format);
    // 下書きから開かず、下書きがあることも言わない（見本のアイテムの下書きはこのモードと関係しない）
    assert!(!sample.draft.exists && !sample.draft.opened);
    assert_eq!(sample.base_version, 0);
    let ops: Vec<&str> = sample
        .outcome
        .doc
        .nodes
        .iter()
        .map(|n| n.op.as_str())
        .collect();
    assert_eq!(ops, ["image.flip", "meta.set_grid"]);
    // 結び付けはエディタの文書の格子のノードを指す
    let sample_graph = head_graph(&env.env(), &sample.session).unwrap();
    let sample_grid = sample_graph
        .nodes
        .iter()
        .find(|n| n.op == "meta.set_grid")
        .unwrap()
        .id;
    assert_eq!(info.bindings.len(), 1);
    assert_eq!(info.bindings[0].node, sample_grid);

    // 編集操作を足しても下書きは置かない。アイテムには保存できない
    env.step(&sample.session, vec![flip("vertical")]);
    for mode in [
        SaveMode::Overwrite,
        SaveMode::SaveAs {
            title: "x".into(),
            stem: "x".into(),
        },
        SaveMode::Revert { to: 0 },
    ] {
        let err = save(&env.env(), &sample.session, mode, None).unwrap_err();
        assert!(matches!(err, EditorError::Invalid { .. }), "{err:?}");
    }
    env.step(&sample.session, vec![Step::Undo]);

    // ヘッドの文書からレシピへ戻すと同じレシピ（ID は付け直す）
    let back = head_graph(&env.env(), &sample.session).unwrap();
    let keep: Vec<NodeId> = back.nodes.iter().map(|n| n.id).collect();
    recipes::replace_from_editor(
        env.lib.db(),
        &runtime,
        recipe,
        recipes::EditorPick {
            graph: &back,
            keep: &keep,
            with_format: info.with_format,
            bindings: info.bindings.clone(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();
    let after = recipes::get(env.lib.db(), &runtime, recipe).unwrap();
    assert_eq!(after.recipe, before.recipe);
    close(&env.engine, &sample.session);
    // 見本の下書きはそのまま、バージョンも足していない
    let kept = env.lib.db().read(|c| drafts::get(c, id)).unwrap().unwrap();
    assert_eq!(kept.updated_at, draft.updated_at);
    assert_eq!(kept.doc_id, draft.doc_id);
    let head = env
        .lib
        .db()
        .read(|c| versions::head(c, id))
        .unwrap()
        .unwrap();
    assert_eq!(head.version, 0);

    // ないレシピ
    let missing = open_recipe(
        &env.env(),
        &OpenRequest {
            item_id: id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
        recipe + 100,
    )
    .unwrap_err();
    assert!(matches!(missing, EditorError::NotFound(_)), "{missing:?}");
}

/// レシピの見本のモード（M14 段 7 の検証後の修正）：見本に保存したバージョンがあっても、文書は元にレシピを末尾に連結したもの（見本の
/// 既存の編集は映らない）。N → 1 のレシピ（今の Kura で適用できないもの）は Invalid、前の保存が終わっていない見本は
/// SavePending。
#[test]
fn recipe_sample_ignores_saved_edits_and_refuses_merge_and_pending() {
    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(20, 20, 31), 20, 20);
    let runtime = env.engine.runtime().unwrap().clone();
    // レシピ：裏返す 1 つ
    let opened = env.open(id);
    let s = opened.session.clone();
    env.step(&s, vec![flip("horizontal")]);
    let graph = head_graph(&env.env(), &s).unwrap();
    let keep: Vec<NodeId> = graph.nodes.iter().map(|n| n.id).collect();
    let recipe = recipes::create_from_editor(
        env.lib.db(),
        &runtime,
        "裏返す",
        "",
        recipes::EditorPick {
            graph: &graph,
            keep: &keep,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();
    // 見本にバージョンを保存する（縦にも裏返して上書き）
    env.step(&s, vec![flip("vertical")]);
    save(&env.env(), &s, SaveMode::Overwrite, None).unwrap();
    env.start_jobs();
    close(&env.engine, &s);
    let head = env
        .lib
        .db()
        .read(|c| versions::head(c, id))
        .unwrap()
        .unwrap();
    assert_eq!(head.version, 1);

    let req = |item_id| OpenRequest {
        item_id,
        viewport: Viewport::whole(),
        from_draft: false,
        flatten_layers: false,
    };
    let sample = open_recipe(&env.env(), &req(id), recipe).unwrap();
    let ops: Vec<(&str, Json)> = sample
        .outcome
        .doc
        .nodes
        .iter()
        .map(|n| (n.op.as_str(), n.params.clone()))
        .collect();
    assert_eq!(ops, [("image.flip", json!({ "axis": "horizontal" }))]);
    close(&env.engine, &sample.session);

    // N → 1 のフラグのレシピは開かない
    env.lib
        .db()
        .write(move |tx| {
            tx.execute(
                "UPDATE edit_recipes SET kind = 'merge' WHERE id = ?1",
                [recipe],
            )?;
            Ok(())
        })
        .unwrap();
    let merge = open_recipe(&env.env(), &req(id), recipe).unwrap_err();
    assert!(matches!(merge, EditorError::Invalid { .. }), "{merge:?}");
    env.lib
        .db()
        .write(move |tx| {
            tx.execute(
                "UPDATE edit_recipes SET kind = 'each' WHERE id = ?1",
                [recipe],
            )?;
            Ok(())
        })
        .unwrap();

    // 前の保存が終わっていない見本は開かない（ふだんの開き方と同じ）
    let other = add_item(&env.lib, &sprite_png(12, 12, 32), 12, 12);
    let o = env.open(other);
    env.step(&o.session, vec![flip("horizontal")]);
    let job = save(&env.env(), &o.session, SaveMode::Overwrite, None)
        .unwrap()
        .job;
    close(&env.engine, &o.session);
    env.jobs.pause(job).unwrap();
    let pending = open_recipe(&env.env(), &req(other), recipe).unwrap_err();
    assert!(
        matches!(pending, EditorError::SavePending { job: j } if j == job),
        "{pending:?}"
    );

    // M32a：ML 入力スロット付きレシピは見本で開かず Invalid を返す。pre_steps 付き音声レシピは見本へ引き継ぐ。
    let rt = env.engine.runtime().unwrap().clone();
    let ml_starter =
        starter_recipes::import_starter(env.lib.db(), &rt, "subject-cutout-trim-png").unwrap();
    let ml_err = open_recipe(&env.env(), &req(id), ml_starter.id).unwrap_err();
    assert!(
        matches!(ml_err, EditorError::Invalid { .. }),
        "ML レシピは見本編集不可: {ml_err:?}"
    );
    let audio_starter =
        starter_recipes::import_starter(env.lib.db(), &rt, "audio-trim-lufs14-ogg").unwrap();
    let audio_item = add_wav(&env.lib, 16_000, 16_000);
    let audio_sample = open_recipe(&env.env(), &req(audio_item), audio_starter.id).unwrap();
    assert_eq!(
        audio_sample.recipe.unwrap().pre_steps.len(),
        1,
        "pre_steps が見本編集へ引き継がれる"
    );

    // M32a tri-review #8：pre_steps ＋ 時間結び付け（10 ms）のレシピを 96 kHz 見本で開くと 960 フレームに解決される。
    let mut trim_g = kura_engine::doc::Graph::new_single();
    trim_g
        .push_linear("audio.trim", 1, json!({ "start": 480, "end": null }), 0)
        .unwrap();
    let trim_recipe = kura_engine::recipe::Recipe {
        name: "無音トリム＋10ms開始".into(),
        description: String::new(),
        kind: kura_engine::recipe::RecipeKind::Each,
        graph: trim_g,
        bindings: vec![kura_engine::recipe::Binding {
            node: NodeId(1),
            param: "start".into(),
            part: None,
            from: kura_engine::recipe::Source::Time {
                ms: 10,
                anchor: kura_engine::recipe::TimeAnchor::Start,
            },
        }],
        ml_inputs: Vec::new(),
        pre_steps: vec![kura_engine::recipe::PreAnalysisStep::AudioTrimSilence {
            threshold_db: -60.0,
            min_silence_ms: 100,
            pad_ms: 10,
        }],
    };
    let trim_id = env
        .lib
        .db()
        .write(move |tx| recipes::insert(tx, &trim_recipe, 10))
        .unwrap();
    let wav96 = add_wav(&env.lib, 96_000, 96_000);
    let opened96 = open_recipe(&env.env(), &req(wav96), trim_id).unwrap();
    let trim_node = opened96
        .outcome
        .doc
        .nodes
        .iter()
        .find(|n| n.op == "audio.trim")
        .unwrap();
    assert_eq!(
        trim_node.params["start"],
        json!(960),
        "96 kHz 見本で 10 ms = 960 フレームへ解決されること"
    );
    close(&env.engine, &opened96.session);
}

/// M19 段 5：［自動］（`Step::AutoAdjust`）が `adjust.levels` / `adjust.white_balance` の入力 0 を等倍で解析して
/// `Edit::SetParams`（取り消し 1 操作）で書き込むこと（直結・未キャッシュの上流ありの両方、対応外操作・フレームの列は拒否）。
#[test]
fn auto_adjust_step_writes_exact_params_and_undoes_in_one_step() {
    use kura_engine::analysis::image::histogram::Histogram;
    use kura_engine::analysis::{Analysis, NoParams};
    use kura_engine::ops::adjust::auto_levels::auto_levels_params;
    use kura_engine::ops::adjust::auto_white_balance::auto_white_balance_params;
    use kura_engine::testgen::InputGen;

    let env = Env::new();
    let photo_val = (InputGen::Photo {
        w: 64,
        h: 48,
        seed: 91,
    })
    .generate()
    .unwrap();
    let png = png_of(&photo_val);
    let id = add_item(&env.lib, &png, 64, 48);
    let opened = env.open(id);
    let s = &opened.session;

    // 1. 入力直結の adjust.levels に［自動］（非既定の R/G/B チャンネルが既定恒等へリセットされ、1 回の Undo で元へ戻る）
    let custom_rgb = json!({
        "red": { "inBlack": 0.15, "inWhite": 0.85, "gamma": 1.4, "outBlack": 0.05, "outWhite": 0.95 },
        "green": { "inBlack": 0.1, "inWhite": 0.9, "gamma": 0.8, "outBlack": 0.0, "outWhite": 1.0 },
        "blue": { "inBlack": 0.0, "inWhite": 0.8, "gamma": 1.2, "outBlack": 0.1, "outWhite": 1.0 }
    });
    let add_levels = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.levels".into(),
                v: 1,
                params: custom_rgb.clone(),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let levels_id = add_levels.created[0];
    let auto_l = env.step(s, vec![Step::AutoAdjust { node: levels_id }]);
    assert!(auto_l.rejected.is_none(), "{:?}", auto_l.rejected);
    let got_params = auto_l
        .doc
        .nodes
        .iter()
        .find(|n| n.id == levels_id)
        .unwrap()
        .params
        .clone();
    let engine = Engine::new().unwrap();
    let hist = engine
        .analyze::<Histogram>(&photo_val, &NoParams {}, &kura_engine::NoMonitor)
        .unwrap();
    let got_lp: kura_engine::ops::adjust::levels::LevelsParams =
        serde_json::from_value(got_params).unwrap();
    let want_lp = auto_levels_params(&hist, 0.1, false);
    assert_eq!(got_lp, want_lp);
    let default_lp = kura_engine::ops::adjust::levels::LevelsParams::default();
    assert_eq!(got_lp.red, default_lp.red);
    assert_eq!(got_lp.green, default_lp.green);
    assert_eq!(got_lp.blue, default_lp.blue);

    // 1 回の Undo で元の非既定 RGB 値へ戻る（通常の SetParams 1 操作）
    let undone = env.step(s, vec![Step::Undo]);
    let after_undo: kura_engine::ops::adjust::levels::LevelsParams = serde_json::from_value(
        undone
            .doc
            .nodes
            .iter()
            .find(|n| n.id == levels_id)
            .unwrap()
            .params
            .clone(),
    )
    .unwrap();
    let want_before: kura_engine::ops::adjust::levels::LevelsParams =
        serde_json::from_value(custom_rgb).unwrap();
    assert_eq!(after_undo, want_before);

    // 2. 上流に adjust.exposure を挟んだ adjust.white_balance に［自動］（キャッシュを空にしても前段を描画して解析）
    let add_chain = env.step(
        s,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "adjust.exposure".into(),
                    v: 1,
                    params: json!({ "ev": 0.4 }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 1,
                    op: "adjust.white_balance".into(),
                    v: 1,
                    params: json!({}),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
        ],
    );
    let exp_id = add_chain.created[0];
    let wb_id = add_chain.created[1];
    // キャッシュを空にして「未キャッシュの上流ノードを前段計画で描く経路」を確実に通す
    {
        let ed = super::editor_for(&env.engine, s).unwrap();
        let mut g = ed.lock_state();
        let st = g.as_mut().unwrap();
        st.cache.clear();
        for inp in st.inputs.values() {
            st.cache.register_external(&inp.value);
        }
    }
    let auto_wb = env.step(s, vec![Step::AutoAdjust { node: wb_id }]);
    assert!(auto_wb.rejected.is_none(), "{:?}", auto_wb.rejected);
    let got_wb = auto_wb
        .doc
        .nodes
        .iter()
        .find(|n| n.id == wb_id)
        .unwrap()
        .params
        .clone();
    // 期待値：exposure(0.4) の出力を直接解析したものと完全一致
    let mut exp_graph = Graph::new_single();
    exp_graph
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.4 }), 1)
        .unwrap();
    let exp_out = rendered(&png, &exp_graph);
    let exp_hist = engine
        .analyze::<Histogram>(&exp_out, &NoParams {}, &kura_engine::NoMonitor)
        .unwrap();
    let got_wb: kura_engine::ops::adjust::white_balance::WhiteBalanceParams =
        serde_json::from_value(got_wb).unwrap();
    let want_wb = auto_white_balance_params(&exp_hist, 100.0);
    assert_eq!(got_wb, want_wb);

    // 3. 対応外の操作（adjust.exposure）への AutoAdjust は rejected
    let bad_op = env.step(s, vec![Step::AutoAdjust { node: exp_id }]);
    assert!(bad_op.rejected.is_some());
    close(&env.engine, s);

    // 4. フレームの列（GIF）では AutoAdjust が拒否される
    let frames = (InputGen::NoiseFrames {
        w: 16,
        h: 12,
        fmt: kura_engine::value::PixelFormat::Indexed8,
        count: 3,
        seed: 92,
    })
    .generate()
    .unwrap();
    let (gif_bytes, _) = env
        .engine
        .codecs()
        .encode_bytes(&frames, "gif", &json!({}), &kura_engine::NoMonitor)
        .unwrap();
    let gif_id = add_item_as(&env.lib, &gif_bytes, "gif", 16, 12);
    let opened_gif = env.open(gif_id);
    let sg = &opened_gif.session;
    let added = env.step(
        sg,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.levels".into(),
                v: 1,
                params: json!({}),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let rej = env.step(
        sg,
        vec![Step::AutoAdjust {
            node: added.created[0],
        }],
    );
    assert!(
        rej.rejected.is_some(),
        "フレームの列では［自動］を拒否すること"
    );
    close(&env.engine, sg);

    // 5. Gray8 入力の adjust.white_balance は等倍ヒストグラムを取らず中立 (0, 0) へ短絡する
    let gray_val = (InputGen::Noise {
        w: 32,
        h: 24,
        fmt: kura_engine::value::PixelFormat::Gray8,
        seed: 95,
    })
    .generate()
    .unwrap();
    let gray_png = png_of(&gray_val);
    let gray_id = add_item(&env.lib, &gray_png, 32, 24);
    let opened_gray = env.open(gray_id);
    let sgr = &opened_gray.session;
    let add_wb = env.step(
        sgr,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.white_balance".into(),
                v: 1,
                params: json!({ "temperature": 40.0, "tint": -20.0 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let gray_wb_id = add_wb.created[0];
    let before_cache_len = {
        let ed = super::editor_for(&env.engine, sgr).unwrap();
        let mut g = ed.lock_state();
        let st = g.as_mut().unwrap();
        st.cache.clear();
        for inp in st.inputs.values() {
            st.cache.register_external(&inp.value);
        }
        st.cache.len()
    };
    let auto_gray = env.step(sgr, vec![Step::AutoAdjust { node: gray_wb_id }]);
    assert!(auto_gray.rejected.is_none(), "{:?}", auto_gray.rejected);
    let got_gray_wb: kura_engine::ops::adjust::white_balance::WhiteBalanceParams =
        serde_json::from_value(
            auto_gray
                .doc
                .nodes
                .iter()
                .find(|n| n.id == gray_wb_id)
                .unwrap()
                .params
                .clone(),
        )
        .unwrap();
    assert_eq!(
        got_gray_wb,
        kura_engine::ops::adjust::white_balance::WhiteBalanceParams::default()
    );
    let hist_cached = {
        let ed = super::editor_for(&env.engine, sgr).unwrap();
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        let in_fp = st.inputs.values().next().unwrap().fingerprint;
        let key = kura_engine::render::cache::analysis_fingerprint(
            in_fp,
            Histogram::ID,
            Histogram::VERSION,
            &json!({}),
        )
        .unwrap();
        st.cache.contains_analysis(&key)
    };
    assert_eq!(before_cache_len, 0);
    assert!(!hist_cached, "グレー入力の WB は解析を実行・登録しない");
    close(&env.engine, sgr);
}

/// M19 段 5：表示用ヒストグラム（`editor::histogram`）が 1 枚画像・フレームの列の両方で動作し、
/// `SEAM_NODE` の前回レベルを壊さず、ズーム中で `View` が部分タイルでも画像全体を数えること。
#[test]
fn display_histogram_counts_whole_output_and_preserves_seam_last() {
    use kura_engine::render::preview::SEAM_NODE;
    use kura_engine::testgen::InputGen;

    let env = Env::new();
    let photo_val = (InputGen::Photo {
        w: 1200,
        h: 800,
        seed: 93,
    })
    .generate()
    .unwrap();
    let png = png_of(&photo_val);
    let id = add_item(&env.lib, &png, 1200, 800);
    let opened = env.open(id);
    let s = &opened.session;

    // ズームイン（左上 200×200 のみ表示・scale = 1.0 → レベル 0 の部分描画）
    let zoomed = Viewport::Image(ImageViewport {
        frame: 0,
        rect: Some(kura_engine::geom::IRect::new(0, 0, 200, 200)),
        scale: 1.0,
        interacting: false,
        focus: None,
    });
    let step_res = step(
        &env.env(),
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
        &zoomed,
    )
    .unwrap();
    // 1200×800 の粗いレベル（長辺 ≥ 512）はレベル 1（600×400 = 240,000 画素）。部分 View (200×200) ではなく全体が数えられる
    let h1 = histogram(&env.env(), s, 0).unwrap().unwrap();
    assert_eq!(h1.rev, step_res.status.rev);
    assert_eq!(h1.frame, 0);
    assert_eq!(h1.count, 600 * 400);
    assert_eq!(h1.r.iter().sum::<u64>(), h1.count);
    assert_eq!(h1.y.iter().sum::<u64>(), h1.count);
    // 2 回目は LRU キャッシュから同一値が返る
    let h2 = histogram(&env.env(), s, 0).unwrap().unwrap();
    assert_eq!(h1, h2);

    // キャンバスをレベル 2 で表示したあとにレベル 1 のヒストグラムを呼んでも SEAM_NODE の last.level が上書きされない
    let zoomed_out = Viewport::Image(ImageViewport {
        frame: 0,
        rect: None,
        scale: 0.25,
        interacting: false,
        focus: None,
    });
    let _ = view(&env.env(), s, &zoomed_out).unwrap();
    let before_level = {
        let ed = super::editor_for(&env.engine, s).unwrap();
        let g = ed.lock_state();
        g.as_ref().unwrap().cache.last(SEAM_NODE).map(|l| l.level)
    };
    let _ = histogram(&env.env(), s, 0).unwrap().unwrap();
    let after_level = {
        let ed = super::editor_for(&env.engine, s).unwrap();
        let g = ed.lock_state();
        g.as_ref().unwrap().cache.last(SEAM_NODE).map(|l| l.level)
    };
    assert_eq!(
        before_level, after_level,
        "SEAM_NODE の前回レベルを壊さない"
    );
    close(&env.engine, s);

    // フレームの列（GIF）：指定フレームのみを 1 枚の画像として数える
    let frames = (InputGen::NoiseFrames {
        w: 20,
        h: 15,
        fmt: kura_engine::value::PixelFormat::Indexed8,
        count: 3,
        seed: 94,
    })
    .generate()
    .unwrap();
    let (gif_bytes, _) = env
        .engine
        .codecs()
        .encode_bytes(&frames, "gif", &json!({}), &kura_engine::NoMonitor)
        .unwrap();
    let gif_id = add_item_as(&env.lib, &gif_bytes, "gif", 20, 15);
    let opened_gif = env.open(gif_id);
    let sg = &opened_gif.session;
    let hf1 = histogram(&env.env(), sg, 1).unwrap().unwrap();
    assert_eq!(hf1.frame, 1);
    assert!(hf1.count > 0 && hf1.count <= 20 * 15);
    // 範囲外フレームは Invalid
    assert!(matches!(
        histogram(&env.env(), sg, 9),
        Err(EditorError::Invalid { .. })
    ));
    close(&env.engine, sg);
}

/// M19 段 5：
/// - `edit_histogram` は進行中の表示（`Latest`）を supersede せず、逆に自身が supersede されたら `Ok(None)` で即中断する。
/// - `SEAM_NODE` の前回記録が無い状態（`None`）で粗いレベル描画をしても Drop ガードで `None` のまま保つ。
/// - `compile_port_plan` が下流ノードを切り詰め、下流に重い操作があるチェーンの `CoarseTarget::NodeInput` も粗いレベル（レベル 1）で描ける。
#[test]
fn display_histogram_cancel_and_coarse_node_input_pruning() {
    use kura_engine::render::preview::SEAM_NODE;
    use kura_engine::testgen::InputGen;

    let env = Env::new();
    let photo_val = (InputGen::Photo {
        w: 1200,
        h: 800,
        seed: 96,
    })
    .generate()
    .unwrap();
    let png = png_of(&photo_val);
    let id = add_item(&env.lib, &png, 1200, 800);
    let opened = env.open(id);
    let s = &opened.session;

    // 1. edit_histogram は既存のアクティブ描画チケットを supersede しない
    let ed = super::editor_for(&env.engine, s).unwrap();
    let active = ed.latest.issue(ed.cancel.clone());
    // もともと SEAM_NODE の last が無い状態から始める
    {
        let mut g = ed.lock_state();
        let st = g.as_mut().unwrap();
        let _ = st.cache.take_last(SEAM_NODE);
    }
    let h = histogram(&env.env(), s, 0).unwrap();
    assert!(h.is_some());
    assert!(
        !active.canceled(),
        "edit_histogram は進行中の表示チケットを中断しないこと"
    );
    {
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        assert!(
            st.cache.last(SEAM_NODE).is_none(),
            "もともと None の SEAM_NODE.last を Drop ガードで掃除すること"
        );
    }

    // 2. 自身が新しい要求に supersede されたら Ok(None) を返し、エラーや状態破壊を起こさない
    let stale = ed.latest.issue(ed.cancel.clone());
    let newer = ed.latest.issue(ed.cancel.clone());
    ed.latest.supersede(newer.generation());
    assert!(stale.canceled());
    {
        let mut g = ed.lock_state();
        let st = g.as_mut().unwrap();
        st.histograms.clear();
        let got =
            histogram::histogram_with_monitor(&ed, st, 0, HistogramTarget::Output, &stale).unwrap();
        assert!(got.is_none(), "supersede されたヒストグラム要求は None");
    }

    // 3. exposure -> levels -> gaussian_blur のチェーンで levels の入力 0 を粗いレベル描画：
    //    下流の levels・gaussian_blur が切り詰められ、NotLinear に落ちずレベル 1 (600×400) で描ける
    let added = env.step(
        s,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "adjust.exposure".into(),
                    v: 1,
                    params: json!({ "ev": 0.2 }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 1,
                    op: "adjust.levels".into(),
                    v: 1,
                    params: json!({}),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 2,
                    op: "filter.gaussian_blur".into(),
                    v: 1,
                    params: json!({ "radius": 40.0 }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
        ],
    );
    let exp_id = added.created[0];
    let levels_id = added.created[1];
    let blur_id = added.created[2];
    {
        let mut g = ed.lock_state();
        let st = g.as_mut().unwrap();
        // compile_port_plan が下流ノードを切り詰めていることを直接検証
        let prefix = histogram::compile_port_plan(
            &ed,
            st,
            st.session.current(),
            kura_engine::doc::PortRef::Node { id: exp_id },
        )
        .unwrap();
        assert!(prefix.node_shape(exp_id).is_some());
        assert!(
            prefix.node_shape(levels_id).is_none() && prefix.node_shape(blur_id).is_none(),
            "下流の levels・blur が切り詰められること"
        );
        let (pv, level, _, ef) = histogram::render_coarse_whole(
            &ed,
            st,
            histogram::CoarseTarget::NodeInput(levels_id),
            512,
            0,
            &kura_engine::NoMonitor,
        )
        .unwrap();
        assert_eq!(
            level, 1,
            "NotLinear でレベル 0 に落ちずレベル 1 で描けること"
        );
        assert_eq!(ef, 0);
        let cnt =
            kura_engine::analysis::image::histogram::count_partial(&pv, 0, &kura_engine::NoMonitor)
                .unwrap();
        assert_eq!(cnt.count, 600 * 400);
        // supersede 後も Step::AutoAdjust は手自体を消さずに適用する（self.cancel 監視のみ）
        let t_old = ed.latest.issue(ed.cancel.clone());
        let t_new = ed.latest.issue(ed.cancel.clone());
        ed.latest.supersede(t_new.generation());
        assert!(t_old.canceled());
        let (_created, rej) = ed
            .apply_steps(
                &env.env(),
                st,
                vec![Step::AutoAdjust { node: levels_id }],
                &ImageViewport::whole(),
            )
            .unwrap();
        assert!(
            rej.is_none(),
            "supersede されても AutoAdjust の編集操作は残ること"
        );
    }
    close(&env.engine, s);
}

/// M19 段 6：Display P3 の表示色空間・`.png` タイルの `iCCP` 埋め込み・Gray8 変換時の sRGB 整合・
/// 非対応（Adobe RGB / 無名破損）ICC の `unmanaged_color_profile` 通知を検証する。
#[test]
fn display_p3_view_info_and_png_tile_icc() {
    use kura_engine::value::{Image, ImageMeta, Raster};

    fn pack_s15(v: f64) -> [u8; 4] {
        ((v * 65_536.0).round() as i32).to_be_bytes()
    }
    fn xyz(v: [f64; 3]) -> Vec<u8> {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        for c in v {
            t.extend_from_slice(&pack_s15(c));
        }
        t
    }
    fn para_srgb() -> Vec<u8> {
        let mut t = b"para\0\0\0\0".to_vec();
        t.extend_from_slice(&3u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        for p in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.040_45] {
            t.extend_from_slice(&pack_s15(p));
        }
        t
    }
    fn desc_ascii(text: &str) -> Vec<u8> {
        let mut b = text.as_bytes().to_vec();
        b.push(0);
        let mut t = b"desc\0\0\0\0".to_vec();
        t.extend_from_slice(&(b.len() as u32).to_be_bytes());
        t.extend_from_slice(&b);
        t
    }
    fn curv_gamma(g: f64) -> Vec<u8> {
        let mut t = b"curv\0\0\0\0".to_vec();
        t.extend_from_slice(&1u32.to_be_bytes());
        t.extend_from_slice(&((g * 256.0).round() as u16).to_be_bytes());
        t
    }
    fn build_icc(cspace: &[u8; 4], tags: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut h = vec![0u8; 128];
        h[16..20].copy_from_slice(cspace);
        h[20..24].copy_from_slice(b"XYZ ");
        h[36..40].copy_from_slice(b"acsp");
        let mut table = Vec::new();
        table.extend_from_slice(&(tags.len() as u32).to_be_bytes());
        let mut body = Vec::new();
        let base = 132 + tags.len() * 12;
        for (sig, data) in tags {
            table.extend_from_slice(*sig);
            table.extend_from_slice(&((base + body.len()) as u32).to_be_bytes());
            table.extend_from_slice(&(data.len() as u32).to_be_bytes());
            body.extend_from_slice(data);
            while body.len() % 4 != 0 {
                body.push(0);
            }
        }
        let mut out = Vec::new();
        out.extend_from_slice(&h);
        out.extend_from_slice(&table);
        out.extend_from_slice(&body);
        let len = out.len() as u32;
        out[0..4].copy_from_slice(&len.to_be_bytes());
        out
    }

    let trc = para_srgb();
    let p3_icc = build_icc(
        b"RGB ",
        &[
            (b"desc", desc_ascii("Display P3")),
            (b"wtpt", xyz([0.964_2, 1.0, 0.824_9])),
            (b"rXYZ", xyz([0.515_121, 0.241_196, -0.001_053])),
            (b"gXYZ", xyz([0.291_977, 0.692_245, 0.041_885])),
            (b"bXYZ", xyz([0.157_104, 0.066_574, 0.784_073])),
            (b"rTRC", trc.clone()),
            (b"gTRC", trc.clone()),
            (b"bTRC", trc),
        ],
    );
    let g22 = curv_gamma(2.2);
    let adobe_icc = build_icc(
        b"RGB ",
        &[
            (b"desc", desc_ascii("Adobe RGB (1998)")),
            (b"wtpt", xyz([0.950_45, 1.0, 1.089_05])),
            (b"rXYZ", xyz([0.609_741, 0.311_111, 0.019_470])),
            (b"gXYZ", xyz([0.205_276, 0.625_671, 0.060_867])),
            (b"bXYZ", xyz([0.149_185, 0.063_217, 0.744_568])),
            (b"rTRC", g22.clone()),
            (b"gTRC", g22.clone()),
            (b"bTRC", g22),
        ],
    );
    let bogus_icc = vec![0xABu8; 200];

    let make_png = |fmt: PixelFormat, fill: &[u8], icc: Option<Vec<u8>>| -> Vec<u8> {
        let px = Raster::filled(16, 16, fmt, None, fill).unwrap();
        let v = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta {
                icc: icc.map(Arc::new),
                ..ImageMeta::default()
            },
        }));
        png_of(&v)
    };
    let tile_png_icc = |env: &Env, session: &str, rev: u64, level: u8| -> Option<Vec<u8>> {
        let bytes = tile::serve(
            &env.engine,
            &TileRequest {
                session,
                rev,
                level,
                frame: 0,
                tx: 0,
                ty: 0,
                format: TileFormat::Png,
            },
        )
        .unwrap();
        let decoded = CodecSet::pinned()
            .decode(
                &mut std::io::Cursor::new(&bytes),
                "png",
                &kura_engine::doc::DecodeOptions::default(),
                &kura_engine::Limits::default(),
                &NoMonitor,
            )
            .unwrap()
            .0;
        match decoded {
            Value::Image(img) => img.meta.icc.as_deref().cloned(),
            _ => panic!("expected image"),
        }
    };

    let env = Env::new();

    // 1. Display P3 RGB8 → color_space = DisplayP3, unmanaged = None, PNG タイルに iCCP あり
    let id_p3 = add_item(
        &env.lib,
        &make_png(PixelFormat::Rgb8, &[255, 0, 0], Some(p3_icc.clone())),
        16,
        16,
    );
    let opened = env.open(id_p3);
    let info = shown(&opened.outcome.view);
    assert_eq!(info.color_space, DisplayColorSpace::DisplayP3);
    assert_eq!(info.unmanaged_color_profile, None);
    assert!(info.warnings.is_empty());
    assert_eq!(
        tile_png_icc(&env, &opened.session, info.rev, info.level).as_deref(),
        Some(p3_icc.as_slice())
    );
    // Gray8 へ形式変換すると color_space = Srgb に切り替わり、PNG タイルからも iCCP が外れる
    let conv = env.step(
        &opened.session,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "image.convert".into(),
                v: 1,
                params: json!({
                    "format": "gray8",
                    "colors": 256,
                    "dither": "none",
                    "matte": [0, 0, 0]
                }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(conv.rejected.is_none(), "{:?}", conv.rejected);
    let cinfo = shown(&conv.view);
    assert_eq!(cinfo.color_space, DisplayColorSpace::Srgb);
    assert_eq!(cinfo.unmanaged_color_profile, None);
    assert_eq!(
        tile_png_icc(&env, &opened.session, cinfo.rev, cinfo.level),
        None
    );
    close(&env.engine, &opened.session);

    // 2. Gray8 + Display P3 ICC → Srgb, unmanaged = None, PNG タイル iCCP なし
    let id_gray_p3 = add_item(
        &env.lib,
        &make_png(PixelFormat::Gray8, &[128], Some(p3_icc)),
        16,
        16,
    );
    let opened = env.open(id_gray_p3);
    let info = shown(&opened.outcome.view);
    assert_eq!(info.color_space, DisplayColorSpace::Srgb);
    assert_eq!(info.unmanaged_color_profile, None);
    assert_eq!(
        tile_png_icc(&env, &opened.session, info.rev, info.level),
        None
    );
    close(&env.engine, &opened.session);

    // 3. Adobe RGB（M20 段 6）：既定作業色空間 DisplayP3 へ自動変換され、color_space = DisplayP3・
    //    unmanaged = None・warnings は空・PNG タイルに Display P3 の iCCP が付く
    let id_adobe = add_item(
        &env.lib,
        &make_png(PixelFormat::Rgb8, &[200, 100, 50], Some(adobe_icc)),
        16,
        16,
    );
    let opened = env.open(id_adobe);
    let info = shown(&opened.outcome.view);
    assert_eq!(info.color_space, DisplayColorSpace::DisplayP3);
    assert_eq!(info.unmanaged_color_profile, None);
    assert!(info.warnings.is_empty(), "{:?}", info.warnings);
    let adobe_tile_icc = tile_png_icc(&env, &opened.session, info.rev, info.level);
    assert!(
        adobe_tile_icc
            .as_deref()
            .is_some_and(kura_engine::imaging::icc::is_display_p3),
        "Display P3 変換後のタイル PNG に Display P3 ICC が付く"
    );
    close(&env.engine, &opened.session);

    // 4. CLUT プロファイル（A2B0 タグ付き）：変換不能なため無変換で通し、unmanaged = Some(Some(name)) と
    //    ColorSpaceAssumed 警告が出る（保存を止めない）
    let clut_icc = build_icc(
        b"RGB ",
        &[
            (b"desc", desc_ascii("Custom CLUT Profile")),
            (b"A2B0", vec![0u8; 32]),
        ],
    );
    let id_clut = add_item(
        &env.lib,
        &make_png(PixelFormat::Rgb8, &[180, 90, 40], Some(clut_icc)),
        16,
        16,
    );
    let opened = env.open(id_clut);
    let info = shown(&opened.outcome.view);
    assert_eq!(info.color_space, DisplayColorSpace::Srgb);
    assert_eq!(
        info.unmanaged_color_profile,
        Some(UnmanagedColorProfile {
            name: Some("Custom CLUT Profile".into()),
        })
    );
    assert_eq!(info.warnings.len(), 1);
    assert_eq!(
        info.warnings[0].code,
        kura_engine::IssueCode::ColorSpaceAssumed
    );
    assert_eq!(
        tile_png_icc(&env, &opened.session, info.rev, info.level),
        None
    );
    close(&env.engine, &opened.session);

    // 5. 破損・無名 ICC → Srgb, unmanaged = Some(None), ColorSpaceAssumed 警告が 1 回出る
    let id_bogus = add_item(
        &env.lib,
        &make_png(PixelFormat::Rgb8, &[10, 20, 30], Some(bogus_icc)),
        16,
        16,
    );
    let opened = env.open(id_bogus);
    let info = shown(&opened.outcome.view);
    assert_eq!(info.color_space, DisplayColorSpace::Srgb);
    assert_eq!(
        info.unmanaged_color_profile,
        Some(UnmanagedColorProfile { name: None })
    );
    assert_eq!(info.warnings.len(), 1);
    assert_eq!(
        info.warnings[0].code,
        kura_engine::IssueCode::ColorSpaceAssumed
    );
    close(&env.engine, &opened.session);
}

/// M19 段 7（B1・C1・C2・C3・M1）：独立した `compare_view` は `EditSession`・`dirty`・`st.view`・`Latest`・`SEAM_NODE` を
/// 汚さず、Display P3 比較タイルの PNG に `iCCP` が載り、パン時の継ぎはぎと 2 スロット探索で 404 が起きず、
/// 下流の `crop` では正確なアフィン対応を返し、反転・回転・`trim_alpha`・`split_grid` では `mapping = None` になる。
#[test]
fn m19_stage7_compare_view_isolation_p3_iccp_pan_and_mapping() {
    use kura_engine::geom::IRect;
    use kura_engine::render::preview::SEAM_NODE;
    use kura_engine::value::{Image, ImageMeta, Raster};

    fn pack_s15(v: f64) -> [u8; 4] {
        ((v * 65_536.0).round() as i32).to_be_bytes()
    }
    fn make_p3_icc() -> Vec<u8> {
        let xyz = |v: [f64; 3]| -> Vec<u8> {
            let mut t = b"XYZ \0\0\0\0".to_vec();
            for c in v {
                t.extend_from_slice(&pack_s15(c));
            }
            t
        };
        let mut trc = b"para\0\0\0\0".to_vec();
        trc.extend_from_slice(&3u16.to_be_bytes());
        trc.extend_from_slice(&0u16.to_be_bytes());
        for p in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.040_45] {
            trc.extend_from_slice(&pack_s15(p));
        }
        let mut desc = b"desc\0\0\0\0".to_vec();
        let label = b"Display P3\0";
        desc.extend_from_slice(&(label.len() as u32).to_be_bytes());
        desc.extend_from_slice(label);
        let tags: &[(&[u8; 4], Vec<u8>)] = &[
            (b"desc", desc),
            (b"wtpt", xyz([0.964_2, 1.0, 0.824_9])),
            (b"rXYZ", xyz([0.515_121, 0.241_196, -0.001_053])),
            (b"gXYZ", xyz([0.291_977, 0.692_245, 0.041_885])),
            (b"bXYZ", xyz([0.157_104, 0.066_574, 0.784_073])),
            (b"rTRC", trc.clone()),
            (b"gTRC", trc.clone()),
            (b"bTRC", trc),
        ];
        let mut h = vec![0u8; 128];
        h[16..20].copy_from_slice(b"RGB ");
        h[20..24].copy_from_slice(b"XYZ ");
        h[36..40].copy_from_slice(b"acsp");
        let mut table = Vec::new();
        table.extend_from_slice(&(tags.len() as u32).to_be_bytes());
        let mut body = Vec::new();
        let base = 132 + tags.len() * 12;
        for (sig, data) in tags {
            table.extend_from_slice(*sig);
            table.extend_from_slice(&((base + body.len()) as u32).to_be_bytes());
            table.extend_from_slice(&(data.len() as u32).to_be_bytes());
            body.extend_from_slice(data);
            while body.len() % 4 != 0 {
                body.push(0);
            }
        }
        let mut out = Vec::new();
        out.extend_from_slice(&h);
        out.extend_from_slice(&table);
        out.extend_from_slice(&body);
        let total = out.len() as u32;
        out[0..4].copy_from_slice(&total.to_be_bytes());
        out
    }

    let p3_icc = make_p3_icc();
    let (w, h) = (400u32, 300u32);
    let mut raw = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            raw.extend_from_slice(&[(x % 256) as u8, (y % 256) as u8, 120]);
        }
    }
    let val = Value::Image(Arc::new(Image {
        px: Raster::from_rows(w, h, PixelFormat::Rgb8, None, &raw).unwrap(),
        meta: ImageMeta {
            icc: Some(Arc::new(p3_icc.clone())),
            ..ImageMeta::default()
        },
    }));
    let png = png_of(&val);

    let env = Env::new();
    let id = add_item(&env.lib, &png, i64::from(w), i64::from(h));
    let opened = env.open(id);
    let s = &opened.session;

    // exposure → crop(100, 50, 200, 150) を追加
    let added = env.step(
        s,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "adjust.exposure".into(),
                    v: 1,
                    params: json!({ "ev": 1.0 }),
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
                    params: json!({ "rect": { "x": 100, "y": 50, "w": 200, "h": 150 } }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
        ],
    );
    assert!(added.rejected.is_none());
    let crop_id = added.created[1];
    let rev_before = added.status.rev;
    let main_info = shown(&added.view).clone();

    // 進行中の通常 Latest チケットおよび SEAM_NODE.last が compare_view に壊されないことを検証
    let ed = super::editor_for(&env.engine, s).unwrap();
    let active_main_ticket = ed.latest.issue(ed.cancel.clone());
    {
        let mut g = ed.lock_state();
        let _ = g.as_mut().unwrap().cache.take_last(SEAM_NODE);
    }

    // 1. Original 比較（パン用タイル 0,0 の範囲だけ要求）
    let vp1 = ImageViewport {
        frame: 0,
        rect: Some(IRect::new(0, 0, 100, 100)),
        scale: 1.0,
        interacting: false,
        focus: None,
    };
    let CompareViewOutcome::Shown(cmp1) =
        compare_view(&env.env(), s, &vp1, ImageCompare::Original).unwrap()
    else {
        panic!("compare original should succeed");
    };
    assert_eq!(cmp1.rev, rev_before);
    assert_eq!(cmp1.full, (400, 300));
    assert_eq!(cmp1.color_space, DisplayColorSpace::DisplayP3);
    assert_eq!(
        cmp1.mapping,
        Some(ImageCompareMapping {
            scale_x: 1.0,
            scale_y: 1.0,
            offset_x: -100.0,
            offset_y: -50.0,
        })
    );
    assert!(
        !active_main_ticket.canceled(),
        "compare_view は通常の Latest を supersede しないこと"
    );
    {
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        assert_eq!(st.session.rev().0, rev_before, "rev は進まない");
        assert!(
            st.cache.last(SEAM_NODE).is_none(),
            "SEAM_NODE.last を汚さない"
        );
    }
    // 通常表示タイルも無傷で残っている（0 ms 復帰可能）
    assert!(
        tile::serve(
            &env.engine,
            &TileRequest {
                session: s,
                rev: main_info.rev,
                level: main_info.level,
                frame: 0,
                tx: 0,
                ty: 0,
                format: TileFormat::Rgba,
            },
        )
        .is_ok()
    );

    // 2. Display P3 比較タイルの PNG に iCCP が載っていること（M1）
    let cmp_png = tile::serve_compare(
        &env.engine,
        &CompareTileRequest {
            session: s,
            key: &cmp1.key,
            level: cmp1.level,
            frame: 0,
            tx: 0,
            ty: 0,
            format: TileFormat::Png,
        },
    )
    .unwrap();
    let decoded_cmp = CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(&cmp_png),
            "png",
            &kura_engine::doc::DecodeOptions::default(),
            &kura_engine::Limits::default(),
            &NoMonitor,
        )
        .unwrap()
        .0;
    let Value::Image(decoded_img) = decoded_cmp else {
        panic!("expected image");
    };
    assert_eq!(
        decoded_img.meta.icc.as_deref().map(Vec::as_slice),
        Some(p3_icc.as_slice()),
        "Display P3 比較 PNG タイルにも iCCP が載ること"
    );

    // 3. パンして右側のタイル (1, 0) を描画した後も、継ぎはぎ＋2 スロット探索で (0,0) と (1,0) の両方が 404 にならない（M1）
    let vp2 = ImageViewport {
        frame: 0,
        rect: Some(IRect::new(160, 0, 40, 100)), // 逆写像先 x ∈ [260, 300) → tx = 1
        scale: 1.0,
        interacting: false,
        focus: None,
    };
    let CompareViewOutcome::Shown(cmp2) =
        compare_view(&env.env(), s, &vp2, ImageCompare::Original).unwrap()
    else {
        panic!("compare pan should succeed");
    };
    assert_eq!(cmp2.key, cmp1.key);
    for tx in [0u32, 1u32] {
        assert!(
            tile::serve_compare(
                &env.engine,
                &CompareTileRequest {
                    session: s,
                    key: &cmp2.key,
                    level: cmp2.level,
                    frame: 0,
                    tx,
                    ty: 0,
                    format: TileFormat::Rgba,
                },
            )
            .is_ok(),
            "パン後もタイル ({tx},0) が取得できること"
        );
    }

    // 4. NodeInput(crop_id) 比較：exposure 適用後・crop 前の画像で、mapping は crop の平行移動
    let CompareViewOutcome::Shown(cmp_before_crop) =
        compare_view(&env.env(), s, &vp1, ImageCompare::NodeInput(crop_id)).unwrap()
    else {
        panic!("compare before crop should succeed");
    };
    assert_ne!(cmp_before_crop.key, cmp1.key);
    assert_eq!(cmp_before_crop.full, (400, 300));
    assert_eq!(cmp_before_crop.mapping, cmp1.mapping);

    // 5. 存在しないノードは Failed(Invalid)
    assert!(matches!(
        compare_view(&env.env(), s, &vp1, ImageCompare::NodeInput(NodeId(999))).unwrap(),
        CompareViewOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            ..
        })
    ));

    // 6. C3：下流に image.flip や sprite.split_grid があると mapping = None、split_grid 後のフレーム 3 も元画像 0 にクランプ
    let _ = env.step(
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
    let CompareViewOutcome::Shown(cmp_flip) =
        compare_view(&env.env(), s, &vp1, ImageCompare::Original).unwrap()
    else {
        panic!("compare after flip should succeed");
    };
    assert_eq!(cmp_flip.mapping, None, "反転があると mapping = None");

    let split_added = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 3,
                op: "sprite.split_grid".into(),
                v: 1,
                params: json!({
                    "grid": { "cellW": 100, "cellH": 75, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 },
                    "durationMs": 100,
                    "skipEmpty": false
                }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(split_added.rejected.is_none());
    let vp_frame3 = ImageViewport {
        frame: 3,
        ..ImageViewport::whole()
    };
    let CompareViewOutcome::Shown(cmp_split) =
        compare_view(&env.env(), s, &vp_frame3, ImageCompare::Original).unwrap()
    else {
        panic!("compare original with frame=3 should clamp to frame 0");
    };
    assert_eq!(cmp_split.mapping, None);
    assert_eq!(cmp_split.frames.len(), 1);
    close(&env.engine, s);
}

/// M19 段 7（B2・B6・C3）：ノード入力ヒストグラム（出力と LRU 共存・下流編集で入力キャッシュ維持）と
/// `ImageViewInfo.nodes` の形式遷移（`Gray8 → Rgb8`）・`mappable_from_output` 判定を検証する。
#[test]
fn m19_stage7_node_input_histogram_and_node_infos() {
    use kura_engine::value::{Image, ImageMeta, Raster};

    let gray_val = Value::Image(Arc::new(Image {
        px: Raster::filled(64, 64, PixelFormat::Gray8, None, &[100]).unwrap(),
        meta: ImageMeta::default(),
    }));
    let env = Env::new();
    let id = add_item(&env.lib, &png_of(&gray_val), 64, 64);
    let opened = env.open(id);
    let s = &opened.session;

    // levels(master で暗くする: Gray8 のまま) → white_balance(temp=40: Gray8→Rgb8 拡張) → crop
    let added = env.step(
        s,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "adjust.levels".into(),
                    v: 1,
                    params: json!({ "master": { "inBlack": 0.0, "inWhite": 1.0, "gamma": 0.5, "outBlack": 0.0, "outWhite": 1.0 } }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 1,
                    op: "adjust.white_balance".into(),
                    v: 1,
                    params: json!({ "temperature": 40.0, "tint": 0.0 }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 2,
                    op: "image.crop".into(),
                    v: 1,
                    params: json!({ "rect": { "x": 8, "y": 8, "w": 32, "h": 32 } }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
        ],
    );
    assert!(added.rejected.is_none());
    let (levels_id, wb_id, crop_id) = (added.created[0], added.created[1], added.created[2]);
    let info = shown(&added.view);
    assert_eq!(info.nodes.len(), 3);
    assert_eq!(
        info.nodes[0],
        ImageNodeInfo {
            id: levels_id,
            in_format: Some("gray8".into()),
            out_format: Some("gray8".into()),
            mappable_from_output: true,
            in_width: Some(64),
            in_height: Some(64),
        }
    );
    assert_eq!(
        info.nodes[1],
        ImageNodeInfo {
            id: wb_id,
            in_format: Some("gray8".into()),
            out_format: Some("rgb8".into()),
            mappable_from_output: true,
            in_width: Some(64),
            in_height: Some(64),
        }
    );
    assert_eq!(
        info.nodes[2],
        ImageNodeInfo {
            id: crop_id,
            in_format: Some("rgb8".into()),
            out_format: Some("rgb8".into()),
            mappable_from_output: true,
            in_width: Some(64),
            in_height: Some(64),
        }
    );

    // 出力ヒストグラム（crop 後 32×32 = 1024 px, WB 済みで R != B）と WB 入力ヒストグラム（64×64 = 4096 px, Gray なので R == B）
    let h_out = histogram_target(&env.env(), s, 0, HistogramTarget::Output)
        .unwrap()
        .unwrap();
    let h_wb_in = histogram_target(&env.env(), s, 0, HistogramTarget::NodeInput(wb_id))
        .unwrap()
        .unwrap();
    assert_eq!(h_out.node, None);
    assert_eq!(h_out.count, 32 * 32);
    assert_ne!(h_out.r, h_out.b);
    assert_eq!(h_wb_in.node, Some(wb_id));
    assert_eq!(h_wb_in.count, 64 * 64);
    assert_eq!(h_wb_in.r, h_wb_in.b);

    // 下流に image.trim_alpha を足すと上流ノードの mappable_from_output が false になる（C3）
    let trim_added = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 3,
                op: "image.trim_alpha".into(),
                v: 1,
                params: json!({ "threshold": 0, "mode": "union" }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let tinfo = shown(&trim_added.view);
    assert!(!tinfo.nodes[1].mappable_from_output);
    close(&env.engine, s);
}

/// M19 段 7（B3・C4・M4）：`Step::WhiteBalancePick` の 8bit・16bit・Indexed8（パレット解決）・Gray8・
/// 黒/白飛び/透明拒否・下流幾何操作（crop＋flip＋rotate）逆写像・`in_node_space: true`＋フレームクランプ・1 回の Undo。
#[test]
fn m19_stage7_white_balance_pick_formats_geometry_and_edges() {
    use kura_engine::value::{Image, ImageMeta, Palette, Raster};

    // 1. 8bit RGB8：左半分に暖色 (210, 180, 140)、右上に黒 (0,0,0)、右下に純白 (255,255,255)
    let (w, h) = (32u32, 32u32);
    let mut raw = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let px = if x < 16 {
                [210u8, 180, 140, 255]
            } else if y < 10 {
                [0, 0, 0, 255]
            } else if y < 20 {
                [255, 255, 255, 255]
            } else {
                [120, 130, 140, 0]
            };
            raw.extend_from_slice(&px);
        }
    }
    let val = Value::Image(Arc::new(Image {
        px: Raster::from_rows(w, h, PixelFormat::Rgba8, None, &raw).unwrap(),
        meta: ImageMeta::default(),
    }));
    let env = Env::new();
    let id = add_item(&env.lib, &png_of(&val), i64::from(w), i64::from(h));
    let opened = env.open(id);
    let s = &opened.session;

    // WB → crop(0, 0, 32, 32) → flip(horizontal) → rotate(angle=90, canvas=expand)
    let added = env.step(
        s,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "adjust.white_balance".into(),
                    v: 1,
                    params: json!({}),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 1,
                    op: "image.flip".into(),
                    v: 1,
                    params: json!({ "axis": "horizontal" }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 2,
                    op: "image.rotate".into(),
                    v: 1,
                    params: json!({ "angle": 90.0, "canvas": "expand", "filter": "nearest" }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
        ],
    );
    let wb_id = added.created[0];
    // 元 (4, 5)（暖色 (210,180,140)）→ flip_h で (27, 5) → rotate_cw90 で (32-1-5, 27) = (26, 27)
    let picked = env.step(
        s,
        vec![Step::WhiteBalancePick {
            node: wb_id,
            frame: 0,
            x: 26,
            y: 27,
            in_node_space: false,
        }],
    );
    assert!(picked.rejected.is_none(), "{:?}", picked.rejected);
    // 適用後の出力 (26, 27) をサンプルすると中立グレー（±1 LSB）になっている
    let out_px = sample(&env.env(), s, 0, 26, 27).unwrap().unwrap();
    let max_c = out_px.rgba[0].max(out_px.rgba[1]).max(out_px.rgba[2]);
    let min_c = out_px.rgba[0].min(out_px.rgba[1]).min(out_px.rgba[2]);
    assert!(
        max_c - min_c <= 1,
        "中立グレーになっていません: {:?}",
        out_px.rgba
    );

    // 1 回の Undo で初期値（{}）に戻る
    let undone = env.step(s, vec![Step::Undo]);
    assert!(undone.rejected.is_none());
    let wb_node = undone.doc.nodes.iter().find(|n| n.id == wb_id).unwrap();
    assert_eq!(wb_node.params, json!({}));

    // 黒 (20, 4)・純白 (20, 14)・透明 (20, 24) は in_node_space=true で直接取得しても拒否される
    for (bx, by) in [(20, 4), (20, 14), (20, 24), (99, 99)] {
        let rej = env.step(
            s,
            vec![Step::WhiteBalancePick {
                node: wb_id,
                frame: 0,
                x: bx,
                y: by,
                in_node_space: true,
            }],
        );
        assert!(rej.rejected.is_some(), "({bx},{by}) は拒否されること");
    }

    // M4：下流に split_grid を足して frame = 3 で in_node_space = true を送っても frame = 0 にクランプされて成功する
    let _ = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 3,
                op: "sprite.split_grid".into(),
                v: 1,
                params: json!({
                    "grid": { "cellW": 16, "cellH": 16, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 },
                    "durationMs": 100,
                    "skipEmpty": false
                }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let fallback_pick = env.step(
        s,
        vec![Step::WhiteBalancePick {
            node: wb_id,
            frame: 3,
            x: 4,
            y: 5,
            in_node_space: true,
        }],
    );
    assert!(
        fallback_pick.rejected.is_none(),
        "{:?}",
        fallback_pick.rejected
    );
    close(&env.engine, s);

    // 2. C4：Indexed8（パレット解決済み sample.rgba で動作し read_rgba エラーにならないこと）
    let pal = Palette {
        colors: vec![[210, 180, 140, 255], [0, 0, 0, 255]],
    };
    let idx_val = Value::Image(Arc::new(Image {
        px: Raster::filled(16, 16, PixelFormat::Indexed8, Some(pal), &[0]).unwrap(),
        meta: ImageMeta::default(),
    }));
    let id_idx = add_item(&env.lib, &png_of(&idx_val), 16, 16);
    let opened_idx = env.open(id_idx);
    let added_idx = env.step(
        &opened_idx.session,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.white_balance".into(),
                v: 1,
                params: json!({}),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let wb_idx = added_idx.created[0];
    let picked_idx = env.step(
        &opened_idx.session,
        vec![Step::WhiteBalancePick {
            node: wb_idx,
            frame: 0,
            x: 4,
            y: 4,
            in_node_space: false,
        }],
    );
    assert!(picked_idx.rejected.is_none(), "{:?}", picked_idx.rejected);
    let out_idx = sample(&env.env(), &opened_idx.session, 0, 4, 4)
        .unwrap()
        .unwrap();
    assert!(
        out_idx.rgba[0].max(out_idx.rgba[1]).max(out_idx.rgba[2])
            - out_idx.rgba[0].min(out_idx.rgba[1]).min(out_idx.rgba[2])
            <= 1
    );
    close(&env.engine, &opened_idx.session);

    // 3. 16bit Rgb16 精度検証
    let mut px16 = [0u8; 6];
    px16[0..2].copy_from_slice(&42_000u16.to_le_bytes());
    px16[2..4].copy_from_slice(&36_000u16.to_le_bytes());
    px16[4..6].copy_from_slice(&31_000u16.to_le_bytes());
    let val16 = Value::Image(Arc::new(Image {
        px: Raster::filled(16, 16, PixelFormat::Rgb16, None, &px16).unwrap(),
        meta: ImageMeta::default(),
    }));
    let id16 = add_item(&env.lib, &png_of(&val16), 16, 16);
    let opened16 = env.open(id16);
    let added16 = env.step(
        &opened16.session,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.white_balance".into(),
                v: 1,
                params: json!({}),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let wb16 = added16.created[0];
    let picked16 = env.step(
        &opened16.session,
        vec![Step::WhiteBalancePick {
            node: wb16,
            frame: 0,
            x: 3,
            y: 3,
            in_node_space: false,
        }],
    );
    assert!(picked16.rejected.is_none(), "{:?}", picked16.rejected);
    let out16 = sample(&env.env(), &opened16.session, 0, 3, 3)
        .unwrap()
        .unwrap();
    assert!(
        out16.rgba[0].max(out16.rgba[1]).max(out16.rgba[2])
            - out16.rgba[0].min(out16.rgba[1]).min(out16.rgba[2])
            <= 1
    );
    close(&env.engine, &opened16.session);
}

/// M19 段 7（B4・M5）：OS 非依存 `HorizonDetector` トレイト経由の水平検出、
/// 透明画素の中立灰 (128,128,128) 合成、非 `image.rotate` 拒否、検出器なし時の `Unavailable`。
#[test]
fn m19_stage7_detect_horizon_trait_injection_and_alpha_composite() {
    use kura_engine::value::{Image, ImageMeta, Raster};

    use kura_core::edit::{HorizonDetector, HorizonSuggestion};

    struct CaptureDetector {
        captured: Mutex<Option<(Vec<u8>, u32, u32)>>,
        reply: Mutex<Option<HorizonSuggestion>>,
    }
    impl HorizonDetector for CaptureDetector {
        fn detect_horizon(
            &self,
            rgba: &[u8],
            width: u32,
            height: u32,
        ) -> std::result::Result<Option<HorizonSuggestion>, String> {
            *self.captured.lock().unwrap() = Some((rgba.to_vec(), width, height));
            Ok(*self.reply.lock().unwrap())
        }
    }
    struct HorizonFactory(Arc<CaptureDetector>);
    impl EngineFactory for HorizonFactory {
        fn runtime_config(&self) -> RuntimeConfig {
            FakeEngineFactory::default().runtime_config()
        }
        fn codecs(&self, work_dir: &Path) -> CodecSet {
            FakeEngineFactory::default().codecs(work_dir)
        }
        fn horizon_detector(&self) -> Option<Arc<dyn HorizonDetector>> {
            Some(self.0.clone())
        }
    }

    let det = Arc::new(CaptureDetector {
        captured: Mutex::new(None),
        reply: Mutex::new(Some(HorizonSuggestion {
            angle_deg: -3.4,
            confidence: 0.92,
        })),
    });
    let env = Env::with(Arc::new(HorizonFactory(det.clone())));

    // 左半分：完全透明でゴミ RGB=(255, 0, 255, 0)、右半分：不透明 (10, 20, 30, 255)
    let mut raw = Vec::with_capacity(32 * 32 * 4);
    for _y in 0..32 {
        for x in 0..32 {
            if x < 16 {
                raw.extend_from_slice(&[255, 0, 255, 0]);
            } else {
                raw.extend_from_slice(&[10, 20, 30, 255]);
            }
        }
    }
    let val = Value::Image(Arc::new(Image {
        px: Raster::from_rows(32, 32, PixelFormat::Rgba8, None, &raw).unwrap(),
        meta: ImageMeta::default(),
    }));
    let id = add_item(&env.lib, &png_of(&val), 32, 32);
    let opened = env.open(id);
    let s = &opened.session;

    let added = env.step(
        s,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "adjust.exposure".into(),
                    v: 1,
                    params: json!({ "ev": 0.0 }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 1,
                    op: "image.rotate".into(),
                    v: 1,
                    params: json!({ "angle": 12.0, "canvas": "crop", "filter": "bilinear" }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
        ],
    );
    let (exp_id, rot_id) = (added.created[0], added.created[1]);

    // image.rotate 以外は拒否
    assert!(matches!(
        detect_horizon(&env.env(), s, exp_id, 0),
        Err(EditorError::Invalid { .. })
    ));

    // image.rotate で検出：透明画素が中立灰 (128,128,128,255) に合成されていること（M5）
    let sug = detect_horizon(&env.env(), s, rot_id, 0).unwrap().unwrap();
    assert_eq!(sug.angle_deg, -3.4);
    let (buf, cw, ch) = det.captured.lock().unwrap().clone().unwrap();
    assert_eq!((cw, ch), (32, 32));
    assert_eq!(
        &buf[0..4],
        &[128, 128, 128, 255],
        "透明画素のゴミ RGB が中立灰へ合成されること"
    );
    assert_eq!(&buf[16 * 4..16 * 4 + 4], &[10, 20, 30, 255]);

    // 見つからないときは Ok(None)
    *det.reply.lock().unwrap() = None;
    assert_eq!(detect_horizon(&env.env(), s, rot_id, 0).unwrap(), None);
    close(&env.engine, s);

    // 検出器未注入（既定 FakeEngineFactory）は Unavailable
    let plain = Env::new();
    let pid = add_item(&plain.lib, &sprite_png(16, 16, 1), 16, 16);
    let pop = plain.open(pid);
    let padd = plain.step(
        &pop.session,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "image.rotate".into(),
                v: 1,
                params: json!({ "angle": 0.0, "canvas": "crop", "filter": "bilinear" }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(matches!(
        detect_horizon(&plain.env(), &pop.session, padd.created[0], 0),
        Err(EditorError::Unavailable(_))
    ));
    close(&plain.engine, &pop.session);
}

/// M19 段 7（B5・C7）：`Step::ApplyPreset` の途中挿入・`created` 複数返却・`KeepBase` 出力形式保持・1 回の Undo・
/// レシピ見本モード拒否・結び付け付きレシピの `prefix.next_id` 保護と `Moved` 検査・Merge/音声レシピ拒否。
#[test]
fn m19_stage7_apply_preset_mid_insert_bindings_and_guards() {
    use kura_engine::recipe::{Binding, Recipe, RecipeKind, SettingKey, Source as BindSource};

    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(64, 64, 7), 64, 64);

    // ピボット素材設定を DB へ登録（結び付けテスト用）
    env.lib
        .db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO asset_settings (item_id, pivot_x, pivot_y, updated_at) VALUES (?1, 12.0, 20.0, 1)",
                params![id],
            )?;
            Ok(())
        })
        .unwrap();

    // 1. 通常の画像プリセット（exposure → tone、出力形式 To("webp")）
    let mut preset_g = Graph::new_single();
    preset_g
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.4 }), 1)
        .unwrap();
    preset_g
        .push_linear("adjust.tone", 1, json!({ "contrast": 15.0 }), 2)
        .unwrap();
    preset_g.outputs[0].format = FormatChoice::To {
        format: "webp".into(),
        options: json!({}),
    };
    let preset_recipe = Recipe {
        name: "暖色コントラスト".into(),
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
        .write(move |tx| recipes::insert(tx, &preset_recipe, 1))
        .unwrap();

    // 2. ピボット結び付け付きレシピ
    let mut bound_g = Graph::new_single();
    let pv_node = bound_g
        .push_linear(
            "meta.set_pivot",
            1,
            json!({ "pivot": { "x": 0, "y": 0 } }),
            1,
        )
        .unwrap();
    let bound_recipe = Recipe {
        name: "ピボット適用".into(),
        description: String::new(),
        kind: RecipeKind::Each,
        graph: bound_g,
        bindings: vec![Binding {
            node: pv_node,
            param: "pivot".into(),
            part: None,
            from: BindSource::Setting {
                key: SettingKey::Pivot,
            },
        }],
        ml_inputs: Vec::new(),
        pre_steps: Vec::new(),
    };
    let bound_id = env
        .lib
        .db()
        .write(move |tx| recipes::insert(tx, &bound_recipe, 2))
        .unwrap();

    // 3. 音声レシピ（画像エディタでは拒否）
    let mut aud_g = Graph::new_single();
    aud_g
        .push_linear("audio.gain", 1, json!({ "db": -3.0 }), 1)
        .unwrap();
    let aud_recipe = Recipe {
        name: "音声用".into(),
        description: String::new(),
        kind: RecipeKind::Each,
        graph: aud_g,
        bindings: Vec::new(),
        ml_inputs: Vec::new(),
        pre_steps: Vec::new(),
    };
    let aud_id = env
        .lib
        .db()
        .write(move |tx| recipes::insert(tx, &aud_recipe, 3))
        .unwrap();

    // エディタを開いて [invert, flip] + 出力形式 To("png") を設定
    let opened = env.open(id);
    let s = &opened.session;
    let setup = env.step(
        s,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "adjust.invert".into(),
                    v: 1,
                    params: json!({}),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 1,
                    op: "image.flip".into(),
                    v: 1,
                    params: json!({ "axis": "horizontal" }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::SetOutput {
                    output: OutputId(0),
                    format: FormatChoice::To {
                        format: "png".into(),
                        options: json!({}),
                    },
                    quantize: None,
                    expand: kura_engine::doc::Expand::One,
                },
                mode: CommitMode::Step,
            },
        ],
    );
    let (inv_id, flip_id) = (setup.created[0], setup.created[1]);

    // 途中挿入 at = 1（invert と flip の間）
    let applied = env.step(
        s,
        vec![Step::ApplyPreset {
            recipe_id: preset_id,
            at: 1,
        }],
    );
    assert!(applied.rejected.is_none(), "{:?}", applied.rejected);
    assert_eq!(applied.created.len(), 2, "挿入した全ノード ID を返すこと");
    assert_eq!(
        applied.doc.order,
        vec![inv_id, applied.created[0], applied.created[1], flip_id]
    );
    // 出力形式はレシピの webp ではなく現在の png を維持（KeepBase）
    let head_g = head_graph(&env.env(), s).unwrap();
    assert_eq!(
        head_g.outputs[0].format,
        FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        }
    );

    // 1 回の Undo で挿入した 2 ノードがまとめて戻る
    let undone = env.step(s, vec![Step::Undo]);
    assert_eq!(undone.doc.order, vec![inv_id, flip_id]);

    // C7：結び付け付きレシピを at = 1（invert は SpaceMap::Identity）へ途中挿入 → prefix.next_id で ID 衝突せず成功
    let bound_ok = env.step(
        s,
        vec![Step::ApplyPreset {
            recipe_id: bound_id,
            at: 1,
        }],
    );
    assert!(bound_ok.rejected.is_none(), "{:?}", bound_ok.rejected);
    assert_eq!(bound_ok.created.len(), 1);
    let pv_inserted = bound_ok
        .doc
        .nodes
        .iter()
        .find(|n| n.id == bound_ok.created[0])
        .unwrap();
    assert_eq!(pv_inserted.params, json!({ "pivot": { "x": 12, "y": 20 } }));

    // C7：flip（SpaceMap::Affine で座標変化）の後ろ at = 3 へピボット結び付け付きレシピを挿入 → Moved 相当で拒否
    let bound_moved = env.step(
        s,
        vec![Step::ApplyPreset {
            recipe_id: bound_id,
            at: 3,
        }],
    );
    assert!(
        bound_moved.rejected.is_some(),
        "座標変化後の設定結び付けは拒否されること"
    );

    // 音声レシピの適用は拒否
    let bad_media = env.step(
        s,
        vec![Step::ApplyPreset {
            recipe_id: aud_id,
            at: 0,
        }],
    );
    assert!(bad_media.rejected.is_some());
    close(&env.engine, s);

    // C7：レシピ見本モード（open_recipe）では Step::ApplyPreset を拒否する
    let sample_opened = open_recipe(
        &env.env(),
        &OpenRequest {
            item_id: id,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
        preset_id,
    )
    .unwrap();
    let sample_rej = env.step(
        &sample_opened.session,
        vec![Step::ApplyPreset {
            recipe_id: preset_id,
            at: 0,
        }],
    );
    assert!(
        sample_rej.rejected.is_some(),
        "レシピ見本モードでは ApplyPreset を拒否すること"
    );
    close(&env.engine, &sample_opened.session);

    // M32a tri-review #11：apply_preset は schema: 2（ml_inputs / pre_steps 付き）レシピを明示エラーで拒否する
    let v2_ml = starter_recipes::import_starter(
        env.lib.db(),
        &env.engine.runtime().unwrap().clone(),
        "subject-cutout-trim-png",
    )
    .unwrap();
    let opened_v2 = env.open(id);
    let v2_rej = env.step(
        &opened_v2.session,
        vec![Step::ApplyPreset {
            recipe_id: v2_ml.id,
            at: 0,
        }],
    );
    assert!(
        v2_rej.rejected.is_some(),
        "ML 入力付き v2 レシピはプリセット適用を拒否すること"
    );
    close(&env.engine, &opened_v2.session);
}

/// M19 段 7 修正（Major 2）：`detect_horizon` の極小画像（`7×7`）・細長バナー（`4000×12`）・`trim_alpha` 後 `< 8px` は
/// Swift を呼ばず `Ok(None)`、有効細長（`2048×12`）はレベル 0 維持、レベル 0 フォールバック大画像（`2500×2500 Indexed8`）は
/// フルサイズ一時確保なしに `2048×2048` へ中立灰合成付きボックス縮小して検出へ渡す。
#[test]
fn m19_stage7_detect_horizon_tiny_narrow_and_large_indexed8() {
    use kura_engine::value::{Image, ImageMeta, Palette, Raster};

    use kura_core::edit::{HorizonDetector, HorizonSuggestion};

    struct HorizonCall {
        w: u32,
        h: u32,
        first: [u8; 4],
        last: [u8; 4],
    }
    struct SpyDetector {
        calls: Mutex<Vec<HorizonCall>>,
    }
    impl HorizonDetector for SpyDetector {
        fn detect_horizon(
            &self,
            rgba: &[u8],
            width: u32,
            height: u32,
        ) -> std::result::Result<Option<HorizonSuggestion>, String> {
            assert_eq!(rgba.len(), (width as usize) * (height as usize) * 4);
            let first = [rgba[0], rgba[1], rgba[2], rgba[3]];
            let last_off = rgba.len() - 4;
            let last = [
                rgba[last_off],
                rgba[last_off + 1],
                rgba[last_off + 2],
                rgba[last_off + 3],
            ];
            self.calls.lock().unwrap().push(HorizonCall {
                w: width,
                h: height,
                first,
                last,
            });
            Ok(Some(HorizonSuggestion {
                angle_deg: -1.5,
                confidence: 0.9,
            }))
        }
    }
    struct SpyFactory(Arc<SpyDetector>);
    impl EngineFactory for SpyFactory {
        fn runtime_config(&self) -> RuntimeConfig {
            FakeEngineFactory::default().runtime_config()
        }
        fn codecs(&self, work_dir: &Path) -> CodecSet {
            FakeEngineFactory::default().codecs(work_dir)
        }
        fn horizon_detector(&self) -> Option<Arc<dyn HorizonDetector>> {
            Some(self.0.clone())
        }
    }

    let spy = Arc::new(SpyDetector {
        calls: Mutex::new(Vec::new()),
    });
    let env = Env::with(Arc::new(SpyFactory(spy.clone())));

    let run_on = |val: &Value, w: u32, h: u32, add_trim: bool| -> Option<HorizonSuggestion> {
        let id = add_item(&env.lib, &png_of(val), i64::from(w), i64::from(h));
        let opened = env.open(id);
        let mut steps = Vec::new();
        if add_trim {
            steps.push(Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "image.trim_alpha".into(),
                    v: 1,
                    params: json!({ "threshold": 0, "mode": "union" }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            });
        }
        steps.push(Step::Commit {
            edit: Edit::AddNode {
                at: usize::from(add_trim),
                op: "image.rotate".into(),
                v: 1,
                params: json!({ "angle": 0.0, "canvas": "crop", "filter": "bilinear" }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        });
        let added = env.step(&opened.session, steps);
        assert!(added.rejected.is_none(), "{:?}", added.rejected);
        let rot_id = *added.created.last().unwrap();
        let res = detect_horizon(&env.env(), &opened.session, rot_id, 0).unwrap();
        close(&env.engine, &opened.session);
        res
    };

    // 1. 極小 7×7：Swift を呼ばず Ok(None)
    let tiny = Value::Image(Arc::new(Image {
        px: Raster::filled(7, 7, PixelFormat::Rgba8, None, &[80, 90, 100, 255]).unwrap(),
        meta: ImageMeta::default(),
    }));
    assert_eq!(run_on(&tiny, 7, 7, false), None);
    assert!(spy.calls.lock().unwrap().is_empty());

    // 2. 極端な細長バナー 4000×12（2048 縮小で短辺 6 < 8）：Swift を呼ばず Ok(None)
    let banner = Value::Image(Arc::new(Image {
        px: Raster::filled(4000, 12, PixelFormat::Rgb8, None, &[80, 90, 100]).unwrap(),
        meta: ImageMeta::default(),
    }));
    assert_eq!(run_on(&banner, 4000, 12, false), None);
    assert!(spy.calls.lock().unwrap().is_empty());

    // 3. trim_alpha 後に 4×4 へ縮む Dim::AtMost 画像：Swift を呼ばず Ok(None)
    let mut sparse = vec![0u8; 32 * 32 * 4];
    for y in 14..18 {
        for x in 14..18 {
            let o = (y * 32 + x) * 4;
            sparse[o..o + 4].copy_from_slice(&[200, 100, 50, 255]);
        }
    }
    let trim_tiny = Value::Image(Arc::new(Image {
        px: Raster::from_rows(32, 32, PixelFormat::Rgba8, None, &sparse).unwrap(),
        meta: ImageMeta::default(),
    }));
    assert_eq!(run_on(&trim_tiny, 32, 32, true), None);
    assert!(spy.calls.lock().unwrap().is_empty());

    // 4. 有効な細長画像 2048×12：短辺 >= 8 を保つためレベル 0 のまま 2048×12 で呼ばれる
    let narrow_ok = Value::Image(Arc::new(Image {
        px: Raster::filled(2048, 12, PixelFormat::Rgb8, None, &[30, 60, 90]).unwrap(),
        meta: ImageMeta::default(),
    }));
    assert!(run_on(&narrow_ok, 2048, 12, false).is_some());
    {
        let calls = spy.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!((calls[0].w, calls[0].h), (2048, 12));
    }

    // 5. レベル 0 フォールバック大画像（2500×2500 Indexed8）：2048×2048 へ中立灰合成付きボックス縮小される
    let pal = Palette {
        colors: vec![[255, 0, 255, 0], [40, 80, 120, 255]],
    };
    let mut idx_rows = vec![0u8; 2500 * 2500];
    for y in 0..2500usize {
        for x in 1250..2500usize {
            idx_rows[y * 2500 + x] = 1;
        }
    }
    let big_idx = Value::Image(Arc::new(Image {
        px: Raster::from_rows(2500, 2500, PixelFormat::Indexed8, Some(pal), &idx_rows).unwrap(),
        meta: ImageMeta::default(),
    }));
    assert!(run_on(&big_idx, 2500, 2500, false).is_some());
    {
        let calls = spy.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!((calls[1].w, calls[1].h), (2048, 2048));
        assert_eq!(
            calls[1].first,
            [128, 128, 128, 255],
            "左上の透明画素が中立灰へ合成されていること"
        );
        assert_eq!(calls[1].last, [40, 80, 120, 255]);
    }
}

/// M19 段 7 修正（Major 3）：`WB → flip(horizontal) → rotate(15°, crop)` 端クランプの連鎖成功と、
/// `WB → crop` の出力外座標拒否（クロップ前の隠れた画素へ抜けないこと）。
#[test]
fn m19_stage7_wb_pick_flip_rotate_crop_edge_and_out_of_bounds() {
    use kura_engine::value::{Image, ImageMeta, Raster};

    // (10..22, 10..22) に暖色 (210, 180, 140)、外周に別色 (140, 180, 210) を置いた 32×32 画像
    let mut raw = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32u32 {
        for x in 0..32u32 {
            let px = if (10..22).contains(&x) && (10..22).contains(&y) {
                [210u8, 180, 140, 255]
            } else {
                [140u8, 180, 210, 255]
            };
            raw.extend_from_slice(&px);
        }
    }
    let val = Value::Image(Arc::new(Image {
        px: Raster::from_rows(32, 32, PixelFormat::Rgba8, None, &raw).unwrap(),
        meta: ImageMeta::default(),
    }));
    let env = Env::new();
    let id = add_item(&env.lib, &png_of(&val), 32, 32);

    // 1. WB → flip(horizontal) → rotate(15°, crop, size=32×32)：四隅すべてが sx=0.5 端クランプ連鎖で有効に取得できる
    let op1 = env.open(id);
    let s1 = &op1.session;
    let add1 = env.step(
        s1,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "adjust.white_balance".into(),
                    v: 1,
                    params: json!({}),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 1,
                    op: "image.flip".into(),
                    v: 1,
                    params: json!({ "axis": "horizontal" }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 2,
                    op: "image.rotate".into(),
                    v: 1,
                    params: json!({
                        "angle": 15.0,
                        "canvas": "crop",
                        "filter": "bilinear",
                        "size": { "w": 32, "h": 32 }
                    }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
        ],
    );
    assert!(add1.rejected.is_none(), "{:?}", add1.rejected);
    let wb1 = add1.created[0];
    for (cx, cy) in [(0, 0), (31, 0), (0, 31), (31, 31)] {
        let res = env.step(
            s1,
            vec![Step::WhiteBalancePick {
                node: wb1,
                frame: 0,
                x: cx,
                y: cy,
                in_node_space: false,
            }],
        );
        assert!(
            res.rejected.is_none(),
            "WB → flip_h → rotate(15°, crop) corner ({cx},{cy}) failed: {:?}",
            res.rejected
        );
    }
    close(&env.engine, s1);

    // 2. WB → crop(10, 10, 12, 12)：出力外 (-5,-5) / (12,5) はクロップ前画素へ抜けず拒否、出力内 (0,0) は成功
    let op2 = env.open(id);
    let s2 = &op2.session;
    let add2 = env.step(
        s2,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "adjust.white_balance".into(),
                    v: 1,
                    params: json!({}),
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
                    params: json!({ "rect": { "x": 10, "y": 10, "w": 12, "h": 12 } }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
        ],
    );
    assert!(add2.rejected.is_none(), "{:?}", add2.rejected);
    let wb2 = add2.created[0];
    for (bx, by) in [(-5, -5), (-1, 5), (12, 5), (5, 12)] {
        let rej = env.step(
            s2,
            vec![Step::WhiteBalancePick {
                node: wb2,
                frame: 0,
                x: bx,
                y: by,
                in_node_space: false,
            }],
        );
        assert!(
            rej.rejected.is_some(),
            "crop 出力外座標 ({bx},{by}) は拒否されること"
        );
    }
    let ok = env.step(
        s2,
        vec![Step::WhiteBalancePick {
            node: wb2,
            frame: 0,
            x: 0,
            y: 0,
            in_node_space: false,
        }],
    );
    assert!(ok.rejected.is_none(), "{:?}", ok.rejected);
    let px0 = sample(&env.env(), s2, 0, 0, 0).unwrap().unwrap();
    assert!(
        px0.rgba[0].max(px0.rgba[1]).max(px0.rgba[2])
            - px0.rgba[0].min(px0.rgba[1]).min(px0.rgba[2])
            <= 1
    );
    close(&env.engine, s2);
}

/// M19 段 7 修正（Major 4・Minor 3）：異方性リサイズ時の比較ミップレベルが拡大側の軸（`.max()`）で選ばれること、
/// 同じ `(key, level)` を再表示しても `ChangedTiles::All` が返りフロントキャッシュ破棄後も全タイル取得できること。
#[test]
fn m19_stage7_compare_view_anisotropic_mip_and_reentry_changed() {
    use kura_engine::value::{Image, ImageMeta, Raster};

    let val = Value::Image(Arc::new(Image {
        px: Raster::filled(512, 512, PixelFormat::Rgb8, None, &[120, 150, 180]).unwrap(),
        meta: ImageMeta::default(),
    }));
    let env = Env::new();
    let id = add_item(&env.lib, &png_of(&val), 512, 512);
    let opened = env.open(id);
    let s = &opened.session;

    // 512×512 → 1024×256（scale_x = 2.0, scale_y = 0.5）
    let resized = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "image.resize".into(),
                v: 1,
                params: json!({
                    "width": { "px": 1024 },
                    "height": { "px": 256 },
                    "filter": "bilinear"
                }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    assert!(resized.rejected.is_none(), "{:?}", resized.rejected);

    // vp.scale = 0.6：拡大側 X は 0.6 * 2.0 = 1.2 → レベル 0（旧 .min() だと 0.6 * 0.5 = 0.3 → レベル 1 でぼやけていた）
    let vp = ImageViewport {
        frame: 0,
        rect: None,
        scale: 0.6,
        interacting: false,
        focus: None,
    };
    let CompareViewOutcome::Shown(first) =
        compare_view(&env.env(), s, &vp, ImageCompare::Original).unwrap()
    else {
        panic!("first compare_view should succeed");
    };
    assert_eq!(first.level, 0, "拡大側軸の倍率でレベル 0 が選ばれること");
    assert_eq!(first.changed, ChangedTiles::All);
    let m = first.mapping.unwrap();
    assert!((m.scale_x - 2.0).abs() < 1e-6 && (m.scale_y - 0.5).abs() < 1e-6);

    // Minor 3：同一 (key, level)・同一ビューポートで再表示しても ChangedTiles::All が返り、タイル配信も 200 OK
    let CompareViewOutcome::Shown(second) =
        compare_view(&env.env(), s, &vp, ImageCompare::Original).unwrap()
    else {
        panic!("second compare_view should succeed");
    };
    assert_eq!(second.key, first.key);
    assert_eq!(second.level, first.level);
    assert_eq!(
        second.changed,
        ChangedTiles::All,
        "再比較時も ChangedTiles::All を返しフロントの破棄済みキャッシュで空白にならないこと"
    );
    assert!(
        tile::serve_compare(
            &env.engine,
            &CompareTileRequest {
                session: s,
                key: &second.key,
                level: second.level,
                frame: 0,
                tx: 0,
                ty: 0,
                format: TileFormat::Rgba,
            },
        )
        .is_ok()
    );
    close(&env.engine, s);
}

/// M19 段 7 修正（Minor 1）：`Expand::PerElement` を持つ文書へ結び付け付きプリセットを適用しても
/// `prefix` 側が `One / quantize: None` へ正規化されて成功し、文書の `PerElement` が保持されること。
#[test]
fn m19_stage7_apply_preset_with_bindings_preserves_per_element_expand() {
    use kura_engine::doc::Expand;
    use kura_engine::recipe::{Binding, Recipe, RecipeKind, SettingKey, Source as BindSource};

    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(64, 64, 9), 64, 64);
    env.lib
        .db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO asset_settings (item_id, pivot_x, pivot_y, updated_at) VALUES (?1, 8.0, 16.0, 1)",
                params![id],
            )?;
            Ok(())
        })
        .unwrap();

    let mut bound_g = Graph::new_single();
    let pv_node = bound_g
        .push_linear(
            "meta.set_pivot",
            1,
            json!({ "pivot": { "x": 0, "y": 0 } }),
            1,
        )
        .unwrap();
    let bound_recipe = Recipe {
        name: "ピボット適用".into(),
        description: String::new(),
        kind: RecipeKind::Each,
        graph: bound_g,
        bindings: vec![Binding {
            node: pv_node,
            param: "pivot".into(),
            part: None,
            from: BindSource::Setting {
                key: SettingKey::Pivot,
            },
        }],
        ml_inputs: Vec::new(),
        pre_steps: Vec::new(),
    };
    let bound_id = env
        .lib
        .db()
        .write(move |tx| recipes::insert(tx, &bound_recipe, 1))
        .unwrap();

    let opened = env.open(id);
    let s = &opened.session;
    let per = Expand::PerElement {
        name: "{stem}_{index:03}".into(),
    };
    let setup = env.step(
        s,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "adjust.exposure".into(),
                    v: 1,
                    params: json!({ "ev": 0.1 }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::AddNode {
                    at: 1,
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
            },
            Step::Commit {
                edit: Edit::SetOutput {
                    output: OutputId(0),
                    format: FormatChoice::Keep,
                    quantize: None,
                    expand: per.clone(),
                },
                mode: CommitMode::Step,
            },
        ],
    );
    assert!(setup.rejected.is_none(), "{:?}", setup.rejected);

    // at = 1（exposure の後ろ・split_grid の前）へ結び付け付きプリセットを挿入しても PerElement が保たれる
    let applied = env.step(
        s,
        vec![Step::ApplyPreset {
            recipe_id: bound_id,
            at: 1,
        }],
    );
    assert!(applied.rejected.is_none(), "{:?}", applied.rejected);
    let head = head_graph(&env.env(), s).unwrap();
    assert_eq!(head.outputs[0].expand, per);
    close(&env.engine, s);
}

/// M20 段 3：複数 `Downscale` 継ぎ目を持つ分岐 DAG で、`SeamLastGuard` が
/// `edit_histogram`（別のレベルの 2 継ぎ目）および `compare_view`（`unpin_after` を伴う 1 継ぎ目）の両方で
/// メインキャンバスの全継ぎ目の `cache.last` を壊さず（かつ元々 `None` の継ぎ目も掃除して）保つこと。
#[test]
fn m20_stage3_multi_seam_guard_protects_all_seams_across_histogram_and_compare() {
    use kura_engine::doc::{Node, NodeId, PortRef};
    use kura_engine::render::preview::SEAM_NODE;
    use kura_engine::testgen::InputGen;

    let env = Env::new();
    let photo_val = (InputGen::Photo {
        w: 1600,
        h: 1200,
        seed: 203,
    })
    .generate()
    .unwrap();
    let png = png_of(&photo_val);
    let id = add_item(&env.lib, &png, 1600, 1200);
    let opened = env.open(id);
    let s = &opened.session;

    // メインチェーン paint.actions（継ぎ目 0）＋ 上のブランチ image.blank -> paint.actions（継ぎ目 1）→ layer.blend → exposure
    let mut g = Graph::new_single();
    let spine_paint = NodeId(1);
    let blank = NodeId(2);
    let branch_paint = NodeId(3);
    let blend = NodeId(4);
    let exp = NodeId(5);
    g.next_id = 6;
    g.nodes = vec![
        Node {
            id: spine_paint,
            op: "paint.actions".into(),
            v: 1,
            params: json!({ "actions": [] }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        },
        Node {
            id: blank,
            op: "image.blank".into(),
            v: 1,
            params: json!({
                "width": 1600,
                "height": 1200,
                "format": "rgba8",
                "color": [0, 0, 0, 0]
            }),
            inputs: vec![],
            seed: 2,
            enabled: true,
            meta: None,
        },
        Node {
            id: branch_paint,
            op: "paint.actions".into(),
            v: 1,
            params: json!({ "actions": [] }),
            inputs: vec![PortRef::Node { id: blank }],
            seed: 3,
            enabled: true,
            meta: None,
        },
        Node {
            id: blend,
            op: "layer.blend".into(),
            v: 1,
            params: json!({ "mode": "normal", "opacity": 0.8, "offset": { "x": 0, "y": 0 } }),
            inputs: vec![
                PortRef::Node { id: spine_paint },
                PortRef::Node { id: branch_paint },
            ],
            seed: 4,
            enabled: true,
            meta: None,
        },
        Node {
            id: exp,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.2 }),
            inputs: vec![PortRef::Node { id: blend }],
            seed: 5,
            enabled: true,
            meta: None,
        },
    ];
    g.outputs[0].from = PortRef::Node { id: exp };

    let step = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::Replace { graph: g },
            mode: CommitMode::Step,
        }],
    );
    assert!(step.rejected.is_none(), "{:?}", step.rejected);

    // メインキャンバスを scale=0.25（レベル 2）で描き、2 つの継ぎ目の cache.last をレベル 2 で埋める
    let vp_l2 = ImageViewport {
        frame: 0,
        rect: None,
        scale: 0.25,
        interacting: false,
        focus: None,
    };
    let rendered = view(&env.env(), s, &Viewport::Image(vp_l2)).unwrap();
    let info = shown(&rendered.view);
    assert_eq!(info.level, 2);

    let seam0 = SEAM_NODE;
    let seam1 = NodeId(SEAM_NODE.0 - 1);
    let ed = super::editor_for(&env.engine, s).unwrap();
    {
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        assert_eq!(st.cache.last(seam0).map(|l| l.level), Some(2));
        assert_eq!(st.cache.last(seam1).map(|l| l.level), Some(2));
    }

    // 1. ヒストグラム（長辺 ≥ 512 px → レベル 1 で 2 継ぎ目を描画）：両方の継ぎ目がレベル 2 のまま保たれる
    let hist = histogram(&env.env(), s, 0).unwrap();
    assert!(hist.is_some());
    {
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        assert_eq!(
            st.cache.last(seam0).map(|l| l.level),
            Some(2),
            "histogram 後も seam0 のレベル 2 を保つ"
        );
        assert_eq!(
            st.cache.last(seam1).map(|l| l.level),
            Some(2),
            "histogram 後も seam1 のレベル 2 を保つ"
        );
    }

    // 2. Original 比較（1 継ぎ目のみ・render_view が unpin_after を呼ぶ）：seam1 が消されず両方残る！
    let vp_cmp = ImageViewport {
        frame: 0,
        rect: None,
        scale: 0.5,
        interacting: false,
        focus: None,
    };
    let CompareViewOutcome::Shown(cmp) =
        compare_view(&env.env(), s, &vp_cmp, ImageCompare::Original).unwrap()
    else {
        panic!("compare original should succeed");
    };
    assert_eq!(cmp.level, 1);
    {
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        assert_eq!(
            st.cache.last(seam0).map(|l| l.level),
            Some(2),
            "compare_view 後も seam0 を保つ"
        );
        assert_eq!(
            st.cache.last(seam1).map(|l| l.level),
            Some(2),
            "compare_view の unpin_after でも seam1 が消されないこと"
        );
    }

    // 3. もともと両方の継ぎ目が None の状態で histogram を呼んでも、Drop ガードで両方 None のまま掃除される
    {
        let mut g = ed.lock_state();
        let st = g.as_mut().unwrap();
        let _ = st.cache.take_last(seam0);
        let _ = st.cache.take_last(seam1);
        st.histograms.clear();
    }
    let hist2 = histogram(&env.env(), s, 0).unwrap();
    assert!(hist2.is_some());
    {
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        assert!(st.cache.last(seam0).is_none());
        assert!(st.cache.last(seam1).is_none());
    }

    close(&env.engine, s);
}

/// M20 段 3：複数入力（`Primary`＋`Fixed`）を持つ分岐 DAG で、`compile_port_plan` が到達可能な
/// 入力スロットのみへ絞り（主入力は種共有のため常に残す）、`histogram_target`・`compare_view` が
/// 入力数の食い違いなしに部分計画をレベルの計画にし、描画できること。
#[test]
fn m20_stage3_compile_port_plan_projects_reachable_inputs_for_multi_input_dag() {
    use kura_engine::doc::{DecodeOptions, InputRole, InputSlot, Node, NodeId, PortRef};
    use kura_engine::render::cache::FingerprintedInput;
    use kura_engine::testgen::InputGen;

    let env = Env::new();
    let photo_val = (InputGen::Photo {
        w: 1200,
        h: 800,
        seed: 204,
    })
    .generate()
    .unwrap();
    let sticker_val = (InputGen::Noise {
        w: 128,
        h: 96,
        fmt: PixelFormat::Rgba8,
        seed: 205,
    })
    .generate()
    .unwrap();
    let png = png_of(&photo_val);
    let id = add_item(&env.lib, &png, 1200, 800);
    let opened = env.open(id);
    let s = &opened.session;

    let in1 = InputId(1);
    let sticker_digest = Digest([0x55; 32]);
    let ed = super::editor_for(&env.engine, s).unwrap();
    {
        let mut g = ed.lock_state();
        let st = g.as_mut().unwrap();
        st.shapes.insert(in1, sticker_val.shape());
        st.inputs.insert(
            in1,
            FingerprintedInput::new(sticker_val.clone(), sticker_digest).unwrap(),
        );
    }

    let mut graph = Graph::new_single();
    graph.inputs.push(InputSlot {
        id: in1,
        role: InputRole::Fixed {
            hash: sticker_digest,
        },
        decode: DecodeOptions::default(),
    });
    let exp = NodeId(1);
    let blend = NodeId(2);
    let levels = NodeId(3);
    graph.next_id = 4;
    graph.nodes = vec![
        Node {
            id: exp,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.2 }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        },
        Node {
            id: blend,
            op: "layer.blend".into(),
            v: 1,
            params: json!({ "mode": "normal", "opacity": 0.75, "offset": { "x": 40, "y": 20 } }),
            inputs: vec![PortRef::Node { id: exp }, PortRef::Input { id: in1 }],
            seed: 2,
            enabled: true,
            meta: None,
        },
        Node {
            id: levels,
            op: "adjust.levels".into(),
            v: 1,
            params: json!({}),
            inputs: vec![PortRef::Node { id: blend }],
            seed: 3,
            enabled: true,
            meta: None,
        },
    ];
    graph.outputs[0].from = PortRef::Node { id: levels };

    let replaced = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::Replace { graph },
            mode: CommitMode::Step,
        }],
    );
    assert!(replaced.rejected.is_none(), "{:?}", replaced.rejected);

    // 1. compile_port_plan が到達可能な入力だけへ絞ることを直接検証
    {
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        let before_blend =
            histogram::compile_port_plan(&ed, st, st.session.current(), PortRef::Node { id: exp })
                .unwrap();
        assert_eq!(
            before_blend.input_ids(),
            vec![InputId(0)],
            "exp まででは未到達の固定素材 Input(1) を含めない"
        );
        let before_levels = histogram::compile_port_plan(
            &ed,
            st,
            st.session.current(),
            PortRef::Node { id: blend },
        )
        .unwrap();
        assert_eq!(
            before_levels.input_ids(),
            vec![InputId(0), in1],
            "blend 以降では到達可能な Input(0) と Input(1) の両方を含む"
        );
    }

    // 2. blend の前（入力 1 つ）と levels の前（入力 2 つ）の両方で histogram_target と compare_view が通る
    let h_before_blend =
        histogram_target(&env.env(), s, 0, HistogramTarget::NodeInput(blend)).unwrap();
    assert!(h_before_blend.is_some());
    let h_before_levels =
        histogram_target(&env.env(), s, 0, HistogramTarget::NodeInput(levels)).unwrap();
    assert!(h_before_levels.is_some());

    let vp = ImageViewport {
        frame: 0,
        rect: None,
        scale: 0.5,
        interacting: false,
        focus: None,
    };
    let CompareViewOutcome::Shown(cmp_blend) =
        compare_view(&env.env(), s, &vp, ImageCompare::NodeInput(blend)).unwrap()
    else {
        panic!("NodeInput(blend) should succeed");
    };
    assert_eq!(cmp_blend.level, 1);
    let CompareViewOutcome::Shown(cmp_levels) =
        compare_view(&env.env(), s, &vp, ImageCompare::NodeInput(levels)).unwrap()
    else {
        panic!("NodeInput(levels) should succeed");
    };
    assert_eq!(cmp_levels.level, 1);

    close(&env.engine, s);
}

/// M21 段 3：`Step::ApplyPreset` がマスク付き調整ダイヤモンドを含む分岐文書に対して
/// メインチェーン単位の途中位置（`at = 1`・`at = 2`）へ DAG プリセット・結び付け付きプリセットを正しく挿入でき、
/// `KeepBase` 出力形式保持・全 `entry_ports` 張り替え・1 回の Undo・座標変化後 `Moved` 拒否・範囲外拒否を満たすこと。
#[test]
fn m21_stage3_apply_preset_mid_insert_into_masked_document() {
    use kura_engine::doc::{InputId, Node, NodeId, PortRef};
    use kura_engine::recipe::{Binding, Recipe, RecipeKind, SettingKey, Source as BindSource};
    use kura_engine::session::{SubgraphNode, SubgraphPort, SubgraphSplice};

    let env = Env::new();
    let id = add_item(&env.lib, &sprite_png(64, 64, 19), 64, 64);
    env.lib
        .db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO asset_settings (item_id, pivot_x, pivot_y, updated_at) VALUES (?1, 14.0, 22.0, 1)",
                params![id],
            )?;
            Ok(())
        })
        .unwrap();

    // 1. マスク付き調整 DAG プリセット（出力 To("webp")）
    let mut dag_preset_g = Graph::new_single();
    dag_preset_g.nodes = vec![
        Node {
            id: NodeId(1),
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(2),
            op: "mask.color_range".into(),
            v: 1,
            params: json!({ "color": [128, 128, 128], "tolerance": 80, "softness": 10 }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 2,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(3),
            op: "layer.blend".into(),
            v: 1,
            params: json!({ "mode": "normal", "opacity": 0.7 }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(1) },
                PortRef::Node { id: NodeId(2) },
            ],
            seed: 3,
            enabled: true,
            meta: None,
        },
    ];
    dag_preset_g.outputs[0].from = PortRef::Node { id: NodeId(3) };
    dag_preset_g.outputs[0].format = FormatChoice::To {
        format: "webp".into(),
        options: json!({}),
    };
    dag_preset_g.next_id = 4;
    let dag_preset = Recipe {
        name: "マスク露出".into(),
        description: String::new(),
        kind: RecipeKind::Each,
        graph: dag_preset_g,
        bindings: Vec::new(),
        ml_inputs: Vec::new(),
        pre_steps: Vec::new(),
    };
    let dag_preset_id = env
        .lib
        .db()
        .write(move |tx| recipes::insert(tx, &dag_preset, 1))
        .unwrap();

    // 2. ピボット結び付け付きプリセット
    let mut bound_g = Graph::new_single();
    let pv_node = bound_g
        .push_linear(
            "meta.set_pivot",
            1,
            json!({ "pivot": { "x": 0, "y": 0 } }),
            1,
        )
        .unwrap();
    let bound_recipe = Recipe {
        name: "ピボット適用".into(),
        description: String::new(),
        kind: RecipeKind::Each,
        graph: bound_g,
        bindings: vec![Binding {
            node: pv_node,
            param: "pivot".into(),
            part: None,
            from: BindSource::Setting {
                key: SettingKey::Pivot,
            },
        }],
        ml_inputs: Vec::new(),
        pre_steps: Vec::new(),
    };
    let bound_id = env
        .lib
        .db()
        .write(move |tx| recipes::insert(tx, &bound_recipe, 2))
        .unwrap();

    // エディタを開いてメインチェーン [exp, D1(blend: tone, shape), flip] + 出力形式 To("png") を構築
    let opened = env.open(id);
    let s = &opened.session;
    let s1 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.15 }),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
    );
    let exp = s1.created[0];
    let s2 = env.step(
        s,
        vec![Step::Commit {
            edit: Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "adjust.tone".into(),
                        v: 1,
                        params: json!({ "contrast": 20.0 }),
                        inputs: vec![SubgraphPort::Node { id: exp }],
                        seed: None,
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.shape".into(),
                        v: 1,
                        params: json!({
                            "kind": "rect",
                            "rect": { "x": 1024, "y": 1024, "w": 8192, "h": 8192 },
                            "antialias": true,
                            "format": "gray8"
                        }),
                        inputs: vec![SubgraphPort::Node { id: exp }],
                        seed: None,
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({ "mode": "normal", "opacity": 0.8 }),
                        inputs: vec![
                            SubgraphPort::Node { id: exp },
                            SubgraphPort::New { index: 0 },
                            SubgraphPort::New { index: 1 },
                        ],
                        seed: None,
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 2,
                }),
            },
            mode: CommitMode::Step,
        }],
    );
    let d1_blend = s2.created[0];
    let d1_tone = NodeId(d1_blend.0 - 2);
    let d1_shape = NodeId(d1_blend.0 - 1);
    let s3 = env.step(
        s,
        vec![
            Step::Commit {
                edit: Edit::AddNode {
                    at: 2,
                    op: "image.flip".into(),
                    v: 1,
                    params: json!({ "axis": "horizontal" }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            },
            Step::Commit {
                edit: Edit::SetOutput {
                    output: OutputId(0),
                    format: FormatChoice::To {
                        format: "png".into(),
                        options: json!({}),
                    },
                    quantize: None,
                    expand: kura_engine::doc::Expand::One,
                },
                mode: CommitMode::Step,
            },
        ],
    );
    let flip = s3.created[0];
    let before_graph = head_graph(&env.env(), s).unwrap();

    // A. メインチェーン添字 at = 1（exp と D1 の間）へ DAG プリセットを途中挿入
    let applied = env.step(
        s,
        vec![Step::ApplyPreset {
            recipe_id: dag_preset_id,
            at: 1,
        }],
    );
    assert!(applied.rejected.is_none(), "{:?}", applied.rejected);
    assert_eq!(applied.created.len(), 3);
    let preset_out = PortRef::Node {
        id: applied.created[2],
    };
    let after_dag = head_graph(&env.env(), s).unwrap();
    for nid in [d1_tone, d1_shape, d1_blend] {
        let n = after_dag.nodes.iter().find(|x| x.id == nid).unwrap();
        assert_eq!(
            n.inputs[0], preset_out,
            "D1 の入口ノード {nid:?} が挿入された DAG プリセット出力へ張り替わること"
        );
    }
    assert_eq!(
        after_dag.outputs[0].format,
        FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        },
        "KeepBase で出力形式 png を保つこと"
    );
    // 1 回の Undo で元へ
    let undone = env.step(s, vec![Step::Undo]);
    assert!(undone.rejected.is_none());
    assert_eq!(head_graph(&env.env(), s).unwrap(), before_graph);

    // B. メインチェーン添字 at = 2（D1 の直後・flip の前）へピボット結び付け付きプリセットを挿入：
    //    D1 は SpaceMap::Identity なので成功し、pivot = (14, 22) が書かれ、flip が新ノードを読む
    let bound_ok = env.step(
        s,
        vec![Step::ApplyPreset {
            recipe_id: bound_id,
            at: 2,
        }],
    );
    assert!(bound_ok.rejected.is_none(), "{:?}", bound_ok.rejected);
    assert_eq!(bound_ok.created.len(), 1);
    let pv_id = bound_ok.created[0];
    let after_bound = head_graph(&env.env(), s).unwrap();
    assert_eq!(
        after_bound
            .nodes
            .iter()
            .find(|n| n.id == pv_id)
            .unwrap()
            .params,
        json!({ "pivot": { "x": 14, "y": 22 } })
    );
    assert_eq!(
        after_bound
            .nodes
            .iter()
            .find(|n| n.id == flip)
            .unwrap()
            .inputs[0],
        PortRef::Node { id: pv_id }
    );

    // C. メインチェーン添字 at = 4（flip の後ろ）へピボット結び付け付きプリセット → SpaceMap::Affine 変化後なので拒否
    let bound_moved = env.step(
        s,
        vec![Step::ApplyPreset {
            recipe_id: bound_id,
            at: 4,
        }],
    );
    assert!(
        bound_moved.rejected.is_some(),
        "flip 後へのピボット結び付けは拒否されること"
    );

    // D. メインチェーン長（4）を超える at = 5 は範囲外拒否
    let oob = env.step(
        s,
        vec![Step::ApplyPreset {
            recipe_id: dag_preset_id,
            at: 5,
        }],
    );
    assert!(oob.rejected.is_some());

    close(&env.engine, s);
}
