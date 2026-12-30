//! 音声エディタの無音自動トリム受け入れテスト（M27 段 3）。
//!
//! - 前後の無音を `pad_ms` / `min_ms` 付きで正確なフレームへ `Dim::Exact` な `audio.trim` 1 手として確定する。
//! - 1 回の Undo / Redo で元の長さと全標本をビット単位で往復復元する。
//! - 全体が無音なら `AllSilent`、削る無音が無ければ `NoChange` を返し、文書・rev・Undo 履歴を一切汚さない。
//! - トリム後に WAV・Ogg Vorbis へストリーム保存（`output_stream` / `EditHandler`）できることを確かめる。
//! - `WHOLE_VIEW_BYTES` を超える長い音声（複数チャンク）でも窓ごとに流して一括解析と完全一致する区間へトリムできる。

use std::sync::Arc;

use kura_engine::doc::{FormatChoice, NodeId};
use kura_engine::session::Edit;
use kura_engine::value::{Audio, AudioMeta};
use kura_engine::{Dim, Shape, Value};
use serde_json::json;

use super::auto_trim::{AutoTrimSilenceOutcome, AutoTrimSilenceParams, auto_trim_silence};
use super::session_tests::*;
use crate::edit::editor::{
    EditorError, ImageViewport, OpenRequest, SaveMode, Step, Viewport, open, save,
};
use crate::edit::versions;
use crate::jobs::JobState;

/// 3 区間（前無音・矩形トーン・後無音）の WAV を作る。
fn padded_tone_wav(rate: u32, lead: usize, body: usize, trail: usize, amp: f32) -> Vec<u8> {
    let total = lead + body + trail;
    let mut left = vec![0.0f32; total];
    let mut right = vec![0.0f32; total];
    for i in 0..body {
        // 0 をまたぐ周期波だと端フレームがたまたま 0 になり得るため、明示的に非ゼロの振幅を置く
        let s = if i % 4 < 2 { amp } else { -amp };
        left[lead + i] = s;
        right[lead + i] = -s;
    }
    let audio = Audio::new(
        rate,
        vec![Arc::new(left), Arc::new(right)],
        AudioMeta::default(),
    )
    .unwrap();
    encode(&Value::Audio(Arc::new(audio)), "wav")
}

/// 公開中または描画済みの音声出力の標本を読む（短い音声）。
fn read_output_samples(env: &Env, session: &str, ch: usize, frames: usize) -> Vec<f32> {
    let ed = env.editor(session);
    let g = ed.lock_state();
    let st = g.as_ref().unwrap();
    let view = st.view.as_ref().unwrap();
    let mut buf = vec![0.0f32; frames];
    view.value().audio_read(ch, 0, &mut buf).unwrap();
    buf
}

#[test]
fn trims_leading_and_trailing_silence_with_pad_and_round_trips_undo_redo() {
    let env = Env::new();
    let rate = 8_000;
    let (lead, body, trail) = (2_000, 4_000, 1_600);
    let total = (lead + body + trail) as u64;
    let bytes = padded_tone_wav(rate, lead, body, trail, 0.5);
    let item_id = add_audio(&env.lib, &bytes, "wav");
    let opened = env.open(item_id);
    let s = opened.session.clone();
    let initial_samples = read_output_samples(&env, &s, 0, total as usize);

    // pad_ms = 50ms (= 400 frames at 8kHz) -> [1600, 6400)
    let outcome = auto_trim_silence(
        &env.env(),
        &s,
        AutoTrimSilenceParams {
            threshold_db: Some(-60.0),
            min_ms: Some(0),
            pad_ms: Some(50),
        },
        &Viewport::audio_idle(),
    )
    .unwrap();
    let AutoTrimSilenceOutcome::Applied {
        start,
        end,
        original_frames,
        trimmed_frames,
        rate: out_rate,
        result,
    } = outcome
    else {
        panic!("expected Applied, got {outcome:?}");
    };
    assert_eq!(out_rate, rate);
    assert_eq!(original_frames, total);
    assert_eq!((start, end), (1_600, 6_400));
    assert_eq!(trimmed_frames, 2_800);
    assert_eq!(result.created.len(), 1);
    assert!(result.status.can_undo);
    let info = shown_audio(&result.view);
    assert_eq!(info.frames, 4_800);
    assert_eq!(info.nodes.len(), 1);
    assert_eq!(info.nodes[0].op, "audio.trim");

    // 出力の形が Dim::Exact であることを検証（ストリーム書き出し可能）
    {
        let ed = env.editor(&s);
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        let shape = st.plan.output_shapes()[0].1;
        assert_eq!(
            shape,
            Shape::Audio {
                rate,
                channels: 2,
                frames: Dim::Exact(4_800),
            }
        );
    }

    let trimmed_samples = read_output_samples(&env, &s, 0, 4_800);
    assert_eq!(trimmed_samples, initial_samples[1_600..6_400]);

    // 同じ条件でもう一度実行すると NoChange（Undo 履歴も rev も増えない）
    let rev_before = result.status.rev;
    let again = auto_trim_silence(
        &env.env(),
        &s,
        AutoTrimSilenceParams {
            threshold_db: Some(-60.0),
            min_ms: Some(0),
            pad_ms: Some(50),
        },
        &Viewport::audio_idle(),
    )
    .unwrap();
    assert!(matches!(again, AutoTrimSilenceOutcome::NoChange));
    let view_after = env.step(&s, Vec::new(), &Viewport::audio_idle());
    assert_eq!(view_after.status.rev, rev_before);

    // 1 回の Undo で元の長さと全標本へビット単位で戻る
    let undone = env.step(&s, vec![Step::Undo], &Viewport::audio_idle());
    assert_eq!(shown_audio(&undone.view).frames, total);
    assert!(!undone.status.can_undo);
    assert!(undone.status.can_redo);
    assert_eq!(
        read_output_samples(&env, &s, 0, total as usize),
        initial_samples
    );

    // 1 回の Redo で再びトリム後の長さと全標本に戻る
    let redone = env.step(&s, vec![Step::Redo], &Viewport::audio_idle());
    assert_eq!(shown_audio(&redone.view).frames, 4_800);
    assert_eq!(read_output_samples(&env, &s, 0, 4_800), trimmed_samples);
}

#[test]
fn all_silent_and_no_silence_are_noops_without_mutating_history() {
    let env = Env::new();
    let rate = 8_000;

    // 1. 全体が無音 -> AllSilent（rev・can_undo 不変）
    let silent_audio = Audio::new(
        rate,
        vec![Arc::new(vec![0.0f32; 4_000])],
        AudioMeta::default(),
    )
    .unwrap();
    let silent_id = add_audio(
        &env.lib,
        &encode(&Value::Audio(Arc::new(silent_audio)), "wav"),
        "wav",
    );
    let opened = env.open(silent_id);
    let s = opened.session.clone();
    let rev0 = opened.outcome.status.rev;
    let out = auto_trim_silence(
        &env.env(),
        &s,
        AutoTrimSilenceParams::default(),
        &Viewport::audio_idle(),
    )
    .unwrap();
    assert!(matches!(out, AutoTrimSilenceOutcome::AllSilent));
    let check = env.step(&s, Vec::new(), &Viewport::audio_idle());
    assert_eq!(check.status.rev, rev0);
    assert!(!check.status.can_undo);
    assert_eq!(shown_audio(&check.view).frames, 4_000);

    // 2. 前後に無音なし -> NoChange（rev・can_undo 不変）
    let tight_bytes = padded_tone_wav(rate, 0, 4_000, 0, 0.5);
    let tight_id = add_audio(&env.lib, &tight_bytes, "wav");
    let opened2 = env.open(tight_id);
    let s2 = opened2.session.clone();
    let rev2 = opened2.outcome.status.rev;
    let out2 = auto_trim_silence(
        &env.env(),
        &s2,
        AutoTrimSilenceParams::default(),
        &Viewport::audio_idle(),
    )
    .unwrap();
    assert!(matches!(out2, AutoTrimSilenceOutcome::NoChange));
    let check2 = env.step(&s2, Vec::new(), &Viewport::audio_idle());
    assert_eq!(check2.status.rev, rev2);
    assert!(!check2.status.can_undo);
    assert_eq!(shown_audio(&check2.view).frames, 4_000);
}

#[test]
fn streaming_save_to_wav_and_ogg_succeeds_after_auto_trim() {
    // Ogg Vorbis のストリーミング書き出しとエディタ取り置きが共存できる予算で検証する
    let env = Env::with(Arc::new(Budgeted(256 << 20)));
    let rate = 44_100;
    let bytes = padded_tone_wav(rate, 8_820, 22_050, 8_820, 0.4);
    let item_id = add_audio(&env.lib, &bytes, "wav");
    let opened = env.open(item_id);
    let s = opened.session.clone();

    let applied = auto_trim_silence(
        &env.env(),
        &s,
        AutoTrimSilenceParams {
            threshold_db: Some(-60.0),
            min_ms: Some(0),
            pad_ms: Some(0),
        },
        &Viewport::audio_idle(),
    )
    .unwrap();
    assert!(matches!(
        applied,
        AutoTrimSilenceOutcome::Applied {
            start: 8_820,
            end: 30_870,
            ..
        }
    ));

    // 1. WAV 上書き保存（output_stream 経路）
    let started = save(&env.env(), &s, SaveMode::Overwrite, None).unwrap();
    env.jobs.start().unwrap();
    assert!(env.jobs.wait_idle(std::time::Duration::from_secs(60)));
    let job = env.jobs.get(started.job).unwrap();
    assert_eq!(job.state, JobState::Done, "{:?}", job.message);
    let head = env
        .lib
        .db()
        .read(|c| versions::head(c, item_id))
        .unwrap()
        .unwrap();
    assert_eq!(head.ext, "wav");

    // sync_save を通して st.saving を解消してから Ogg Vorbis へ別名保存
    let synced = env.step(&s, Vec::new(), &Viewport::audio_idle());
    assert!(synced.status.saving.is_none());

    let started_ogg = save(
        &env.env(),
        &s,
        SaveMode::SaveAs {
            title: "トリム後 Ogg".into(),
            stem: "trimmed_ogg".into(),
        },
        Some(FormatChoice::To {
            format: "ogg".into(),
            options: json!({ "quality": 5 }),
        }),
    )
    .unwrap();
    assert!(env.jobs.wait_idle(std::time::Duration::from_secs(60)));
    let job_ogg = env.jobs.get(started_ogg.job).unwrap();
    assert_eq!(job_ogg.state, JobState::Done, "{:?}", job_ogg.message);
    let result_json: serde_json::Value =
        serde_json::from_str(job_ogg.result_json.as_deref().unwrap()).unwrap();
    assert_eq!(result_json["outcome"], "saved");
}

#[test]
fn streams_long_audio_across_many_chunks_without_loading_whole_into_ram() {
    let env = Env::new();
    // 8 kHz モノラルで WHOLE_VIEW_BYTES (32 MiB) を超える 130 チャンク超（窓 30 回以上）
    let rate = 8_000;
    let lead = (10 * C + 123) as usize;
    let body = (110 * C) as usize;
    let trail = (12 * C + 456) as usize;
    let total = (lead + body + trail) as u64;
    let mut plane = vec![0.0f32; total as usize];
    for i in 0..body {
        plane[lead + i] = if i % 2 == 0 { 0.35 } else { -0.35 };
    }
    let audio = Audio::new(rate, vec![Arc::new(plane)], AudioMeta::default()).unwrap();
    let bytes = encode(&Value::Audio(Arc::new(audio)), "wav");
    let item_id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open_with(item_id, spans(&[(0, C)])).session;

    let outcome = auto_trim_silence(
        &env.env(),
        &s,
        AutoTrimSilenceParams {
            threshold_db: Some(-60.0),
            min_ms: Some(0),
            pad_ms: Some(0),
        },
        &spans(&[(0, C)]),
    )
    .unwrap();
    let AutoTrimSilenceOutcome::Applied {
        start,
        end,
        original_frames,
        trimmed_frames,
        result,
        ..
    } = outcome
    else {
        panic!("expected Applied, got {outcome:?}");
    };
    assert_eq!(original_frames, total);
    assert_eq!(start, lead as u64);
    assert_eq!(end, (lead + body) as u64);
    assert_eq!(trimmed_frames, (lead + trail) as u64);
    assert_eq!(shown_audio(&result.view).frames, body as u64);
}

#[test]
fn rejects_invalid_threshold_provisional_saving_and_image_session() {
    let env = Env::new();
    let bytes = padded_tone_wav(8_000, 1_000, 2_000, 1_000, 0.5);
    let item_id = add_audio(&env.lib, &bytes, "wav");
    let s = env.open(item_id).session;

    // 1. 閾値範囲外 / NaN -> Invalid
    for bad in [f64::NAN, f64::INFINITY, -120.1, 0.1] {
        let err = auto_trim_silence(
            &env.env(),
            &s,
            AutoTrimSilenceParams {
                threshold_db: Some(bad),
                ..Default::default()
            },
            &Viewport::audio_idle(),
        )
        .unwrap_err();
        assert!(matches!(err, EditorError::Invalid { .. }), "{bad}: {err:?}");
    }

    // 2. 仮操作中（provisional）-> Conflict
    env.step(
        &s,
        vec![add(0, "audio.gain", json!({ "db": -3.0 }))],
        &Viewport::audio_idle(),
    );
    env.step(
        &s,
        vec![Step::Preview {
            edit: Edit::SetParams {
                node: NodeId(1),
                params: json!({ "db": -6.0 }),
            },
        }],
        &Viewport::audio_idle(),
    );
    let err_prov = auto_trim_silence(
        &env.env(),
        &s,
        AutoTrimSilenceParams::default(),
        &Viewport::audio_idle(),
    )
    .unwrap_err();
    assert!(matches!(err_prov, EditorError::Conflict(_)), "{err_prov:?}");
    env.step(&s, vec![Step::CancelPreview], &Viewport::audio_idle());

    // 3. 保存中 -> Busy
    let _started = save(&env.env(), &s, SaveMode::Overwrite, None).unwrap();
    let err_saving = auto_trim_silence(
        &env.env(),
        &s,
        AutoTrimSilenceParams::default(),
        &Viewport::audio_idle(),
    )
    .unwrap_err();
    assert!(matches!(err_saving, EditorError::Busy(_)), "{err_saving:?}");

    // 4. 画像セッション -> Invalid
    let img_env = crate::edit::save_tests::Env::new();
    let (img_id, _, _) = img_env.png(1);
    let img_eenv = crate::edit::editor::EditorEnv {
        library: &img_env.lib,
        jobs: &img_env.jobs,
        engine: &img_env.engine,
    };
    let ivp = Viewport::Image(ImageViewport {
        scale: 1.0,
        interacting: false,
        rect: None,
        frame: 0,
        focus: None,
    });
    let opened_img = open(
        &img_eenv,
        &OpenRequest {
            item_id: img_id,
            from_draft: false,
            flatten_layers: false,
            viewport: ivp.clone(),
        },
    )
    .unwrap();
    let err_img = auto_trim_silence(
        &img_eenv,
        &opened_img.session,
        AutoTrimSilenceParams::default(),
        &ivp,
    )
    .unwrap_err();
    assert!(
        matches!(err_img, EditorError::Invalid { .. }),
        "{err_img:?}"
    );
}
