//! エディタの波形のレベル（A8〜A10）：編集操作のたびに公開したレベルが出力を `compute` したものと同じ・バックグラウンド処理で分割に進めても同じ・
//! 修正している間は前のレベルを配る・土台（ライブラリの解析のレベル）・タイルの並びと古い rev。

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::analysis::AnalyzeCx;
use kura_engine::analysis::audio::peaks::{Peaks, PeaksParams, compute};
use kura_engine::analysis::output::AnalysisOutput;
use kura_engine::codec::CodecSet;
use kura_engine::{Graph, Limits, NoMonitor};
use rusqlite::params;
use serde_json::json;

use super::peaks::{serve_peaks, tile_bytes};
use super::session_tests::*;
use crate::edit::editor::{
    AudioViewInfo, AudioViewport, OpenRequest, Step, TileError, Viewport, open,
};
use crate::library::Library;

fn peaks_of(a: &kura_engine::value::Audio) -> Peaks {
    let limits = Limits::default();
    compute(
        a,
        &PeaksParams::default(),
        &AnalyzeCx {
            mon: &NoMonitor,
            limits: &limits,
        },
    )
    .unwrap()
}

/// 公開した今のレベル（rev つき）。
fn published(env: &Env, s: &str, rev: u64) -> Arc<Peaks> {
    env.editor(s).published_peaks(rev).unwrap()
}

/// バックグラウンド処理を、終わるまで再要求する（`work: true`）。レベルの世代と、何回要求したか。
fn work_until_done(env: &Env, s: &str) -> (u64, usize) {
    let (info, i) = work_until_done_info(env, s);
    (info.peaks.rev.unwrap(), i)
}

/// バックグラウンド処理を、終わるまで再要求する（`work: true`）。終えた表示の情報と、何回要求したか。
fn work_until_done_info(env: &Env, s: &str) -> (AudioViewInfo, usize) {
    let vp = Viewport::Audio(AudioViewport {
        visible: Some((0, 10)),
        ..AudioViewport::idle()
    });
    for i in 1..=400 {
        let out = env.step(s, Vec::new(), &vp);
        let info = shown_audio(&out.view);
        if !info.peaks.pending {
            assert!(!info.work);
            return (info.clone(), i);
        }
        assert!(info.work, "修正している間は work");
    }
    panic!("波形のレベルが終わりません");
}

/// ライブラリの解析のジョブが書くレベル（引数は `analysis::plan::peaks_params(frames)`。256 × 4,096 = 1,048,576 フレームを
/// 超えると、細かいレベルがない）。
fn library_peaks_of(a: &kura_engine::value::Audio) -> Peaks {
    let limits = Limits::default();
    let params: PeaksParams =
        serde_json::from_value(crate::analysis::plan::peaks_params(a.frames() as u64)).unwrap();
    compute(
        a,
        &params,
        &AnalyzeCx {
            mon: &NoMonitor,
            limits: &limits,
        },
    )
    .unwrap()
}

/// A8：短い音声は編集操作の中で直し、公開したレベルは出力を `compute` したものと同じ。変わった区間はチャンクに揃う。
#[test]
fn peaks_follow_each_step() {
    let env = Env::new();
    let frames = 3 * C + 17;
    let bytes = noise_wav(8_000, 2, frames, 31);
    let id = add_audio(&env.lib, &bytes, "wav");
    let opened = env.open(id);
    let s = opened.session.clone();
    let info = shown_audio(&opened.outcome.view).clone();
    let mut last = info.peaks.rev.unwrap();
    assert!(!info.peaks.pending);
    assert_eq!(info.peaks.changed, crate::edit::editor::ChangedSpans::All);
    assert_eq!(
        (info.peaks.rate, info.peaks.channels, info.peaks.frames),
        (8_000, 2, frames)
    );
    assert_eq!(info.peaks.bins, vec![256, 1_024, 4_096, 16_384, 65_536]);
    let original = rendered(&bytes, "wav", &Graph::new_single());
    assert_eq!(*published(&env, &s, last), peaks_of(&original));

    let vp = Viewport::audio_idle();
    let mut g = Graph::new_single();
    for (i, (step, params)) in [
        (
            add(
                0,
                "audio.fade",
                json!({ "fadeIn": 900, "fadeOut": 0, "curve": "linear" }),
            ),
            json!({ "fadeIn": 900, "fadeOut": 0, "curve": "linear" }),
        ),
        (
            set(
                1,
                json!({ "fadeIn": C + 9, "fadeOut": 0, "curve": "linear" }),
            ),
            json!({ "fadeIn": C + 9, "fadeOut": 0, "curve": "linear" }),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let out = env.step(&s, vec![step], &vp);
        let info = shown_audio(&out.view).clone();
        let generation = info.peaks.rev.unwrap();
        assert!(generation > last, "編集操作のたびに新しい世代 {i}");
        last = generation;
        assert!(!info.peaks.pending);
        if i == 0 {
            g.push_linear("audio.fade", 1, params, 1).unwrap();
        } else {
            g.nodes[0].params = params;
            let crate::edit::editor::ChangedSpans::Spans(sp) = &info.peaks.changed else {
                panic!("{:?}", info.peaks.changed)
            };
            assert!(
                sp.iter()
                    .all(|(a, b)| a % C == 0 && (b % C == 0 || *b == frames)),
                "{sp:?}"
            );
            assert!(sp.iter().all(|(_, b)| *b <= 2 * C), "{sp:?}");
        }
        let want = rendered(&bytes, "wav", &g);
        assert_eq!(*published(&env, &s, generation), peaks_of(&want), "{i}");
    }
    // 操作中は修正しない（前のレベルのまま pending）
    let moving = Viewport::Audio(AudioViewport {
        interacting: true,
        ..AudioViewport::idle()
    });
    let before = shown_audio(&env.step(&s, Vec::new(), &vp).view).peaks.rev;
    let out = env.step(
        &s,
        vec![set(
            1,
            json!({ "fadeIn": 5, "fadeOut": 0, "curve": "linear" }),
        )],
        &moving,
    );
    let info = shown_audio(&out.view);
    assert!(info.peaks.pending);
    assert_eq!(info.peaks.rev, before, "前のレベルを出す");
    let out = env.step(&s, Vec::new(), &vp);
    assert!(!shown_audio(&out.view).peaks.pending);
}

/// A8：長い音声（編集操作の中で直せる量を超える）はバックグラウンド処理で分割に進め、終えたレベルは `compute` と同じ。修正している間は前のレベルを
/// 配る（古い rev のタイルが取れる）。
#[test]
fn long_peaks_are_rebuilt_in_the_background() {
    let env = Env::new();
    // 8 kHz モノラルで 32 MiB を超える長さ（表示は区間だけ）
    let frames = 130 * C + 5;
    let bytes = noise_wav(8_000, 1, frames, 32);
    let id = add_audio(&env.lib, &bytes, "wav");
    let opened = env.open_with(
        id,
        Viewport::Audio(AudioViewport {
            work: false,
            ..AudioViewport::idle()
        }),
    );
    let s = opened.session.clone();
    let info = shown_audio(&opened.outcome.view);
    assert!(
        info.peaks.pending,
        "130 チャンクは編集操作の中で直せる量を超える"
    );
    assert_eq!(info.peaks.rev, None);
    let (first, asked) = work_until_done(&env, &s);
    assert!(asked >= 1);
    let original = rendered(&bytes, "wav", &Graph::new_single());
    assert_eq!(*published(&env, &s, first), peaks_of(&original));

    // 全体に効く編集操作：バックグラウンドで作り直す間は前のレベルを配る
    let out = env.step(
        &s,
        vec![add(0, "audio.gain", json!({ "db": -6.0 }))],
        &Viewport::Audio(AudioViewport {
            work: false,
            ..AudioViewport::idle()
        }),
    );
    let info = shown_audio(&out.view);
    assert!(info.peaks.pending);
    assert_eq!(info.peaks.rev, Some(first));
    assert!(
        serve_peaks(&env.engine, &s, first, 256, 0).is_ok(),
        "前のレベルを配る"
    );
    let (next, _) = work_until_done(&env, &s);
    assert!(next > first);
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, json!({ "db": -6.0 }), 1)
        .unwrap();
    assert_eq!(
        *published(&env, &s, next),
        peaks_of(&rendered(&bytes, "wav", &g))
    );
    // 前のレベルは直前として残る
    assert!(serve_peaks(&env.engine, &s, first, 65_536, 0).is_ok());
}

/// 解析のレベルのファイルと事実の行を置く（解析のジョブの代わり）。
fn place_analysis(lib: &Library, id: i64, bytes: &[u8], peaks: &Peaks) {
    let (_, stamp) = CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(bytes),
            "wav",
            &Default::default(),
            &Default::default(),
            &NoMonitor,
        )
        .unwrap();
    let hash = *blake3::hash(bytes).as_bytes();
    let path = lib.layout().peaks_path(&crate::library::hex(&hash));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, peaks.to_canonical().unwrap()).unwrap();
    let digest = stamp.value_digest.0.to_vec();
    let decoder = stamp.codec.clone();
    lib.db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO media_facts (blob_id, state, decoder, reproducible, value_digest, facts_v, analyzed_at)
                 SELECT blob_id, 'ok', ?2, 1, ?3, 1, 1 FROM items WHERE id = ?1",
                params![id, decoder, digest],
            )?;
            Ok(())
        })
        .unwrap();
}

/// A9：編集操作を適用していない元はライブラリの解析のレベルを土台にし、開いた瞬間に出す。長い音声のライブラリのレベル（解析のジョブの
/// 引数 `peaks_params(frames)`）は粗いレベルだけなので、それを仮の世代として出し（`bins` は持っているレベルだけ・pending）、
/// 細かいレベルはバックグラウンド処理で全体を作ってから新しい世代で出す。全体に効く編集操作で作り直す。
#[test]
fn library_peaks_are_the_base() {
    let env = Env::new();
    // 256 × 4,096 = 1,048,576 フレームを超える（ライブラリに 256・1,024 のレベルがない）
    let frames = 130 * C + 5;
    let bytes = noise_wav(8_000, 1, frames, 33);
    let id = add_audio(&env.lib, &bytes, "wav");
    let original = rendered(&bytes, "wav", &Graph::new_single());
    let lib_peaks = library_peaks_of(&original);
    let coarse: Vec<u32> = lib_peaks.levels.iter().map(|l| l.bin).collect();
    assert_eq!(
        coarse,
        vec![4_096, 16_384, 65_536],
        "解析のジョブが書くレベル"
    );
    let full = peaks_of(&original);
    assert_eq!(
        lib_peaks.levels[..],
        full.levels[2..],
        "粗いレベルは全レベルの同じレベルと同じ"
    );
    place_analysis(&env.lib, id, &bytes, &lib_peaks);
    let opened = env.open_with(
        id,
        Viewport::Audio(AudioViewport {
            work: false,
            ..AudioViewport::idle()
        }),
    );
    assert!(opened.source.audio.as_ref().unwrap().lazy);
    let s = opened.session.clone();
    let info = shown_audio(&opened.outcome.view);
    assert!(info.peaks.pending, "細かいレベルはバックグラウンドで作る");
    assert_eq!(info.peaks.bins, coarse, "持っているレベルだけを示す");
    assert_eq!(
        (info.peaks.rate, info.peaks.channels, info.peaks.frames),
        (8_000, 1, frames)
    );
    let g0 = info.peaks.rev.expect("開いた瞬間に粗いレベルが出る");
    assert_eq!(*published(&env, &s, g0), lib_peaks);
    assert!(serve_peaks(&env.engine, &s, g0, 4_096, 0).is_ok());
    assert!(matches!(
        serve_peaks(&env.engine, &s, g0, 256, 0),
        Err(TileError::NotFound(_))
    ));
    let (done, _) = work_until_done_info(&env, &s);
    let g1 = done.peaks.rev.unwrap();
    assert!(g1 > g0, "全レベルは新しい世代");
    assert_eq!(done.peaks.bins, vec![256, 1_024, 4_096, 16_384, 65_536]);
    assert_eq!(done.peaks.changed, crate::edit::editor::ChangedSpans::All);
    assert_eq!(*published(&env, &s, g1), full);
    assert_eq!(
        *published(&env, &s, g0),
        lib_peaks,
        "仮のレベルは直前として残る"
    );
    // 操作を足す編集操作は、エンジンの推論が保守的に全体を返すのでバックグラウンドで作り直す
    let idle = Viewport::Audio(AudioViewport {
        work: false,
        ..AudioViewport::idle()
    });
    let out = env.step(
        &s,
        vec![add(
            0,
            "audio.fade",
            json!({ "fadeIn": 100, "fadeOut": 0, "curve": "linear" }),
        )],
        &idle,
    );
    assert!(shown_audio(&out.view).peaks.pending);
    let (rev, _) = work_until_done(&env, &s);
    let mut g = Graph::new_single();
    g.push_linear(
        "audio.fade",
        1,
        json!({ "fadeIn": 100, "fadeOut": 0, "curve": "linear" }),
        1,
    )
    .unwrap();
    assert_eq!(
        *published(&env, &s, rev),
        peaks_of(&rendered(&bytes, "wav", &g))
    );
    // フェードの長さだけを変える編集操作（始まりの 1 チャンク）は編集操作の中で直る
    let out = env.step(
        &s,
        vec![set(
            1,
            json!({ "fadeIn": 300, "fadeOut": 0, "curve": "linear" }),
        )],
        &idle,
    );
    let info = shown_audio(&out.view);
    assert!(!info.peaks.pending, "{:?}", info.peaks);
    let crate::edit::editor::ChangedSpans::Spans(sp) = &info.peaks.changed else {
        panic!("{:?}", info.peaks.changed)
    };
    assert_eq!(sp, &vec![(0, C)]);
    g.nodes[0].params = json!({ "fadeIn": 300, "fadeOut": 0, "curve": "linear" });
    assert_eq!(
        *published(&env, &s, info.peaks.rev.unwrap()),
        peaks_of(&rendered(&bytes, "wav", &g))
    );
    // 全体に効く編集操作はバックグラウンドで作り直す
    let out = env.step(
        &s,
        vec![add(1, "audio.gain", json!({ "db": 3.0 }))],
        &Viewport::Audio(AudioViewport {
            work: false,
            ..AudioViewport::idle()
        }),
    );
    assert!(shown_audio(&out.view).peaks.pending);
    let (rev, _) = work_until_done(&env, &s);
    g.push_linear("audio.gain", 1, json!({ "db": 3.0 }), 2)
        .unwrap();
    assert_eq!(
        *published(&env, &s, rev),
        peaks_of(&rendered(&bytes, "wav", &g))
    );

    // バージョン 0 でも、事実の行のダイジェストが違えば土台にしない
    let other = noise_wav(8_000, 1, 2 * C, 34);
    let oid = add_audio(&env.lib, &other, "wav");
    place_analysis(&env.lib, oid, &bytes, &lib_peaks);
    let opened = env.open(oid);
    let info = shown_audio(&opened.outcome.view);
    assert_eq!(info.peaks.frames, 2 * C, "土台を使わずに作った");
}

/// A9：長い音声の下書き（編集操作のある文書）から開くと、ライブラリの粗いレベル（編集操作の前の波形）を仮の世代で出し、バックグラウンド処理で全体を
/// 作り直して新しい世代で出す。同じ世代のタイルは変わらず、修正し終えたレベルはその rev の出力の `compute`。
#[test]
fn long_draft_shows_the_library_peaks_until_rebuilt() {
    let env = Env::new();
    let frames = 130 * C + 5;
    let bytes = noise_wav(8_000, 1, frames, 37);
    let id = add_audio(&env.lib, &bytes, "wav");
    let lib_peaks = library_peaks_of(&rendered(&bytes, "wav", &Graph::new_single()));
    place_analysis(&env.lib, id, &bytes, &lib_peaks);
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, json!({ "db": -6.0 }), 1)
        .unwrap();
    place_draft(&env.lib, id, &bytes, &g);
    let opened = open_draft(
        &env,
        id,
        Viewport::Audio(AudioViewport {
            work: false,
            ..AudioViewport::idle()
        }),
    );
    let s = opened.session.clone();
    let info = shown_audio(&opened.outcome.view).clone();
    assert!(info.peaks.pending);
    let g0 = info.peaks.rev.unwrap();
    assert_eq!(info.peaks.bins, vec![4_096, 16_384, 65_536]);
    assert_eq!(
        *published(&env, &s, g0),
        lib_peaks,
        "編集操作の前の波形（仮）"
    );
    let mut seen = Generations::default();
    seen.see(&env, &s, g0);
    let (done, _) = work_until_done_info(&env, &s);
    let g1 = done.peaks.rev.unwrap();
    assert_ne!(g1, g0);
    assert_eq!(
        *published(&env, &s, g1),
        peaks_of(&rendered(&bytes, "wav", &g))
    );
    seen.see(&env, &s, g1);
}

/// 公開したレベルのタイルをすべて（`/edit/{s}/{gen}/peaks/{bin}/{tile}` の内容。レベルの世代の今か直前でなければ None）。
fn tiles_of(env: &Env, s: &str, gen_: u64) -> Option<BTreeMap<(u32, u32), Vec<u8>>> {
    let p = env.editor(s).published_peaks(gen_)?;
    let mut out = BTreeMap::new();
    for l in &p.levels {
        for tile in 0.. {
            match serve_peaks(&env.engine, s, gen_, l.bin, tile) {
                Ok(b) => {
                    out.insert((l.bin, tile), b);
                }
                Err(_) => break,
            }
        }
    }
    Some(out)
}

/// レベルの世代ごとに最初に見たタイルを保持し、同じ世代のタイルのバイト列が二度と変わらないことを確認する。
#[derive(Default)]
struct Generations(BTreeMap<u64, BTreeMap<(u32, u32), Vec<u8>>>);

impl Generations {
    /// 今のレベルの世代 `gen_` のタイルを見る（前に見ていれば同じか確認する）。前に見たほかの世代も、まだ配っていれば同じ。
    fn see(&mut self, env: &Env, s: &str, gen_: u64) {
        for (g, tiles) in &self.0 {
            if let Some(now) = tiles_of(env, s, *g) {
                assert_eq!(&now, tiles, "世代 {g} のタイルが変わった");
            }
        }
        let tiles = tiles_of(env, s, gen_).expect("今の世代を配る");
        assert!(!tiles.is_empty());
        self.0.entry(gen_).or_insert(tiles);
    }
}

/// 開くときの表示（操作中）。
fn interacting() -> Viewport {
    Viewport::Audio(AudioViewport {
        interacting: true,
        work: false,
        ..AudioViewport::idle()
    })
}

/// 下書きを置く（バージョン 0 のヘッドに `g` を適用した文書）。
fn place_draft(lib: &Library, id: i64, bytes: &[u8], g: &Graph) {
    let hash = *blake3::hash(bytes).as_bytes();
    crate::edit::drafts::save(
        lib.db(),
        id,
        g,
        crate::edit::Base { hash, version: 0 },
        None,
    )
    .unwrap();
}

fn open_draft(env: &Env, id: i64, viewport: Viewport) -> crate::edit::editor::Opened {
    let opened = open(
        &env.env(),
        &OpenRequest {
            item_id: id,
            viewport,
            from_draft: true,
            flatten_layers: false,
        },
    )
    .unwrap();
    assert!(opened.draft.opened);
    opened
}

/// A9：下書き（編集操作のある文書）から開くと、土台（ライブラリのレベル＝編集操作の前の波形）は仮のレベルとして自分の世代で出し（pending）、
/// 修正し終えたら新しい世代で公開する。同じ世代のタイルのバイト列は二度と変わらず、仮でないレベルはその rev の出力の `compute`。
#[test]
fn draft_base_is_provisional_and_generations_never_change() {
    let env = Env::new();
    let frames = 3 * C + 17;
    let bytes = noise_wav(8_000, 1, frames, 36);
    let id = add_audio(&env.lib, &bytes, "wav");
    // 短い音声のライブラリのレベルは全レベル（解析のジョブの引数がエディタと同じ）なので、部分更新の元にもなる
    let lib_peaks = library_peaks_of(&rendered(&bytes, "wav", &Graph::new_single()));
    assert_eq!(lib_peaks.levels.len(), 5);
    place_analysis(&env.lib, id, &bytes, &lib_peaks);
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, json!({ "db": -6.0 }), 1)
        .unwrap();
    place_draft(&env.lib, id, &bytes, &g);
    // 操作中で開く：編集操作の中で直さないので、土台を仮のレベルとして出す
    let opened = open_draft(&env, id, interacting());
    let s = opened.session.clone();
    let info = shown_audio(&opened.outcome.view).clone();
    assert!(info.peaks.pending, "土台は編集操作の前の波形（仮のレベル）");
    let g0 = info.peaks.rev.unwrap();
    assert_eq!(*published(&env, &s, g0), lib_peaks);
    let mut seen = Generations::default();
    seen.see(&env, &s, g0);
    // 操作を止めると修正し、新しい世代で公開する
    let out = env.step(&s, Vec::new(), &Viewport::audio_idle());
    let info = shown_audio(&out.view).clone();
    assert!(!info.peaks.pending);
    let g1 = info.peaks.rev.unwrap();
    assert_ne!(g1, g0, "修正したレベルは別の世代");
    assert_eq!(
        *published(&env, &s, g1),
        peaks_of(&rendered(&bytes, "wav", &g))
    );
    seen.see(&env, &s, g1);
    // 続く編集操作も、そのたびに新しい世代
    let out = env.step(
        &s,
        vec![add(
            1,
            "audio.fade",
            json!({ "fadeIn": 700, "fadeOut": 0, "curve": "linear" }),
        )],
        &Viewport::audio_idle(),
    );
    let g2 = shown_audio(&out.view).peaks.rev.unwrap();
    assert!(g2 != g1 && g2 != g0);
    g.push_linear(
        "audio.fade",
        1,
        json!({ "fadeIn": 700, "fadeOut": 0, "curve": "linear" }),
        2,
    )
    .unwrap();
    assert_eq!(
        *published(&env, &s, g2),
        peaks_of(&rendered(&bytes, "wav", &g))
    );
    seen.see(&env, &s, g2);
    // 取り消しで同じサンプルに戻っても、レベルは新しい世代で出す（同じ番号を使い回さない）
    let out = env.step(&s, vec![Step::Undo], &Viewport::audio_idle());
    let g3 = shown_audio(&out.view).peaks.rev.unwrap();
    assert!(g3 > g2);
    seen.see(&env, &s, g3);
}

/// A10：`/edit/{s}/{peaks.rev}/peaks/{bin}/{tile}` の内容はタイルの並び。古い世代・ないレベル・範囲の外は 404。
#[test]
fn peaks_tiles_are_served_by_rev() {
    let env = Env::new();
    let frames = 3 * C + 17;
    let bytes = noise_wav(8_000, 2, frames, 35);
    let id = add_audio(&env.lib, &bytes, "wav");
    let opened = env.open(id);
    let s = opened.session.clone();
    let r0 = shown_audio(&opened.outcome.view).peaks.rev.unwrap();
    let p0 = published(&env, &s, r0);
    for (bin, tile) in [(256, 0), (1_024, 0), (65_536, 0)] {
        assert_eq!(
            serve_peaks(&env.engine, &s, r0, bin, tile).unwrap(),
            tile_bytes(&p0, bin, tile).unwrap(),
            "{bin}/{tile}"
        );
    }
    assert!(matches!(
        serve_peaks(&env.engine, &s, r0, 256, 9),
        Err(TileError::NotFound(_))
    ));
    assert!(matches!(
        serve_peaks(&env.engine, &s, r0, 300, 0),
        Err(TileError::NotFound(_))
    ));
    assert!(matches!(
        serve_peaks(&env.engine, "abc", r0, 256, 0),
        Err(TileError::NotFound(_))
    ));
    let vp = Viewport::audio_idle();
    env.step(&s, vec![add(0, "audio.gain", json!({ "db": -1.0 }))], &vp);
    assert!(
        serve_peaks(&env.engine, &s, r0, 256, 0).is_ok(),
        "直前のレベル"
    );
    env.step(&s, vec![set(1, json!({ "db": -2.0 }))], &vp);
    assert!(matches!(
        serve_peaks(&env.engine, &s, r0, 256, 0),
        Err(TileError::NotFound(_))
    ));
}

/// 段 7（F15 の申し送り 3）：波形のレベルの区切りは窓（ストリームの窓 16 チャンク）の途中でもチャンクごとに止める。区切りに渡した
/// チャンクの数だけ流し（窓の途中で止まり）、続きは次の区切りで流す。ランダムな数で区切って組み終えたレベルは `compute` と同じ。
#[test]
fn background_peaks_stop_mid_window_and_resume() {
    use rand_chacha::rand_core::Rng;

    let env = Env::new();
    let frames = 130 * C + 5;
    let bytes = noise_wav(8_000, 1, frames, 37);
    let id = add_audio(&env.lib, &bytes, "wav");
    let idle = Viewport::Audio(AudioViewport {
        work: false,
        ..AudioViewport::idle()
    });
    let s = env.open_with(id, idle.clone()).session.clone();
    let out = env.step(&s, vec![add(0, "audio.gain", json!({ "db": -6.0 }))], &idle);
    assert!(shown_audio(&out.view).peaks.pending);
    let editor = env.editor(&s);
    let missing = || {
        editor
            .lock_state()
            .as_ref()
            .unwrap()
            .audio
            .as_ref()
            .unwrap()
            .peaks
            .missing_chunks()
    };
    let script = |n: u64| {
        editor
            .lock_state()
            .as_mut()
            .unwrap()
            .audio
            .as_mut()
            .unwrap()
            .script = Some(n);
    };
    let total = frames.div_ceil(C) as usize;
    assert_eq!(missing(), Some(total), "編集操作の中では流さない");
    let work = Viewport::Audio(AudioViewport {
        work: true,
        ..AudioViewport::idle()
    });
    // ストリームの窓（16 チャンク）の途中で止まる
    script(3);
    let out = env.step(&s, Vec::new(), &work);
    assert!(shown_audio(&out.view).peaks.pending);
    assert_eq!(missing(), Some(total - 3), "窓の途中で止まる");
    // 渡した数だけ流し、続きから流す
    let mut r = kura_engine::determinism::rng(29);
    let mut left = total - 3;
    let generation = loop {
        let n = 1 + (r.next_u32() % 23) as usize;
        script(n as u64);
        let out = env.step(&s, Vec::new(), &work);
        let info = shown_audio(&out.view);
        match missing() {
            Some(m) => {
                assert_eq!(m, left - n, "渡した数だけ流す");
                assert!(info.peaks.pending);
                left = m;
            }
            None => {
                assert!(n >= left);
                assert!(!info.peaks.pending);
                break info.peaks.rev.unwrap();
            }
        }
    };
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, json!({ "db": -6.0 }), 1)
        .unwrap();
    assert_eq!(
        *published(&env, &s, generation),
        peaks_of(&rendered(&bytes, "wav", &g))
    );
}

/// バックグラウンド処理を進まなくするテストの場：8 kHz モノラル 131 チャンクの WAV に gain を適用して、波形のレベルが残っているエディタ。
struct Stuck {
    env: Env,
    session: String,
    bytes: Vec<u8>,
    path: std::path::PathBuf,
    total: usize,
}

impl Stuck {
    fn open(seed: u64, hold: Option<u64>) -> (Self, Option<kura_engine::budget::Lease>) {
        let env = Env::new();
        let frames = 130 * C + 5;
        let bytes = noise_wav(8_000, 1, frames, seed);
        let id = add_audio(&env.lib, &bytes, "wav");
        let path = env
            .lib
            .layout()
            .content_path(blake3::hash(&bytes).as_bytes(), "wav");
        let budget = env.engine.runtime().unwrap().budget().clone();
        let held = hold.map(|keep| {
            budget
                .try_acquire(
                    budget.total() - keep,
                    kura_engine::budget::Class::Interactive,
                )
                .unwrap()
                .unwrap()
        });
        let idle = Self::viewport(false, false);
        let session = env.open_with(id, idle.clone()).session.clone();
        let out = env.step(
            &session,
            vec![add(0, "audio.gain", json!({ "db": -6.0 }))],
            &idle,
        );
        let info = shown_audio(&out.view);
        assert!(info.peaks.pending);
        assert!(!info.work_stalled, "編集操作の応答には立たない");
        (
            Self {
                env,
                session,
                bytes,
                path,
                total: frames.div_ceil(C) as usize,
            },
            held,
        )
    }

    fn viewport(work: bool, interacting: bool) -> Viewport {
        Viewport::Audio(AudioViewport {
            work,
            interacting,
            ..AudioViewport::idle()
        })
    }

    /// バックグラウンド処理を `n` チャンクの区切りで 1 回要求する。
    fn work(&self, n: u64) -> AudioViewInfo {
        self.with_job(|a| a.script = Some(n));
        let out = self
            .env
            .step(&self.session, Vec::new(), &Self::viewport(true, false));
        shown_audio(&out.view).clone()
    }

    fn with_job<R>(&self, f: impl FnOnce(&mut crate::edit::editor::audio::AudioState) -> R) -> R {
        let editor = self.env.editor(&self.session);
        let mut guard = editor.lock_state();
        f(guard.as_mut().unwrap().audio.as_mut().unwrap())
    }

    fn missing(&self) -> Option<usize> {
        self.with_job(|a| a.peaks.missing_chunks())
    }

    fn warned(&self) -> u32 {
        self.with_job(|a| a.peaks.warned)
    }

    /// 終わるまで要求し（進まない応答はない）、組み終えたレベルが全体の描画のレベルと同じことを確認する。
    fn finish_like_compute(&self) {
        let generation = loop {
            let info = self.work(1_000);
            assert!(!info.work_stalled);
            if !info.peaks.pending {
                break info.peaks.rev.unwrap();
            }
        };
        let mut g = Graph::new_single();
        g.push_linear("audio.gain", 1, json!({ "db": -6.0 }), 1)
            .unwrap();
        assert_eq!(
            *published(&self.env, &self.session, generation),
            peaks_of(&rendered(&self.bytes, "wav", &g))
        );
    }
}

/// 段 7 の検証後の修正（バックグラウンド処理の空回り）：ソースが読めなくなると、波形のレベルは読める箇所まで進み、組みかけを残して止まる。1 チャンクも
/// 進まなかった `work: true` の要求の応答にだけ `work_stalled` が立つ（表示は Shown のまま）。warn は失敗が続く間は最初の 1 回
/// だけ。読めるようになれば続きから進み、組み終えたレベルは `compute` と同じ。
#[test]
fn background_peaks_report_a_stall_while_the_source_cannot_be_read() {
    let (t, _) = Stuck::open(39, None);
    // 先頭から 40 チャンク目の途中までのファイルにする（リーダーは開いたまま）
    std::fs::OpenOptions::new()
        .write(true)
        .open(&t.path)
        .unwrap()
        .set_len(40 * C * 2)
        .unwrap();
    let info = t.work(16);
    assert!(!info.work_stalled, "進んだ");
    assert_eq!(t.missing(), Some(t.total - 16));
    // 次の窓は読め、その次の窓（32..48）で止まる：進んだので立たない
    let info = t.work(1_000);
    assert!(!info.work_stalled, "進んでから止まった");
    assert_eq!(t.missing(), Some(t.total - 32), "組みかけを残す");
    assert_eq!(t.warned(), 1);
    for _ in 0..3 {
        let info = t.work(1_000);
        assert!(info.work_stalled, "1 チャンクも進まない");
        assert!(info.work && info.peaks.pending);
        assert_eq!(t.missing(), Some(t.total - 32));
    }
    assert_eq!(t.warned(), 1, "warn は最初の 1 回だけ");
    // ほかの要求の応答には立たない（バックグラウンド処理を要求していない・操作中）
    for vp in [Stuck::viewport(false, false), Stuck::viewport(true, true)] {
        let out = t.env.step(&t.session, Vec::new(), &vp);
        assert!(!shown_audio(&out.view).work_stalled);
    }
    // 読めるようになれば続きから進む（リーダーは開き直す）
    std::fs::write(&t.path, &t.bytes).unwrap();
    let info = t.work(16);
    assert!(!info.work_stalled);
    assert_eq!(t.missing(), Some(t.total - 48), "続きから");
    t.finish_like_compute();
    assert_eq!(t.warned(), 1);
}

/// 段 7 の検証後の修正（バックグラウンド処理の空回り）：窓の確保が拒否された（「あとにします」）区切りも `work_stalled` で通知し、組みかけは残す。
/// 予算が空けば進む。
#[test]
fn background_peaks_report_a_stall_while_the_budget_refuses() {
    // ソースの LRU（8 MiB）と少しだけを残して埋める
    let (t, held) = Stuck::open(40, Some((8 << 20) + (1 << 20)));
    assert_eq!(t.missing(), Some(t.total));
    for _ in 0..2 {
        let info = t.work(16);
        assert!(info.work_stalled, "予算の拒否で進まない");
        assert!(info.work && info.peaks.pending);
        assert_eq!(t.missing(), Some(t.total));
    }
    assert_eq!(t.warned(), 0, "予算の拒否はエラーでない");
    drop(held);
    let info = t.work(16);
    assert!(!info.work_stalled);
    assert_eq!(t.missing(), Some(t.total - 16));
    t.finish_like_compute();
}

/// バックグラウンド処理が残っていない・終わった応答には立たない（`work` が偽なら `work_stalled` も偽）。
#[test]
fn finished_work_is_not_reported_as_stalled() {
    let (t, _) = Stuck::open(41, None);
    t.finish_like_compute();
    let info = t.work(1_000);
    assert!(!info.work && !info.work_stalled);
}
