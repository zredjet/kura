//! 固定素材プール（`InputRole::Fixed`）の追加・予算計上・ML ブロブピン同期・不要分解放。

use kura_engine::doc::{DecodeOptions, InputRole as DocRole, WorkingColorSpace};
use kura_engine::monitor::Monitor;
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::session::{CommitMode, Edit};
use kura_engine::{Digest, Value};

use super::{
    Editor, EditorEnv, EditorError, FixedInputAdded, LoadedFixed, SaveKind, State,
    commit_doc_checked, editor_of, layers, settle, source,
};
use kura_core::edit::fixed_format_id;
use kura_core::edit::{EngineRuntime, anchors, versions};
use kura_core::library::{Library, hex, ledger};

/// 台帳のハッシュ `hash` が指す固定の素材（画像・フレーム列）をエディタの固定素材プールへ読み込み、
/// 文書へ `InputRole::Fixed` スロットを追加する（M20 段 7。同一 `(hash, decode)` が既に文書にあれば再利用する）。
/// 作業色空間が自動選定の `Srgb` かつ追加した素材が広色域（Display P3 / Adobe RGB / ProPhoto 等）なら `DisplayP3` へ引き上げる。
pub fn add_fixed_input(
    env: &EditorEnv<'_>,
    session: &str,
    hash: [u8; 32],
    decode: DecodeOptions,
) -> Result<FixedInputAdded, EditorError> {
    let editor = editor_of(env, session)?;
    let db = env.library.db();
    let layout = env.library.layout();
    let (blob_id, ext, _) = db
        .read(|c| ledger::blob_of(c, &hash))?
        .ok_or_else(|| EditorError::NotFound(format!("固定の素材（{}）", hex(&hash))))?;
    let format = fixed_format_id(&ext).ok_or_else(|| EditorError::Invalid {
        message: format!("固定の素材の形式（{ext}）を読めません"),
        issues: Vec::new(),
    })?;
    let options_digest = anchors::options_digest(&decode)?;
    let key = (Digest(hash), options_digest);

    // 既にプールにあるか軽く確認（なければロックの外で読む）。音声セッションは即座に拒否する
    let already_pooled = {
        let guard = editor.lock_state();
        let st = guard.as_ref().ok_or(EditorError::NoSession)?;
        if st.needs_reopen {
            return Err(EditorError::Conflict(
                "バージョンに戻したので、エディタを開き直してください".into(),
            ));
        }
        if st.audio.is_some() {
            return Err(EditorError::Invalid {
                message: "音声のエディタには固定の素材を追加できません".into(),
                issues: Vec::new(),
            });
        }
        st.fixed_pool.contains_key(&key)
    };
    let freshly_loaded = if already_pooled {
        None
    } else {
        let anchor = db
            .read(|c| anchors::find(c, &hash, &options_digest))?
            .map(|a| {
                let path = layout.content_path(&a.hash, &a.ext);
                (a, path)
            });
        let limits = editor.runtime.preview(|e| e.limits().clone());
        let original_path = layout.content_path(&hash, &ext);
        let read = source::read(&source::SourceCx {
            runtime: &editor.runtime,
            codecs: &editor.codecs,
            original: &original_path,
            source: Digest(hash),
            format,
            opts: &decode,
            anchor,
            limits: &limits,
            mon: editor.cancel.as_ref(),
            shape: None,
            check_whole: false,
        })?;
        if !matches!(
            read.value,
            Value::Image(_) | Value::Frames(_) | Value::Font(_) | Value::Lut(_)
        ) {
            return Err(EditorError::Invalid {
                message: "固定の素材として足せるのは画像・フレーム列・フォント・3D LUT だけです"
                    .into(),
                issues: Vec::new(),
            });
        }
        let shape = read.value.shape();
        let input = FingerprintedInput::decoded(read.value, Digest(hash), &read.decoded);
        Some(LoadedFixed {
            input,
            shape,
            blob_id,
            format,
        })
    };

    let mut guard = editor.lock_state();
    if editor.cancel.canceled() {
        return Err(EditorError::Canceled);
    }
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    if st.needs_reopen {
        return Err(EditorError::Conflict(
            "バージョンに戻したので、エディタを開き直してください".into(),
        ));
    }
    if st.audio.is_some() {
        return Err(EditorError::Invalid {
            message: "音声のエディタには固定の素材を追加できません".into(),
            issues: Vec::new(),
        });
    }
    let inserted_into_pool = if let Some(loaded) = freshly_loaded
        && !st.fixed_pool.contains_key(&key)
    {
        register_fixed_external(st, &editor.runtime, &loaded.input.value)?;
        st.fixed_pool.insert(key, loaded);
        true
    } else {
        false
    };
    let shape = st
        .fixed_pool
        .get(&key)
        .map(|f| f.shape)
        .ok_or_else(|| EditorError::Failed("固定の素材プールに値がありません".into()))?;
    // §20.6：作業色空間が自動選定の Srgb で、追加する固定素材が広色域なら同じ 1 Undo 単位の中で DisplayP3 へ自動引き上げする
    let promote_working_color_space = if !st.explicit_color_space
        && st.session.head().working_color_space() == Some(WorkingColorSpace::Srgb)
        && let Some(loaded) = st.fixed_pool.get(&key)
        && kura_engine::imaging::color::default_working_color_space(std::iter::once(
            &loaded.input.value,
        )) == WorkingColorSpace::DisplayP3
    {
        Some(WorkingColorSpace::DisplayP3)
    } else {
        None
    };
    let role = DocRole::Fixed { hash: Digest(hash) };
    let edit = Edit::AddInput {
        role: role.clone(),
        decode: decode.clone(),
        reuse_existing: true,
        promote_working_color_space,
    };
    let head_before = st.session.head_rev();
    let commit_res = editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, edit, CommitMode::Step));
    if let Err(err) = commit_res {
        if inserted_into_pool && let Some(removed) = st.fixed_pool.remove(&key) {
            st.cache.unregister_external(&removed.input.value);
            let _ = st.lease.settle(&mut st.cache);
        }
        return Err(EditorError::from_engine("固定の素材を追加できません", err));
    }
    let input_id = st
        .session
        .head()
        .find_input(&role, &decode)
        .ok_or_else(|| EditorError::Failed("追加した固定の素材スロットが見つかりません".into()))?;
    let draft_wants_head = !editor.autosave.is_off()
        && (st.session.is_dirty() || st.saving.is_some_and(|s| s.kind != SaveKind::Revert));
    let mut ensure_res: Result<(), EditorError> = Ok(());
    let mut head_protected_by_draft = false;
    if st.session.head_rev() != head_before {
        if draft_wants_head {
            match layers::merge::ensure_head_ephemeral_blobs_in_db(
                env.library,
                &editor.codecs,
                st,
                true,
            ) {
                Ok(out) => {
                    if !out.missing_in_db {
                        if !st.ephemeral_fixed_blobs.is_empty() {
                            head_protected_by_draft = editor.schedule_draft_immediate(st);
                        } else {
                            editor.schedule_draft(st);
                            head_protected_by_draft = true;
                        }
                    }
                }
                Err(err) => {
                    ensure_res = Err(err);
                }
            }
        } else if !st.ephemeral_fixed_blobs.is_empty() {
            editor.schedule_draft_immediate(st);
        } else {
            editor.schedule_draft(st);
        }
    } else {
        head_protected_by_draft = draft_wants_head;
    }
    layers::merge::release_unreferenced_ephemeral_blobs(env.library, st, !head_protected_by_draft);
    ensure_res?;
    Ok(FixedInputAdded {
        input_id,
        hash,
        shape,
        status: Editor::status(st),
        doc: Editor::report_doc(st),
    })
}

/// アイテム `item_id` の今の内容を固定の素材としてエディタへ足す（[`add_fixed_input`] のアイテムバージョン）。
pub fn add_fixed_item(
    env: &EditorEnv<'_>,
    session: &str,
    item_id: i64,
    decode: DecodeOptions,
) -> Result<FixedInputAdded, EditorError> {
    let head = env
        .library
        .db()
        .read(|c| versions::head(c, item_id))?
        .ok_or_else(|| EditorError::NotFound(format!("アイテム {item_id}")))?;
    if head.trashed {
        return Err(EditorError::Conflict(
            "ゴミ箱のアイテムは固定の素材として使えません".into(),
        ));
    }
    add_fixed_input(env, session, head.hash, decode)
}

/// 主入力・固定素材プールへ足す外部値をキャッシュへ登録し、予算確保を精算する。
/// 失敗時は登録を取り消す前に総予算超過か（`TooLarge`）一時不足か（`Busy`）を判定してから巻き戻す。
pub(super) fn register_fixed_external(
    st: &mut State,
    runtime: &EngineRuntime,
    value: &Value,
) -> Result<(), EditorError> {
    st.cache.register_external(value);
    if let Err(err) = st.lease.settle(&mut st.cache) {
        let over_total = st.cache.bytes() > runtime.budget().total();
        st.cache.unregister_external(value);
        let _ = st.lease.settle(&mut st.cache);
        return Err(if over_total {
            EditorError::TooLarge(err.to_string())
        } else {
            EditorError::Busy(err.to_string())
        });
    }
    Ok(())
}

/// セッション履歴（`session.referenced_inputs()`）および選択範囲（`selection.referenced_fixed_hashes()`）
/// のいずれからも参照されなくなった ML 固定素材の `BlobPin` を外して返す（解放は必ず `State` ロックの外で行う）。
/// 当該ハッシュが `fixed_pool` に残っていれば同時に `unregister_external` ＋精算して RAM も回収する（M26 段 3）。
pub(super) fn sync_ml_pins(st: &mut State) -> Vec<kura_core::library::BlobPin> {
    if st.ml_pins.is_empty() {
        return Vec::new();
    }
    let mut live: std::collections::BTreeSet<[u8; 32]> = st.selection.referenced_fixed_hashes();
    for slot in st.session.referenced_inputs() {
        if let DocRole::Fixed { hash } = slot.role {
            live.insert(hash.0);
        }
    }
    let stale_hashes: Vec<[u8; 32]> = st
        .ml_pins
        .keys()
        .filter(|h| !live.contains(*h))
        .copied()
        .collect();
    if stale_hashes.is_empty() {
        return Vec::new();
    }
    let mut evicted = Vec::with_capacity(stale_hashes.len());
    let mut pool_removed = false;
    for h in stale_hashes {
        if let Some(pin) = st.ml_pins.remove(&h) {
            evicted.push(pin);
        }
        let digest = Digest(h);
        let keys: Vec<(Digest, [u8; 32])> = st
            .fixed_pool
            .keys()
            .filter(|(d, _)| *d == digest)
            .copied()
            .collect();
        for k in keys {
            if let Some(removed) = st.fixed_pool.remove(&k) {
                st.cache.unregister_external(&removed.input.value);
                pool_removed = true;
            }
        }
    }
    if pool_removed {
        settle(st);
    }
    evicted
}

/// `State` ロックを解放した**外**で退避済み `BlobPin` を drop し、1 件以上外れた場合は未参照 ML 固定素材を即回収する（M26 段 3）。
pub(super) fn drop_ml_pins_outside_lock(library: &Library, pins: Vec<kura_core::library::BlobPin>) {
    if pins.is_empty() {
        return;
    }
    drop(pins);
    if let Err(err) = kura_core::edit::ml_assets::sweep_unreferenced(library) {
        tracing::warn!(%err, "未参照の ML 固定素材を回収できませんでした");
    }
}

/// 履歴全体（Undo・現在・Redo・仮の値）および選択範囲履歴のどこからも参照されていない固定素材プール項目を
/// 明示的に解放する（`unregister_external` ＋確保精算）。解放した件数を返す。
pub fn prune_fixed_pool(env: &EditorEnv<'_>, session: &str) -> Result<usize, EditorError> {
    let editor = editor_of(env, session)?;
    let (count, evicted_pins) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        let mut used = std::collections::BTreeSet::new();
        for slot in st.session.referenced_inputs() {
            if let DocRole::Fixed { hash } = slot.role
                && let Ok(d) = anchors::options_digest(&slot.decode)
            {
                used.insert((hash, d));
            }
        }
        if let Ok(default_opt) = anchors::options_digest(&DecodeOptions::default()) {
            for h in st.selection.referenced_fixed_hashes() {
                used.insert((Digest(h), default_opt));
            }
        }
        let stale: Vec<(Digest, [u8; 32])> = st
            .fixed_pool
            .keys()
            .filter(|k| !used.contains(*k))
            .copied()
            .collect();
        let count = stale.len();
        for key in stale {
            if let Some(removed) = st.fixed_pool.remove(&key) {
                st.cache.unregister_external(&removed.input.value);
            }
        }
        if count > 0 {
            settle(st);
        }
        let evicted = sync_ml_pins(st);
        (count, evicted)
    };
    drop_ml_pins_outside_lock(&editor.library, evicted_pins);
    Ok(count)
}
