//! スペクトログラム（A38〜。M17 段 8。docs/editing.md §18.4）：表示の要求の `spectro` で、見えている区間を時間の縮小のレベルの
//! タイルで作って公開し、配信がまとめて返す。値は全体の描画に `kura-spec/1` を適用して縮めたものと同じ。

use kura_engine::Graph;
use kura_engine::audio::spec::{SpecChannel, SpecInput, SpecParams};
use serde_json::json;

use super::session_tests::*;
use super::spec::{SpecSide, chan_code, chan_token, serve_spec};
use super::spectro::{SpectroChannels, SpectroInfo, SpectroRequest, pick_level};
use crate::edit::editor::{AudioViewport, Viewport};

/// 出力のスペクトログラムの要求。
fn req(channels: SpectroChannels, width: u32, anchor: Option<u64>) -> SpectroRequest {
    SpectroRequest {
        node: None,
        side: SpecSide::Output,
        channels,
        width,
        anchor,
    }
}

/// 見えている区間 `visible` のスペクトログラムを要求する要求（PCM は先頭の 1 チャンクだけ）。
fn vp(visible: (u64, u64), r: SpectroRequest, work: bool, interacting: bool) -> Viewport {
    Viewport::Audio(AudioViewport {
        visible: Some(visible),
        spans: vec![(0, C)],
        work,
        interacting,
        spectro: Some(r),
        ..AudioViewport::idle()
    })
}

fn script(env: &Env, s: &str, n: u64) {
    env.editor(s)
        .lock_state()
        .as_mut()
        .unwrap()
        .audio
        .as_mut()
        .unwrap()
        .script = Some(n);
}

/// スペクトログラムのためにポートを流した回数（テストの数）。
fn streams(env: &Env, s: &str) -> u64 {
    env.editor(s)
        .lock_state()
        .as_ref()
        .unwrap()
        .audio
        .as_ref()
        .unwrap()
        .spec
        .spectro
        .streams
}

fn spectro(out: &crate::edit::editor::StepOutcome) -> SpectroInfo {
    shown_audio(&out.view)
        .spectro
        .clone()
        .expect("スペクトログラムの状態")
}

/// バックグラウンド処理の区切り（1 回 `n` チャンク）で作り終えるまで要求する。
fn build_all(env: &Env, s: &str, view: &Viewport, n: u64) -> SpectroInfo {
    for _ in 0..40 {
        script(env, s, n);
        let info = spectro(&env.step(s, Vec::new(), view));
        if !info.pending {
            return info;
        }
    }
    panic!("作り終えません");
}

/// 全体の描画にかけた `kura-spec/1` のレベル `level` のタイル `tiles`（チャンネル `chan`）。
fn want_tiles(
    bytes: &[u8],
    graph: &Graph,
    chan: SpecChannel,
    level: u8,
    tiles: &[u64],
) -> Vec<Vec<u8>> {
    let audio = rendered(bytes, "wav", graph);
    let planes: Vec<Vec<f32>> = (0..audio.channels())
        .map(|ch| {
            let mut v = vec![0f32; audio.frames()];
            audio.read(ch, 0, &mut v).unwrap();
            v
        })
        .collect();
    let p = SpecParams::for_rate(audio.rate()).unwrap();
    let input = SpecInput {
        start: 0,
        len: audio.frames() as u64,
        planes: &planes,
    };
    let (per, f) = (p.frames_per_chunk(), p.level_frames(level).unwrap());
    let total = (audio.frames() as u64).div_ceil(C);
    tiles
        .iter()
        .map(|&t| {
            let (c0, c1) = (t * f, ((t + 1) * f).min(total));
            let chunks = p
                .chunks(&input, chan, c0, c1, &kura_engine::NoMonitor)
                .unwrap();
            let cols: Vec<u8> = chunks
                .iter()
                .flat_map(|c| match level {
                    0 => c.data.clone(),
                    l => c.levels[usize::from(l) - 1].clone(),
                })
                .collect();
            let mut out = Vec::new();
            out.extend_from_slice(b"kst1");
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&chan_code(chan).to_le_bytes());
            out.extend_from_slice(&p.rate().to_le_bytes());
            out.extend_from_slice(&(p.n() as u32).to_le_bytes());
            out.extend_from_slice(&(p.hop() as u32).to_le_bytes());
            out.extend_from_slice(&(p.bands().len() as u16).to_le_bytes());
            out.extend_from_slice(&(f as u16).to_le_bytes());
            out.extend_from_slice(&(c0 * per).to_le_bytes());
            out.extend_from_slice(&((cols.len() / p.bands().len()) as u32).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend(cols);
            out
        })
        .collect()
}

fn served(env: &Env, s: &str, key: &str, chan: SpecChannel, level: u8, t: u64) -> Option<Vec<u8>> {
    serve_spec(&env.engine, s, key, &chan_token(chan), level, t).ok()
}

/// A38：長い音声の見えている区間を、幅に合う時間の縮小のレベルで、作り始め位置に近いタイルから作る（編集操作・表示の要求では
/// 2 チャンクまで、残りはバックグラウンド処理の区切りで）。分けたチャンネルはどれもそろったタイルだけを `ready` に出す。配るレベルのタイルは
/// 全体の描画にかけて縮めたものと同じで、要求したレベルより粗いレベルもストアに入る。作っていないレベル・欠けたタイルは 404。
#[test]
fn spectrogram_tiles_match_the_whole_render() {
    let env = Env::new();
    let frames = 150 * C + 77;
    let bytes = noise_wav(8_000, 2, frames, 61);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open_with(id, spans(&[(0, C)])).session.clone();
    let gain = json!({ "db": -3.0 });
    env.step(
        &s,
        vec![add(0, "audio.gain", gain.clone())],
        &spans(&[(0, C)]),
    );
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, gain, 1).unwrap();
    // 20 チャンクを 1,000 画素で：レベル 1（4 フレーム）。タイル 2〜7（チャンク 8〜31）を、20C の近く（タイル 5）から
    let visible = (10 * C, 30 * C);
    let r = req(SpectroChannels::Split, 1_000, Some(20 * C + 5));
    let out = env.step(&s, Vec::new(), &vp(visible, r.clone(), false, false));
    let info = spectro(&out);
    assert_eq!((info.level, info.per_column), (1, 4));
    assert_eq!(
        info.channels,
        vec![SpecChannel::Index(0), SpecChannel::Index(1)]
    );
    assert_eq!(info.port_channels, 2);
    assert_eq!(
        (info.wanted, info.built),
        (24, 2),
        "編集操作の要求は 2 チャンクまで"
    );
    assert!(info.ready.is_empty(), "タイル 5 はまだそろわない");
    assert!(info.pending);
    assert!(shown_audio(&out.view).work, "残りはバックグラウンド処理で");
    let info = build_all(&env, &s, &vp(visible, r, true, false), 8);
    assert_eq!(info.ready, vec![(2, 8)]);
    assert_eq!(info.built, 24);
    for ch in 0..2 {
        let chan = SpecChannel::Index(ch);
        let want = want_tiles(&bytes, &g, chan, 1, &[2, 3, 4, 5, 6, 7]);
        for (t, want) in (2..8).zip(want) {
            assert_eq!(
                served(&env, &s, &info.key, chan, 1, t).expect("配る"),
                want,
                "チャンネル {ch}・タイル {t}"
            );
        }
        // 粗いレベル：レベル 2 のタイル 1（チャンク 16〜31）はそろう。タイル 0（0〜15）は欠ける
        let want = want_tiles(&bytes, &g, chan, 2, &[1]);
        assert_eq!(served(&env, &s, &info.key, chan, 2, 1).unwrap(), want[0]);
        assert!(served(&env, &s, &info.key, chan, 2, 0).is_none());
        assert!(
            served(&env, &s, &info.key, chan, 0, 20).is_none(),
            "細かいレベルは作らない"
        );
    }
    assert!(
        served(&env, &s, &info.key, SpecChannel::Sum, 1, 5).is_none(),
        "要求していないチャンネル"
    );
}

/// A39：チャンネルを分けても、1 つのまとまりはポートを 1 回だけ流す（和と同じ回数）。選べないチャンネルは空で、何も作らない。
#[test]
fn split_streams_the_port_once() {
    let env = Env::new();
    let bytes = noise_wav(8_000, 2, 30 * C, 62);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open_with(id, spans(&[(0, C)])).session.clone();
    let visible = (0, 4 * C);
    // 4 チャンクを広い幅で：レベル 0
    let split = req(SpectroChannels::Split, 100_000, None);
    script(&env, &s, 4);
    let info = spectro(&env.step(&s, Vec::new(), &vp(visible, split, true, false)));
    assert_eq!((info.level, info.ready.clone()), (0, vec![(0, 4)]));
    let once = streams(&env, &s);
    assert!(once >= 1);
    let sum = req(SpectroChannels::One(SpecChannel::Sum), 100_000, None);
    script(&env, &s, 4);
    let info = spectro(&env.step(&s, Vec::new(), &vp(visible, sum, true, false)));
    assert_eq!(info.ready, vec![(0, 4)]);
    assert_eq!(streams(&env, &s), 2 * once, "分けても和と同じ回数");
    // モノラルでない M は選べるが、ない番号は選べない
    let bad = req(SpectroChannels::One(SpecChannel::Index(2)), 100_000, None);
    let info = spectro(&env.step(&s, Vec::new(), &vp(visible, bad, false, false)));
    assert!(info.channels.is_empty());
    assert!(info.ready.is_empty() && !info.pending);
    assert_eq!(info.wanted, 0);
    assert_eq!(streams(&env, &s), 2 * once);
}

/// A40：操作中は、前の要求からキーが変わったポートを作らない（前の画像のまま）。出力の後ろだけを変える編集操作では、変わった区間に
/// 掛からないチャンクの列を前のキーから全レベルでコピーする（値は新しい文書を全体で描いたものと同じ）。全体を変える編集操作ではコピーせず、
/// キーが同じ次の要求から作る。
#[test]
fn interacting_keeps_the_old_key() {
    let env = Env::new();
    let frames = 140 * C;
    let bytes = noise_wav(8_000, 1, frames, 63);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open_with(id, spans(&[(0, C)])).session.clone();
    let fade = |out: u64| json!({ "fadeIn": 0, "fadeOut": out, "curve": "linear" });
    env.step(
        &s,
        vec![
            add(0, "audio.gain", json!({ "db": -1.0 })),
            add(1, "audio.fade", fade(C)),
        ],
        &spans(&[(0, C)]),
    );
    // 16 チャンクを 1,000 画素で：レベル 1。タイル 4〜7（チャンク 16〜31）と、窓の右端の半列（チャンク 32 の先頭のフレームの列）の
    // タイル 8
    let visible = (16 * C, 32 * C);
    let r = req(SpectroChannels::Split, 1_000, None);
    let before = build_all(&env, &s, &vp(visible, r.clone(), true, false), 8);
    assert_eq!((before.level, before.ready.clone()), (1, vec![(4, 9)]));
    // 末尾のフェードを 2 チャンクに（操作中）：キーは変わるが、見えている部分はコピーする
    let out = env.step(
        &s,
        vec![set(2, fade(2 * C))],
        &vp(visible, r.clone(), false, true),
    );
    let after = spectro(&out);
    assert_ne!(after.key, before.key);
    assert_eq!(after.ready, vec![(4, 9)], "操作中でもコピーしたものは出す");
    assert!(!after.pending);
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, json!({ "db": -1.0 }), 1)
        .unwrap();
    g.push_linear("audio.fade", 1, fade(2 * C), 1).unwrap();
    let chan = SpecChannel::Index(0);
    let want = want_tiles(&bytes, &g, chan, 1, &[4, 7]);
    assert_eq!(served(&env, &s, &after.key, chan, 1, 4).unwrap(), want[0]);
    assert_eq!(served(&env, &s, &after.key, chan, 1, 7).unwrap(), want[1]);
    let want = want_tiles(&bytes, &g, chan, 2, &[1]);
    assert_eq!(
        served(&env, &s, &after.key, chan, 2, 1).unwrap(),
        want[0],
        "粗いレベルもコピーする"
    );
    // 全体を変える編集操作（操作中）：コピーせず、作らない
    let out = env.step(
        &s,
        vec![set(1, json!({ "db": -6.0 }))],
        &vp(visible, r.clone(), false, true),
    );
    let changed = spectro(&out);
    assert_ne!(changed.key, after.key);
    assert!(changed.ready.is_empty() && changed.pending);
    assert_eq!(changed.built, 0);
    // 操作中でもキーが前の要求と同じなら作る（編集操作の要求の 2 チャンク）
    let out = env.step(&s, Vec::new(), &vp(visible, r, false, true));
    assert_eq!(spectro(&out).built, 2);
}

/// A41：ノードのポートは、見えている区間を下流の写像（resample）でポートのフレームに写像してからレベルを選ぶ。値はそのノードまでの
/// 文書を全体で描いたものと同じ。
#[test]
fn node_ports_pick_levels_in_port_frames() {
    let env = Env::new();
    let frames = 70 * C;
    let bytes = noise_wav(8_000, 1, frames, 64);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open_with(id, spans(&[(0, C)])).session.clone();
    let gain = json!({ "db": -2.0 });
    env.step(
        &s,
        vec![
            add(0, "audio.gain", gain.clone()),
            add(1, "audio.resample", json!({ "rate": 16_000 })),
        ],
        &spans(&[(0, C)]),
    );
    // 出力（16 kHz）の 40C..56C は gain の出力（8 kHz）の 20C..28C。300 画素で、ポートの 8 チャンクはレベル 1（出力の 16 チャンク
    // ならレベル 2）
    let p = SpecParams::for_rate(8_000).unwrap();
    assert_eq!(pick_level(&p, 8 * C, 300), 1);
    assert_eq!(pick_level(&p, 16 * C, 300), 2);
    let r = SpectroRequest {
        node: Some(kura_engine::doc::NodeId(1)),
        ..req(SpectroChannels::Split, 300, None)
    };
    let info = build_all(&env, &s, &vp((40 * C, 56 * C), r, true, false), 8);
    assert_eq!((info.rate, info.frames, info.level), (8_000, frames, 1));
    assert_eq!((info.map[0].in_rate, info.map[0].out_rate), (8_000, 16_000));
    assert_eq!(info.ready, vec![(5, 8)], "窓の右端の半列のタイル 7 も");
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, gain, 1).unwrap();
    let chan = SpecChannel::Index(0);
    let want = want_tiles(&bytes, &g, chan, 1, &[5, 6]);
    assert_eq!(served(&env, &s, &info.key, chan, 1, 5).unwrap(), want[0]);
    assert_eq!(served(&env, &s, &info.key, chan, 1, 6).unwrap(), want[1]);
    // 連鎖にないノードは状態を返さない（フロントは出力に戻す）
    let gone = SpectroRequest {
        node: Some(kura_engine::doc::NodeId(9)),
        ..req(SpectroChannels::Split, 300, None)
    };
    let out = env.step(&s, Vec::new(), &vp((0, C), gone, false, false));
    assert!(shown_audio(&out.view).spectro.is_none());
}

/// A42：バックグラウンド処理の区切りは、波形のレベルが残っていれば半分ずつ分け合う（残っていなければ全部使う）。
#[test]
fn slices_are_shared_with_the_peaks() {
    let env = Env::new();
    // 長い音声：gain の編集操作で波形のレベルを作り直す
    let bytes = noise_wav(8_000, 2, 150 * C, 65);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open_with(id, spans(&[(0, C)])).session.clone();
    let out = env.step(
        &s,
        vec![add(0, "audio.gain", json!({ "db": -3.0 }))],
        &spans(&[(0, C)]),
    );
    assert!(shown_audio(&out.view).peaks.pending);
    let visible = (0, 32 * C);
    let r = req(SpectroChannels::Split, 1_000, None);
    script(&env, &s, 8);
    let info = spectro(&env.step(&s, Vec::new(), &vp(visible, r.clone(), true, false)));
    assert_eq!(info.built, 4, "波形のレベルと半分ずつ");
    // 操作中は波形のレベル・計測を進めないので分けない（キーが同じなら全部使って作る）
    script(&env, &s, 8);
    let out = env.step(&s, Vec::new(), &vp(visible, r.clone(), true, true));
    assert!(shown_audio(&out.view).peaks.pending);
    assert_eq!(spectro(&out).built, 12, "操作中は分けない");
    // 短い音声（波形のレベルは開いたときにそろう）：全部使う
    let bytes = noise_wav(8_000, 2, 30 * C, 66);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open_with(id, spans(&[(0, C)])).session.clone();
    script(&env, &s, 8);
    let out = env.step(&s, Vec::new(), &vp(visible, r, true, false));
    assert!(!shown_audio(&out.view).peaks.pending);
    assert_eq!(spectro(&out).built, 8);
}

/// 見直しの修正：コピーだけで作らない編集操作（操作中のドラッグ）が、ストアがポートの形を保持する数（16）を超えて続いても、`ready` の
/// タイルは配れる（形を前のキーからコピーするだけだったので、前のキーの形が追い出されると 404 が続いた）。
#[test]
fn copied_tiles_stay_servable_over_many_hands() {
    let env = Env::new();
    let frames = 140 * C;
    let bytes = noise_wav(8_000, 1, frames, 67);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open_with(id, spans(&[(0, C)])).session.clone();
    let fade = |out: u64| json!({ "fadeIn": 0, "fadeOut": out, "curve": "linear" });
    env.step(&s, vec![add(0, "audio.fade", fade(C))], &spans(&[(0, C)]));
    let visible = (16 * C, 32 * C);
    let r = req(SpectroChannels::Split, 1_000, None);
    build_all(&env, &s, &vp(visible, r.clone(), true, false), 8);
    let chan = SpecChannel::Index(0);
    for k in 2..24 {
        // 末尾のフェード（見えている部分の外）を操作中に変える：キーは替わるが、作らずに前のキーからコピーする
        let out = env.step(
            &s,
            vec![set(1, fade(k * C))],
            &vp(visible, r.clone(), false, true),
        );
        let info = spectro(&out);
        assert_eq!(info.built, info.wanted, "{k}: コピーした");
        assert!(!info.ready.is_empty());
        for &(t0, t1) in &info.ready {
            for t in t0..t1 {
                assert!(
                    served(&env, &s, &info.key, chan, info.level, t).is_some(),
                    "{k}: タイル {t} を配れる"
                );
            }
        }
    }
}

/// 見直しの修正：拡大して編集し（作るのは見えている部分だけ）、全体に戻したとき、要求したチャンクの外の列も前の元からコピーし、
/// 作り直すのは変わった部分だけ（元を 1 つしか保持せず、作ったキーを元にした時点で外の列をコピーできなくなり、全体を作り直していた）。
/// コピーして組んだタイルは全体の描画にかけたものと同じ。
#[test]
fn zooming_out_after_an_edit_copies_from_older_bases() {
    let env = Env::new();
    let frames = 140 * C;
    let bytes = noise_wav(8_000, 1, frames, 68);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open_with(id, spans(&[(0, C)])).session.clone();
    let fade = |len: u64| json!({ "fadeIn": len, "fadeOut": 0, "curve": "linear" });
    env.step(&s, vec![add(0, "audio.fade", fade(C))], &spans(&[(0, C)]));
    // 全体（100 画素：いちばん粗いレベル）を作る
    let whole = (0, frames);
    let wide = req(SpectroChannels::Split, 100, None);
    let all = build_all(&env, &s, &vp(whole, wide.clone(), true, false), 64);
    // 先頭の 16 チャンクに拡大して作り、先頭のフェードを 2 チャンクにして作り直す
    let near = (0, 16 * C);
    let fine = req(SpectroChannels::Split, 1_000, None);
    build_all(&env, &s, &vp(near, fine.clone(), true, false), 8);
    env.step(
        &s,
        vec![set(1, fade(2 * C))],
        &vp(near, fine.clone(), false, false),
    );
    let zoomed = build_all(&env, &s, &vp(near, fine, true, false), 8);
    assert_ne!(zoomed.key, all.key);
    // 全体に戻す（操作中の要求）：全部そろっている
    let out = env.step(&s, Vec::new(), &vp(whole, wide, false, true));
    let back = spectro(&out);
    assert_eq!(
        (back.key.as_str(), back.level),
        (zoomed.key.as_str(), all.level)
    );
    assert_eq!(back.built, back.wanted, "{back:?}");
    assert!(!back.pending);
    let mut g = Graph::new_single();
    g.push_linear("audio.fade", 1, fade(2 * C), 1).unwrap();
    let chan = SpecChannel::Index(0);
    let want = want_tiles(&bytes, &g, chan, back.level, &[0]);
    assert_eq!(
        served(&env, &s, &back.key, chan, back.level, 0).unwrap(),
        want[0]
    );
}
