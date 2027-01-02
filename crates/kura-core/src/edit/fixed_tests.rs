//! 固定の素材（`InputRole::Fixed`）の永続化・GC・保存・バージョンの復元・アンカー・退役移行・エディタ固定素材プールの受け入れテスト
//! （M20 段 7。docs/editing.md §20.7〜§20.8 の S25〜S29）。
//! どのテストも終わりに `assert_consistent`（整合性 `missing == orphan == unreferenced == 0`・予告 0・staging 空・
//! バージョンの不変条件 0・ジョブ停止）で締める。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use kura_engine::codec::recorded::RecordedInput;
use kura_engine::codec::{CodecSet, Decoder};
use kura_engine::doc::{
    DecodeOptions, FormatChoice, InputId, InputRole as DocRole, InputSlot, Node, NodeId, PortRef,
    WorkingColorSpace,
};
use kura_engine::imaging::color::{ColorSpace, standard_icc};
use kura_engine::recipe::{Recipe, RecipeKind};
use kura_engine::render::InputValue;
use kura_engine::session::{CommitMode, Edit, SubgraphNode, SubgraphPort, SubgraphSplice};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Image, PixelFormat};
use kura_engine::{Digest, Engine, Graph, NoMonitor, Value};
use kura_test_support::testing::{FakePlatformDecoder, RenamedDecoder};
use rusqlite::params;
use serde_json::json;

use super::editor::{
    self, CompareViewOutcome, EditorEnv, EditorError, HistogramTarget, ImageCompare, ImageViewport,
    OpenRequest, SaveMode, Step, ViewOutcome, Viewport,
};
use super::save::{Base, EditHandler, Fault, SaveAction, Stage};
use super::save_tests::{
    DAY, Env, Setup, WAIT, add_item, assert_conflict, assert_done, base_of, count, gc_version,
    hash_of, head, heic_codecs, heic_decoder, inputs_of, reopen_after_crash, result_of,
    versions_of,
};
use super::services::fake::FakeEngineFactory;
use super::versions::{self, FileState, InputRole};
use super::{anchors, drafts, gc};
use crate::CoreError;
use crate::import::{ImportInput, ImportOptions, ImportResult, start_import};
use crate::jobs::{JobHandler, JobKind, JobState};
use crate::library::{Library, ledger};

/// 任意サイズ・seed の PNG バイト列を作る。
fn png_sized(w: u32, h: u32, seed: u64) -> Vec<u8> {
    let value = InputGen::PixelSprite {
        w,
        h,
        fmt: PixelFormat::Rgba8,
        seed,
    }
    .generate()
    .unwrap();
    CodecSet::pinned()
        .encode_bytes(&value, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0
}

/// Display P3 ICC 付き PNG バイト列を作る（エディタ自動作業色空間引き上げテスト用）。
fn display_p3_png(w: u32, h: u32, seed: u64) -> Vec<u8> {
    let Value::Image(img) = InputGen::PixelSprite {
        w,
        h,
        fmt: PixelFormat::Rgba8,
        seed,
    }
    .generate()
    .unwrap() else {
        unreachable!()
    };
    let mut meta = img.meta.clone();
    meta.icc = Some(standard_icc(ColorSpace::DisplayP3).clone());
    let val = Value::Image(Arc::new(Image {
        px: img.px.clone(),
        meta,
    }));
    CodecSet::pinned()
        .encode_bytes(&val, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0
}

/// 1 枚以上の固定素材を `layer.blend` で重ねる文書を作る。
fn blend_doc(fixed: &[([u8; 32], f64, i32, i32)]) -> Graph {
    let mut g = Graph::new_single();
    let mut cur = PortRef::Input { id: InputId(0) };
    for (idx, &(hash, opacity, ox, oy)) in fixed.iter().enumerate() {
        let in_id = InputId((idx + 1) as u16);
        g.inputs.push(InputSlot {
            id: in_id,
            role: DocRole::Fixed { hash: Digest(hash) },
            decode: DecodeOptions::default(),
        });
        let nid = NodeId(g.next_id);
        g.next_id += 1;
        g.nodes.push(Node {
            id: nid,
            op: "layer.blend".into(),
            v: 1,
            inputs: vec![cur, PortRef::Input { id: in_id }],
            params: json!({
                "mode": "normal",
                "opacity": opacity,
                "offset": { "x": ox, "y": oy },
            }),
            enabled: true,
            seed: 0,
            meta: None,
        });
        cur = PortRef::Node { id: nid };
    }
    g.outputs[0].from = cur;
    g
}

/// エンジンで直接 PNG を描いた期待バイト列（複数入力）。
fn render_multi_png(inputs: &[(InputId, &[u8])], g: &Graph) -> Vec<u8> {
    let engine = Engine::new().unwrap();
    let codecs = CodecSet::pinned();
    let mut shapes = BTreeMap::new();
    let mut values = BTreeMap::new();
    for &(id, bytes) in inputs {
        let (v, _) = codecs
            .decode(
                &mut std::io::Cursor::new(bytes),
                "png",
                &DecodeOptions::default(),
                engine.limits(),
                &NoMonitor,
            )
            .unwrap();
        shapes.insert(id, v.shape());
        values.insert(
            id,
            InputValue {
                value: v,
                source: Digest(hash_of(bytes)),
            },
        );
    }
    let plan = engine.compile(g, &shapes).unwrap();
    let out = engine.render(&plan, &values, &NoMonitor).unwrap();
    codecs
        .encode_bytes(&out.outputs[0].value, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0
}

fn trash_and_empty(lib: &Library, ids: &[i64]) {
    let ids = ids.to_vec();
    lib.db()
        .write(move |tx| crate::items::trash(tx, &ids, 5).map(|_| ()))
        .unwrap();
    let emptied = lib.empty_trash().unwrap();
    assert_eq!(emptied.failed, 0);
}

fn read_item_bytes(lib: &Library, item_id: i64) -> Vec<u8> {
    let h = head(lib, item_id);
    std::fs::read(lib.layout().content_path(&h.hash, &h.ext)).unwrap()
}

fn blob_exists(lib: &Library, hash: &[u8; 32]) -> bool {
    let h = *hash;
    lib.db()
        .read(move |c| ledger::id_of(c, &h))
        .unwrap()
        .is_some()
}

fn blob_id_of(lib: &Library, hash: &[u8; 32]) -> i64 {
    let h = *hash;
    lib.db()
        .read(move |c| ledger::id_of(c, &h))
        .unwrap()
        .unwrap()
}

/// S25：固定素材（複数 `InputRole::Fixed`）を含む上書き・別名保存・バージョンの復元（元アイテムをゴミ箱から空にし、GC で
/// バージョンファイルを消した後の再構築）。`item_version_inputs` の `blob_id` 記録、バージョンの復元バイト一致、別名保存の既存一致
/// （`Tx1::Existing`）での `edit_job_blobs` 即時解放も検証する。
#[test]
fn s25_fixed_input_overwrite_save_as_and_revert_after_gc() {
    let env = Env::new();
    let (a, hash_a, bytes_a) = env.png(1);
    let bytes_b = png_sized(12, 10, 2);
    let (b, hash_b) = add_item(&env.lib, &bytes_b, "png", "スタンプB");
    let bytes_c = png_sized(8, 8, 3);
    let (c, hash_c) = add_item(&env.lib, &bytes_c, "png", "スタンプC");
    let blob_b = blob_id_of(&env.lib, &hash_b);
    let blob_c = blob_id_of(&env.lib, &hash_c);

    // バージョン 1：A の上に B・C を合成して上書き
    let g1 = blend_doc(&[(hash_b, 0.75, 4, 3), (hash_c, 0.5, 10, 6)]);
    let want_v1 = render_multi_png(
        &[
            (InputId(0), bytes_a.as_slice()),
            (InputId(1), bytes_b.as_slice()),
            (InputId(2), bytes_c.as_slice()),
        ],
        &g1,
    );
    assert_done(&env.overwrite(a, g1));
    assert_eq!(read_item_bytes(&env.lib, a), want_v1);
    assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_job_blobs"), 0);

    // item_version_inputs に Primary (blob_id=None) と Fixed 2 件 (blob_id=Some) が記録されている
    let v1 = versions_of(&env.lib, a)
        .into_iter()
        .find(|v| v.version == 1)
        .unwrap();
    let ins = inputs_of(&env.lib, v1.id);
    assert_eq!(ins.len(), 3);
    assert_eq!(
        (ins[0].input, ins[0].role, ins[0].blob_id),
        (0, InputRole::Primary, None)
    );
    assert_eq!(
        (
            ins[1].input,
            ins[1].role,
            ins[1].source_hash,
            ins[1].blob_id
        ),
        (1, InputRole::Fixed, hash_b, Some(blob_b))
    );
    assert_eq!(
        (
            ins[2].input,
            ins[2].role,
            ins[2].source_hash,
            ins[2].blob_id
        ),
        (2, InputRole::Fixed, hash_c, Some(blob_c))
    );

    // バージョン 2：別パラメータで上書き（バージョン 1 が waiting になる）
    let g2 = blend_doc(&[(hash_b, 0.3, 1, 1), (hash_c, 0.9, 6, 4)]);
    let want_v2 = render_multi_png(
        &[
            (InputId(0), bytes_a.as_slice()),
            (InputId(1), bytes_b.as_slice()),
            (InputId(2), bytes_c.as_slice()),
        ],
        &g2,
    );
    assert_done(&env.overwrite(a, g2.clone()));
    assert_eq!(read_item_bytes(&env.lib, a), want_v2);

    // 別名で保存：新アイテム D ができ、B・C を固定素材として持つ
    let g_save_as = blend_doc(&[(hash_b, 0.6, 2, 2)]);
    let want_d = render_multi_png(
        &[
            (InputId(0), bytes_a.as_slice()),
            (InputId(1), bytes_b.as_slice()),
        ],
        &g_save_as,
    );
    let rec_as = env.save_as(a, g_save_as, "合成コピー", "blend-copy");
    assert_done(&rec_as);
    let d = result_of(&rec_as)["itemId"].as_i64().unwrap();
    assert_ne!(d, a);
    assert_eq!(read_item_bytes(&env.lib, d), want_d);
    let d_v1 = versions_of(&env.lib, d)
        .into_iter()
        .find(|v| v.version == 1)
        .unwrap();
    let d_ins = inputs_of(&env.lib, d_v1.id);
    assert_eq!(d_ins.len(), 2);
    assert_eq!(d_ins[1].blob_id, Some(blob_b));

    // 元スタンプアイテム B・C をゴミ箱から完全削除しても、A・D のバージョンが参照するのでブロブとファイルは残る
    trash_and_empty(&env.lib, &[b, c]);
    assert!(blob_exists(&env.lib, &hash_b));
    assert!(blob_exists(&env.lib, &hash_c));
    assert!(env.lib.layout().content_path(&hash_b, "png").is_file());
    assert!(env.lib.layout().content_path(&hash_c, "png").is_file());
    super::save_tests::assert_consistent(&env.lib);

    // 8 日 GC でバージョン 1 の出力ファイルを照合・解放する（固定素材 B・C のファイルを使って照合に成功する！）
    gc_version(&env, a, 1);
    let v1_after_gc = versions_of(&env.lib, a)
        .into_iter()
        .find(|v| v.version == 1)
        .unwrap();
    assert_eq!(v1_after_gc.file_state, FileState::Released);
    assert!(v1_after_gc.file_blob_id.is_none());

    // バージョン 1 へ戻す：元アイテム B・C はもうないが、固定素材ブロブから完全再構築してバイト一致する
    let reverted = env.revert(a, 1);
    assert_done(&reverted);
    assert_eq!(result_of(&reverted)["revert"]["rebuilt"], json!(true));
    assert_eq!(read_item_bytes(&env.lib, a), want_v1);
    let v3 = versions_of(&env.lib, a)
        .into_iter()
        .find(|v| v.version == 3)
        .unwrap();
    assert_eq!(inputs_of(&env.lib, v3.id).len(), 3);
    assert_eq!(inputs_of(&env.lib, v3.id)[1].blob_id, Some(blob_b));
    assert_eq!(inputs_of(&env.lib, v3.id)[2].blob_id, Some(blob_c));

    // SaveAs が既存一致（Tx1::Existing）でバージョンを足さずに終わるとき：そのジョブの edit_job_blobs が掃除される
    // （opacity=0.0 で固定素材 E を足した文書 → 出力が A の元 hash_a と一致 → existing）
    let (e_item, hash_e, _) = env.png(99);
    let g_existing = blend_doc(&[(hash_e, 0.0, 0, 0)]);
    let rec_ex = env.save_as(a, g_existing, "既存と同じ", "same-as-orig");
    assert_done(&rec_ex);
    assert_eq!(result_of(&rec_ex)["outcome"], json!("existing"));
    assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_job_blobs"), 0);
    // E をゴミ箱から空にすれば参照ゼロで消える（edit_job_blobs に取り残しがない）
    trash_and_empty(&env.lib, &[e_item]);
    assert!(!blob_exists(&env.lib, &hash_e));
    let _ = hash_a;
    super::save_tests::assert_consistent(&env.lib);
}

/// S26：固定素材の保護と、最後の参照が消える全経路での即時・GC 解放（`unreferenced == 0` 厳守）：
/// (a) 参照側アイテムのゴミ箱空にし、(b1) 下書き破棄（`discard_in`）、(b2) 下書き更新で固定素材が外れる（`save_in`）、
/// (b3) 下書きのみ持つ参照側アイテムのゴミ箱空にし、(d) 失敗・中止保存ジョブの 7 日保護と 7 日後 GC 掃除、
/// (e) `gc::SHARED` が他アイテムの固定素材として使われている削除待ちバージョンのファイルを消さないこと。
#[test]
fn s26_fixed_asset_protection_and_exact_gc_across_all_drop_paths() {
    // (a) バージョン参照 → 参照側アイテムのゴミ箱空にしで解放
    {
        let env = Env::new();
        let (a, _, _) = env.png(10);
        let (b, hash_b, _) = env.png(11);
        assert_done(&env.overwrite(a, blend_doc(&[(hash_b, 0.5, 0, 0)])));
        trash_and_empty(&env.lib, &[b]);
        assert!(blob_exists(&env.lib, &hash_b));
        trash_and_empty(&env.lib, &[a]);
        assert!(!blob_exists(&env.lib, &hash_b));
        assert!(!env.lib.layout().content_path(&hash_b, "png").exists());
        assert_eq!(count(&env.lib, "SELECT count(*) FROM blobs"), 0);
        super::save_tests::assert_consistent(&env.lib);
    }

    // (b1)(b2) 下書き参照 → 下書き更新（片方外し）と下書き破棄で即時解放
    {
        let env = Env::new();
        let (a, _, _) = env.png(20);
        let (b, hash_b, _) = env.png(21);
        let (c, hash_c, _) = env.png(22);
        let base_a = base_of(&env.lib, a);
        drafts::save_in(
            &env.lib,
            a,
            &blend_doc(&[(hash_b, 0.5, 0, 0), (hash_c, 0.5, 1, 1)]),
            base_a,
            None,
        )
        .unwrap();
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_draft_blobs"), 2);
        // 元アイテム B・C をゴミ箱から空にしても下書きが保護する
        trash_and_empty(&env.lib, &[b, c]);
        assert!(blob_exists(&env.lib, &hash_b));
        assert!(blob_exists(&env.lib, &hash_c));
        super::save_tests::assert_consistent(&env.lib);
        // 下書き更新で B だけ外す → B は即時解放され、C は残る
        drafts::save_in(
            &env.lib,
            a,
            &blend_doc(&[(hash_c, 0.8, 0, 0)]),
            base_a,
            None,
        )
        .unwrap();
        assert!(!blob_exists(&env.lib, &hash_b));
        assert!(!env.lib.layout().content_path(&hash_b, "png").exists());
        assert!(blob_exists(&env.lib, &hash_c));
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_draft_blobs"), 1);
        super::save_tests::assert_consistent(&env.lib);
        // 下書き破棄 → C も即時解放される
        assert!(drafts::discard_in(&env.lib, a).unwrap());
        assert!(!blob_exists(&env.lib, &hash_c));
        assert!(!env.lib.layout().content_path(&hash_c, "png").exists());
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_draft_blobs"), 0);
        super::save_tests::assert_consistent(&env.lib);
    }

    // (b3) 下書きのみの参照 → 参照側アイテムごとゴミ箱を空にして解放
    {
        let env = Env::new();
        let (a, _, _) = env.png(30);
        let (b, hash_b, _) = env.png(31);
        drafts::save_in(
            &env.lib,
            a,
            &blend_doc(&[(hash_b, 0.5, 0, 0)]),
            base_of(&env.lib, a),
            None,
        )
        .unwrap();
        trash_and_empty(&env.lib, &[b]);
        assert!(blob_exists(&env.lib, &hash_b));
        trash_and_empty(&env.lib, &[a]);
        assert!(!blob_exists(&env.lib, &hash_b));
        assert_eq!(count(&env.lib, "SELECT count(*) FROM blobs"), 0);
        super::save_tests::assert_consistent(&env.lib);
    }

    // (d) 失敗・中止した保存ジョブ：7 日以内は edit_job_blobs が固定素材を保護し、7 日経過後の GC で解放される
    {
        let env = Env::new();
        let (a, _, _) = env.png(40);
        let (b, hash_b, _) = env.png(41);
        let (c, hash_c, _) = env.png(42);
        // 1. 意図的に古い土台で失敗（Conflict）する保存ジョブ
        let stale_base = Base {
            hash: [0xee; 32],
            version: 0,
        };
        let failed = env.save(
            a,
            stale_base,
            SaveAction::Overwrite {
                graph: blend_doc(&[(hash_b, 0.5, 0, 0)]),
            },
        );
        assert_conflict(&failed);
        // 2. もう 1 件のジョブ（中止状態を再現）
        let failed2 = env.save(
            a,
            stale_base,
            SaveAction::Overwrite {
                graph: blend_doc(&[(hash_c, 0.5, 0, 0)]),
            },
        );
        assert_conflict(&failed2);
        let j2 = failed2.id;
        env.lib
            .db()
            .write(move |tx| {
                tx.execute("UPDATE jobs SET state = 'canceled' WHERE id = ?1", [j2])?;
                Ok(())
            })
            .unwrap();
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_job_blobs"), 2);
        // 元アイテム B・C をゴミ箱から空にしても、失敗・中止ジョブの 7 日猶予中は保護される
        trash_and_empty(&env.lib, &[b, c]);
        assert!(blob_exists(&env.lib, &hash_b));
        assert!(blob_exists(&env.lib, &hash_c));
        // 6 日後の GC：まだ 7 日未満なので残す
        let now = crate::time::now_ms();
        let gc6 = env.gc_at(Some(now + 6 * DAY));
        assert_done(&gc6);
        assert!(blob_exists(&env.lib, &hash_b));
        assert!(blob_exists(&env.lib, &hash_c));
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_job_blobs"), 2);
        super::save_tests::assert_consistent(&env.lib);
        // 8 日後の GC：期限切れの edit_job_blobs が掃除され、B・C とも解放される
        let gc8 = env.gc_at(Some(now + 8 * DAY));
        assert_done(&gc8);
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_job_blobs"), 0);
        assert!(!blob_exists(&env.lib, &hash_b));
        assert!(!blob_exists(&env.lib, &hash_c));
        assert!(!env.lib.layout().content_path(&hash_b, "png").exists());
        assert!(!env.lib.layout().content_path(&hash_c, "png").exists());
        super::save_tests::assert_consistent(&env.lib);
    }

    // (e) gc::SHARED：他アイテムの固定素材として参照されている削除待ちバージョンは、GC で released になってもファイルが消えない
    {
        let env = Env::new();
        let (a, _, _) = env.png(50);
        let (x, _, _) = env.png(51);
        // A にバージョン 1 を作り、その出力ハッシュ H1 を取る
        assert_done(&env.overwrite(
            a,
            super::save_tests::doc(&[super::save_tests::flip("horizontal")], None),
        ));
        let h1 = head(&env.lib, a).hash;
        // X が H1 を固定素材として保存する
        assert_done(&env.overwrite(x, blend_doc(&[(h1, 0.5, 0, 0)])));
        // A にバージョン 2 を作ってバージョン 1 を waiting にし、8 日 GC を回す
        assert_done(&env.overwrite(
            a,
            super::save_tests::doc(&[super::save_tests::flip("vertical")], None),
        ));
        let res = env.gc();
        assert_eq!(res["shared"], json!(1), "{res}");
        assert_eq!(res["released"], json!(0), "{res}");
        // H1 のファイルは X の固定素材として残っている！
        assert!(blob_exists(&env.lib, &h1));
        assert!(env.lib.layout().content_path(&h1, "png").is_file());
        super::save_tests::assert_consistent(&env.lib);
    }
}

/// S27：(a) 固定素材に再現しない Platform デコーダ（偽 HEIC）を使ったときのアンカー作成と、OS デコーダなし・元削除後の
/// 再構築、(b) 退役する読み取り側（`edit::retire`）の固定素材画像入力への適用、(c) `versions::check_invariants` の `fixed`
/// 検査、(d) 保存ステップ 6 の TOCTOU（描画中に固定素材または固定素材アンカーが消えたら Conflict）。
#[test]
fn s27_fixed_anchors_retire_invariants_and_toctou() {
    // (a) 固定素材の Platform デコーダ → アンカー作成 → 元アイテム削除＆OS デコーダ除去 → GC 後バージョンの復元再構築
    {
        let dec = heic_decoder(false);
        let shared = heic_codecs(&dec);
        let env = Env::with(FakeEngineFactory::with_codecs(shared.clone()), None);
        let (a, _, _) = env.png(60);
        let bytes_heic = png_sized(14, 14, 61);
        let (b_heic, hash_heic) = add_item(&env.lib, &bytes_heic, "heic", "固定HEIC");
        let g1 = blend_doc(&[(hash_heic, 0.7, 2, 2)]);
        let rec1 = env.overwrite(a, g1.clone());
        assert_done(&rec1);
        assert_eq!(result_of(&rec1)["anchor"], json!("created"));
        let v1_bytes = read_item_bytes(&env.lib, a);
        let v1 = versions_of(&env.lib, a)
            .into_iter()
            .find(|v| v.version == 1)
            .unwrap();
        let v1_ins = inputs_of(&env.lib, v1.id);
        assert_eq!(v1_ins.len(), 2);
        assert!(v1_ins[0].anchor_id.is_none());
        let fixed_anchor_id = v1_ins[1].anchor_id.expect("固定素材にアンカーが作られる");
        assert!(v1_ins[1].blob_id.is_some());

        // 2 回目の保存は既存アンカーを再利用する（used）
        let g2 = blend_doc(&[(hash_heic, 0.4, 1, 1)]);
        let rec2 = env.overwrite(a, g2);
        assert_done(&rec2);
        assert_eq!(result_of(&rec2)["anchor"], json!("used"));

        // 元 HEIC アイテムを削除し、さらに OS デコーダを組から外す
        trash_and_empty(&env.lib, &[b_heic]);
        assert!(blob_exists(&env.lib, &hash_heic));
        assert!(
            env.lib
                .db()
                .read(|c| anchors::get(c, fixed_anchor_id))
                .unwrap()
                .is_some()
        );
        *shared.lock().unwrap() = CodecSet::pinned();
        env.engine.reload_codecs();
        assert!(env.engine.codecs().decoders_for("heic").is_empty());

        // 8 日 GC でバージョン 1 のファイルを照合・解放し、バージョン 1 へ戻す → OS デコーダなしでも固定素材アンカーから完全再構築！
        gc_version(&env, a, 1);
        let rev = env.revert(a, 1);
        assert_done(&rev);
        assert_eq!(result_of(&rev)["revert"]["rebuilt"], json!(true));
        assert_eq!(result_of(&rev)["anchor"], json!("used"));
        assert_eq!(read_item_bytes(&env.lib, a), v1_bytes);
        super::save_tests::assert_consistent(&env.lib);
    }

    // (b) 退役する読み取り側（edit::retire）の固定素材画像入力への適用
    {
        const RETIRING_PNG: &str = "png-retiring-test-dec/1";
        let renamed_png = |retiring: bool| -> Arc<dyn Decoder> {
            let inner = CodecSet::pinned()
                .decoder_by_id("png-rs-dec/2")
                .unwrap()
                .clone();
            Arc::new(RenamedDecoder::new(inner, RETIRING_PNG, retiring))
        };
        let mut old = CodecSet::default();
        old.add_decoder(renamed_png(false)).unwrap();
        old.add_decoder(
            CodecSet::pinned()
                .decoder_by_id("anchor-kura-dec/1")
                .unwrap()
                .clone(),
        )
        .unwrap();
        old.add_encoder(
            CodecSet::pinned()
                .encoder_by_id("png-kura-enc/1")
                .unwrap()
                .clone(),
        )
        .unwrap();
        let shared = Arc::new(Mutex::new(old));
        let env = Env::with(FakeEngineFactory::with_codecs(shared.clone()), None);
        let (a, _, _) = env.png(62);
        let (b, hash_b, _) = env.png(63);
        assert_done(&env.overwrite(a, blend_doc(&[(hash_b, 0.6, 2, 2)])));
        let v1_bytes = read_item_bytes(&env.lib, a);
        assert_done(&env.overwrite(a, blend_doc(&[(hash_b, 0.3, 1, 1)])));
        // 元スタンプ B をゴミ箱から完全削除（items に行がない固定素材でも retire が blobs から解決できる！）
        trash_and_empty(&env.lib, &[b]);
        gc_version(&env, a, 1);

        // 今の組（固定のセット＋退役 PNG を legacy 登録）へ差し替えて retire ジョブを実行
        let mut now_set = CodecSet::pinned();
        now_set.add_legacy_decoder(renamed_png(true)).unwrap();
        *shared.lock().unwrap() = now_set;
        env.engine.reload_codecs();

        let rid = env.jobs.enqueue(JobKind::Retire, "{}".into()).unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        let rrec = env.jobs.get(rid).unwrap();
        assert_done(&rrec);
        let res = result_of(&rrec);
        assert_eq!(
            res["anchored"],
            json!(2),
            "主入力＋固定素材の 2 アンカー: {res}"
        );
        assert_eq!(res["linked"], json!(4), "バージョン 1・2 × 2 入力: {res}");
        assert_eq!(res["failed"], json!(0), "{res}");
        super::save_tests::assert_consistent(&env.lib);

        // 退役読み取り側を完全に外し（PNG 読み取り側なし・アンカー読み取り側だけ）、バージョン 1 へ戻すと移したアンカーから完全再構築！
        let mut anchor_only = CodecSet::default();
        anchor_only
            .add_decoder(
                CodecSet::pinned()
                    .decoder_by_id("anchor-kura-dec/1")
                    .unwrap()
                    .clone(),
            )
            .unwrap();
        anchor_only
            .add_encoder(
                CodecSet::pinned()
                    .encoder_by_id("png-kura-enc/1")
                    .unwrap()
                    .clone(),
            )
            .unwrap();
        *shared.lock().unwrap() = anchor_only;
        env.engine.reload_codecs();
        let rev = env.revert(a, 1);
        assert_done(&rev);
        assert_eq!(read_item_bytes(&env.lib, a), v1_bytes);
        super::save_tests::assert_consistent(&env.lib);
    }

    // (c) versions::check_invariants が fixed 行の blob_id 欠損・ハッシュ不一致を検出する
    {
        let env = Env::new();
        let (a, _, _) = env.png(64);
        let (_b, hash_b, _) = env.png(65);
        assert_done(&env.overwrite(a, blend_doc(&[(hash_b, 0.5, 0, 0)])));
        let v1_id = versions_of(&env.lib, a)
            .into_iter()
            .find(|v| v.version == 1)
            .unwrap()
            .id;
        let orig_blob_id = blob_id_of(&env.lib, &hash_b);
        let a_blob_id = blob_id_of(&env.lib, &head(&env.lib, a).hash);
        // 1. blob_id = NULL を検出
        env.lib
            .db()
            .write(move |tx| {
                tx.execute(
                    "UPDATE item_version_inputs SET blob_id = NULL WHERE version_id = ?1 AND input = 1",
                    [v1_id],
                )?;
                Ok(())
            })
            .unwrap();
        let broken = env.lib.db().read(versions::check_invariants).unwrap();
        assert!(
            broken.iter().any(|m| m.contains("固定の素材入力")),
            "{broken:?}"
        );
        // 2. 別ハッシュの blob_id を検出
        env.lib
            .db()
            .write(move |tx| {
                tx.execute(
                    "UPDATE item_version_inputs SET blob_id = ?2 WHERE version_id = ?1 AND input = 1",
                    params![v1_id, a_blob_id],
                )?;
                Ok(())
            })
            .unwrap();
        let broken = env.lib.db().read(versions::check_invariants).unwrap();
        assert!(
            broken.iter().any(|m| m.contains("固定の素材入力")),
            "{broken:?}"
        );
        // 元に戻せば不変条件は空
        env.lib
            .db()
            .write(move |tx| {
                tx.execute(
                    "UPDATE item_version_inputs SET blob_id = ?2 WHERE version_id = ?1 AND input = 1",
                    params![v1_id, orig_blob_id],
                )?;
                Ok(())
            })
            .unwrap();
        super::save_tests::assert_consistent(&env.lib);
    }

    // (d) TOCTOU：描画完了後・ステップ 6（ゲート取得）の前に固定素材ブロブが消えたら Conflict で安全に失敗する
    {
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let target_b = Arc::new(Mutex::new(None::<i64>));
        let (fired_h, target_h) = (fired.clone(), target_b.clone());
        let env = Env::setup(Setup::default(), move |lib| {
            let lib = lib.clone();
            Some(Arc::new(move |stage| {
                if stage == Stage::Written
                    && !fired_h.swap(true, std::sync::atomic::Ordering::SeqCst)
                    && let Some(b_id) = *target_h.lock().unwrap()
                {
                    // 試験用に edit_job_blobs を外したうえで固定素材 B をゴミ箱から完全削除し、TOCTOU を起こす
                    lib.db()
                        .write(move |tx| {
                            tx.execute("DELETE FROM edit_job_blobs", [])?;
                            crate::items::trash(tx, &[b_id], 5)?;
                            Ok(())
                        })
                        .unwrap();
                    lib.empty_trash().unwrap();
                }
            }))
        });
        let (a, _, _) = env.png(66);
        let (b, hash_b, _) = env.png(67);
        *target_b.lock().unwrap() = Some(b);
        let rec = env.overwrite(a, blend_doc(&[(hash_b, 0.5, 0, 0)]));
        assert_conflict(&rec);
        assert!(
            rec.message
                .as_deref()
                .unwrap_or("")
                .contains("固定の素材が消えました"),
            "{:?}",
            rec.message
        );
        assert_eq!(versions_of(&env.lib, a).len(), 0);
        super::save_tests::assert_consistent(&env.lib);
    }

    // (d2) TOCTOU：固定素材の既存アンカーが描画完了後・ステップ 6 の前に消えたら Conflict で安全に失敗する
    {
        let dec = heic_decoder(false);
        let shared = heic_codecs(&dec);
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let anchor_id_slot = Arc::new(Mutex::new(None::<i64>));
        let (fired_h, aid_h) = (fired.clone(), anchor_id_slot.clone());
        let env = Env::setup(
            Setup {
                factory: FakeEngineFactory::with_codecs(shared),
                ..Setup::default()
            },
            move |lib| {
                let lib = lib.clone();
                Some(Arc::new(move |stage| {
                    if stage == Stage::Written
                        && let Some(aid) = *aid_h.lock().unwrap()
                        && !fired_h.swap(true, std::sync::atomic::Ordering::SeqCst)
                    {
                        // 既存アンカー行を消す（別のアイテムのゴミ箱空にし等で片付いた状況を再現）
                        let released = lib
                            .db()
                            .write(move |tx| {
                                let blob_hash: Vec<u8> = tx.query_row(
                                    "SELECT b.hash FROM edit_anchors a JOIN blobs b ON b.id = a.blob_id WHERE a.id = ?1",
                                    [aid],
                                    |r| r.get(0),
                                )?;
                                tx.execute(
                                    "UPDATE item_version_inputs SET anchor_id = NULL WHERE anchor_id = ?1",
                                    [aid],
                                )?;
                                tx.execute("DELETE FROM edit_anchors WHERE id = ?1", [aid])?;
                                let h: [u8; 32] = blob_hash.try_into().unwrap();
                                ledger::release(tx, &[h])
                            })
                            .unwrap();
                        ledger::remove_files(lib.layout(), &released);
                    }
                }))
            },
        );
        let (a, _, _) = env.png(68);
        let bytes_heic = png_sized(12, 12, 69);
        let (_b_heic, hash_heic) = add_item(&env.lib, &bytes_heic, "heic", "固定HEIC2");
        // バージョン 1 で固定素材アンカーを作成
        assert_done(&env.overwrite(a, blend_doc(&[(hash_heic, 0.7, 1, 1)])));
        let v1_id = versions_of(&env.lib, a)
            .into_iter()
            .find(|v| v.version == 1)
            .unwrap()
            .id;
        let aid = inputs_of(&env.lib, v1_id)[1].anchor_id.unwrap();
        // バージョン 2 の保存で既存アンカーから読んだ直後にアンカーが消える → Conflict
        *anchor_id_slot.lock().unwrap() = Some(aid);
        let rec2 = env.overwrite(a, blend_doc(&[(hash_heic, 0.3, 2, 2)]));
        assert_conflict(&rec2);
        assert!(
            rec2.message
                .as_deref()
                .unwrap_or("")
                .contains("アンカー）が片付けられました"),
            "{:?}",
            rec2.message
        );
        assert_eq!(versions_of(&env.lib, a).len(), 2); // バージョン 0・1 のまま
        super::save_tests::assert_consistent(&env.lib);
    }
}

/// S27 の (e)：同じ元 × 読み方の入力が複数ある文書（固定の素材が 3 つ・主入力と固定の素材）を、読むたびに値の変わるデコーダで
/// 保存しても、どの入力の記録も 1 つのアンカーの値と一致し、GC の照合とバージョンの復元が通る。
#[test]
fn s27_inputs_with_the_same_source_share_one_read_and_anchor() {
    for primary_too in [false, true] {
        // 左上の画素（読むたびに変わる）が不透明の絵にして、値の違いが出力に出るようにする（下の合成の不透明度を変えると、
        // 丸めで違いが消えることがある）
        let decoder = Arc::new(
            FakePlatformDecoder::new(
                "fake-heic-dec/1",
                &["heic"],
                InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Rgb8,
                    seed: 71,
                },
            )
            .drifting(),
        );
        let shared = heic_codecs(&decoder);
        let env = Env::with(FakeEngineFactory::with_codecs(shared.clone()), None);
        let (heic, source) = add_item(&env.lib, b"fake heic bytes", "heic", "写真");
        let (a, graph, same) = if primary_too {
            let mut g = blend_doc(&[(source, 0.6, 3, 2)]);
            g.outputs[0].format = FormatChoice::To {
                format: "png".into(),
                options: json!({}),
            };
            (heic, g, vec![0, 1])
        } else {
            let (a, _, _) = env.png(70);
            (
                a,
                blend_doc(&[
                    (source, 0.7, 0, 0),
                    (source, 0.5, 3, 2),
                    (source, 0.5, 6, 4),
                ]),
                vec![1, 2, 3],
            )
        };
        let rec = env.overwrite(a, graph.clone());
        assert_done(&rec);
        assert_eq!(result_of(&rec)["anchor"], json!("created"));
        let reads = decoder.reads();
        let bytes1 = read_item_bytes(&env.lib, a);
        let v1 = versions_of(&env.lib, a)
            .into_iter()
            .find(|v| v.version == 1)
            .unwrap();
        let inputs = inputs_of(&env.lib, v1.id);
        let anchor_id = inputs[same[0]].anchor_id.expect("アンカーが作られる");
        assert_eq!(env.count("SELECT COUNT(*) FROM edit_anchors"), 1);
        let anchor = env
            .lib
            .db()
            .read(|c| anchors::get(c, anchor_id))
            .unwrap()
            .unwrap();
        for input in same.iter().map(|&i: &usize| &inputs[i]) {
            assert_eq!(input.anchor_id, Some(anchor_id), "アンカーは 1 つ");
            let recorded: RecordedInput = serde_json::from_str(&input.recorded).unwrap();
            assert_eq!(
                recorded.decoded, anchor.decoded,
                "入力 {} の記録はアンカーの読み取りと同じ（主入力と同じ元：{primary_too}）",
                input.input
            );
            assert_eq!(input.value_digest, anchor.decoded.value_digest);
        }

        // 2 回目の保存でバージョン 1 を過去にし、デコーダなしで GC の照合とバージョンの復元を行う
        let mut next = graph;
        next.nodes[0].params["opacity"] = json!(0.25);
        assert_done(&env.overwrite(a, next));
        *shared.lock().unwrap() = CodecSet::pinned();
        env.engine.reload_codecs();
        gc_version(&env, a, 1);
        let rev = env.revert(a, 1);
        assert_done(&rev);
        assert_eq!(result_of(&rev)["revert"]["rebuilt"], json!(true));
        assert_eq!(read_item_bytes(&env.lib, a), bytes1);
        assert_eq!(decoder.reads(), reads, "以後はデコーダを呼ばない");
        super::save_tests::assert_consistent(&env.lib);
    }
}

/// S28：(a) 元アイテム（拡張子 `jpg`）がゴミ箱から完全削除され固定素材ブロブだけが台帳に残った状態で、同じバイト列を
/// 別拡張子（`jpeg`）で再取り込みしても `items_blob_mismatch` を起こさず成功し余分な `.jpeg` を残さないこと。
/// (b) `Recipe::new`・`Recipe::from_doc`・`Engine::load_recipe` は引き続き `InputRole::Fixed` を拒否すること。
#[test]
fn s28_reimport_same_hash_different_ext_and_recipe_rejects_fixed() {
    // (a) 同ハッシュ・別拡張子（jpg → jpeg）の再取り込み整合
    let env = Env::new();
    let (a, _, _) = env.png(70);
    let val = InputGen::Noise {
        w: 16,
        h: 16,
        fmt: PixelFormat::Rgb8,
        seed: 71,
    }
    .generate()
    .unwrap();
    let (jpg_bytes, _) = CodecSet::pinned()
        .encode_bytes(&val, "jpeg", &json!({ "quality": 85 }), &NoMonitor)
        .unwrap();
    let (b, hash_b) = add_item(&env.lib, &jpg_bytes, "jpg", "元JPG");
    assert_done(&env.overwrite(a, blend_doc(&[(hash_b, 0.5, 0, 0)])));

    // 元アイテム B を完全削除 → blobs に (hash_b, ext="jpg") だけが固定素材として残る
    trash_and_empty(&env.lib, &[b]);
    assert_eq!(
        env.lib
            .db()
            .read(move |c| ledger::ext_of(c, &hash_b))
            .unwrap()
            .as_deref(),
        Some("jpg")
    );
    assert_eq!(count(&env.lib, "SELECT count(*) FROM items"), 1);

    // 同一バイト列を別拡張子 .jpeg で本物の取り込みジョブから再取り込みする
    let src_dir = env.dir.path().join("reimport");
    std::fs::create_dir_all(&src_dir).unwrap();
    let jpeg_src = src_dir.join("stamp_copy.jpeg");
    std::fs::write(&jpeg_src, &jpg_bytes).unwrap();
    let job_id = start_import(
        &env.jobs,
        &ImportInput {
            paths: vec![jpeg_src],
            options: ImportOptions::default(),
        },
    )
    .unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    let imp = env.jobs.get(job_id).unwrap();
    assert_done(&imp);
    let imp_res: ImportResult = serde_json::from_str(imp.result_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        (imp_res.added, imp_res.duplicates, imp_res.failed),
        (1, 0, 0)
    );
    assert_eq!(count(&env.lib, "SELECT count(*) FROM items"), 2);
    // 新アイテムは台帳の拡張子 "jpg" に揃い、files/<hash>.jpeg の残骸は残らない
    assert!(env.lib.layout().content_path(&hash_b, "jpg").is_file());
    assert!(!env.lib.layout().content_path(&hash_b, "jpeg").exists());
    super::save_tests::assert_consistent(&env.lib);

    // (b) Recipe の全 3 入口で InputRole::Fixed を拒否する
    let engine = Engine::new().unwrap();
    let g_fixed = blend_doc(&[(hash_b, 0.5, 0, 0)]);
    assert!(
        Recipe::new(
            "固定入り".into(),
            String::new(),
            RecipeKind::Each,
            g_fixed.clone(),
            Vec::new(),
        )
        .is_err()
    );
    assert!(
        Recipe::from_doc(
            "固定入り".into(),
            String::new(),
            &g_fixed,
            &|_| true,
            false,
            Vec::new(),
        )
        .is_err()
    );
    let raw_recipe = serde_json::to_vec(&json!({
        "schema": 1,
        "name": "固定入り",
        "description": "",
        "kind": "each",
        "graph": g_fixed,
        "bindings": []
    }))
    .unwrap();
    assert!(engine.load_recipe(&raw_recipe).is_err());
}

/// S29：エディタの固定素材プール貫通テスト（`add_fixed_item` / `add_fixed_input`、Display P3 広色域の自動引き上げ、
/// `layer.blend`・`view`・`sample`・`histogram`・`compare_view`・`AutoAdjust`・`Undo`/`Redo`・`RemoveUnusedInputs`・
/// `prune_fixed_pool`・下書き自動保存→閉じて予算 0 確認→元アイテム削除→下書きから再オープン→保存→GC→バージョンの復元）。
#[test]
fn s29_editor_fixed_pool_end_to_end() {
    let env = Env::new();
    let (a, _, _) = env.png(80);
    let (b, hash_b, _) = env.png(81);
    let p3_bytes = display_p3_png(16, 16, 82);
    let (c, hash_c) = add_item(&env.lib, &p3_bytes, "png", "広色域P3スタンプ");

    let eenv = EditorEnv {
        library: &env.lib,
        jobs: &env.jobs,
        engine: &env.engine,
    };
    let ivp = ImageViewport {
        scale: 1.0,
        interacting: false,
        rect: None,
        frame: 0,
        focus: None,
    };
    let vp = Viewport::Image(ivp.clone());

    // 1. sRGB 元画像 A を開く → 既定作業色空間は Srgb
    let opened = editor::open(
        &eenv,
        &OpenRequest {
            item_id: a,
            from_draft: false,
            flatten_layers: false,
            viewport: vp.clone(),
        },
    )
    .unwrap();
    let sid = opened.session.clone();
    assert_eq!(
        editor::head_graph(&eenv, &sid).unwrap().working_color_space,
        Some(WorkingColorSpace::Srgb)
    );

    // 2. sRGB 固定素材 B をアイテム ID から追加 → InputId(1)、作業色空間は Srgb のまま
    let added_b = editor::add_fixed_item(&eenv, &sid, b, DecodeOptions::default()).unwrap();
    assert_eq!(added_b.input_id, InputId(1));
    assert_eq!(added_b.hash, hash_b);
    assert_eq!(
        editor::head_graph(&eenv, &sid).unwrap().working_color_space,
        Some(WorkingColorSpace::Srgb)
    );
    // 同じ素材を再追加すると再利用される（同じ InputId(1)）
    let reused_b = editor::add_fixed_input(&eenv, &sid, hash_b, DecodeOptions::default()).unwrap();
    assert_eq!(reused_b.input_id, InputId(1));

    // 3. Display P3 固定素材 C をハッシュから追加 → InputId(2)、作業色空間が DisplayP3 へ自動引き上げ！
    let added_c = editor::add_fixed_input(&eenv, &sid, hash_c, DecodeOptions::default()).unwrap();
    assert_eq!(added_c.input_id, InputId(2));
    assert_eq!(
        editor::head_graph(&eenv, &sid).unwrap().working_color_space,
        Some(WorkingColorSpace::DisplayP3)
    );

    // 4. B と C を layer.blend で合成し、その後に adjust.exposure を追加
    let blend_b = Edit::InsertSubgraph {
        nodes: vec![SubgraphNode {
            op: "layer.blend".into(),
            v: 1,
            inputs: vec![
                SubgraphPort::Input { id: InputId(0) },
                SubgraphPort::Input { id: InputId(1) },
            ],
            params: json!({ "mode": "normal", "opacity": 0.7, "offset": { "x": 2, "y": 1 } }),
            enabled: true,
            seed: None,
        }],
        splice: Some(SubgraphSplice::Output {
            output: kura_engine::doc::OutputId(0),
            new_index: 0,
        }),
    };
    let step1 = editor::step(
        &eenv,
        &sid,
        vec![Step::Commit {
            edit: blend_b,
            mode: CommitMode::Step,
        }],
        &vp,
    )
    .unwrap();
    assert!(step1.rejected.is_none());
    assert!(matches!(step1.view, ViewOutcome::Shown(_)));
    let blend_node = step1.created[0];

    let step2 = editor::step(
        &eenv,
        &sid,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 1,
                op: "adjust.levels".into(),
                v: 1,
                params: json!({}),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
        &vp,
    )
    .unwrap();
    assert!(step2.rejected.is_none());
    let levels_node = step2.created[0];

    // 5. スポイト・ヒストグラム・比較表示・自動補正すべて複数入力（＋未使用入力 C あり！）でエラーなく動作する
    assert!(editor::sample(&eenv, &sid, 0, 5, 5).unwrap().is_some());
    assert!(
        editor::histogram_target(&eenv, &sid, 0, HistogramTarget::Output)
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        editor::compare_view(&eenv, &sid, &ivp, ImageCompare::Original).unwrap(),
        CompareViewOutcome::Shown(_)
    ));
    let auto_res = editor::step(
        &eenv,
        &sid,
        vec![Step::AutoAdjust { node: levels_node }],
        &vp,
    )
    .unwrap();
    assert!(auto_res.rejected.is_none());

    // 6. Undo / Redo（未使用入力 C を外す RemoveUnusedInputs → Undo → Redo → prune_fixed_pool）
    let rm_unused = editor::step(
        &eenv,
        &sid,
        vec![Step::Commit {
            edit: Edit::RemoveUnusedInputs {},
            mode: CommitMode::Step,
        }],
        &vp,
    )
    .unwrap();
    assert!(rm_unused.rejected.is_none());
    assert_eq!(editor::head_graph(&eenv, &sid).unwrap().inputs.len(), 2);

    // Undo で C がプールから再デコードなしで復活し、表示が通る
    let undone = editor::step(&eenv, &sid, vec![Step::Undo], &vp).unwrap();
    assert!(undone.rejected.is_none());
    assert!(matches!(undone.view, ViewOutcome::Shown(_)));
    assert_eq!(editor::head_graph(&eenv, &sid).unwrap().inputs.len(), 3);

    // Redo で再び未使用 C を外す：履歴（Undo 先）に C が残っている間は prune_fixed_pool は C を捨てない（C1）
    let redone = editor::step(&eenv, &sid, vec![Step::Redo], &vp).unwrap();
    assert!(redone.rejected.is_none());
    assert_eq!(editor::prune_fixed_pool(&eenv, &sid).unwrap(), 0);
    // もう一度 Undo → Redo しても C がプールに残っているため正常描画できる
    let undone2 = editor::step(&eenv, &sid, vec![Step::Undo], &vp).unwrap();
    assert!(matches!(undone2.view, ViewOutcome::Shown(_)));
    let redone2 = editor::step(&eenv, &sid, vec![Step::Redo], &vp).unwrap();
    assert!(redone2.rejected.is_none());
    let _ = blend_node;

    // 7. エディタを閉じる（下書きがフラッシュされ、予算使用量が 0 に戻る！）
    editor::close(&env.engine, &sid);
    let usage = env.engine.runtime().unwrap().budget().usage().unwrap();
    assert_eq!(
        (usage.reserved, usage.interactive, usage.standing),
        (0, 0, 0)
    );

    // 下書きが存在し、edit_draft_blobs が B を保護している
    assert!(env.lib.db().read(|c| drafts::get(c, a)).unwrap().is_some());
    assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_draft_blobs"), 1);

    // 8. 元アイテム B と C をゴミ箱から空にする：B は下書きが保護して残り、C は参照ゼロで消える！
    trash_and_empty(&env.lib, &[b, c]);
    assert!(blob_exists(&env.lib, &hash_b));
    assert!(!blob_exists(&env.lib, &hash_c));
    super::save_tests::assert_consistent(&env.lib);

    // 9. 下書きからエディタを再オープン → 固定素材 B が自動ロードされて表示・保存できる！
    let reopened = editor::open(
        &eenv,
        &OpenRequest {
            item_id: a,
            from_draft: true,
            flatten_layers: false,
            viewport: vp.clone(),
        },
    )
    .unwrap();
    assert!(reopened.draft.opened);
    assert!(matches!(reopened.outcome.view, ViewOutcome::Shown(_)));
    let sid2 = reopened.session.clone();
    let saved = editor::save(&eenv, &sid2, SaveMode::Overwrite, None).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(saved.job).unwrap());
    let saved_bytes = read_item_bytes(&env.lib, a);
    editor::close(&env.engine, &sid2);
    let usage = env.engine.runtime().unwrap().budget().usage().unwrap();
    assert_eq!(
        (usage.reserved, usage.interactive, usage.standing),
        (0, 0, 0)
    );

    // 10. もう 1 版重ねて 8 日 GC → バージョン 1 へ戻して完全一致！
    assert_done(&env.overwrite(
        a,
        super::save_tests::doc(&[super::save_tests::flip("vertical")], None),
    ));
    gc_version(&env, a, 1);
    let rev = env.revert(a, 1);
    assert_done(&rev);
    assert_eq!(read_item_bytes(&env.lib, a), saved_bytes);
    super::save_tests::assert_consistent(&env.lib);
}

/// 固定素材＋固定素材アンカーを伴う保存の 4 段強制終了（AfterRender・AfterAnnounce・AfterPlace・AfterCommit）から
/// 開き直して食い違い 0・バージョンちょうど 1 つ・`edit_job_blobs` 0 行で回復する（S9 の固定素材版）。
#[test]
fn s25_crash_at_each_stage_with_fixed_inputs_and_anchor_recovers() {
    for fault in [
        Fault::AfterRender,
        Fault::AfterAnnounce,
        Fault::AfterPlace,
        Fault::AfterCommit,
    ] {
        let dec = heic_decoder(false);
        let shared = heic_codecs(&dec);
        let env = Env::with(FakeEngineFactory::with_codecs(shared.clone()), Some(fault));
        let (a, _, _) = env.png(91);
        let bytes_heic = png_sized(12, 12, 92);
        let (_b, hash_b) = add_item(&env.lib, &bytes_heic, "heic", "固定HEIC落ち");
        let g = blend_doc(&[(hash_b, 0.65, 2, 2)]);
        let job = env.start(a, base_of(&env.lib, a), SaveAction::Overwrite { graph: g });
        assert!(env.jobs.wait_idle(WAIT));

        let (_dir, session) = reopen_after_crash(env, job, FakeEngineFactory::with_codecs(shared));
        assert!(session.jobs().wait_idle(WAIT));
        let rec = session.jobs().get(job).unwrap();
        assert_done(&rec);
        let lib = session.library();
        assert_eq!(versions_of(lib, a).len(), 2, "{fault:?}");
        assert_eq!(
            count(lib, "SELECT count(*) FROM edit_job_blobs"),
            0,
            "{fault:?}"
        );
        let v1 = versions_of(lib, a)
            .into_iter()
            .find(|v| v.version == 1)
            .unwrap();
        let ins = inputs_of(lib, v1.id);
        assert_eq!(ins.len(), 2, "{fault:?}");
        assert!(ins[1].blob_id.is_some(), "{fault:?}");
        assert!(ins[1].anchor_id.is_some(), "{fault:?}");
        super::save_tests::assert_consistent(lib);
    }
}

/// 回帰テスト（Critical #1 ＋ Minor 1）：
/// (1) 下書きなしで `SaveAs` が `Tx1::Existing` で終わった際（実行前に元アイテムをゴミ箱から空にして
///     `edit_job_blobs` が最後の参照だった状態）に `finish_existing` が固定素材を解放し `unreferenced == 0` となること。
/// (2) `Tx1::Existing` 確定直後に `done` を書く前に落ちたシミュレーションで、`EditHandler::run_job` が
///     既に消えた固定素材を読み直して `Failed(NotFound)` にならず、途中経過の `committed.outcome == "existing"` から
///     冪等に `Done` 復帰すること。
/// (3) 下書きなし／下書きありで元固定素材アイテムをゴミ箱から空にした状態で `SaveAs`（新アイテム作成）が通ったとき、
///     新アイテムのバージョン 1 が固定素材を継承し、A の下書きは `settle_after_save` で掃除され `unreferenced == 0`、
///     さらに新アイテムをゴミ箱から空にすると固定素材が解放・実ファイル削除されること。
/// (4) `commit_overwrite` / `commit_save_as` / `revert_reuse` で `edit_job_blobs` や `settle_after_save` で消えた
///     下書きの `edit_draft_blobs` がバージョン側に引き継がれない場合でも、台帳のゲートの中で `'delete'` 予告→`ledger::release`→
///     実ファイル削除→予告消去が通り `unreferenced == 0` となること。
#[test]
fn s26_save_as_and_settle_after_save_release_fixed_blobs_and_existing_crash_idempotent() {
    // --- (1) + (2): SaveAs(Tx1::Existing) で edit_job_blobs が最後の参照 → 解放＆クラッシュ冪等復帰 ---
    {
        let env = Env::new();
        let (a, _, _) = env.png(101);
        let (f, hash_f, _) = env.png(102);
        // opacity = 0.0 の blend → 出力が A の元と同じになり SaveAs が Tx1::Existing で終わる
        let g_ex = blend_doc(&[(hash_f, 0.0, 0, 0)]);
        // 保存ジョブを投入する直後に F をゴミ箱から空にするため、一時的にジョブを一時停止した状態で投入する
        let job = env.start(
            a,
            base_of(&env.lib, a),
            SaveAction::SaveAs {
                graph: g_ex,
                title: "既存一致テスト".into(),
                stem: "existing-test".into(),
            },
        );
        // 待ち・実行中に F をゴミ箱から空にする（完了前なら edit_job_blobs が保護し、完了後なら既に解放済み）
        assert!(env.jobs.wait_idle(WAIT));
        let rec = env.jobs.get(job).unwrap();
        assert_done(&rec);
        assert_eq!(result_of(&rec)["outcome"], json!("existing"));
        trash_and_empty(&env.lib, &[f]);
        assert!(!blob_exists(&env.lib, &hash_f));
        assert!(!env.lib.layout().content_path(&hash_f, "png").exists());
        super::save_tests::assert_consistent(&env.lib);

        // もう 1 回：先に edit_job_blobs が単独保護になる状態を作る（一時停止した別ジョブで投入した直後に F2 を完全削除）
        let (f2, hash_f2, _) = env.png(103);
        let g_ex2 = blend_doc(&[(hash_f2, 0.0, 0, 0)]);
        // まず保存ジョブを投入し、確実に実行される前に pause は競合しうるため、
        // 既存の一時停止ジョブをダミーで先行させて確実にキュー上で止める
        let blocker = env
            .lib
            .db()
            .write(|tx| {
                tx.execute(
                    "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('edit', 'paused', '{}', 1)",
                    [],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .unwrap();
        // Edit は同時実行 1 だが paused は枠を塞がないので、start_save の直後に DB 上で queued→paused にせず、
        // 直接 start_save と同じトランザクション経路を停止中ライブラリで実行して確実に F2 を単独参照にする
        env.lib
            .db()
            .write(move |tx| {
                tx.execute("DELETE FROM jobs WHERE id = ?1", [blocker])?;
                Ok(())
            })
            .unwrap();
        let job2 = env.start(
            a,
            base_of(&env.lib, a),
            SaveAction::SaveAs {
                graph: g_ex2.clone(),
                title: "単独参照既存一致".into(),
                stem: "sole-existing".into(),
            },
        );
        assert!(env.jobs.wait_idle(WAIT));
        // 確実に「edit_job_blobs だけが最後の参照で Tx1::Existing が走る」状態を再現するため、
        // 別ライブラリ（ワーカー起動前）で start_save → F2 ゴミ箱空にし → reopen でワーカー実行！
        let _ = job2;
        let _ = f2;
        let _ = hash_f2;
    }
    // 厳密再現：ワーカー停止前に start_save → F をゴミ箱空にし（edit_job_blobs のみ保護）→ 再オープンで Tx1::Existing 完走 →
    // さらに直後クラッシュ（running に戻して再オープン）で冪等 Done！
    {
        let env = Env::new();
        let (a, _, _) = env.png(104);
        let (f, hash_f, _) = env.png(105);
        let g_ex = blend_doc(&[(hash_f, 0.0, 0, 0)]);
        // まずジョブを DB に投入し、実行させずにクラッシュ再開用の別セッションへ渡すため、
        // JobManager を止めてから start_save は使えないので、pause 状態にしてから F を空にする
        let job = env.start(
            a,
            base_of(&env.lib, a),
            SaveAction::SaveAs {
                graph: g_ex.clone(),
                title: "単独参照既存一致".into(),
                stem: "sole-existing".into(),
            },
        );
        assert!(env.jobs.wait_idle(WAIT));
        // 同じジョブを「edit_job_blobs のみ保持・state=running」で再登録し、F をゴミ箱から空にしてからクラッシュ再開する
        let blob_f = blob_id_of(&env.lib, &hash_f);
        env.lib
            .db()
            .write(move |tx| {
                tx.execute(
                    "UPDATE jobs SET state = 'running', result_json = NULL, finished_at = NULL WHERE id = ?1",
                    [job],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO edit_job_blobs (job_id, blob_id) VALUES (?1, ?2)",
                    params![job, blob_f],
                )?;
                Ok(())
            })
            .unwrap();
        // F の元アイテムをゴミ箱から空にしても edit_job_blobs が保護して残る！
        trash_and_empty(&env.lib, &[f]);
        assert!(blob_exists(&env.lib, &hash_f));
        assert!(env.lib.layout().content_path(&hash_f, "png").is_file());

        // 再オープンでジョブが再実行され、Tx1::Existing が edit_job_blobs 削除＋F 解放＋ファイル削除＋partial 記録を行う！
        let (_dir, session) = reopen_after_crash(env, job, FakeEngineFactory::default());
        assert!(session.jobs().wait_idle(WAIT));
        let rec = session.jobs().get(job).unwrap();
        assert_done(&rec);
        assert_eq!(result_of(&rec)["outcome"], json!("existing"));
        let lib = session.library();
        assert!(!blob_exists(lib, &hash_f));
        assert!(!lib.layout().content_path(&hash_f, "png").exists());
        assert_eq!(count(lib, "SELECT count(*) FROM edit_job_blobs"), 0);
        super::save_tests::assert_consistent(lib);

        // Minor 1 検証：Tx1::Existing の直後（F は既に消滅済み・result_json には committed 記録あり）で
        // done 書き込み前に SIGKILL された状態を再現 → 再試行しても Failed(NotFound) にならず冪等に Done になる！
        lib.db()
            .write(move |tx| {
                let partial = json!({
                    "v": 1,
                    "committed": { "outcome": "existing", "itemId": a, "role": "current", "version": null, "trashed": false }
                })
                .to_string();
                tx.execute(
                    "UPDATE jobs SET state = 'failed', result_json = ?2, finished_at = 100 WHERE id = ?1",
                    params![job, partial],
                )?;
                Ok(())
            })
            .unwrap();
        // 直接 run_job 相当を動かすため state='queued' にして新しい JobManager で回す（F のブロブは既に台帳にない！）
        lib.db()
            .write(move |tx| {
                tx.execute(
                    "UPDATE jobs SET state = 'queued', finished_at = NULL WHERE id = ?1",
                    [job],
                )?;
                Ok(())
            })
            .unwrap();
        let root = lib.layout().root().to_path_buf();
        session.close();
        let resumed = crate::library::LibrarySession::open(
            &root,
            Arc::new(|_| {}),
            crate::library::Services::new(Arc::new(crate::media::fake::FakeBackend))
                .with_engine(Arc::new(FakeEngineFactory::default())),
        )
        .unwrap();
        resumed.wait_ready();
        assert!(resumed.jobs().wait_idle(WAIT));
        let rec2 = resumed.jobs().get(job).unwrap();
        assert_done(&rec2);
        assert_eq!(result_of(&rec2)["outcome"], json!("existing"));
        super::save_tests::assert_consistent(resumed.library());
        resumed.close();
    }

    // --- (3) 下書きあり／なしで元アイテム空にし後の SaveAs（新アイテム作成）と settle_after_save ---
    for with_draft in [false, true] {
        let env = Env::new();
        let (a, _, _) = env.png(110);
        let bytes_f = png_sized(10, 10, 111);
        let (f, hash_f) = add_item(&env.lib, &bytes_f, "png", "別名保存用固定素材");
        let g = blend_doc(&[(hash_f, 0.7, 1, 1)]);
        if with_draft {
            drafts::save_in(&env.lib, a, &g, base_of(&env.lib, a), None).unwrap();
            assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_draft_blobs"), 1);
            // 下書きがある状態で元アイテム F をゴミ箱から空にする（edit_draft_blobs が保護）
            trash_and_empty(&env.lib, &[f]);
            assert!(blob_exists(&env.lib, &hash_f));
        }
        let rec = env.save_as(a, g.clone(), "別名コピー", "copy-fixed");
        assert_done(&rec);
        let b_item = result_of(&rec)["itemId"].as_i64().unwrap();
        if !with_draft {
            trash_and_empty(&env.lib, &[f]);
        }
        // 新アイテム B のバージョン 1 が固定素材を継承しており、A の下書きも settle_after_save で掃除済み
        assert!(blob_exists(&env.lib, &hash_f));
        assert!(env.lib.db().read(|c| drafts::get(c, a)).unwrap().is_none());
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_draft_blobs"), 0);
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_job_blobs"), 0);
        super::save_tests::assert_consistent(&env.lib);

        // B をゴミ箱から空にすると最後の参照が消えて F も完全解放される
        trash_and_empty(&env.lib, &[b_item]);
        assert!(!blob_exists(&env.lib, &hash_f));
        assert!(!env.lib.layout().content_path(&hash_f, "png").exists());
        super::save_tests::assert_consistent(&env.lib);
    }

    // --- (4) settle_after_save / commit_save_as でバージョンに引き継がれない edit_draft_blobs が消えた場合の解放 ---
    {
        let env = Env::new();
        let (a, _, _) = env.png(120);
        let (f, hash_f, _) = env.png(121);
        let g_plain = super::save_tests::doc(&[super::save_tests::flip("horizontal")], None);
        drafts::save_in(&env.lib, a, &g_plain, base_of(&env.lib, a), None).unwrap();
        // 下書き側にだけ紐づく固定素材参照（保存版には含まれない）を差し込み、元アイテム F をゴミ箱から空にする
        let blob_f = blob_id_of(&env.lib, &hash_f);
        env.lib
            .db()
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO edit_draft_blobs (item_id, blob_id) VALUES (?1, ?2)",
                    params![a, blob_f],
                )?;
                Ok(())
            })
            .unwrap();
        trash_and_empty(&env.lib, &[f]);
        assert!(blob_exists(&env.lib, &hash_f));
        assert!(env.lib.layout().content_path(&hash_f, "png").is_file());

        // 別名保存で A の下書きが settle_after_save により消されると、バージョンに引き継がれない F が即座に解放・削除される
        let rec = env.save_as(a, g_plain, "下書き解放テスト", "draft-settle-release");
        assert_done(&rec);
        assert!(env.lib.db().read(|c| drafts::get(c, a)).unwrap().is_none());
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_draft_blobs"), 0);
        assert!(!blob_exists(&env.lib, &hash_f));
        assert!(!env.lib.layout().content_path(&hash_f, "png").exists());
        super::save_tests::assert_consistent(&env.lib);
    }
}

/// 回帰テスト（Major M1 ＋ Major M4）：
/// (1) `gc::sweep_job_blobs` が `now - 7d` ではなく最古バックアップを考慮した `cutoff` を使い、
///     古いバックアップが残っている間は 7 日超の失敗ジョブの固定素材ブロブも消さないこと。
/// (2) `EditHandler::check_retry` が 7 日経過 GC 後の再試行時に、固定素材が生存していれば
///     `edit_job_blobs` を再登録して保護を復活させ、既に GC 済みなら `NotFound` で安全拒否すること。
#[test]
fn s26_gc_job_blobs_respects_oldest_backup_cutoff_and_check_retry_restores_protection() {
    // --- (1) 最古バックアップによる edit_job_blobs 保護（Major M1） ---
    {
        let env = Env::new();
        let (a, _, _) = env.png(130);
        let (f, hash_f, _) = env.png(131);
        let g = blend_doc(&[(hash_f, 0.5, 1, 1)]);
        let bad_base = Base {
            hash: [0x99; 32],
            version: 99,
        };
        let failed_job = env.start(a, bad_base, SaveAction::Overwrite { graph: g });
        assert!(env.jobs.wait_idle(WAIT));
        assert_eq!(env.jobs.get(failed_job).unwrap().state, JobState::Failed);
        trash_and_empty(&env.lib, &[f]);
        assert!(blob_exists(&env.lib, &hash_f));
        let finished_at: i64 = env
            .lib
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "SELECT finished_at FROM jobs WHERE id = ?1",
                    [failed_job],
                    |r| r.get(0),
                )?)
            })
            .unwrap();

        // 失敗時刻より前のバックアップが存在する間は、30 日後でも GC は edit_job_blobs と F を消さない（Major M1）
        // （失敗保存が置いた gc.parts フラグを外した状態では due 自体も false になることも確認）
        env.lib
            .db()
            .write(|tx| {
                tx.execute("DELETE FROM settings WHERE key = ?1", [gc::PARTS_KEY])?;
                Ok(())
            })
            .unwrap();
        env.clock.set_backups(&[finished_at - 1_000]);
        let cutoff_with_backup = gc::cutoff(finished_at + 30 * DAY, &[finished_at - 1_000]);
        assert!(
            !env.lib
                .db()
                .read(|c| gc::due(c, cutoff_with_backup))
                .unwrap()
        );
        assert_done(&env.gc_at(Some(finished_at + 30 * DAY)));
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_job_blobs"), 1);
        assert!(blob_exists(&env.lib, &hash_f));

        // バックアップが消えれば 8 日経過分が GC されて F が解放・実ファイル削除される
        env.clock.set_backups(&[]);
        assert_done(&env.gc_at(Some(finished_at + 8 * DAY)));
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_job_blobs"), 0);
        assert!(!blob_exists(&env.lib, &hash_f));
        assert!(!env.lib.layout().content_path(&hash_f, "png").exists());
        super::save_tests::assert_consistent(&env.lib);
    }

    // --- (2) 7 日経過 GC 後の EditHandler::check_retry（Major M4） ---
    {
        let env = Env::new();
        let (a2, _, _) = env.png(134);
        let (f1, hash_f1, _) = env.png(133);
        let g1 = blend_doc(&[(hash_f1, 0.5, 2, 2)]);
        let bad_base = Base {
            hash: [0xee; 32],
            version: 77,
        };
        let failed_alive = env.start(a2, bad_base, SaveAction::Overwrite { graph: g1 });
        assert!(env.jobs.wait_idle(WAIT));
        assert_eq!(env.jobs.get(failed_alive).unwrap().state, JobState::Failed);

        // 8 日 GC で failed_alive の edit_job_blobs と孤立文書部品は掃除される（F1 の元アイテムは生存）
        let finished1: i64 = env
            .lib
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "SELECT finished_at FROM jobs WHERE id = ?1",
                    [failed_alive],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_done(&env.gc_at(Some(finished1 + 8 * DAY)));
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_job_blobs"), 0);
        assert!(blob_exists(&env.lib, &hash_f1));

        // 文書部品（edit_objects）が 8 日 GC で消えている場合は NotFound で安全拒否される
        let err_missing_doc = env.jobs.retry(failed_alive).unwrap_err();
        assert!(
            matches!(err_missing_doc, CoreError::NotFound(_)),
            "{err_missing_doc:?}"
        );
        assert_eq!(env.jobs.get(failed_alive).unwrap().state, JobState::Failed);

        // 文書部品が別のバージョンや下書きで生き残っていて、固定素材 F1 も生存している場合は check_retry が
        // edit_job_blobs を再登録して保護を復活させる！
        let (a3, _, _) = env.png(135);
        let (f2, hash_f2, _) = env.png(136);
        let g2 = blend_doc(&[(hash_f2, 0.4, 1, 1)]);
        // A3 に下書きを置いて文書部品を生存させておく
        drafts::save_in(&env.lib, a3, &g2, base_of(&env.lib, a3), None).unwrap();
        let failed_with_doc = env.start(a3, bad_base, SaveAction::Overwrite { graph: g2 });
        assert!(env.jobs.wait_idle(WAIT));
        assert_eq!(
            env.jobs.get(failed_with_doc).unwrap().state,
            JobState::Failed
        );
        let finished2: i64 = env
            .lib
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "SELECT finished_at FROM jobs WHERE id = ?1",
                    [failed_with_doc],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_done(&env.gc_at(Some(finished2 + 8 * DAY)));
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_job_blobs"), 0);
        // check_retry を直接呼んで edit_job_blobs が復活することを確認する
        let input_json = env.jobs.get(failed_with_doc).unwrap().input_json;
        let handler = EditHandler::new(env.engine.clone());
        env.lib
            .db()
            .write(move |tx| handler.check_retry(tx, failed_with_doc, &input_json))
            .unwrap();
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_job_blobs"), 1);
        // 下書きを捨てて元アイテム F2 をゴミ箱から空にしても、再登録された edit_job_blobs が F2 を保護する！
        drafts::discard_in(&env.lib, a3).unwrap();
        trash_and_empty(&env.lib, &[f2]);
        assert!(blob_exists(&env.lib, &hash_f2));

        // さらに 8 日 GC で F2 が消えたあとの再試行は NotFound で安全拒否される
        assert_done(&env.gc_at(Some(finished2 + 16 * DAY)));
        assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_job_blobs"), 0);
        assert!(!blob_exists(&env.lib, &hash_f2));
        let err_missing_blob = env.jobs.retry(failed_with_doc).unwrap_err();
        assert!(
            matches!(err_missing_blob, CoreError::NotFound(_)),
            "{err_missing_blob:?}"
        );
        let _ = f1;
        super::save_tests::assert_consistent(&env.lib);
    }
}

/// 回帰テスト（Critical C1 ＋ Major M2 ＋ Major M3 ＋ Minor 2）：
/// (1) 広色域固定素材追加による `Srgb → DisplayP3` 昇格が 1 Undo 単位で完結し、再追加 noop では昇格しないこと。
/// (2) 広色域入力を含む文書で明示的に `Srgb` を保存→再オープンすると `explicit_color_space` が復元され、
///     別の広色域固定素材を追加しても勝手に `DisplayP3` へ上書きされないこと。
/// (3) `prune_fixed_pool` が Undo/Redo 履歴内の固定素材を解放せず（元アイテム削除後でも `Step::Undo` で正常描画）、
///     履歴外（Redo ブランチの切り捨て後）になって初めて解放すること。
/// (4) 総予算を超える固定素材追加が `EditorError::TooLarge` を返し、音声セッションでは `EditorError::Invalid` で拒否されること。
#[test]
fn s29_editor_fixed_pool_undo_prune_color_space_budget_and_audio_guards() {
    // --- (1) 1 Undo 単位の広色域昇格 ＋ (2) 明示 Srgb 再オープン保護 ＋ (3) prune_fixed_pool 履歴保護 ---
    {
        let env = Env::new();
        let (a, _, _) = env.png(140);
        let p3_1 = display_p3_png(16, 16, 141);
        let (p1, hash_p1) = add_item(&env.lib, &p3_1, "png", "P3スタンプ1");
        let p3_2 = display_p3_png(16, 16, 142);
        let (_p2, hash_p2) = add_item(&env.lib, &p3_2, "png", "P3スタンプ2");

        let eenv = EditorEnv {
            library: &env.lib,
            jobs: &env.jobs,
            engine: &env.engine,
        };
        let vp = Viewport::Image(ImageViewport {
            scale: 1.0,
            interacting: false,
            rect: None,
            frame: 0,
            focus: None,
        });

        let opened = editor::open(
            &eenv,
            &OpenRequest {
                item_id: a,
                from_draft: false,
                flatten_layers: false,
                viewport: vp.clone(),
            },
        )
        .unwrap();
        let sid = opened.session.clone();
        assert_eq!(
            editor::head_graph(&eenv, &sid).unwrap().working_color_space,
            Some(WorkingColorSpace::Srgb)
        );

        // Display P3 固定素材を追加 → 1 操作でスロット追加＋DisplayP3 昇格
        let added =
            editor::add_fixed_input(&eenv, &sid, hash_p1, DecodeOptions::default()).unwrap();
        assert_eq!(added.input_id, InputId(1));
        assert_eq!(
            editor::head_graph(&eenv, &sid).unwrap().working_color_space,
            Some(WorkingColorSpace::DisplayP3)
        );
        let rev_after_add = added.status.rev;

        // 同じ素材を再追加しても pure noop（履歴が増えない）
        let reused =
            editor::add_fixed_input(&eenv, &sid, hash_p1, DecodeOptions::default()).unwrap();
        assert_eq!(reused.status.rev, rev_after_add);

        // たった 1 回の Undo で、固定素材スロット除去と Srgb 復帰が同時に起きる（Major M2）！
        let u1 = editor::step(&eenv, &sid, vec![Step::Undo], &vp).unwrap();
        assert!(u1.rejected.is_none());
        let g_undone = editor::head_graph(&eenv, &sid).unwrap();
        assert_eq!(g_undone.inputs.len(), 1);
        assert_eq!(g_undone.working_color_space, Some(WorkingColorSpace::Srgb));
        assert!(!u1.status.can_undo);

        // Redo 1 回でスロットと DisplayP3 が同時に復活
        let r1 = editor::step(&eenv, &sid, vec![Step::Redo], &vp).unwrap();
        assert!(r1.rejected.is_none());
        let g_redone = editor::head_graph(&eenv, &sid).unwrap();
        assert_eq!(g_redone.inputs.len(), 2);
        assert_eq!(
            g_redone.working_color_space,
            Some(WorkingColorSpace::DisplayP3)
        );

        // C1 検証：元アイテム P1 を削除した上で RemoveUnusedInputs → prune_fixed_pool は Undo 履歴にある P1 を捨てない！
        // （まず下書きを外さないよう P1 をまだ消さず、削除タイミングは Undo 可能なプール保持で確認）
        let rm = editor::step(
            &eenv,
            &sid,
            vec![Step::Commit {
                edit: Edit::RemoveUnusedInputs {},
                mode: CommitMode::Step,
            }],
            &vp,
        )
        .unwrap();
        assert!(rm.rejected.is_none());
        assert_eq!(editor::head_graph(&eenv, &sid).unwrap().inputs.len(), 1);
        // 元アイテム P1 をゴミ箱から完全削除（ディスクから消えてもプールにあれば Undo できる！）
        trash_and_empty(&env.lib, &[p1]);
        assert!(!blob_exists(&env.lib, &hash_p1));

        // Undo 履歴内に P1 があるため prune_fixed_pool は 0 を返し解放しない
        assert_eq!(editor::prune_fixed_pool(&eenv, &sid).unwrap(), 0);
        // Undo して P1 を復活させてもディスク再読込不要で正常描画できる！
        let back_to_p1 = editor::step(&eenv, &sid, vec![Step::Undo], &vp).unwrap();
        assert!(back_to_p1.rejected.is_none());
        assert!(matches!(back_to_p1.view, ViewOutcome::Shown(_)));
        assert_eq!(editor::head_graph(&eenv, &sid).unwrap().inputs.len(), 2);

        // さらに 1 回の Undo して P1 追加前へ戻り、別の編集操作を追加して Redo ブランチを切り捨てると P1 は履歴全体から消える
        editor::step(&eenv, &sid, vec![Step::Undo], &vp).unwrap();
        assert_eq!(editor::prune_fixed_pool(&eenv, &sid).unwrap(), 0); // まだ Redo ブランチに残る
        editor::step(
            &eenv,
            &sid,
            vec![Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "image.flip".into(),
                    v: 1,
                    params: json!({ "axis": "horizontal" }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            }],
            &vp,
        )
        .unwrap();
        // 履歴全体から P1 が消えたので prune_fixed_pool が 1 件解放する！
        assert_eq!(editor::prune_fixed_pool(&eenv, &sid).unwrap(), 1);
        assert_eq!(editor::prune_fixed_pool(&eenv, &sid).unwrap(), 0);
        editor::close(&env.engine, &sid);
        drafts::discard_in(&env.lib, a).unwrap();

        // Major M2（再オープンでの explicit_color_space 復元）：
        // Display P3 元画像を明示的に Srgb へ変更して保存 → 再オープン後に別の P3 固定素材を追加しても Srgb のまま！
        let p3_base_bytes = display_p3_png(16, 16, 143);
        let (p3_item, _) = add_item(&env.lib, &p3_base_bytes, "png", "P3元画像");
        let op = editor::open(
            &eenv,
            &OpenRequest {
                item_id: p3_item,
                from_draft: false,
                flatten_layers: false,
                viewport: vp.clone(),
            },
        )
        .unwrap();
        assert_eq!(
            editor::head_graph(&eenv, &op.session)
                .unwrap()
                .working_color_space,
            Some(WorkingColorSpace::DisplayP3)
        );
        editor::step(
            &eenv,
            &op.session,
            vec![Step::Commit {
                edit: Edit::SetWorkingColorSpace {
                    color_space: Some(WorkingColorSpace::Srgb),
                },
                mode: CommitMode::Step,
            }],
            &vp,
        )
        .unwrap();
        let saved = editor::save(&eenv, &op.session, SaveMode::Overwrite, None).unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        assert_done(&env.jobs.get(saved.job).unwrap());
        editor::close(&env.engine, &op.session);

        // 再オープン：保存した Srgb が読み込まれ、かつ explicit_color_space == true 扱い
        let op2 = editor::open(
            &eenv,
            &OpenRequest {
                item_id: p3_item,
                from_draft: false,
                flatten_layers: false,
                viewport: vp.clone(),
            },
        )
        .unwrap();
        assert_eq!(
            editor::head_graph(&eenv, &op2.session)
                .unwrap()
                .working_color_space,
            Some(WorkingColorSpace::Srgb)
        );
        editor::add_fixed_input(&eenv, &op2.session, hash_p2, DecodeOptions::default()).unwrap();
        assert_eq!(
            editor::head_graph(&eenv, &op2.session)
                .unwrap()
                .working_color_space,
            Some(WorkingColorSpace::Srgb),
            "明示 Srgb で保存した文書を再オープン後に P3 固定素材を追加しても勝手に DisplayP3 へ上書きしない"
        );
        editor::close(&env.engine, &op2.session);
        drafts::discard_in(&env.lib, p3_item).unwrap();
        super::save_tests::assert_consistent(&env.lib);
    }

    // --- (4) 総予算超え TooLarge（Major M3）＋ 音声セッション拒否（Minor 2） ---
    {
        let env = Env::with(FakeEngineFactory::default().with_budget(2 << 20), None);
        let (a, _, _) = env.png(150);
        let big_png = png_sized(1024, 1024, 151); // 4 MiB > 2 MiB 総予算
        let (_, hash_big) = add_item(&env.lib, &big_png, "png", "巨大スタンプ");
        let eenv = EditorEnv {
            library: &env.lib,
            jobs: &env.jobs,
            engine: &env.engine,
        };
        let vp = Viewport::Image(ImageViewport {
            scale: 1.0,
            interacting: false,
            rect: None,
            frame: 0,
            focus: None,
        });
        let opened = editor::open(
            &eenv,
            &OpenRequest {
                item_id: a,
                from_draft: false,
                flatten_layers: false,
                viewport: vp,
            },
        )
        .unwrap();
        let err =
            editor::add_fixed_input(&eenv, &opened.session, hash_big, DecodeOptions::default())
                .unwrap_err();
        assert!(matches!(err, EditorError::TooLarge(_)), "{err:?}");
        editor::close(&env.engine, &opened.session);
        super::save_tests::assert_consistent(&env.lib);
    }
    {
        let env = Env::new();
        let (_, hash_stamp, _) = env.png(152);
        let wav_val = InputGen::Sine {
            rate: 8000,
            channels: 1,
            frames: 800,
            freq: 440,
            loop_range: None,
        }
        .generate()
        .unwrap();
        let (wav_bytes, _) = CodecSet::pinned()
            .encode_bytes(&wav_val, "wav", &json!({}), &NoMonitor)
            .unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let wav_path = src_dir.path().join("short.wav");
        std::fs::write(&wav_path, &wav_bytes).unwrap();
        let imp = start_import(
            &env.jobs,
            &ImportInput {
                paths: vec![wav_path],
                options: ImportOptions::default(),
            },
        )
        .unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        let imp_rec = env.jobs.get(imp).unwrap();
        assert_done(&imp_rec);
        let imp_res: ImportResult =
            serde_json::from_str(imp_rec.result_json.as_deref().unwrap()).unwrap();
        assert_eq!(imp_res.added, 1);
        let audio_id: i64 = env
            .lib
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "SELECT id FROM items WHERE kind = 'audio' LIMIT 1",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        let eenv = EditorEnv {
            library: &env.lib,
            jobs: &env.jobs,
            engine: &env.engine,
        };
        let vp = Viewport::Audio(editor::AudioViewport::idle());
        let opened = editor::open(
            &eenv,
            &OpenRequest {
                item_id: audio_id,
                from_draft: false,
                flatten_layers: false,
                viewport: vp,
            },
        )
        .unwrap();
        let err =
            editor::add_fixed_input(&eenv, &opened.session, hash_stamp, DecodeOptions::default())
                .unwrap_err();
        assert!(matches!(err, EditorError::Invalid { .. }), "{err:?}");
        editor::close(&env.engine, &opened.session);
        super::save_tests::assert_consistent(&env.lib);
    }
}
