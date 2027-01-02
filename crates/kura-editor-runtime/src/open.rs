//! エディタを開く処理（文書・元・固定素材の読み込み、予算確保、音声引き継ぎ、初期表示）。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kura_core::edit::save::{Base, check_doc, pending_save};
use kura_core::edit::work_pcm::WorkPcmStore;
use kura_core::edit::{anchors, batch, drafts, fixed_format_id, ml_assets, versions};
use kura_core::import::{MediaKind, format_id};
use kura_core::library::{BlobPin, hex, ledger};
use kura_engine::budget::default_reserved;
use kura_engine::doc::{DecodeOptions, InputId, InputRole as DocRole, OutputId, WorkingColorSpace};
use kura_engine::monitor::{CancelFlag, Latest, Monitor};
use kura_engine::render::cache::{FingerprintedInput, NodeCache};
use kura_engine::render::region::PartialValue;
use kura_engine::session::{EditSession, HistoryLimits};
use kura_engine::{Digest, EngineError, Graph, Plan, Shape};

use super::autosave::Autosave;
use super::layers::LayerImportWarning;
use super::save_ops::{recipe_sample, version_graph_fresh};
use super::view::{doc_delta, format_name, shape_size};
use super::{
    AudioSourceInfo, DraftInfo, Editor, EditorEnv, EditorError, EphemeralBlobOrigin, LoadedFixed,
    LoadedPrimary, OpenRequest, Opened, Published, SampleBoundLiteral, SourceInfo, State,
    StepOutcome, Viewport, audio, draft_interval, layers, read_param_value, selection, session_id,
    source,
};

/// エディタを開く（モジュールの説明）。前のエディタは閉じる。
pub fn open(env: &EditorEnv<'_>, req: &OpenRequest) -> Result<Opened, EditorError> {
    open_inner(env, req, None)
}

/// レシピ `recipe` の見本のモードで、アイテム `req.item_id` を開く（M14 段 7。docs/editing.md §4.3「見本で編集」）：アイテムの
/// 元（バージョン 0 の空の文書）にレシピを末尾に連結した文書で開き、下書きは置かず・開かず（`req.from_draft` は見ない）、保存は拒否する。
/// N → 1 のレシピ・今の Kura で適用できないレシピは Invalid。前の保存が終わっていないアイテムは開かない（SavePending）。
pub fn open_recipe(
    env: &EditorEnv<'_>,
    req: &OpenRequest,
    recipe: i64,
) -> Result<Opened, EditorError> {
    open_inner(env, req, Some(recipe))
}

fn open_inner(
    env: &EditorEnv<'_>,
    req: &OpenRequest,
    recipe_id: Option<i64>,
) -> Result<Opened, EditorError> {
    let db = env.library.db();
    let item_id = req.item_id;
    let runtime = env
        .engine
        .runtime()
        .map_err(|e| EditorError::Unavailable(e.to_string()))?
        .clone();
    // H3: 新セッション ID を旧エディタ終了より先に活性集合へ登録し、アイテム切替中の
    // `old.shutdown()` で `staging/sam2-emb/` が誤削除されないようにする（途中失敗時は Drop で解除）
    struct OpenSam2RegGuard<'a> {
        engine: &'a Arc<super::EngineServices>,
        staging_dir: std::path::PathBuf,
        id: String,
        armed: bool,
    }
    impl Drop for OpenSam2RegGuard<'_> {
        fn drop(&mut self) {
            if self.armed {
                self.engine
                    .unregister_editor_session(&self.id, &self.staging_dir);
            }
        }
    }
    let new_session_id = session_id();
    env.engine.register_editor_session(&new_session_id);
    let mut sam2_reg_guard = OpenSam2RegGuard {
        engine: env.engine,
        staging_dir: env.library.layout().staging_dir(),
        id: new_session_id.clone(),
        armed: true,
    };
    // 前のエディタを閉じる（予約枠・キャッシュを外してから開く）
    if let Some(old) = env.engine.take_editor(None) {
        old.shutdown();
    }
    let head = db
        .read(|c| versions::head(c, item_id))?
        .ok_or_else(|| EditorError::NotFound(format!("アイテム {item_id}")))?;
    if head.trashed {
        return Err(EditorError::Conflict(
            "ゴミ箱のアイテムは編集できません".into(),
        ));
    }
    if !matches!(head.kind, MediaKind::Image | MediaKind::Audio) {
        return Err(EditorError::Invalid {
            message: format!("{} は編集できません（画像と音声だけ）", head.kind.as_str()),
            issues: Vec::new(),
        });
    }
    // 同じアイテムの前の保存が終わっていなければ開かない（ADR-189）。開くと、その保存で古くなる土台の上で編集操作を受け、下書きを
    // 置き換えてしまう。セッションを作らないので編集操作は Rust に届かない（下書きは残り、終わったあとに開き直すと付け替わっている）
    if let Some(job) = db.read(|c| pending_save(c, item_id))? {
        return Err(EditorError::SavePending { job });
    }
    let recipe = match recipe_id {
        Some(id) => Some(recipe_sample(env, &runtime, id)?),
        None => None,
    };
    let draft = recipe
        .is_none()
        .then(|| {
            db.read(|c| {
                let Some(d) = drafts::get(c, item_id)? else {
                    return Ok(None);
                };
                let fresh = drafts::is_fresh(c, &d)?;
                Ok(Some((d, fresh)))
            })
        })
        .transpose()?
        .flatten();
    let mut info = DraftInfo {
        exists: draft.is_some(),
        fresh: draft.as_ref().is_some_and(|(_, f)| *f),
        updated_at: draft.as_ref().map(|(d, _)| d.updated_at),
        opened: false,
    };
    let (mut graph, base, fresh_doc) = match (&recipe, req.from_draft, &draft) {
        (Some((_, graph, _)), _, _) => (
            graph.clone(),
            Base {
                hash: head.hash,
                version: head.version,
            },
            false,
        ),
        (None, true, Some(_)) => {
            let opened = drafts::open(db, &runtime, item_id)?
                .ok_or_else(|| EditorError::NotFound(format!("アイテム {item_id} の下書き")))?;
            info.opened = true;
            info.fresh = opened.fresh;
            (opened.graph, opened.base, false)
        }
        (None, _, _) => {
            let (graph, fresh) = version_graph_fresh(env, &runtime, item_id, head.version)?;
            (
                graph,
                Base {
                    hash: head.hash,
                    version: head.version,
                },
                fresh,
            )
        }
    };
    let original = db
        .read(|c| versions::original(c, item_id))?
        .ok_or_else(|| EditorError::NotFound(format!("アイテム {item_id}")))?;
    let format = format_id(&original.ext).ok_or_else(|| EditorError::Invalid {
        message: format!("元の形式（{}）を読めません", original.ext),
        issues: Vec::new(),
    })?;
    let layout = env.library.layout();
    let original_path = layout.content_path(&original.hash, &original.ext);

    // 未編集（バージョン 0・下書きなし・レシピなし）の PSD / 1 コマ Aseprite をレイヤー展開する（M22 段 3。初回 dirty = false）
    let mut layers_unfolded = false;
    let mut layer_import_warnings: Vec<LayerImportWarning> = Vec::new();
    if fresh_doc
        && head.kind == MediaKind::Image
        && recipe.is_none()
        && !req.flatten_layers
        && matches!(format, "psd" | "aseprite")
    {
        let limits = runtime.preview(|e| e.limits().clone());
        let open_codecs = env.engine.codecs();
        let shape_lease = source::admit_shape_work(
            &runtime,
            &open_codecs,
            &original_path,
            format,
            "レイヤー構造を読む",
        )?;
        let unfolded = layers::import::unfold_initial_layers(&original_path, format, &limits);
        drop(shape_lease);
        if let Some(unfolded) = unfolded? {
            graph = unfolded.graph;
            layer_import_warnings = unfolded.warnings;
            layers_unfolded = true;
        }
    } else if graph
        .inputs
        .iter()
        .any(|s| s.role == DocRole::Primary && s.decode.layer.is_some())
    {
        layers_unfolded = true;
    }

    check_doc(&graph)?;
    let output = graph
        .outputs
        .first()
        .map(|o| o.id)
        .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
    let opts = graph
        .inputs
        .iter()
        .find(|s| s.role == DocRole::Primary)
        .map(|slot| slot.decode.clone())
        .unwrap_or_default();
    // 試聴のストアが持つ作業用のファイルは、同じ元（エディタと同じキー）なら開き終えるまで保持して使い回す。違う元のものは
    // 保持せず、ストアを空にして手放す（開く間にディスクを二重に使わない。M13 段 4B・その検証後の修正）
    let _pcm_work = (head.kind == MediaKind::Audio)
        .then(|| env.engine.pcm_cache().work())
        .flatten()
        .filter(|w| {
            w.is_for(&audio::source::work_key(
                Digest(original.hash),
                format,
                &opts,
            ))
        });
    if head.kind == MediaKind::Audio {
        // M11 の試聴のストアが丸ごと読んだ値とその予算を返す（エディタと二重に持たない）
        env.engine.pcm_cache().clear();
    }
    let options_digest = anchors::options_digest(&opts)?;
    let anchor = db.read(|c| anchors::find(c, &original.hash, &options_digest))?;
    // すべての主入力スロット（複数 Primary / DecodeOptions::layer 対応。M22 段 3）を重複排除して解決する
    let mut primary_parts: Vec<OpenPrimaryPart> = Vec::new();
    let mut seen_primary = std::collections::BTreeSet::new();
    for slot in &graph.inputs {
        if slot.role != DocRole::Primary {
            continue;
        }
        let opt_digest = anchors::options_digest(&slot.decode)?;
        if !seen_primary.insert(opt_digest) {
            continue;
        }
        let p_anchor = if opt_digest == options_digest {
            anchor.clone()
        } else {
            db.read(|c| anchors::find(c, &original.hash, &opt_digest))?
        };
        primary_parts.push(OpenPrimaryPart {
            opts: slot.decode.clone(),
            options_digest: opt_digest,
            anchor: p_anchor.map(|a| {
                let path = layout.content_path(&a.hash, &a.ext);
                (a, path)
            }),
        });
    }
    let facts = if head.kind == MediaKind::Audio {
        db.read(|c| Ok(audio::source::read_facts_stamp(c, &original.hash)?))?
    } else {
        None
    };
    // 既存の保存版・下書きに含まれる固定素材（InputRole::Fixed）をすべて解決しておく（M20 段 7）
    let mut fixed_parts: Vec<OpenFixedPart> = Vec::new();
    let mut seen_fixed = std::collections::BTreeSet::new();
    for slot in &graph.inputs {
        if let DocRole::Fixed { hash } = slot.role {
            let opt_digest = anchors::options_digest(&slot.decode)?;
            if !seen_fixed.insert((hash, opt_digest)) {
                continue;
            }
            let (blob_id, ext, _) = db
                .read(|c| ledger::blob_of(c, &hash.0))?
                .ok_or_else(|| EditorError::NotFound(format!("固定の素材（{}）", hex(&hash.0))))?;
            let fmt = fixed_format_id(&ext).ok_or_else(|| EditorError::Invalid {
                message: format!("固定の素材の形式（{ext}）を読めません"),
                issues: Vec::new(),
            })?;
            let f_anchor = db
                .read(|c| anchors::find(c, &hash.0, &opt_digest))?
                .map(|a| {
                    let path = layout.content_path(&a.hash, &a.ext);
                    (a, path)
                });
            // 下書き再開時、`edit_draft_blobs` のみから参照される PNG / `.cube` ブロブ（結合・平坦化・3D LUT で
            // 生成された一時固定ブロブ等）を識別し、再開後の削除→Undo→保存でも再登録・即時下書き保護が効くようにする。
            let ephemeral = info.opened
                && matches!(fmt, "png" | "cube")
                && db.read(|c| is_draft_only_blob(c, blob_id, &hash.0))?;
            fixed_parts.push(OpenFixedPart {
                source: hash,
                blob_id,
                original_path: layout.content_path(&hash.0, &ext),
                format: fmt,
                opts: slot.decode.clone(),
                options_digest: opt_digest,
                anchor: f_anchor,
                ephemeral,
            });
        }
    }
    let pixel_art = db
        .read(|c| kura_core::asset::get(c, item_id))
        .map(|a| a.effective.pixel_art)
        .unwrap_or_else(|err| {
            tracing::warn!(%err, item_id, "ドット絵の判定を読めません（ドット絵でないとして開きます）");
            false
        });

    let recipe_bind = match &recipe {
        Some((_, _, recipe_def)) if !recipe_def.bindings.is_empty() => {
            let asset_facts = db.read(|c| batch::facts_of(c, item_id))?;
            Some((recipe_def.clone(), asset_facts))
        }
        _ => None,
    };

    // ここからは閉じる・ほかを開く・開く途中の中止（`cancel_open`）で止まる（エディタをストアに入れてから読む）
    let codecs = env.engine.codecs();
    let editor = Arc::new(Editor {
        id: new_session_id,
        item_id,
        original_path: original_path.clone(),
        original_format: format,
        original_hash: Digest(original.hash),
        library: env.library.clone(),
        runtime: runtime.clone(),
        codecs: codecs.clone(),
        reservation: env.engine.reservation(),
        services: Arc::downgrade(env.engine),
        latest: Latest::new(),
        compare_latest: Latest::new(),
        selection_latest: Latest::new(),
        mask_latest: Latest::new(),
        layer_thumb_latest: Latest::new(),
        psd_export_cancel: Mutex::new(None),
        ml_cancel: Mutex::new(super::ml::MlCancelSlot::default()),
        eq_match_cancel: Mutex::new(None),
        eq_match_cache: Mutex::new(super::audio::eq_match::EqMatchProfileCache::default()),
        cancel: Arc::new(CancelFlag::default()),
        state: Mutex::new(None),
        opened: AtomicBool::new(false),
        published: Mutex::new(Published::default()),
        autosave: if recipe.is_some() {
            Autosave::off(env.library.clone(), item_id)
        } else {
            Autosave::start(env.library.clone(), item_id, draft_interval())
        },
        recipe: recipe_id,
        sam2_registered: AtomicBool::new(true),
    });
    sam2_reg_guard.armed = false;
    env.engine.install_editor(editor.clone());
    // 置いたあとに再確認する（上の確認と置くまでの間に、このアイテムを含む一括が投入されたら開かない。一括をキューに追加する API はストアの
    // ロックを持ったまま開いているアイテムを読んで行を入れるので、置く前に投入した一括はここで見え、置いたあとに投入する一括は Open で
    // スキップする。M14 段 4 の検証後の修正）
    let pending = db
        .read(|c| pending_save(c, item_id))
        .map_err(EditorError::from)
        .and_then(|found| match found {
            Some(job) => Err(EditorError::SavePending { job }),
            None => Ok(()),
        });
    if let Err(err) = pending {
        if let Some(e) = env.engine.take_editor(Some(&editor.id)) {
            e.shutdown();
        } else {
            editor.shutdown();
        }
        return Err(err);
    }
    let result = finish_open(
        &editor,
        OpenParts {
            graph,
            base,
            output,
            original_path,
            source: Digest(original.hash),
            format,
            opts,
            options_digest,
            anchor: anchor.map(|a| {
                let path = layout.content_path(&a.hash, &a.ext);
                (a, path)
            }),
            primary_inputs: primary_parts,
            layers_unfolded,
            pixel_art,
            from_draft: info.opened,
            fresh_image_doc: fresh_doc && head.kind == MediaKind::Image,
            audio: head.kind == MediaKind::Audio,
            facts,
            peaks_path: (head.kind == MediaKind::Audio)
                .then(|| layout.peaks_path(&hex(&original.hash))),
            work_pcm: (head.kind == MediaKind::Audio).then(|| env.engine.work_pcm().clone()),
            fixed_inputs: fixed_parts,
            recipe_bind,
        },
        &req.viewport,
    );
    match result {
        Ok((source, outcome)) => Ok(Opened {
            session: editor.id.clone(),
            item_id,
            base_version: base.version,
            source,
            original_format: format.to_string(),
            pixel_art,
            draft: info,
            outcome,
            recipe: recipe.map(|(sample, _, _)| sample),
            layers_unfolded,
            layer_import_warnings,
        }),
        Err(err) => {
            if let Some(e) = env.engine.take_editor(Some(&editor.id)) {
                e.shutdown();
            } else {
                editor.shutdown();
            }
            Err(err)
        }
    }
}

/// 開くときに読み込む主入力 1 件分（複数 `Primary` スロット対応。M22 段 3）。
struct OpenPrimaryPart {
    opts: DecodeOptions,
    options_digest: [u8; 32],
    anchor: Option<(anchors::Anchor, std::path::PathBuf)>,
}

/// 開くのに読んだもの。
struct OpenParts {
    graph: Graph,
    base: Base,
    output: OutputId,
    original_path: std::path::PathBuf,
    source: Digest,
    format: &'static str,
    opts: kura_engine::doc::DecodeOptions,
    /// 読み方の設定のダイジェスト（`anchors::options_digest`。保存に貸す入力のキー）。
    options_digest: [u8; 32],
    anchor: Option<(anchors::Anchor, std::path::PathBuf)>,
    /// 文書内のユニークな主入力スロット一覧（M22 段 3）。
    primary_inputs: Vec<OpenPrimaryPart>,
    /// PSD / 1 コマ Aseprite をレイヤー展開した文書か。
    layers_unfolded: bool,
    pixel_art: bool,
    from_draft: bool,
    /// 未編集の元画像から新規に開く文書（M20 段 6：既定の作業色空間を割り当てる）。
    fresh_image_doc: bool,
    /// 音声のアイテム。
    audio: bool,
    /// 元の内容の事実の行の読み取りの記録（音声だけ）。
    facts: Option<audio::source::FactsStamp>,
    /// ライブラリの解析の波形のレベルのファイル（音声だけ）。
    peaks_path: Option<std::path::PathBuf>,
    /// 作業用の PCM のストア（音声だけ。直接読めない形式の長い音声を作業用のファイルから開く）。
    work_pcm: Option<Arc<WorkPcmStore>>,
    /// 既存の文書（保存版・下書き）に含まれる固定の素材（M20 段 7）。
    fixed_inputs: Vec<OpenFixedPart>,
    /// レシピ見本モードで結び付けを解決するためのレシピ定義と見本アイテムの素材設定。
    recipe_bind: Option<(kura_engine::recipe::Recipe, kura_engine::recipe::Facts)>,
}

/// 開くときに読み込む固定の素材 1 件分。
struct OpenFixedPart {
    source: Digest,
    blob_id: i64,
    original_path: std::path::PathBuf,
    format: &'static str,
    opts: DecodeOptions,
    options_digest: [u8; 32],
    anchor: Option<(anchors::Anchor, std::path::PathBuf)>,
    /// 下書き再開時点で `edit_draft_blobs` 専有の一時固定 PNG ブロブか。
    ephemeral: bool,
}

/// 見本編集でバインディング解決に成功した項目の `(original, instantiated)` 対を記録する。
fn build_bound_records(
    composed: &Graph,
    bound: &[kura_engine::recipe::BoundValue],
) -> Vec<SampleBoundLiteral> {
    bound
        .iter()
        .map(|bv| {
            let original = composed
                .nodes
                .iter()
                .find(|n| n.id == bv.node && n.op == bv.op)
                .and_then(|n| read_param_value(&n.params, &bv.param, bv.part).cloned());
            SampleBoundLiteral {
                node: bv.node,
                op: bv.op.clone(),
                param: bv.param.clone(),
                part: bv.part,
                original,
                instantiated: bv.value.clone(),
            }
        })
        .collect()
}

/// 見本編集（[`open_recipe`]）でレシピのバインディングを解決する。
///
/// - まず全バインディングで `Engine::instantiate` を試行し、全件成功すればその結果と
///   元の見本リテラル記録を返す（一括実行と 1 ビット一致）。
/// - 見本依存の `BindError`（`Missing` / `Moved` / `OutOfRange` / `NoLength` / `NotAudio`）で
///   失敗した場合は、エラーにせず解決可能なバインディングのサブセットのみを選択的に適用し、
///   見本に適用できない項目だけは元の見本リテラル既定値のまま残す。
fn resolve_sample_bindings(
    engine: &kura_engine::Engine,
    composed: &Graph,
    recipe: &kura_engine::recipe::Recipe,
    shapes: &BTreeMap<InputId, Shape>,
    facts: &kura_engine::recipe::Facts,
) -> (Graph, Vec<SampleBoundLiteral>) {
    use kura_engine::recipe::{BindError, Binding, Recipe};

    let base_single = Graph::new_single();
    let instantiate = |r: &Recipe| {
        if r.has_pre_steps() && !r.has_ml_inputs() {
            engine.instantiate_with_inputs(&base_single, r, shapes, facts, &[], &[])
        } else {
            engine.instantiate(&base_single, r, shapes, facts)
        }
    };
    match instantiate(recipe) {
        Ok(inst) => {
            let records = build_bound_records(composed, &inst.bound);
            return (inst.graph, records);
        }
        Err(
            BindError::Missing { .. }
            | BindError::Moved { .. }
            | BindError::OutOfRange { .. }
            | BindError::NoLength { .. }
            | BindError::NotAudio { .. },
        ) => {}
        Err(_) => return (composed.clone(), Vec::new()),
    }

    // 選択的解決：ノード順（同ノード複数バインディングはまず組で試し、駄目なら 1 件ずつ試す）で
    // この見本アイテムへ適用できるバインディングだけを集める。
    let mut accepted: Vec<Binding> = Vec::new();
    let probe = |bindings: Vec<Binding>| Recipe {
        name: recipe.name.clone(),
        description: recipe.description.clone(),
        kind: recipe.kind,
        graph: recipe.graph.clone(),
        bindings,
        ml_inputs: recipe.ml_inputs.clone(),
        pre_steps: recipe.pre_steps.clone(),
    };
    for rnode in &recipe.graph.nodes {
        let mine: Vec<Binding> = recipe
            .bindings
            .iter()
            .filter(|b| b.node == rnode.id)
            .cloned()
            .collect();
        if mine.is_empty() {
            continue;
        }
        let mut with_group = accepted.clone();
        with_group.extend(mine.iter().cloned());
        if instantiate(&probe(with_group)).is_ok() {
            accepted.extend(mine);
        } else if mine.len() > 1 {
            for b in mine {
                let mut with_one = accepted.clone();
                with_one.push(b.clone());
                if instantiate(&probe(with_one)).is_ok() {
                    accepted.push(b);
                }
            }
        }
    }
    if accepted.is_empty() {
        return (composed.clone(), Vec::new());
    }
    match instantiate(&probe(accepted)) {
        Ok(inst) => {
            let records = build_bound_records(composed, &inst.bound);
            (inst.graph, records)
        }
        Err(_) => (composed.clone(), Vec::new()),
    }
}

/// ブロブが `edit_draft_blobs` 以外の永続・ジョブ参照元（`items`・`item_versions`・`item_version_inputs`・
/// `edit_anchors`・`edit_job_blobs`）を 1 件も持たないか判定する。
fn is_draft_only_blob(
    conn: &rusqlite::Connection,
    blob_id: i64,
    hash: &[u8; 32],
) -> kura_core::Result<bool> {
    let other_refs: i64 = conn.query_row(
        "SELECT
            (SELECT EXISTS(SELECT 1 FROM items WHERE hash = ?1))
          + (SELECT EXISTS(SELECT 1 FROM item_versions WHERE file_blob_id = ?2))
          + (SELECT EXISTS(SELECT 1 FROM item_version_inputs WHERE blob_id = ?2))
          + (SELECT EXISTS(SELECT 1 FROM edit_anchors WHERE blob_id = ?2))
          + (SELECT EXISTS(SELECT 1 FROM edit_job_blobs WHERE blob_id = ?2))",
        rusqlite::params![hash.as_slice(), blob_id],
        |r| r.get(0),
    )?;
    Ok(other_refs == 0)
}

/// 元を読み、状態を作って最初の表示を描く。
fn finish_open(
    editor: &Editor,
    parts: OpenParts,
    vp: &Viewport,
) -> Result<(SourceInfo, StepOutcome), EditorError> {
    let runtime = &editor.runtime;
    let limits = runtime.preview(|e| e.limits().clone());
    let started = Instant::now();
    let mut primary_pool: BTreeMap<[u8; 32], LoadedPrimary> = BTreeMap::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut audio_info: Option<audio::source::InputInfo> = None;
    let mut first_primary_value: Option<kura_engine::Value> = None;

    let single_standard = parts.audio
        || (parts.primary_inputs.len() == 1 && parts.primary_inputs[0].opts.layer.is_none());
    if single_standard {
        let read = read_input(editor, &parts, &limits)?;
        warnings.extend(read.warnings);
        audio_info = read.audio;
        let sh = read.input.value.shape();
        first_primary_value = Some(read.input.value.clone());
        let key = parts
            .primary_inputs
            .first()
            .map_or(parts.options_digest, |p| p.options_digest);
        primary_pool.insert(
            key,
            LoadedPrimary {
                input: read.input,
                shape: sh,
            },
        );
    } else {
        // 複数 Primary（展開レイヤー群）：アンカーなし分を 1 パス一括デコード、アンカーあり分は個別アンカー読み
        let mut batch_parts: Vec<&OpenPrimaryPart> = Vec::new();
        for pp in &parts.primary_inputs {
            if pp.anchor.is_some() {
                let p_read = source::read(&source::SourceCx {
                    runtime,
                    codecs: &editor.codecs,
                    original: &parts.original_path,
                    source: parts.source,
                    format: parts.format,
                    opts: &pp.opts,
                    anchor: pp.anchor.clone(),
                    limits: &limits,
                    mon: editor.cancel.as_ref(),
                    shape: None,
                    check_whole: false,
                })?;
                warnings.extend(p_read.warnings);
                let sh = p_read.value.shape();
                if first_primary_value.is_none() {
                    first_primary_value = Some(p_read.value.clone());
                }
                let p_input =
                    FingerprintedInput::decoded(p_read.value, parts.source, &p_read.decoded);
                primary_pool.insert(
                    pp.options_digest,
                    LoadedPrimary {
                        input: p_input,
                        shape: sh,
                    },
                );
            } else {
                batch_parts.push(pp);
            }
        }
        if !batch_parts.is_empty() {
            let opts_list: Vec<DecodeOptions> =
                batch_parts.iter().map(|p| p.opts.clone()).collect();
            let decoded_batch = source::read_batch(
                runtime,
                &editor.codecs,
                &parts.original_path,
                parts.format,
                &opts_list,
                &limits,
                editor.cancel.as_ref(),
            )?;
            for (pp, (val, stamp)) in batch_parts.into_iter().zip(decoded_batch) {
                let sh = val.shape();
                if first_primary_value.is_none() {
                    first_primary_value = Some(val.clone());
                }
                let p_input = FingerprintedInput::decoded(val, parts.source, &stamp);
                primary_pool.insert(
                    pp.options_digest,
                    LoadedPrimary {
                        input: p_input,
                        shape: sh,
                    },
                );
            }
        }
    }

    let mut fixed_pool: BTreeMap<(Digest, [u8; 32]), LoadedFixed> = BTreeMap::new();
    for fp in &parts.fixed_inputs {
        let f_read = source::read(&source::SourceCx {
            runtime,
            codecs: &editor.codecs,
            original: &fp.original_path,
            source: fp.source,
            format: fp.format,
            opts: &fp.opts,
            anchor: fp.anchor.clone(),
            limits: &limits,
            mon: editor.cancel.as_ref(),
            shape: None,
            check_whole: false,
        })?;
        warnings.extend(f_read.warnings);
        let f_shape = f_read.value.shape();
        let f_input = FingerprintedInput::decoded(f_read.value, fp.source, &f_read.decoded);
        fixed_pool.insert(
            (fp.source, fp.options_digest),
            LoadedFixed {
                input: f_input,
                shape: f_shape,
                blob_id: fp.blob_id,
                format: fp.format,
            },
        );
    }
    let mut graph = parts.graph.clone();
    let default_wcs = kura_engine::imaging::color::default_working_color_space(
        primary_pool
            .values()
            .map(|p| &p.input.value)
            .chain(fixed_pool.values().map(|f| &f.input.value)),
    );
    if parts.fresh_image_doc && graph.working_color_space.is_none() {
        graph.working_color_space = Some(default_wcs);
    }
    // 既存の保存版・下書きで、広色域入力を含むのに明示的に Srgb が保存されていた場合は自動昇格を抑制する
    let explicit_color_space = !parts.fresh_image_doc
        && graph.working_color_space == Some(WorkingColorSpace::Srgb)
        && default_wcs == WorkingColorSpace::DisplayP3;
    let mut inputs = BTreeMap::new();
    let mut shapes = BTreeMap::new();
    for slot in &graph.inputs {
        match slot.role {
            DocRole::Primary => {
                let opt_digest = anchors::options_digest(&slot.decode)?;
                if let Some(loaded) = primary_pool.get(&opt_digest) {
                    inputs.insert(slot.id, loaded.input.clone());
                    shapes.insert(slot.id, loaded.shape);
                }
            }
            DocRole::Fixed { hash } => {
                let opt_digest = anchors::options_digest(&slot.decode)?;
                if let Some(loaded) = fixed_pool.get(&(hash, opt_digest)) {
                    inputs.insert(slot.id, loaded.input.clone());
                    shapes.insert(slot.id, loaded.shape);
                }
            }
            DocRole::Selection => {}
        }
    }
    let sample_bound_literals = if let Some((ref recipe_def, ref recipe_facts)) = parts.recipe_bind
    {
        let (resolved_graph, records) = runtime
            .preview(|e| resolve_sample_bindings(e, &graph, recipe_def, &shapes, recipe_facts));
        graph = resolved_graph;
        records
    } else {
        Vec::new()
    };
    let (session, plan) = runtime.preview(|e| {
        let mut session =
            EditSession::open(e, &graph, Digest(parts.base.hash), HistoryLimits::default())
                .map_err(|err| EditorError::from_engine("文書を開けません", err))?;
        if parts.from_draft {
            // 下書きはまだ保存していない文書
            session.clear_saved();
        }
        let plan = e
            .compile_snapshot(session.current(), &shapes, None)
            .map_err(|issues| {
                EditorError::from_engine("文書を描けません", EngineError::Invalid(issues))
            })?;
        Ok::<_, EditorError>((session, plan))
    })?;
    let source_info = if parts.layers_unfolded || parts.primary_inputs.len() > 1 {
        let canvas_shape = plan
            .output_shapes()
            .into_iter()
            .find(|(id, _)| *id == parts.output)
            .map(|(_, s)| s)
            .or_else(|| shapes.values().next().copied())
            .ok_or_else(|| EditorError::Failed("文書の出力形がありません".into()))?;
        source_info_from_shape(&canvas_shape)
    } else {
        let v = first_primary_value
            .ok_or_else(|| EditorError::Failed("主入力の値がありません".into()))?;
        let sh = v.shape();
        source_info(&sh, v, audio_info.as_ref())
    };
    let rev = session.rev();
    let reported = (session.current().clone(), rev);
    let audio_state = audio_info.map(|info| {
        let base = audio_base(editor, &parts, &info, &plan, &shapes, &inputs);
        audio::AudioState {
            input: info,
            peaks: audio::peaks::PeaksJob::new(base),
            measure: audio::measure::MeasureJob::default(),
            last_area: Default::default(),
            held: None,
            solve: None,
            stale: false,
            solve_failed: None,
            spec: Default::default(),
            dynamics: Default::default(),
            audition: Default::default(),
            #[cfg(test)]
            script: None,
        }
    });
    // 開く文書が参照している ML 固定素材を `State` ロック取得前にピン保護する（ロック順: ingest_guard → BlobPin → Db）。
    // `ml_pins` を `guard` より前に宣言し、早期 Err リターン時も必ず `guard` が先に drop される順序を保つ（M26 段 3）。
    let mut ml_pins: BTreeMap<[u8; 32], BlobPin> = BTreeMap::new();
    if !parts.fixed_inputs.is_empty() {
        let _ingest = editor.library.ingest_guard();
        let db = editor.library.db();
        for fp in &parts.fixed_inputs {
            if ml_pins.contains_key(&fp.source.0) {
                continue;
            }
            if db
                .read(|c| ml_assets::has_asset_for_hash(c, &fp.source.0))
                .unwrap_or(false)
            {
                let pin = editor.library.pin_blob(fp.source.0);
                ml_pins.insert(fp.source.0, pin);
            }
        }
    }
    let had_ml_activity = !ml_pins.is_empty();
    // 閉じる・ほかを開くのと競らないよう、ロックの中で中止を確認してから予約枠・確保を立てる
    let mut guard = editor.lock_state();
    if editor.cancel.canceled() {
        return Err(EditorError::Canceled);
    }
    let budget = runtime.budget();
    let mut cache = NodeCache::new(0);
    for loaded in primary_pool.values() {
        cache.register_external(&loaded.input.value);
    }
    for loaded in fixed_pool.values() {
        cache.register_external(&loaded.input.value);
    }
    let reserved = default_reserved(budget.total());
    editor
        .reservation
        .hold(budget, &editor.id, reserved)
        .map_err(|e| EditorError::from_engine("予約枠を確保できません", e))?;
    let lease = match runtime.open_cache(&mut cache, reserved) {
        Ok(lease) => lease,
        Err(e) => {
            editor.reservation.release(budget, &editor.id);
            return Err(if cache.bytes() > budget.total() {
                EditorError::TooLarge(e.to_string())
            } else {
                EditorError::Busy(e.to_string())
            });
        }
    };
    let mut ephemeral_fixed_blobs = BTreeMap::new();
    for fp in &parts.fixed_inputs {
        if fp.ephemeral {
            ephemeral_fixed_blobs.insert(
                fp.source,
                EphemeralBlobOrigin {
                    created_in_session: false,
                },
            );
        }
    }
    let mut st = State {
        session,
        inputs,
        shapes,
        primary_pool,
        fixed_pool,
        ephemeral_fixed_blobs,
        ml_pins,
        ml_remembered_generators: BTreeMap::new(),
        ml_remembered_hash_generators: BTreeMap::new(),
        ml_meta_cache: BTreeMap::new(),
        had_ml_activity,
        cache,
        lease,
        output: parts.output,
        plans: vec![(rev, plan.clone())],
        plan,
        plan_rev: rev,
        view: None,
        view_rev: None,
        resolved_sizes: Vec::new(),
        compare_view: None,
        selection: selection::SelectionState::new(),
        paint_stream: None,
        reported,
        base: parts.base,
        pixel_art: parts.pixel_art,
        explicit_color_space,
        saving: None,
        needs_reopen: false,
        audio: audio_state,
        sample_bound_literals,
        histograms: Vec::new(),
        last_ml_head_digest: None,
    };
    if let (Some(a), Some(input)) = (&st.audio, st.inputs.get(&InputId(0))) {
        editor.lock_published().input = Some((input.value.clone(), a.input.decoder.clone()));
        if let Some((generation, base)) = a.peaks.shown() {
            editor.publish_peaks(generation, base);
        }
    }
    let ticket = editor.latest.issue(editor.cancel.clone());
    let view = match editor.render(&mut st, vp, &ticket) {
        Ok(v) => v,
        Err(e) => {
            let pins = std::mem::take(&mut st.ml_pins).into_values().collect();
            drop((st, guard));
            super::fixed_pool::drop_ml_pins_outside_lock(&editor.library, pins);
            return Err(e);
        }
    };
    let selection = selection::sync_after_step(editor, &mut st, &vp.image());
    let (full, status) = (doc_delta(None, st.session.current()), Editor::status(&st));
    lend_audio_input(editor, &parts, &st);
    *guard = Some(st);
    editor.opened.store(true, Ordering::Release);
    drop(guard);
    tracing::info!(
        session = editor.id,
        item_id = editor.item_id,
        ms = started.elapsed().as_secs_f64() * 1000.0,
        "エディタを開きました"
    );
    Ok((
        source_info,
        StepOutcome {
            status,
            created: Vec::new(),
            rejected: None,
            doc: full,
            view,
            notices: warnings,
            selection,
        },
    ))
}

/// 開いた音声の入力を保存に貸す（M13 段 4C。`EngineServices::lend_input`。貸す形と貸すものは `audio::source::lent_input`）。
/// `finish_open` が状態のロックの中で、中止を確認したあとに呼ぶ（閉じるのが引き上げるのはロックを取ったあとなので、貸し残さない）。
fn lend_audio_input(editor: &Editor, parts: &OpenParts, st: &State) {
    let (Some(a), Some(input)) = (&st.audio, st.inputs.get(&InputId(0))) else {
        return;
    };
    let cx = audio::source::LendCx {
        item_id: editor.item_id,
        source: parts.source,
        format: parts.format,
        options_digest: parts.options_digest,
        anchor: parts.anchor.as_ref().map(|(anchor, _)| anchor),
    };
    let Some(lent) = audio::source::lent_input(&cx, input, &a.input) else {
        return;
    };
    if let Some(services) = editor.services.upgrade() {
        services.lend_input(&editor.id, lent);
    }
}

/// 波形のレベルの土台（ライブラリの解析のレベル）：ヘッドが元（バージョン 0）・入力の記録の値のダイジェストが事実の行と同じ・出力に量子化が
/// ない、をすべて満たせば、レベルのファイル（長い音声は粗いレベルだけのことがある。`audio::peaks::read_base`）と、空の文書から
/// 今の文書までに変わった区間（`Engine::delta`）。ほかは None。
fn audio_base(
    editor: &Editor,
    parts: &OpenParts,
    info: &audio::source::InputInfo,
    plan: &Plan,
    shapes: &BTreeMap<InputId, Shape>,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
) -> Option<(
    Arc<kura_engine::analysis::audio::peaks::Peaks>,
    audio::peaks::Dirty,
)> {
    let facts = parts.facts.as_ref()?;
    let decoded = info.decoded.as_ref()?;
    if parts.base.version != 0 || decoded.value_digest.0 != facts.value_digest {
        return None;
    }
    let path = parts.peaks_path.as_ref()?;
    let peaks = audio::peaks::read_base(path, info.rate, info.channels, info.frames)?;
    let empty = Graph::new_single();
    let dirty = editor
        .runtime
        .preview(|e| {
            let p0 = e.compile(&empty, shapes).ok()?;
            let delta = e.delta(&p0, inputs, plan, inputs).ok()?;
            delta.outputs.into_iter().find(|(o, _)| *o == parts.output)
        })
        .map(|(_, area)| audio::peaks::Dirty::of_area(&area))?;
    Some((peaks, dirty))
}

/// 読んだ入力（音声なら元の要約も）。
struct ReadInput {
    input: FingerprintedInput,
    audio: Option<audio::source::InputInfo>,
    warnings: Vec<String>,
}

/// 元を読む：音声は遅延のソースで開けるならそれ（[`audio::source::open_lazy`]）、アンカーのない長い音声は作業用のファイル
/// （[`read_work`]）、ほかは今の経路（丸ごと読む。`source::read`）。アンカーのない短い音声は、境の判定で段ごとに確保して読んだ
/// 形を今の経路に渡して読み直さない（段 7）。音声は今の経路が、試す読み方の形（アンカーの見出し・確保して読んだ元の形）で
/// 丸ごと読む上限を確認する（アンカーが遅延で使えなかった長い音声は TooLarge。元の形を先に読まない）。
fn read_input(
    editor: &Editor,
    parts: &OpenParts,
    limits: &kura_engine::Limits,
) -> Result<ReadInput, EditorError> {
    let runtime = &editor.runtime;
    // 確保の中で読んだ元の形（あれば今の経路で読み直さない）
    let mut known: Option<Shape> = None;
    if parts.audio {
        let lazy = runtime.preview(|_| {
            audio::source::open_lazy(&audio::source::LazyCx {
                codecs: &editor.codecs,
                original: &parts.original_path,
                source: parts.source,
                format: parts.format,
                opts: &parts.opts,
                anchor: parts.anchor.as_ref(),
                facts: parts.facts.as_ref(),
                limits,
                threads: runtime.preview_threads(),
                budget_total: runtime.budget().total(),
                mon: editor.cancel.as_ref(),
            })
        })?;
        if let Some(o) = lazy {
            return Ok(ReadInput {
                input: o.input,
                audio: Some(o.info),
                warnings: Vec::new(),
            });
        }
        // アンカーのないものは作業用のファイルの経路を試す。短い（か音声でない）なら、段ごとに確保して読んだ形を今の経路に渡す
        if parts.anchor.is_none()
            && let Some(store) = &parts.work_pcm
        {
            match read_work(editor, parts, store, limits)? {
                WorkRead::Opened(o) => {
                    let o = *o;
                    return Ok(ReadInput {
                        input: o.input,
                        audio: Some(o.info),
                        warnings: Vec::new(),
                    });
                }
                WorkRead::Short(shape) => known = Some(shape),
            }
        }
    }
    let read = source::read(&source::SourceCx {
        runtime,
        codecs: &editor.codecs,
        original: &parts.original_path,
        source: parts.source,
        format: parts.format,
        opts: &parts.opts,
        anchor: parts.anchor.clone(),
        limits,
        mon: editor.cancel.as_ref(),
        shape: known,
        check_whole: parts.audio,
    })?;
    if parts.audio != matches!(read.value, kura_engine::Value::Audio(_)) {
        return Err(EditorError::Invalid {
            message: "アイテムの種類と元の内容（音声か）が合いません".into(),
            issues: Vec::new(),
        });
    }
    let audio = match &read.value {
        kura_engine::Value::Audio(a) if parts.audio => Some(audio::source::InputInfo {
            rate: a.rate(),
            channels: u16::try_from(a.channels()).unwrap_or(u16::MAX),
            frames: a.frames() as u64,
            decoder: read.decoded.codec.clone(),
            lazy: false,
            decoded: Some(read.decoded.clone()),
            work: None,
        }),
        _ => None,
    };
    Ok(ReadInput {
        input: FingerprintedInput::decoded(read.value, parts.source, &read.decoded),
        audio,
        warnings: read.warnings,
    })
}

/// [`read_work`] の結果。
enum WorkRead {
    /// 作業用のファイルから遅延で開いた。
    Opened(Box<audio::source::OpenedAudio>),
    /// 短い（値が境以下）か音声でない：段ごとに確保して読んだ形（呼び出し側が今の経路に渡して丸ごと読む。読み直さない）。
    Short(Shape),
}

/// 直接読めない形式（アンカーなし）の音声：値が `work_threshold` を超えれば作業用のファイルにして遅延のソースで開く（同じキーの
/// ものがあれば使い回す）。短ければ、読んだ形（呼び出し側が丸ごと読む）。作る間の予算は対話の枠で待たずに確保し、閉じる・ほかを
/// 開くと止まる（`editor.cancel`）。
fn read_work(
    editor: &Editor,
    parts: &OpenParts,
    store: &WorkPcmStore,
    limits: &kura_engine::Limits,
) -> Result<WorkRead, EditorError> {
    let runtime = &editor.runtime;
    let started = Instant::now();
    let total = runtime.budget().total();
    let threads = runtime.preview_threads();
    let cx = audio::source::WorkCx {
        runtime,
        codecs: &editor.codecs,
        store,
        path: &parts.original_path,
        source: parts.source,
        format: parts.format,
        opts: &parts.opts,
        limits,
        mon: editor.cancel.as_ref(),
    };
    let handle = match store.find(&cx.key()) {
        // 試聴の /pcm が作ったもの（作られるのは長いものだけ）
        Some(h) => h,
        None => {
            let (shape, stage) = audio::source::read_shape_staged(&cx, None)?
                .map_err(|e| EditorError::from_engine("元の大きさを読めません", e))?;
            // 短い・音声でない（種類が合わない）ものは今の経路へ（丸ごと読み、種類は読んだ値で確認する。形は読み直さない）
            if !matches!(shape, Shape::Audio { .. })
                || shape.value_bytes() <= audio::source::work_threshold(total)
            {
                return Ok(WorkRead::Short(shape));
            }
            audio::source::make_work(&cx, shape, stage)?
        }
    };
    let opened = audio::source::open_work(handle, limits, threads, total)?;
    tracing::debug!(
        path = %opened.work.path().display(),
        ms = started.elapsed().as_secs_f64() * 1000.0,
        "元を作業用のファイルから開きました"
    );
    audio::source::work_input(opened, parts.source).map(|o| WorkRead::Opened(Box::new(o)))
}

/// 展開済み多レイヤー文書の出力形からキャンバス基準の `SourceInfo` を組む（M22 段 3）。
fn source_info_from_shape(shape: &Shape) -> SourceInfo {
    let (width, height) = shape_size(shape);
    let fmt_str = |fmt: kura_engine::value::PixelFormat| -> String {
        use kura_engine::value::PixelFormat::*;
        match fmt {
            Gray8 => "gray8",
            GrayA8 => "grayA8",
            Rgb8 => "rgb8",
            Rgba8 => "rgba8",
            Gray16 => "gray16",
            GrayA16 => "grayA16",
            Rgb16 => "rgb16",
            Rgba16 => "rgba16",
            Indexed8 => "indexed8",
        }
        .to_string()
    };
    match *shape {
        Shape::Image { fmt, .. } => SourceInfo {
            kind: "image",
            width,
            height,
            frames: None,
            format: Some(fmt_str(fmt)),
            audio: None,
        },
        Shape::Frames { count, fmt, .. } => SourceInfo {
            kind: "frames",
            width,
            height,
            frames: Some(count.max()),
            format: Some(fmt_str(fmt)),
            audio: None,
        },
        Shape::Audio { .. } => SourceInfo {
            kind: "audio",
            width: 0,
            height: 0,
            frames: None,
            format: None,
            audio: None,
        },
        Shape::Font { .. } | Shape::Lut { .. } => SourceInfo {
            kind: if matches!(shape, Shape::Font { .. }) {
                "font"
            } else {
                "lut"
            },
            width: 0,
            height: 0,
            frames: None,
            format: None,
            audio: None,
        },
    }
}

/// 元の形の要約。
fn source_info(
    shape: &Shape,
    value: kura_engine::Value,
    audio: Option<&audio::source::InputInfo>,
) -> SourceInfo {
    let (width, height) = shape_size(shape);
    let meta = match &value {
        kura_engine::Value::Audio(a) => Some(a.meta.clone()),
        _ => None,
    };
    let format = PartialValue::full(value);
    match shape {
        Shape::Image { .. } => SourceInfo {
            kind: "image",
            width,
            height,
            frames: None,
            format: format_name(&format),
            audio: None,
        },
        Shape::Frames { count, .. } => SourceInfo {
            kind: "frames",
            width,
            height,
            frames: Some(count.max()),
            format: format_name(&format),
            audio: None,
        },
        Shape::Audio { .. } => {
            let meta = meta.unwrap_or_default();
            SourceInfo {
                kind: "audio",
                width,
                height,
                frames: None,
                format: None,
                audio: audio.map(|a| AudioSourceInfo {
                    rate: a.rate,
                    channels: a.channels,
                    frames: a.frames,
                    bits: meta.source.map(|s| s.bits),
                    float: meta.source.is_some_and(|s| s.float),
                    loop_range: meta.loop_range.map(|l| (l.start, l.end)),
                    decoder: a.decoder.clone(),
                    lazy: a.lazy,
                }),
            }
        }
        Shape::Font { .. } | Shape::Lut { .. } => SourceInfo {
            kind: if matches!(shape, Shape::Font { .. }) {
                "font"
            } else {
                "lut"
            },
            width: 0,
            height: 0,
            frames: None,
            format: None,
            audio: None,
        },
    }
}
