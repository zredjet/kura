//! 試聴だけの重ね（M17 段 6。docs/editing.md §18.7）：一時的に外して聞く音（試聴の計画）。文書・rev・取り消しの列を変えず、
//! 外した音はそのノードを外した文書の全体の描画と同じ。外したノードを動かしても `auditionId` は変わらない。長い音声で重い
//! ストリーミング求解が要るときは、表示より先に解き、それまで外していない音（`auditionId` は `samplesId`）。

use kura_engine::Graph;
use kura_engine::doc::NodeId;
use kura_engine::render::region::Area;
use serde_json::json;

use super::audition::{AuditionPhase, AuditionRequest};
use super::serve::{EDIT_DECODER_PREFIX, serve_audition_pcm};
use super::serve_tests::parse_wav;
use super::session_tests::*;
use crate::asset::pcm::PcmError;
use crate::edit::editor::{AudioViewInfo, AudioViewport, CommitMode, Edit, Step, Viewport};

/// 区間 `spans` を描き、ノード `node` を外した音も同じ区間で要求する要求。
fn bypass(node: u32, spans: &[(u64, u64)], work: bool) -> Viewport {
    Viewport::Audio(AudioViewport {
        spans: spans.to_vec(),
        work,
        audition: Some(AuditionRequest {
            bypass: NodeId(node),
            spans: spans.to_vec(),
        }),
        ..AudioViewport::idle()
    })
}

/// ベル 1 つの EQ の引数（8 kHz の音声）。
fn eq(gain: f64) -> serde_json::Value {
    json!({ "bands": [{ "type": "bell", "freq": 1000.0, "gainDb": gain, "q": 1.2 }], "phase": "minimum", "gainDb": 0.0 })
}

/// gain だけの文書。
fn only_gain(db: f64) -> Graph {
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, json!({ "db": db }), 1)
        .unwrap();
    g
}

/// 公開した試聴の値（`id`）の区間 [a, b) が、全体の描画 `want` とサンプルごとに同じ。
fn same_audition(env: &Env, s: &str, id: &str, a: u64, b: u64, want: &kura_engine::value::Audio) {
    let value = env
        .editor(s)
        .published_audition_covering(id, &Area::span(a, b))
        .expect("公開した試聴の値が区間を覆っていない");
    for c in 0..want.channels() {
        let mut x = vec![0.0f32; (b - a) as usize];
        let mut y = vec![0.0f32; (b - a) as usize];
        value.audio_read(c, a, &mut x).unwrap();
        want.read(c, a, &mut y).unwrap();
        assert!(
            x.iter().zip(&y).all(|(p, q)| p.to_bits() == q.to_bits()),
            "試聴 {id} のチャンネル {c} の [{a}, {b}) が全体の描画と違う"
        );
    }
}

fn phase(info: &AudioViewInfo) -> AuditionPhase {
    info.audition.as_ref().expect("試聴の情報がない").phase
}

/// 短い音声：外した音は、そのノードを外した文書の全体の描画と同じで、文書・rev・取り消しの列は変わらない。PCM は
/// `/edit/{s}/audition/{id}/pcm` で取れ、デコーダは `kura-edit/1:{auditionId}`。外したノードの引数を変えても `auditionId` は
/// 変わらず、ほかのノードを変えると変わる。要求に試聴がなくなれば `auditionId` は `samplesId` に戻り、試聴の値は片付く。
#[test]
fn bypass_plays_the_doc_without_the_node_and_leaves_the_doc_alone() {
    let env = Env::new();
    let frames = 6 * C + 17;
    let bytes = noise_wav(8_000, 2, frames, 61);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open(id).session.clone();
    let out = env.step(
        &s,
        vec![
            add(0, "audio.gain", json!({ "db": -3.0 })),
            add(1, "audio.eq", eq(6.0)),
        ],
        &spans(&[]),
    );
    assert_eq!(out.created, vec![NodeId(1), NodeId(2)]);
    let before = out.status.clone();
    let shown = shown_audio(&out.view).clone();
    assert_eq!(shown.audition_id, shown.samples_id, "重ねがなければ同じ");
    assert!(shown.audition.is_none());
    // EQ を外して聞く
    let out = env.step(&s, Vec::new(), &bypass(2, &[], false));
    assert_eq!(out.status, before, "文書・rev・取り消しの列は変わらない");
    assert!(out.doc.nodes.is_empty(), "文書の差分はない");
    let info = shown_audio(&out.view).clone();
    assert_eq!(info.samples_id, shown.samples_id, "表示は文書の値のまま");
    assert_ne!(info.audition_id, info.samples_id);
    assert_eq!(phase(&info), AuditionPhase::Ready);
    assert_eq!(info.audition.as_ref().unwrap().valid, vec![(0, frames)]);
    assert_eq!(info.audition.as_ref().unwrap().node, NodeId(2));
    let want = rendered(&bytes, "wav", &only_gain(-3.0));
    same_audition(&env, &s, &info.audition_id, 0, frames, &want);
    // 配信（区間の PCM とデコーダ）・範囲の外は 416・未知の id は 404
    let w =
        parse_wav(&serve_audition_pcm(&env.engine, &s, &info.audition_id, C, 2 * C + 5).unwrap());
    assert_eq!(
        (w.channels, w.rate, w.start, w.total),
        (2, 8_000, C, frames)
    );
    assert_eq!(
        w.decoder,
        format!("{EDIT_DECODER_PREFIX}{}", info.audition_id)
    );
    let mut left = vec![0.0f32; (C + 5) as usize];
    want.read(0, C, &mut left).unwrap();
    for (a, b) in w.planes[0].iter().zip(&left) {
        assert!(
            (a - b).abs() <= 1.0 / 32_768.0 + 1e-6,
            "PCM が外した音と違う"
        );
    }
    assert!(matches!(
        serve_audition_pcm(&env.engine, &s, &info.audition_id, 0, frames + 1),
        Err(PcmError::OutOfRange { .. })
    ));
    assert!(matches!(
        serve_audition_pcm(&env.engine, &s, "0000000000000000", 0, 1),
        Err(PcmError::NotFound)
    ));
    // 外した EQ の引数を変えても外した音は同じ（表示は変わる）
    let out = env.step(&s, vec![set(2, eq(-9.0))], &bypass(2, &[], false));
    let moved = shown_audio(&out.view).clone();
    assert_ne!(moved.samples_id, info.samples_id);
    assert_eq!(moved.audition_id, info.audition_id);
    // ほかのノード（gain）を変えると外した音も変わる
    let out = env.step(
        &s,
        vec![set(1, json!({ "db": -6.0 }))],
        &bypass(2, &[], false),
    );
    let regained = shown_audio(&out.view).clone();
    assert_ne!(regained.audition_id, info.audition_id);
    same_audition(
        &env,
        &s,
        &regained.audition_id,
        0,
        frames,
        &rendered(&bytes, "wav", &only_gain(-6.0)),
    );
    // 試聴をやめる：id は表示と同じ・試聴の値は片付く
    let out = env.step(&s, Vec::new(), &spans(&[]));
    let ended = shown_audio(&out.view).clone();
    assert_eq!(ended.audition_id, ended.samples_id);
    assert!(ended.audition.is_none());
    assert!(matches!(
        serve_audition_pcm(&env.engine, &s, &regained.audition_id, 0, 1),
        Err(PcmError::NotFound)
    ));
}

/// もう外してあるノードは表示と同じ音（Ready・id は `samplesId`）。文書にないノード・外すと出力の形が変わるノード（mono）は
/// 外せない（Unavailable・id は `samplesId`）。
#[test]
fn bypass_falls_back_to_the_shown_sound_when_it_cannot_change_it() {
    let env = Env::new();
    let frames = 4 * C;
    let bytes = noise_wav(8_000, 2, frames, 62);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open(id).session.clone();
    env.step(
        &s,
        vec![add(0, "audio.eq", eq(3.0)), add(1, "audio.mono", json!({}))],
        &spans(&[]),
    );
    // mono を外すと 2 チャンネルになる：外せない
    let out = env.step(&s, Vec::new(), &bypass(2, &[], false));
    let info = shown_audio(&out.view).clone();
    assert_eq!(phase(&info), AuditionPhase::Unavailable);
    assert_eq!(info.audition_id, info.samples_id);
    // 文書にないノード
    let out = env.step(&s, Vec::new(), &bypass(9, &[], false));
    let info = shown_audio(&out.view).clone();
    assert_eq!(phase(&info), AuditionPhase::Unavailable);
    assert_eq!(info.audition_id, info.samples_id);
    // もう外してある EQ：表示と同じ音
    let off = Step::Commit {
        edit: Edit::SetEnabled {
            node: NodeId(1),
            enabled: false,
        },
        mode: CommitMode::Step,
    };
    let out = env.step(&s, vec![off], &bypass(1, &[], false));
    let info = shown_audio(&out.view).clone();
    assert_eq!(phase(&info), AuditionPhase::Ready);
    assert_eq!(info.audition_id, info.samples_id);
    assert_eq!(info.audition.as_ref().unwrap().valid, info.valid);
}

/// 外して聞いても、出力のラウドネスの結果（`samplesId` で保持する）は「計測しています…」に戻らない。
#[test]
fn bypass_keeps_the_loudness_of_the_shown_sound() {
    let env = Env::new();
    let frames = 6 * C;
    let bytes = noise_wav(8_000, 1, frames, 63);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open(id).session.clone();
    env.step(&s, vec![add(0, "audio.eq", eq(4.0))], &spans(&[]));
    let measured = super::measure::measure(&env.env(), &s).unwrap();
    assert!(matches!(
        measured,
        super::measure::LoudnessState::Ready { .. }
    ));
    let out = env.step(&s, Vec::new(), &bypass(1, &[], false));
    let info = shown_audio(&out.view);
    assert_ne!(info.audition_id, info.samples_id);
    assert_eq!(info.loudness, measured);
}

/// 長い音声（出力が 32 MiB を超える）で、表示も試聴もストリーミング求解が要るとき：バックグラウンド処理の区切りは試聴に先に渡し、試聴が解き終えるまで `auditionId` は
/// `samplesId`（外していない音）。試聴が先に解き終え、そのあと表示も解き終える。外した音は全体の描画と同じ。
#[test]
fn long_audio_solves_the_audition_first() {
    let env = Env::new();
    let frames = 150 * C;
    let bytes = noise_wav(8_000, 1, frames, 64);
    let id = add_audio(&env.lib, &bytes, "wav");
    let view = [(70 * C, 72 * C)];
    let plain = Viewport::Audio(AudioViewport {
        spans: view.to_vec(),
        work: false,
        ..AudioViewport::idle()
    });
    let s = env.open_with(id, plain.clone()).session.clone();
    env.step(
        &s,
        vec![add(0, "audio.gain", json!({ "db": -2.0 }))],
        &plain,
    );
    // EQ を足して解き終える
    env.step(&s, vec![add(1, "audio.eq", eq(4.0))], &plain);
    for _ in 0..200 {
        script(&env, &s, 60);
        let out = env.step(
            &s,
            Vec::new(),
            &Viewport::Audio(AudioViewport {
                work: true,
                ..match plain.clone() {
                    Viewport::Audio(a) => a,
                    Viewport::Image(_) => unreachable!(),
                }
            }),
        );
        if shown_audio(&out.view).solving.is_none() {
            break;
        }
    }
    // 上流の gain を変え（表示は EQ の表を解き直す）、同時に gain を外して聞く（試聴は gain なしの入力で EQ の表を解く）
    let out = env.step(
        &s,
        vec![set(1, json!({ "db": -5.0 }))],
        &bypass(1, &view, false),
    );
    let info = shown_audio(&out.view).clone();
    assert!(info.solving.is_some(), "表示も解いている");
    assert!(matches!(phase(&info), AuditionPhase::Solving(_)));
    assert_eq!(
        info.audition_id, info.samples_id,
        "解き終えるまで外していない音"
    );
    let mut audition_done = None;
    let mut display_done = None;
    for call in 1..=400 {
        script(&env, &s, 40);
        let out = env.step(&s, Vec::new(), &bypass(1, &view, true));
        let info = shown_audio(&out.view).clone();
        if audition_done.is_none() && phase(&info) == AuditionPhase::Ready {
            audition_done = Some((call, info.clone()));
            assert!(info.solving.is_some(), "試聴が先に解き終える");
        }
        if info.solving.is_none() {
            display_done = Some(call);
            break;
        }
    }
    let (call, ready) = audition_done.expect("試聴が解き終わらない");
    let shown_done = display_done.expect("表示が解き終わらない");
    assert!(
        call < shown_done,
        "試聴 {call} 回目・表示 {shown_done} 回目"
    );
    assert_ne!(ready.audition_id, ready.samples_id);
    let mut g = Graph::new_single();
    g.push_linear("audio.eq", 1, eq(4.0), 1).unwrap();
    same_audition(
        &env,
        &s,
        &ready.audition_id,
        70 * C,
        72 * C,
        &rendered(&bytes, "wav", &g),
    );
}

/// 試聴の値は確保の `extra` に数える（外して聞くと増え、やめると戻る。表示の今と直前がそろったあとで比べる）。
#[test]
fn audition_values_count_in_the_lease() {
    let env = Env::new();
    let frames = 6 * C;
    let bytes = noise_wav(8_000, 2, frames, 65);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open(id).session.clone();
    env.step(
        &s,
        vec![
            add(0, "audio.gain", json!({ "db": -2.0 })),
            add(1, "audio.eq", eq(4.0)),
        ],
        &spans(&[]),
    );
    env.step(&s, Vec::new(), &spans(&[]));
    let editor = env.editor(&s);
    let plain = editor.audio_counts().unwrap().extra;
    // EQ を外すと gain の値（描いた値）を試聴に持つ
    env.step(&s, Vec::new(), &bypass(2, &[], false));
    let with = editor.audio_counts().unwrap().extra;
    assert!(
        with >= plain + frames * 2 * 4,
        "試聴の値を数える：{plain} → {with}"
    );
    env.step(&s, Vec::new(), &spans(&[]));
    let after = editor.audio_counts().unwrap().extra;
    assert!(after < with, "やめると戻る：{plain} → {with} → {after}");
}

/// 次のバックグラウンド処理の区切りを、時間ではなくチャンクの数 `n` で区切る。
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

/// 全体の描画に適用したラウドネス（正）。
fn whole_loudness(bytes: &[u8], graph: &Graph) -> super::measure::LoudnessValues {
    use kura_engine::analysis::NoParams;
    use kura_engine::analysis::audio::loudness::LoudnessAnalysis;
    let want = rendered(bytes, "wav", graph);
    let report = kura_engine::Engine::new()
        .unwrap()
        .analyze::<LoudnessAnalysis>(
            &kura_engine::Value::Audio(want),
            &NoParams {},
            &kura_engine::NoMonitor,
        )
        .unwrap();
    super::measure::values_of(&report)
}

fn ready(state: &super::measure::LoudnessState) -> super::measure::LoudnessValues {
    match state {
        super::measure::LoudnessState::Ready { values, .. } => values.clone(),
        other => panic!("計測できていない：{other:?}"),
    }
}

/// 短い音声（M17 段 6 の音量を合わせて聞く）：元（全部のノードを外した計画）と外して聞く音をその場で計測し、どちらも全体の
/// 描画に適用した解析と同じ。元の id は編集しても変わらず（再計測しない）、表示の情報の `inputLoudness`・`audition.loudness`
/// に載る。外して聞いていなければ外して聞く音は計測できない。
#[test]
fn input_and_audition_loudness_are_measured_on_request() {
    use super::measure::{MeasureTarget, measure_target};
    let env = Env::new();
    let frames = 6 * C;
    let bytes = noise_wav(8_000, 1, frames, 66);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open(id).session.clone();
    env.step(
        &s,
        vec![
            add(0, "audio.gain", json!({ "db": -4.0 })),
            add(1, "audio.eq", eq(6.0)),
        ],
        &spans(&[]),
    );
    assert!(matches!(
        measure_target(&env.env(), &s, MeasureTarget::Audition),
        Err(crate::edit::editor::EditorError::Invalid { .. })
    ));
    let input = measure_target(&env.env(), &s, MeasureTarget::Input).unwrap();
    let want_input = whole_loudness(&bytes, &Graph::new_single());
    assert_eq!(ready(&input), want_input);
    // 編集しても元は同じ（保持した結果を返す）
    env.step(&s, vec![set(1, json!({ "db": -9.0 }))], &spans(&[]));
    assert_eq!(
        measure_target(&env.env(), &s, MeasureTarget::Input).unwrap(),
        input
    );
    // 外して聞く音
    env.step(&s, Vec::new(), &bypass(2, &[], false));
    let audition = measure_target(&env.env(), &s, MeasureTarget::Audition).unwrap();
    assert_eq!(ready(&audition), whole_loudness(&bytes, &only_gain(-9.0)));
    let out = env.step(&s, Vec::new(), &bypass(2, &[], false));
    let info = shown_audio(&out.view);
    assert_eq!(info.input_loudness, input);
    assert_eq!(info.audition.as_ref().unwrap().loudness, audition);
}

/// 長い音声：元・外して聞く音の計測は予約してバックグラウンド処理で進め（出力の計測と別に持つ）、表示の出力が替わっても捨てない。
/// 結果は全体の描画に適用した解析と同じ。
#[test]
fn long_input_loudness_runs_beside_the_output() {
    use super::measure::{LoudnessState, MeasureTarget, measure, measure_target};
    let env = Env::new();
    let frames = 130 * C;
    let bytes = noise_wav(8_000, 1, frames, 67);
    let id = add_audio(&env.lib, &bytes, "wav");
    let idle = Viewport::Audio(AudioViewport {
        spans: vec![(0, C)],
        work: false,
        ..AudioViewport::idle()
    });
    let work = Viewport::Audio(AudioViewport {
        spans: vec![(0, C)],
        work: true,
        ..AudioViewport::idle()
    });
    let s = env.open_with(id, idle.clone()).session.clone();
    env.step(&s, vec![add(0, "audio.gain", json!({ "db": -3.0 }))], &idle);
    assert!(matches!(
        measure(&env.env(), &s).unwrap(),
        LoudnessState::Measuring { .. }
    ));
    assert!(matches!(
        measure_target(&env.env(), &s, MeasureTarget::Input).unwrap(),
        LoudnessState::Measuring { .. }
    ));
    // 出力を替えて（確定の表示）出力の途中の計測は捨てても、元の途中の計測は残る
    let out = env.step(&s, vec![set(1, json!({ "db": -5.0 }))], &idle);
    let info = shown_audio(&out.view);
    assert!(matches!(
        info.input_loudness,
        LoudnessState::Measuring { .. }
    ));
    assert_eq!(
        info.loudness,
        LoudnessState::Idle,
        "出力の途中の計測は捨てる"
    );
    assert!(info.work, "元を計測している間はバックグラウンド処理がある");
    let mut got = None;
    for _ in 0..1_000 {
        let out = env.step(&s, Vec::new(), &work);
        let info = shown_audio(&out.view);
        if let LoudnessState::Ready { .. } = info.input_loudness {
            got = Some(info.input_loudness.clone());
            break;
        }
    }
    let got = got.expect("元を計測し終えない");
    assert_eq!(ready(&got), whole_loudness(&bytes, &Graph::new_single()));
}

/// 外して聞いている間にそのノードを文書で外すと表示と同じ音になり、前に公開した試聴の値は片付ける（数え続けない）。
#[test]
fn bypassing_a_node_disabled_in_the_doc_clears_the_audition_values() {
    let env = Env::new();
    let frames = 6 * C;
    let bytes = noise_wav(8_000, 2, frames, 68);
    let id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open(id).session.clone();
    env.step(
        &s,
        vec![
            add(0, "audio.gain", json!({ "db": -2.0 })),
            add(1, "audio.eq", eq(4.0)),
        ],
        &spans(&[]),
    );
    let out = env.step(&s, Vec::new(), &bypass(2, &[], false));
    let shown = shown_audio(&out.view).clone();
    assert_ne!(shown.audition_id, shown.samples_id);
    let off = Step::Commit {
        edit: Edit::SetEnabled {
            node: NodeId(2),
            enabled: false,
        },
        mode: CommitMode::Step,
    };
    let out = env.step(&s, vec![off], &bypass(2, &[], false));
    let info = shown_audio(&out.view);
    assert_eq!(phase(info), AuditionPhase::Ready);
    assert_eq!(info.audition_id, info.samples_id);
    assert!(matches!(
        serve_audition_pcm(&env.engine, &s, &shown.audition_id, 0, 1),
        Err(PcmError::NotFound)
    ));
}

/// 長い音声：止まっていて描く区間がない間も、解き終えた試聴の計画の解析は保持する（表示の描画に追い出されない）。外して聞く
/// のをやめたら、保持したものを戻し、外して聞く音の途中の計測も捨てる（バックグラウンド処理を残さない）。
#[test]
fn long_audition_pins_its_tables_and_cleans_up_when_it_ends() {
    use super::measure::{LoudnessState, MeasureTarget, measure_target};
    let env = Env::new();
    let frames = 150 * C;
    let bytes = noise_wav(8_000, 1, frames, 69);
    let id = add_audio(&env.lib, &bytes, "wav");
    let plain = Viewport::Audio(AudioViewport {
        work: false,
        ..AudioViewport::idle()
    });
    let s = env.open_with(id, plain.clone()).session.clone();
    env.step(
        &s,
        vec![
            add(0, "audio.gain", json!({ "db": -2.0 })),
            add(1, "audio.eq", eq(4.0)),
        ],
        &plain,
    );
    // 表示の EQ の表を解き終える
    let work = Viewport::Audio(AudioViewport {
        work: true,
        ..AudioViewport::idle()
    });
    for _ in 0..200 {
        script(&env, &s, 60);
        if shown_audio(&env.step(&s, Vec::new(), &work).view)
            .solving
            .is_none()
        {
            break;
        }
    }
    // gain を外す（試聴は gain なしの入力で EQ の表を解く）。区間は要求しない（止まっている）
    let mut ready = None;
    for _ in 0..200 {
        script(&env, &s, 60);
        let out = env.step(&s, Vec::new(), &bypass(1, &[], true));
        let info = shown_audio(&out.view).clone();
        if phase(&info) == AuditionPhase::Ready {
            ready = Some(info);
            break;
        }
    }
    let ready = ready.expect("試聴が解き終わらない");
    assert_ne!(ready.audition_id, ready.samples_id);
    let editor = env.editor(&s);
    let pinned: Vec<_> = {
        let guard = editor.lock_state();
        let st = guard.as_ref().unwrap();
        let tables: Vec<_> = st
            .audio
            .as_ref()
            .unwrap()
            .audition
            .tables
            .iter()
            .map(|(k, _, _)| *k)
            .collect();
        let external = st.cache.external_analysis_keys();
        assert!(!tables.is_empty(), "試聴の表を保持する");
        assert!(tables.iter().all(|k| external.contains(k)));
        tables
    };
    // 外して聞く音の計測を予約してから、外して聞くのをやめる
    assert!(matches!(
        measure_target(&env.env(), &s, MeasureTarget::Audition).unwrap(),
        LoudnessState::Measuring { .. }
    ));
    env.step(&s, Vec::new(), &plain);
    let guard = editor.lock_state();
    let st = guard.as_ref().unwrap();
    let a = st.audio.as_ref().unwrap();
    assert!(a.audition.tables.is_empty());
    assert!(
        !a.measure.has_work(&ready.samples_id),
        "外して聞く音の途中の計測は捨てる"
    );
    let external = st.cache.external_analysis_keys();
    let held: Vec<_> = a
        .held
        .as_ref()
        .map(|h| h.tables.iter().map(|(k, _, _)| *k).collect())
        .unwrap_or_default();
    assert!(
        pinned
            .iter()
            .all(|k| !external.contains(k) || held.contains(k)),
        "表示が保持していないものは戻す"
    );
}
