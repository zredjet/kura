//! エディタの音声保存（`kura_editor_runtime::save`）と現在コーデックセット連動・FormatUnavailable テスト（S22）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use kura_core_test_support::{
    EditTestEnv as Env, FakeEngineFactory, FakeTools, WAIT, add_audio, assert_consistent,
    assert_done, head, versions_of,
};
use kura_editor_runtime::{
    EditorEnv, EditorError, OpenRequest, SaveMode, SaveStarted, Viewport, open, save,
};
use kura_engine::codec::CodecSet;
use kura_engine::codec::platform::PlatformAacEncoder;
use kura_engine::doc::FormatChoice;
use kura_test_support::testing::platform::FakeAacBackend;
use serde_json::json;

fn save_codecs(tools: &FakeTools) -> CodecSet {
    let mut set = CodecSet::pinned();
    set.add_encoder(Arc::new(PlatformAacEncoder::new(FakeAacBackend::new())))
        .unwrap();
    tools.codecs().add_to(&mut set).unwrap();
    set
}

fn add_mp3(env: &Env) -> i64 {
    let mp3 = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../kura-engine/fixtures/mp3-lame.mp3"),
    )
    .unwrap();
    add_audio(&env.lib, &mp3, "mp3", "mp3 の声").0
}

fn open_editor(env: &Env, item: i64) -> String {
    open(
        &EditorEnv {
            storage: env.lib.editor_storage(),
            jobs: &env.jobs,
            engine: &env.engine,
        },
        &OpenRequest {
            item_id: item,
            viewport: Viewport::audio_idle(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap()
    .session
}

fn editor_save(
    env: &Env,
    session: &str,
    mode: SaveMode,
    format: Option<FormatChoice>,
) -> Result<SaveStarted, EditorError> {
    save(
        &EditorEnv {
            storage: env.lib.editor_storage(),
            jobs: &env.jobs,
            engine: &env.engine,
        },
        session,
        mode,
        format,
    )
}

fn edit_jobs(env: &Env) -> i64 {
    env.count("SELECT count(*) FROM jobs WHERE kind = 'edit'")
}

/// エディタの保存の FormatUnavailable は、開いたときの組ではなく今のコーデックセット（保存のジョブと同じ）で確認する。
#[test]
fn editor_save_checks_the_current_codecs() {
    let codecs = Arc::new(Mutex::new(CodecSet::pinned()));
    let env = Env::with(FakeEngineFactory::with_codecs(codecs.clone()));
    let item = add_mp3(&env);
    let session = open_editor(&env, item);
    let r = editor_save(&env, &session, SaveMode::Overwrite, None);
    assert!(
        matches!(&r, Err(EditorError::FormatUnavailable { format, .. }) if format == "mp3"),
        "{:?}",
        r.err()
    );
    let tools = FakeTools::new("exit 1", "exit 1", "cksum > \"$out\"");
    *codecs.lock().unwrap() = save_codecs(&tools);
    env.engine.reload_codecs();
    let started = editor_save(&env, &session, SaveMode::Overwrite, None).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(started.job).unwrap());
    assert_eq!(head(&env.lib, item).ext, "mp3");
    *codecs.lock().unwrap() = CodecSet::pinned();
    env.engine.reload_codecs();
    let jobs = edit_jobs(&env);
    let r = editor_save(&env, &session, SaveMode::Overwrite, None);
    assert!(
        matches!(&r, Err(EditorError::FormatUnavailable { .. })),
        "{:?}",
        r.err()
    );
    assert_eq!(edit_jobs(&env), jobs, "拒否したのに保存を投入した");
    assert_consistent(&env.lib);
}

/// S22（エディタの保存の経路）：mp3 の元を固定の段のセット（ffmpeg なし）で開き、元の形式のまま上書きしようとすると
/// `editor::save` が `FormatUnavailable{format: "mp3", fallback: Some("ogg")}` を返し、保存のジョブを投入しない。
#[test]
fn s22_editor_save_refuses_mp3_without_ffmpeg() {
    let env = Env::with(
        FakeEngineFactory::with_codecs(Arc::new(Mutex::new(CodecSet::pinned())))
            .with_budget(1 << 30),
    );
    let item = add_mp3(&env);
    let session = open_editor(&env, item);
    match editor_save(&env, &session, SaveMode::Overwrite, None) {
        Err(EditorError::FormatUnavailable { format, fallback }) => {
            assert_eq!((format.as_str(), fallback.as_deref()), ("mp3", Some("ogg")));
        }
        other => panic!("{:?}", other.map(|s| s.job)),
    }
    let r = editor_save(
        &env,
        &session,
        SaveMode::SaveAs {
            title: "別名".into(),
            stem: "別名".into(),
        },
        None,
    );
    assert!(
        matches!(&r, Err(EditorError::FormatUnavailable { .. })),
        "{:?}",
        r.err()
    );
    assert_eq!(edit_jobs(&env), 0, "拒否したのに保存を投入した");
    assert_eq!(versions_of(&env.lib, item).len(), 0);
    let started = editor_save(
        &env,
        &session,
        SaveMode::Overwrite,
        Some(FormatChoice::To {
            format: "ogg".into(),
            options: json!({}),
        }),
    )
    .unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(started.job).unwrap());
    assert_eq!(head(&env.lib, item).ext, "ogg");
    let started = editor_save(&env, &session, SaveMode::Revert { to: 0 }, None).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(started.job).unwrap());
    assert_eq!(head(&env.lib, item).ext, "mp3");
    assert_consistent(&env.lib);
}
