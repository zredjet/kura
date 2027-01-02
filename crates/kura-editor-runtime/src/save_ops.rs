//! 保存・レイヤー付き PSD 書き出し・下書き破棄・レシピ見本・色空間リセット判定。

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError};

use kura_engine::doc::{FormatChoice, InputId, InputRole as DocRole, NodeId, PortRef};
use kura_engine::monitor::CancelFlag;
use kura_engine::session::{CommitMode, Edit};
use kura_engine::{Graph, Shape};

use super::{
    AudioLength, AudioLengths, Editor, EditorEnv, EditorError, PsdExportResult, RecipeSample,
    SaveKind, SaveMode, SaveStarted, Saving, State, VersionSummary, commit_doc_checked, editor_of,
    layers, settle,
};
use kura_core::CoreError;
use kura_core::edit::export_psd::export_graph_to_psd_file;
use kura_core::edit::save::{SaveAction, SaveRequest};
use kura_core::edit::storage::EditorStorage;
use kura_core::edit::versions::{FileState, VersionKind};
use kura_core::edit::{EngineRuntime, anchors};
use kura_core::import::format_id;

/// 開いているエディタの確定頭（未保存編集を含む）をレイヤー付き PSD として `path` へ原子的に書き出す
/// （M22 段 4。docs/editing.md §22.5）。セッションの `rev`・`dirty`・履歴・下書きは一切変更しない。
pub fn export_psd(
    env: &EditorEnv<'_>,
    session: &str,
    path: &std::path::Path,
) -> Result<PsdExportResult, EditorError> {
    let dest = env.storage.check_export_path(path)?;
    let editor = editor_of(env, session)?;
    if editor.recipe.is_some() {
        return Err(EditorError::Invalid {
            message: "レシピの見本からは PSD を書き出せません".into(),
            issues: Vec::new(),
        });
    }

    // 同一セッションでの二重書き出しを防ぎつつ、中止口（cancel_export_psd）とエディタ閉鎖の両方で止められるようにする
    let export_cancel = Arc::new(CancelFlag::default());
    {
        let mut slot = editor
            .psd_export_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            return Err(EditorError::Busy("PSD の書き出しを実行中です".into()));
        }
        *slot = Some(Arc::clone(&export_cancel));
    }
    struct ExportCancelGuard<'a>(&'a Editor);
    impl Drop for ExportCancelGuard<'_> {
        fn drop(&mut self) {
            {
                let mut slot = self
                    .0
                    .psd_export_cancel
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                *slot = None;
            }
            // 書き出し前に一時縮小したキャッシュ上限を通常の望む上限へ戻す
            let mut guard = self.0.lock_state();
            if let Some(st) = guard.as_mut() {
                settle(st);
            }
        }
    }
    let _guard = ExportCancelGuard(&editor);

    // ロックを短時間だけ保持して追い出し可能キャッシュと空上限分を解放・予算返却し（監査 C1(b)）、
    // 確定頭のスナップショット（Arc 共有なので画素コピー 0 B）を取り出して即解放する
    let (graph, output, inputs, shapes) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        editor.evict_reclaimable_caches(st, None, true);
        let head = st.session.head();
        (
            head.to_graph(),
            st.output,
            st.inputs_for_head(),
            st.shapes_for(head),
        )
    };

    struct PairMonitor<'a> {
        a: &'a CancelFlag,
        b: &'a CancelFlag,
    }
    impl kura_engine::Monitor for PairMonitor<'_> {
        fn canceled(&self) -> bool {
            self.a.canceled() || self.b.canceled()
        }
    }
    let mon = PairMonitor {
        a: editor.cancel.as_ref(),
        b: export_cancel.as_ref(),
    };
    export_graph_to_psd_file(
        &editor.runtime,
        &graph,
        output,
        &inputs,
        &shapes,
        &dest,
        kura_engine::budget::Class::Interactive,
        0,
        &mon,
    )
    .map_err(|e| EditorError::from_engine("レイヤー付き PSD を書き出せません", e))
}

/// 実行中のエディタ PSD 書き出しを中止する（実行中でなければ何もしない）。
pub fn cancel_export_psd(env: &EditorEnv<'_>, session: &str) -> bool {
    let Ok(editor) = editor_of(env, session) else {
        return false;
    };
    let slot = editor
        .psd_export_cancel
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(flag) = slot.as_ref() {
        flag.cancel();
        true
    } else {
        false
    }
}

/// 保存を投入する（モジュールの説明）。`format` を渡すと、先に出力の形式を変える編集操作を確定する（取り消せる）。
pub fn save(
    env: &EditorEnv<'_>,
    session: &str,
    mode: SaveMode,
    format: Option<FormatChoice>,
) -> Result<SaveStarted, EditorError> {
    let editor = editor_of(env, session)?;
    if editor.recipe.is_some() {
        return Err(EditorError::Invalid {
            message: "レシピの見本はアイテムに保存できません（レシピを保存してください）".into(),
            issues: Vec::new(),
        });
    }
    let mut guard = editor.lock_state();
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    let mut notices = Vec::new();
    editor.sync_save(env, st, &mut notices);
    if st.needs_reopen {
        return Err(EditorError::Conflict(
            "バージョンに戻したので、エディタを開き直してください".into(),
        ));
    }
    if let Some(s) = st.saving {
        return Err(EditorError::Busy(format!(
            "前の保存（ジョブ {}）が終わるまで待ってください",
            s.job
        )));
    }
    // このエディタを開く前に投入した同じアイテムの保存（閉じて開き直したとき）も、形式を変える編集操作を確定する前に拒否する（投入するときにも
    // 同じトランザクションで再確認する）
    if let Some(job) = env.storage.pending_save(editor.item_id)? {
        return Err(EditorError::Busy(format!(
            "前の保存（ジョブ {job}）が終わるまで待ってください"
        )));
    }
    let revert = matches!(mode, SaveMode::Revert { .. });
    if let Some(format) = format.filter(|_| !revert) {
        let out = st
            .session
            .head()
            .outputs()
            .first()
            .cloned()
            .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
        if out.format != format {
            let edit = Edit::SetOutput {
                output: out.id,
                format,
                quantize: out.quantize,
                expand: out.expand,
            };
            editor
                .runtime
                .preview(|e| commit_doc_checked(e, st, edit, CommitMode::Step))
                .map_err(|e| EditorError::from_engine("出力の形式を変えられません", e))?;
        }
    }
    if !revert {
        // 文書の出力の形式をこの環境で書けるか（MP3 で ffmpeg がない、など）を投入前に確認する（M13 段 3）。確認するのは保存の
        // ジョブと同じ今の組（開いたあとに外部ツールの場所が変わっても効く。読むための `editor.codecs` とは分ける）
        let codecs = env.engine.codecs();
        let graph = st.session.head().to_graph();
        let source = env
            .storage
            .version_original(editor.item_id)?
            .and_then(|o| format_id(&o.ext));
        let head_shapes = st.shapes_for(st.session.head());
        let plan = editor.runtime.preview(|e| e.compile(&graph, &head_shapes));
        if let (Some(source), Ok(plan), Some(out)) = (
            source,
            plan,
            graph.outputs.first().map(|o| o.format.clone()),
        ) && let Some((_, shape)) = plan.output_shapes().first()
            && let Err(kura_core::edit::save::FormatProblem::Unavailable { format, fallback }) =
                kura_core::edit::save::save_format(&codecs, &out, source, shape)
        {
            return Err(EditorError::FormatUnavailable { format, fallback });
        }
    }
    let lengths = save_lengths(env, &editor, st, &mode);
    let space_reset = save_space_reset(env, &editor, st, &mode);
    let restored = if !revert {
        // 一時固定ブロブが Undo→下書き破棄・下書き再開後の削除→Undo・別名保存後の片付け等で DB から解放されていても、
        // 保存ジョブ登録前に固定素材プールから決定的に再登録する（M22 段 2）
        layers::merge::ensure_head_ephemeral_blobs_in_db(&env.storage, &editor.codecs, st, false)?
            .restored
    } else {
        Vec::new()
    };
    let rev = st.session.head_rev();
    let (action, kind) = match mode {
        SaveMode::Overwrite => (
            SaveAction::Overwrite {
                graph: st.session.head().to_graph(),
            },
            SaveKind::Overwrite,
        ),
        SaveMode::SaveAs { title, stem } => (
            SaveAction::SaveAs {
                graph: st.session.head().to_graph(),
                title,
                stem,
            },
            SaveKind::SaveAs,
        ),
        SaveMode::Revert { to } => (SaveAction::Revert { to }, SaveKind::Revert),
    };
    // 同じアイテムの保存が DB で待っていれば（このエディタを開く前に投入したものを含む）Busy。
    // 失敗時は今回新規に再登録した一時ブロブを即ロールバックして `unreferenced == 0` を死守する。
    let job = match env.storage.start_save(
        env.jobs,
        &SaveRequest {
            item_id: editor.item_id,
            base: st.base,
            action,
        },
    ) {
        Ok(job) => job,
        Err(e) => {
            env.storage.release_ephemeral_blobs(&restored);
            return Err(match e {
                CoreError::Busy(message) => EditorError::Busy(message),
                other => other.into(),
            });
        }
    };
    st.saving = Some(Saving { job, rev, kind });
    if !revert {
        // 保存を投入したあとも編集を続けるので、下書きは `after_job` 付きで置く（保存した文書と同じなら保存のジョブが消す）
        if !st.ephemeral_fixed_blobs.is_empty() {
            editor.schedule_draft_immediate(st);
        } else {
            editor.schedule_draft(st);
        }
    }
    Ok(SaveStarted {
        job,
        status: Editor::status(st),
        doc: Editor::report_doc(st),
        lengths,
        space_reset,
    })
}

/// バージョン `version` の文書（バージョンの行がない・文書のないバージョンは空の文書）。
/// レシピ `id` を見本のモードの文書にする：元（空の文書）にレシピを末尾に連結し、結び付けのノードをずらした ID に付け替える。
pub(super) fn recipe_sample(
    env: &EditorEnv<'_>,
    runtime: &EngineRuntime,
    id: i64,
) -> Result<(RecipeSample, Graph, kura_engine::recipe::Recipe), EditorError> {
    let stored = env.storage.get_recipe(runtime, id).map_err(|e| match e {
        CoreError::NotFound(m) => EditorError::NotFound(m),
        e => e.into(),
    })?;
    let invalid = |message: String| EditorError::Invalid {
        message,
        issues: Vec::new(),
    };
    if let Some(problem) = stored.problem {
        return Err(invalid(problem));
    }
    let recipe = stored.recipe;
    if recipe.kind != kura_engine::recipe::RecipeKind::Each {
        return Err(invalid(
            "まとめて 1 つにするレシピは見本で編集できません".into(),
        ));
    }
    if recipe.has_ml_inputs() {
        return Err(invalid(
            "ML ステップを含むレシピは見本で編集できません（複製またはバッチ適用してください）"
                .into(),
        ));
    }
    let base = Graph::new_single();
    let offset = base.next_id;
    let graph = kura_engine::doc::compose(&base, &recipe.graph)
        .map_err(|e| EditorError::from_engine("レシピを見本につなげません", e))?;
    let bindings = recipe
        .bindings
        .iter()
        .cloned()
        .map(|mut b| {
            b.node = NodeId(
                b.node
                    .0
                    .checked_add(offset)
                    .ok_or_else(|| invalid("レシピのノードの ID を使い切りました".into()))?,
            );
            Ok(b)
        })
        .collect::<Result<Vec<_>, EditorError>>()?;
    let with_format = recipe
        .graph
        .outputs
        .first()
        .is_some_and(|o| o.format != FormatChoice::Keep);
    Ok((
        RecipeSample {
            id,
            name: recipe.name.clone(),
            description: recipe.description.clone(),
            bindings,
            with_format,
            pre_steps: recipe.pre_steps.clone(),
        },
        graph,
        recipe,
    ))
}

pub(super) fn version_graph_fresh(
    env: &EditorEnv<'_>,
    runtime: &EngineRuntime,
    item_id: i64,
    version: i64,
) -> Result<(Graph, bool), EditorError> {
    let v = env.storage.version_get(item_id, version)?;
    match v.and_then(|v| v.doc_id) {
        Some(doc_id) => {
            let bytes = env.storage.load_doc_bytes(doc_id)?;
            let g = runtime
                .preview(|e| e.load(&bytes))
                .map_err(|e| EditorError::from_engine("バージョンの文書を読めません", e))?;
            Ok((g, false))
        }
        None => Ok((Graph::new_single(), true)),
    }
}

fn version_graph(
    env: &EditorEnv<'_>,
    runtime: &EngineRuntime,
    item_id: i64,
    version: i64,
) -> Result<Graph, EditorError> {
    version_graph_fresh(env, runtime, item_id, version).map(|(g, _)| g)
}

/// 文書 `graph` の最初の出力の音声の長さ（音声でない・描けなければ None）。
fn audio_length(editor: &Editor, st: &State, graph: &Graph) -> Option<AudioLength> {
    let plan = editor
        .runtime
        .preview(|e| e.compile(graph, &st.shapes))
        .ok()?;
    match plan.output_shapes().first()?.1 {
        Shape::Audio { rate, frames, .. } => Some(AudioLength {
            frames: frames.max(),
            rate,
        }),
        Shape::Image { .. } | Shape::Frames { .. } | Shape::Font { .. } | Shape::Lut { .. } => None,
    }
}

/// 音声の上書き・バージョンに戻すの前（土台のバージョン）と後（確定したヘッド・戻す先のバージョン）の長さ（[`SaveStarted::lengths`]）。アイテムの概要の
/// `duration_ms` では比べられない（レート変換・1 ms 未満の切り詰めで同じになる）。素材の欄の `kura.read` の長さは解析の
/// あとにしか新しくならないので、前の値にも使えない。どちらも文書を今の入力の形で compile して求める（描かない）。
fn save_lengths(
    env: &EditorEnv<'_>,
    editor: &Editor,
    st: &State,
    mode: &SaveMode,
) -> Option<AudioLengths> {
    st.audio.as_ref()?;
    let of_version = |version: i64| {
        let graph = version_graph(env, &editor.runtime, editor.item_id, version)
            .map_err(|err| tracing::warn!(%err, version, "バージョンの長さを求められません"))
            .ok()?;
        audio_length(editor, st, &graph)
    };
    let after = match mode {
        SaveMode::Overwrite => audio_length(editor, st, &st.session.head().to_graph())?,
        SaveMode::Revert { to } => of_version(*to)?,
        SaveMode::SaveAs { .. } => return None,
    };
    Some(AudioLengths {
        before: of_version(st.base.version)?,
        after,
    })
}

/// 文書 `graph` の最初の出力の親メインチェーンが `SpaceMap::Reset` を含むか（描かずに compile のみで判定）。
/// 過去版に現セッション未読の `Fixed` 素材や `Primary(Mask)` スロットが含まれる場合でも
/// 親メインチェーン判定用のフォールバック `Shape` を補って `compile` 失敗による黙殺を防ぐ（M24 段 4）。
pub(super) fn graph_space_reset(editor: &Editor, st: &State, graph: &Graph) -> Option<bool> {
    use kura_engine::shape::Dim;
    use kura_engine::value::PixelFormat;

    let fallback_primary = st.shapes.get(&InputId(0)).copied().unwrap_or(Shape::Image {
        w: Dim::Exact(64),
        h: Dim::Exact(64),
        fmt: PixelFormat::Rgba8,
    });
    let (fb_w, fb_h) = match fallback_primary {
        Shape::Image { w, h, .. } | Shape::Frames { w, h, .. } => (w, h),
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => {
            (Dim::Exact(64), Dim::Exact(64))
        }
    };
    let fallback_mask = Shape::Image {
        w: fb_w,
        h: fb_h,
        fmt: PixelFormat::Gray8,
    };
    let fallback_rgba = Shape::Image {
        w: fb_w,
        h: fb_h,
        fmt: PixelFormat::Rgba8,
    };
    let mut shapes = BTreeMap::new();
    for slot in &graph.inputs {
        let is_mask_slot = slot
            .decode
            .layer
            .is_some_and(|l| l.channel == kura_engine::doc::LayerChannel::Mask);
        match slot.role {
            DocRole::Primary => {
                let from_pool = anchors::options_digest(&slot.decode)
                    .ok()
                    .and_then(|d| st.primary_pool.get(&d))
                    .map(|p| p.shape);
                let sh = from_pool
                    .or_else(|| {
                        if slot.id == InputId(0) && !is_mask_slot {
                            st.shapes.get(&InputId(0)).copied()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(if is_mask_slot {
                        fallback_mask
                    } else {
                        fallback_primary
                    });
                shapes.insert(slot.id, sh);
            }
            DocRole::Fixed { hash } => {
                let from_pool = anchors::options_digest(&slot.decode)
                    .ok()
                    .and_then(|d| st.fixed_pool.get(&(hash, d)))
                    .map(|f| f.shape);
                let is_lut_slot = graph.nodes.iter().any(|n| {
                    n.op == "adjust.lut_3d"
                        && n.inputs.get(1).copied() == Some(PortRef::Input { id: slot.id })
                });
                let sh = from_pool.unwrap_or(if is_lut_slot {
                    // `Limits::check` は `bytes == 0` を拒否するため最小 2³ 格子相当（96 B）を渡す
                    Shape::Lut { bytes: 96, size: 2 }
                } else if is_mask_slot {
                    fallback_mask
                } else {
                    fallback_rgba
                });
                shapes.insert(slot.id, sh);
            }
            DocRole::Selection => {}
        }
    }
    let plan = editor.runtime.preview(|e| e.compile(graph, &shapes)).ok()?;
    let out_id = graph.outputs.first().map_or(st.output, |o| o.id);
    Some(plan.has_space_reset(out_id))
}

/// 画像の上書き・バージョンに戻す保存で、出力寸法が変わらない非可逆変形（ワープ・ゆがみ・`keep` 変形等）による
/// 素材設定（格子・ピボット）への影響通知が必要か（M24 段 4。docs/editing.md §24.5）。
fn save_space_reset(env: &EditorEnv<'_>, editor: &Editor, st: &State, mode: &SaveMode) -> bool {
    if st.audio.is_some() {
        return false;
    }
    let of_version = |version: i64| -> bool {
        if version <= 0 {
            return false;
        }
        version_graph(env, &editor.runtime, editor.item_id, version)
            .ok()
            .and_then(|g| graph_space_reset(editor, st, &g))
            .unwrap_or(false)
    };
    match mode {
        SaveMode::SaveAs { .. } => false,
        SaveMode::Overwrite => {
            let head_reset = if st.plan_rev == st.session.head_rev() {
                st.plan.has_space_reset(st.output)
            } else {
                graph_space_reset(editor, st, &st.session.head().to_graph()).unwrap_or(false)
            };
            head_reset || of_version(st.base.version)
        }
        SaveMode::Revert { to } => of_version(st.base.version) || of_version(*to),
    }
}

/// アイテムの下書きを捨てる（あったら真）。そのアイテムのエディタが開いていれば、待っている下書きも取り消す。
/// この下書きだけが参照していた固定素材ブロブがあれば台帳のゲートの中で解放・実ファイル削除する。
pub fn discard_draft(env: &EditorEnv<'_>, item_id: i64) -> Result<bool, EditorError> {
    if let Some(editor) = super::current_editor(env.engine)
        && editor.item_id == item_id
    {
        editor.autosave.cancel_pending();
    }
    Ok(env.storage.discard_draft(item_id)?)
}

/// アイテムのバージョンの一覧（バージョンの順。まだ保存していなければ空）。
pub fn version_list(
    storage: &EditorStorage,
    item_id: i64,
) -> kura_core::Result<Vec<VersionSummary>> {
    let kind = |k: VersionKind| match k {
        VersionKind::Original => "original",
        VersionKind::Edit => "edit",
        VersionKind::Revert => "revert",
    };
    let state = |s: FileState| match s {
        FileState::Hold => "hold",
        FileState::Waiting => "waiting",
        FileState::Kept => "kept",
        FileState::Released => "released",
    };
    Ok(storage
        .version_list(item_id)?
        .into_iter()
        .map(|v| VersionSummary {
            version: v.version,
            kind: kind(v.kind),
            revert_to: v.revert_to,
            ext: v.ext,
            format: v.format,
            size_bytes: v.size_bytes,
            width: v.width,
            height: v.height,
            duration_ms: v.duration_ms,
            file_state: state(v.file_state),
            created_at: v.created_at,
        })
        .collect())
}
