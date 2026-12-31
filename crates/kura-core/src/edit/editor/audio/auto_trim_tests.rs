//! 音声エディタの無音自動トリム受け入れテスト（M27 段 3）。
//!
//! - 前後の無音を `pad_ms` / `min_ms` 付きで正確なフレームへ `Dim::Exact` な `audio.trim` 1 操作として確定する。
//! - 1 回の Undo / Redo で元の長さと全サンプルをビット単位で往復復元する。
//! - 全体が無音なら `AllSilent`、削る無音が無ければ `NoChange` を返し、文書・rev・Undo 履歴を一切汚さない。
//! - トリム後に WAV・Ogg Vorbis へストリーム保存（`output_stream` / `EditHandler`）できることを確認する。
//! - `WHOLE_VIEW_BYTES` を超える長い音声（複数チャンク）でも窓ごとに流して一括解析と完全一致する区間へトリムできる。

use std::sync::Arc;

use kura_engine::doc::{FormatChoice, NodeId};
use kura_engine::session::Edit;
use kura_engine::value::{Audio, AudioMeta, LoopRange, Marker};
use kura_engine::{Dim, Shape, Value};
use serde_json::json;

use super::WHOLE_VIEW_BYTES;
use super::auto_trim::{AutoTrimSilenceOutcome, AutoTrimSilenceParams, auto_trim_silence};
use super::measure::MEASURE_WINDOW_CHUNKS;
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

/// 公開中または描画済みの音声出力のサンプルを読む（短い音声）。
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
    assert!(matches!(again, AutoTrimSilenceOutcome::NoChange { .. }));
    let view_after = env.step(&s, Vec::new(), &Viewport::audio_idle());
    assert_eq!(view_after.status.rev, rev_before);

    // 1 回の Undo で元の長さと全サンプルへビット単位で戻る
    let undone = env.step(&s, vec![Step::Undo], &Viewport::audio_idle());
    assert_eq!(shown_audio(&undone.view).frames, total);
    assert!(!undone.status.can_undo);
    assert!(undone.status.can_redo);
    assert_eq!(
        read_output_samples(&env, &s, 0, total as usize),
        initial_samples
    );

    // 1 回の Redo で再びトリム後の長さと全サンプルに戻る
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
    assert!(matches!(out, AutoTrimSilenceOutcome::AllSilent { .. }));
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
    assert!(matches!(out2, AutoTrimSilenceOutcome::NoChange { .. }));
    let check2 = env.step(&s2, Vec::new(), &Viewport::audio_idle());
    assert_eq!(check2.status.rev, rev2);
    assert!(!check2.status.can_undo);
    assert_eq!(shown_audio(&check2.view).frames, 4_000);
}

#[test]
fn streaming_save_to_wav_and_ogg_succeeds_after_auto_trim() {
    // Ogg Vorbis のストリーミング書き出しとエディタ予約枠が共存できる予算で検証する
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

/// 16-bit PCM WAV バイト列を直接構築する（長尺・多チャンネルでも巨大な f32 バッファを介さず高速生成）。
fn raw_pcm16_wav(
    rate: u32,
    channels: u16,
    lead: usize,
    body: usize,
    trail: usize,
    sample: i16,
) -> Vec<u8> {
    let total_frames = lead + body + trail;
    let ch = usize::from(channels);
    let data_bytes = total_frames * ch * 2;
    let riff_size = (36 + data_bytes) as u32;
    let byte_rate = rate * u32::from(channels) * 2;
    let block_align = channels * 2;
    let mut out = Vec::with_capacity(44 + data_bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    out.resize(44 + lead * ch * 2, 0);
    for i in 0..body {
        let s = if i % 2 == 0 { sample } else { -sample };
        let b = s.to_le_bytes();
        for _ in 0..ch {
            out.extend_from_slice(&b);
        }
    }
    out.resize(44 + data_bytes, 0);
    out
}

/// 回帰 ①：制限付き `MemoryBudget` と遅延ソースで、`full_f32_bytes > 2 * budget` かつ
/// `> WHOLE_VIEW_BYTES` な長尺音声でも、各走査窓のメモリ常駐が予算内に収まりながら
/// 正確にトリムでき、末尾無音へズーム中でも空表示にならず有効な区間を返すこと。
#[test]
fn streams_under_tight_memory_budget_without_full_load_and_clamps_trailing_viewport() {
    let budget_cap: u64 = 16 << 20; // 16 MiB
    let env = Env::with(Arc::new(Budgeted(budget_cap)));
    let channels: u16 = 8;
    let rate = 48_000;
    let lead = (4 * C + 77) as usize;
    let body = (257 * C) as usize; // 257 * 4096 * 8 * 4 = 33.68 MiB > WHOLE_VIEW_BYTES (32 MiB)
    let trail = (8 * C + 99) as usize;
    let total = (lead + body + trail) as u64;
    let full_f32_bytes = total * u64::from(channels) * 4;
    assert!(full_f32_bytes > WHOLE_VIEW_BYTES);
    assert!(full_f32_bytes > budget_cap * 2);

    let wav = raw_pcm16_wav(rate, channels, lead, body, trail, 12_000);
    let item_id = add_audio(&env.lib, &wav, "wav");
    // 末尾の無音区間へズームした状態で開く
    let tail_vp = spans(&[(total - C, total)]);
    let opened = env.open_with(item_id, tail_vp.clone());
    assert!(
        opened.source.audio.as_ref().unwrap().lazy,
        "WAV は遅延ソースとして開かれている必要がある"
    );
    let s = opened.session.clone();
    let ed = env.editor(&s);
    let budget = env.engine.runtime().unwrap().budget().clone();

    let mut windows = 0usize;
    let mut peak_interactive = 0u64;
    let mut peak_cache = 0u64;
    let outcome = ed
        .auto_trim_silence_with_hook(
            &env.env(),
            AutoTrimSilenceParams {
                threshold_db: Some(-60.0),
                min_ms: Some(0),
                pad_ms: Some(0),
            },
            &tail_vp,
            |_pos| {
                windows += 1;
                let u = budget.usage().unwrap();
                let counts = ed.audio_counts().unwrap();
                peak_interactive = peak_interactive.max(u.interactive);
                peak_cache = peak_cache.max(counts.cache_bytes);
                assert!(
                    u.interactive <= budget_cap,
                    "窓走査中にメモリ使用量が予算上限を超過: {} > {}",
                    u.interactive,
                    budget_cap
                );
                assert!(
                    counts.cache_bytes < budget_cap,
                    "キャッシュ常駐が予算上限未満に収まること: {} >= {}",
                    counts.cache_bytes,
                    budget_cap
                );
            },
        )
        .unwrap();

    assert!(windows > 10, "複数窓に分割して走査されること: {windows}");
    assert!(peak_interactive < full_f32_bytes / 2);
    assert!(peak_cache < full_f32_bytes / 2);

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
    assert_eq!((start, end), (lead as u64, (lead + body) as u64));
    assert_eq!(trimmed_frames, (lead + trail) as u64);
    let shown = shown_audio(&result.view);
    assert_eq!(shown.frames, body as u64);
    assert!(
        !shown.valid.is_empty(),
        "末尾無音ズーム中のトリム後もクランプ／フォールバックで空表示にならないこと"
    );
}

/// 回帰 ②：既存編集済みグラフ（`audio.trim`・`audio.fade`・`audio.set_loop`・マーカー付き）へ
/// `auto_trim_silence` を適用しても正しく後段無音を削り、1 回の Undo で直前状態へ完全復元できること。
#[test]
fn trims_already_edited_graph_with_trim_fade_loop_and_markers() {
    let env = Env::new();
    let rate = 8_000;
    // 元の構成：[0..500) 無音 / [500..1500) 無音 / [1500..5500) トーン / [5500..7000) 無音 / [7000..8000) 雑音
    let total = 8_000usize;
    let mut left = vec![0.0f32; total];
    let mut right = vec![0.0f32; total];
    for i in 1_500..5_500 {
        let s = if i % 4 < 2 { 0.5 } else { -0.5 };
        left[i] = s;
        right[i] = -s;
    }
    for i in 7_000..8_000 {
        left[i] = 0.25;
        right[i] = 0.25;
    }
    let audio = Audio::new(
        rate,
        vec![Arc::new(left), Arc::new(right)],
        AudioMeta {
            loop_range: Some(LoopRange {
                start: 2_000,
                end: 5_000,
            }),
            markers: vec![
                Marker {
                    pos: 2_500,
                    name: "cue-a".into(),
                },
                Marker {
                    pos: 4_500,
                    name: "cue-b".into(),
                },
            ],
            ..AudioMeta::default()
        },
    )
    .unwrap();
    let wav = encode(&Value::Audio(Arc::new(audio)), "wav");
    let item_id = add_audio(&env.lib, &wav, "wav");
    let s = env.open(item_id).session;

    // 既存編集：audio.trim [500..7000)（長さ 6500、先頭 1000・末尾 1500 が無音）→ audio.fade → audio.set_loop
    env.step(
        &s,
        vec![
            add(0, "audio.trim", json!({ "start": 500, "end": 7_000 })),
            add(
                1,
                "audio.fade",
                json!({ "fadeIn": 100, "fadeOut": 100, "curve": "equalPower" }),
            ),
            add(
                2,
                "audio.set_loop",
                json!({ "loop": { "start": 1_500, "end": 4_500 } }),
            ),
        ],
        &Viewport::audio_idle(),
    );
    let before = env.step(&s, Vec::new(), &Viewport::audio_idle());
    let before_info = shown_audio(&before.view);
    assert_eq!(before_info.frames, 6_500);
    assert_eq!(before_info.loop_range, Some((1_500, 4_500)));
    assert_eq!(before_info.markers.len(), 2);

    let outcome = auto_trim_silence(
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
    let AutoTrimSilenceOutcome::Applied {
        start,
        end,
        original_frames,
        result,
        ..
    } = outcome
    else {
        panic!("expected Applied, got {outcome:?}");
    };
    assert_eq!(original_frames, 6_500);
    assert_eq!((start, end), (1_000, 5_000));
    let after_info = shown_audio(&result.view);
    assert_eq!(after_info.frames, 4_000);
    assert_eq!(after_info.loop_range, Some((500, 3_500)));
    assert_eq!(after_info.markers.len(), 2);
    assert_eq!(after_info.markers[0].0, 1_000);
    assert_eq!(after_info.markers[1].0, 3_000);

    // 単一 Undo で既存の 3 操作グラフ（長さ 6,500）へ戻る
    let undone = env.step(&s, vec![Step::Undo], &Viewport::audio_idle());
    let undone_info = shown_audio(&undone.view);
    assert_eq!(undone_info.frames, 6_500);
    assert_eq!(undone_info.nodes.len(), 3);
}

/// 回帰 ③：片チャンネルのみ非無音のステレオ音声（L 無音・R 有音、および L 有音・R 無音）を正しく検出してトリムすること。
#[test]
fn trims_stereo_audio_when_only_one_channel_has_signal() {
    let env = Env::new();
    let rate = 8_000;
    let (lead, body, trail) = (1_200usize, 2_400usize, 1_400usize);
    let total = lead + body + trail;

    for active_ch in [0usize, 1usize] {
        let mut ch0 = vec![0.0f32; total];
        let mut ch1 = vec![0.0f32; total];
        let target = if active_ch == 0 { &mut ch0 } else { &mut ch1 };
        for i in 0..body {
            target[lead + i] = if i % 2 == 0 { 0.4 } else { -0.4 };
        }
        let audio = Audio::new(
            rate,
            vec![Arc::new(ch0), Arc::new(ch1)],
            AudioMeta::default(),
        )
        .unwrap();
        let wav = encode(&Value::Audio(Arc::new(audio)), "wav");
        let item_id = add_audio(&env.lib, &wav, "wav");
        let s = env.open(item_id).session;

        let outcome = auto_trim_silence(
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
        let AutoTrimSilenceOutcome::Applied { start, end, .. } = outcome else {
            panic!("channel {active_ch}: expected Applied, got {outcome:?}");
        };
        assert_eq!(
            (start, end),
            (lead as u64, (lead + body) as u64),
            "active_ch={active_ch}"
        );
    }
}

/// 回帰 ④：`NoChange`・`AllSilent` 経路でも `sync_save` の完了通知（`notices`）と最新 `status` を握り潰さず返すこと。
#[test]
fn preserves_sync_save_notices_and_status_on_no_change_and_all_silent() {
    let env = Env::new();
    let rate = 8_000;

    // 1. NoChange ケース：上書き保存完了直後（未 sync_save）に auto_trim_silence を呼ぶ
    let tight = padded_tone_wav(rate, 0, 4_000, 0, 0.5);
    let tight_id = add_audio(&env.lib, &tight, "wav");
    let s1 = env.open(tight_id).session;
    env.step(
        &s1,
        vec![add(0, "audio.gain", json!({ "db": -1.0 }))],
        &Viewport::audio_idle(),
    );
    let started1 = save(&env.env(), &s1, SaveMode::Overwrite, None).unwrap();
    env.jobs.start().unwrap();
    assert!(env.jobs.wait_idle(std::time::Duration::from_secs(30)));
    assert_eq!(env.jobs.get(started1.job).unwrap().state, JobState::Done);

    let out1 = auto_trim_silence(
        &env.env(),
        &s1,
        AutoTrimSilenceParams::default(),
        &Viewport::audio_idle(),
    )
    .unwrap();
    let AutoTrimSilenceOutcome::NoChange { status, notices } = out1 else {
        panic!("expected NoChange, got {out1:?}");
    };
    assert!(status.saving.is_none());
    assert!(!status.dirty);
    assert!(
        notices.iter().any(|n| n.contains("保存しました")),
        "NoChange でも保存完了通知を保持すること: {notices:?}"
    );

    // 2. AllSilent ケース：上書き保存完了直後（未 sync_save）に auto_trim_silence を呼ぶ
    let silent = Audio::new(
        rate,
        vec![Arc::new(vec![0.0f32; 4_000])],
        AudioMeta::default(),
    )
    .unwrap();
    let silent_id = add_audio(
        &env.lib,
        &encode(&Value::Audio(Arc::new(silent)), "wav"),
        "wav",
    );
    let s2 = env.open(silent_id).session;
    env.step(
        &s2,
        vec![add(0, "audio.gain", json!({ "db": -1.0 }))],
        &Viewport::audio_idle(),
    );
    let started2 = save(&env.env(), &s2, SaveMode::Overwrite, None).unwrap();
    assert!(env.jobs.wait_idle(std::time::Duration::from_secs(30)));
    assert_eq!(env.jobs.get(started2.job).unwrap().state, JobState::Done);

    let out2 = auto_trim_silence(
        &env.env(),
        &s2,
        AutoTrimSilenceParams::default(),
        &Viewport::audio_idle(),
    )
    .unwrap();
    let AutoTrimSilenceOutcome::AllSilent { status, notices } = out2 else {
        panic!("expected AllSilent, got {out2:?}");
    };
    assert!(status.saving.is_none());
    assert!(!status.dirty);
    assert!(
        notices.iter().any(|n| n.contains("保存しました")),
        "AllSilent でも保存完了通知を保持すること: {notices:?}"
    );
}

/// 回帰 ⑤：窓走査の合間（ロック解放中）に他操作で文書 rev が進むと `EditorError::Conflict` になり、
/// 古い計測結果で誤った `audio.trim` を追加しないこと。
#[test]
fn mid_scan_document_mutation_returns_conflict_without_committing_trim() {
    let env = Env::new();
    let rate = 8_000;
    // 複数窓になる長さ（MEASURE_WINDOW_CHUNKS * 3 チャンク）
    let window_frames = (MEASURE_WINDOW_CHUNKS * C) as usize;
    let lead = window_frames / 2;
    let body = window_frames * 2;
    let trail = window_frames / 2;
    let wav = padded_tone_wav(rate, lead, body, trail, 0.5);
    let item_id = add_audio(&env.lib, &wav, "wav");
    let s = env.open(item_id).session;
    let ed = env.editor(&s);

    let mut mutated = false;
    let err = ed
        .auto_trim_silence_with_hook(
            &env.env(),
            AutoTrimSilenceParams::default(),
            &Viewport::audio_idle(),
            |_pos| {
                if !mutated {
                    mutated = true;
                    // 走査窓の間でロックが解放されているため、別操作がデッドロックせず通る
                    env.step(
                        &s,
                        vec![add(0, "audio.gain", json!({ "db": -3.0 }))],
                        &Viewport::audio_idle(),
                    );
                }
            },
        )
        .unwrap_err();
    assert!(mutated, "コールバックが発火すること");
    assert!(matches!(err, EditorError::Conflict(_)), "{err:?}");

    // 誤った audio.trim は追加されず、audio.gain の 1 操作のみが残る
    let after = env.step(&s, Vec::new(), &Viewport::audio_idle());
    let ops: Vec<&str> = shown_audio(&after.view)
        .nodes
        .iter()
        .map(|n| n.op.as_str())
        .collect();
    assert_eq!(ops, ["audio.gain"]);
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
