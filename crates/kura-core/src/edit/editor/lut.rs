//! 3D LUT（`.cube`）の文書添付一時固定資源インポート・書き出し可否判定・原子的書き出し（M33b）。
//!
//! - `.cube` は `import::format_id` や `FORMATS` には登録せず、ライブラリ素材 `items` にはしない。
//! - 読み込みは絶対パス・通常ファイル・非シンボリックリンク（`O_NOFOLLOW | O_NONBLOCK`）・
//!   `Limits::max_lut_bytes` 上限を検証し、`CubeCodec` で厳密復号したうえでクラッシュ安全に
//!   CAS＋`blobs` 台帳へ登録し、1 Undo 手で `InputRole::Fixed`＋`adjust.lut_3d` を追加する。
//! - 書き出しは明示的な 13 操作ホワイトリスト（`kura_engine::lut_export`）を通過した場合のみ、
//!   合成 `Rgb16` 格子画像を実描画して同一ディレクトリの `.kura-lut-*.tmp`（`0600` / `O_CREAT | O_EXCL | O_NOFOLLOW`）
//!   から `sync_all` → `rename` → 親ディレクトリ `sync_all` で原子的に保存する。

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kura_engine::Value;
use kura_engine::budget::Class;
use kura_engine::codec::cube::FORMAT as CUBE_FORMAT;
use kura_engine::doc::{
    DecodeOptions, InputId, InputRole as DocRole, InputSlot, Node, NodeId, PortRef,
};
use kura_engine::lut_export::{EXPORT_LUT_SIZES, export_graph_to_cube};
use kura_engine::monitor::Monitor;
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::session::{CommitMode, Edit};
use serde_json::json;

use super::super::anchors;
use super::super::export_psd::check_export_path;
use super::fixed_pool::register_fixed_external;
use super::{
    Editor, EditorEnv, EditorError, EphemeralBlobOrigin, LoadedFixed, SaveKind, StepOutcome,
    Viewport, commit_doc_checked, editor_of, layers, selection, settle,
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

const READ_CHUNK: usize = 64 * 1024;

/// 3D LUT（`.cube`）書き出し可否チェック結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LutExportCheck {
    /// 現在の文書を `.cube` として書き出せるか。
    pub exportable: bool,
    /// 書き出しをブロックしている有効ノードの操作 ID 一覧。
    pub blocking_ops: Vec<String>,
}

/// 3D LUT（`.cube`）書き出し完了結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LutExportResult {
    /// 書き出し先ファイルパス。
    pub path: PathBuf,
    /// 書き出したファイルのバイト数。
    pub size_bytes: u64,
    /// 1 辺の格子サイズ（`17` / `33` / `65`）。
    pub size: u32,
}

fn normalize_color_space(color_space: Option<&str>) -> Result<&'static str, EditorError> {
    match color_space.unwrap_or("working") {
        "working" => Ok("working"),
        "srgb" => Ok("srgb"),
        "displayP3" => Ok("displayP3"),
        other => Err(EditorError::Invalid {
            message: format!("未対応の LUT 色空間です（{other}）"),
            issues: Vec::new(),
        }),
    }
}

/// `.cube` 入力ファイルを安全に読む（絶対パス・通常ファイル・非シンボリックリンク・サイズ上限）。
fn read_cube_file_safe(path: &Path, limit: u64, mon: &dyn Monitor) -> Result<Vec<u8>, EditorError> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(EditorError::Invalid {
            message: "3D LUT ファイルのパスが正しくありません".into(),
            issues: Vec::new(),
        });
    }
    let sym = std::fs::symlink_metadata(path).map_err(|e| EditorError::Invalid {
        message: format!("3D LUT ファイルを確認できません：{e}"),
        issues: Vec::new(),
    })?;
    if sym.file_type().is_symlink() {
        return Err(EditorError::Invalid {
            message: "シンボリックリンクの 3D LUT ファイルは読み込めません".into(),
            issues: Vec::new(),
        });
    }
    if !sym.file_type().is_file() {
        return Err(EditorError::Invalid {
            message: "通常のファイルを選択してください".into(),
            issues: Vec::new(),
        });
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use crate::project::sync_status::{O_NOFOLLOW, O_NONBLOCK};
        use std::os::unix::fs::OpenOptionsExt;
        if O_NOFOLLOW != 0 || O_NONBLOCK != 0 {
            opts.custom_flags(O_NOFOLLOW | O_NONBLOCK);
        }
    }
    let mut file = opts.open(path).map_err(|e| EditorError::Invalid {
        message: format!("3D LUT ファイルを開けません：{e}"),
        issues: Vec::new(),
    })?;
    let meta = file.metadata().map_err(|e| EditorError::Invalid {
        message: format!("3D LUT ファイルの情報を取得できません：{e}"),
        issues: Vec::new(),
    })?;
    if !meta.is_file() {
        return Err(EditorError::Invalid {
            message: "通常のファイルを選択してください".into(),
            issues: Vec::new(),
        });
    }
    let len = meta.len();
    if len == 0 {
        return Err(EditorError::Invalid {
            message: ".cube ファイルが空です".into(),
            issues: Vec::new(),
        });
    }
    if len > limit {
        return Err(EditorError::TooLarge(format!(
            ".cube ファイル（{len} B）が上限 {limit} B を超えます"
        )));
    }

    let mut buf = Vec::with_capacity(len.min(64 * 1024) as usize);
    let mut chunk = [0u8; READ_CHUNK];
    loop {
        if mon.canceled() {
            return Err(EditorError::Canceled);
        }
        let n = file.read(&mut chunk).map_err(|e| EditorError::Invalid {
            message: format!("3D LUT ファイルを読めません：{e}"),
            issues: Vec::new(),
        })?;
        if n == 0 {
            break;
        }
        if (buf.len() as u64).saturating_add(n as u64) > limit {
            return Err(EditorError::TooLarge(format!(
                ".cube ファイルが上限 {limit} B を超えます"
            )));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    if buf.is_empty() {
        return Err(EditorError::Invalid {
            message: ".cube ファイルが空です".into(),
            issues: Vec::new(),
        });
    }
    Ok(buf)
}

/// 同一ディレクトリの一時ファイル（`0600`・`O_CREAT | O_EXCL | O_NOFOLLOW`）へ書き、`sync_all` → `rename` → 親 `sync_all`。
fn write_cube_atomic(dest: &Path, bytes: &[u8]) -> Result<(), EditorError> {
    if let Ok(meta) = std::fs::symlink_metadata(dest) {
        if meta.file_type().is_symlink() {
            return Err(EditorError::Invalid {
                message: "シンボリックリンクの上書きはできません".into(),
                issues: Vec::new(),
            });
        }
        if meta.is_dir() {
            return Err(EditorError::Invalid {
                message: "フォルダには書き出せません".into(),
                issues: Vec::new(),
            });
        }
    }
    let parent = dest.parent().ok_or_else(|| EditorError::Invalid {
        message: "書き出し先のフォルダが見つかりません".into(),
        issues: Vec::new(),
    })?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".kura-lut-{}-{seq}.tmp", std::process::id()));

    struct TmpGuard(PathBuf, bool);
    impl Drop for TmpGuard {
        fn drop(&mut self) {
            if self.1 {
                let _ = std::fs::remove_file(&self.0);
            }
        }
    }
    let mut guard = TmpGuard(tmp_path.clone(), true);

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use crate::project::sync_status::O_NOFOLLOW;
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
        if O_NOFOLLOW != 0 {
            opts.custom_flags(O_NOFOLLOW);
        }
    }
    let mut file = opts
        .open(&tmp_path)
        .map_err(|e| EditorError::Failed(format!("一時ファイルを作成できません：{e}")))?;
    file.write_all(bytes)
        .map_err(|e| EditorError::Failed(format!("3D LUT を書き込めません：{e}")))?;
    file.sync_all()
        .map_err(|e| EditorError::Failed(format!("3D LUT の同期に失敗しました：{e}")))?;
    drop(file);

    std::fs::rename(&tmp_path, dest)
        .map_err(|e| EditorError::Failed(format!("書き出し先へ配置できません：{e}")))?;
    guard.1 = false;

    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// `.cube` 3D LUT ファイルを文書に添付する一時固定資源として読み込み、`adjust.lut_3d` ノードを 1 Undo 手で追加する。
pub fn attach_lut_3d(
    env: &EditorEnv<'_>,
    session: &str,
    path: &Path,
    color_space: Option<&str>,
    vp: &Viewport,
) -> Result<StepOutcome, EditorError> {
    let cs = normalize_color_space(color_space)?;
    let editor = editor_of(env, session)?;
    if editor.recipe.is_some() {
        return Err(EditorError::Invalid {
            message: "レシピの見本編集では 3D LUT (.cube) を読み込めません".into(),
            issues: Vec::new(),
        });
    }
    let limits = {
        let guard = editor.lock_state();
        let st = guard.as_ref().ok_or(EditorError::NoSession)?;
        if st.needs_reopen {
            return Err(EditorError::Conflict(
                "版に戻したので、エディタを開き直してください".into(),
            ));
        }
        if st.audio.is_some() {
            return Err(EditorError::Invalid {
                message: "音声のエディタには 3D LUT を読み込めません".into(),
                issues: Vec::new(),
            });
        }
        if st.session.is_provisional() {
            return Err(EditorError::Conflict(
                "操作の途中で 3D LUT は読み込めません".into(),
            ));
        }
        editor.runtime.preview(|e| e.limits().clone())
    };

    // 錠の外で安全読込・厳密復号・クラッシュ安全 CAS 登録を行う
    let bytes = read_cube_file_safe(path, limits.max_lut_bytes, editor.cancel.as_ref())?;
    let (decoded_val, decoded_stamp) = editor
        .runtime
        .preview(|_| {
            editor.codecs.decode(
                &mut Cursor::new(&bytes),
                CUBE_FORMAT,
                &DecodeOptions::default(),
                &limits,
                editor.cancel.as_ref(),
            )
        })
        .map_err(|e| EditorError::from_engine("3D LUT (.cube) を読み込めません", e))?;
    if !matches!(decoded_val, Value::Lut(_)) {
        return Err(EditorError::Failed("3D LUT の復号結果が不正です".into()));
    }
    let opt_digest = anchors::options_digest(&DecodeOptions::default())?;
    let (hash, blob_id, created_new_blob) =
        layers::merge::place_ephemeral_bytes(env.library, CUBE_FORMAT, &bytes)?;

    let ticket = editor.latest.issue(editor.cancel.clone());
    editor.latest.supersede(ticket.generation());

    let mut guard = editor.lock_state();
    let rollback_db = |created: bool| {
        if created {
            layers::merge::release_ephemeral_blobs(env.library, &[hash]);
        }
    };
    if editor.cancel.canceled() {
        rollback_db(created_new_blob);
        return Err(EditorError::Canceled);
    }
    let Some(st) = guard.as_mut() else {
        rollback_db(created_new_blob);
        return Err(EditorError::NoSession);
    };
    if st.needs_reopen {
        rollback_db(created_new_blob);
        return Err(EditorError::Conflict(
            "版に戻したので、エディタを開き直してください".into(),
        ));
    }
    if st.audio.is_some() {
        rollback_db(created_new_blob);
        return Err(EditorError::Invalid {
            message: "音声のエディタには 3D LUT を読み込めません".into(),
            issues: Vec::new(),
        });
    }
    if st.session.is_provisional() {
        rollback_db(created_new_blob);
        return Err(EditorError::Conflict(
            "操作の途中で 3D LUT は読み込めません".into(),
        ));
    }

    let pool_key = (hash, opt_digest);
    let inserted_into_pool = if !st.fixed_pool.contains_key(&pool_key) {
        let shape = decoded_val.shape();
        let fp_input = FingerprintedInput::decoded(decoded_val, hash, &decoded_stamp);
        if let Err(err) = register_fixed_external(st, &editor.runtime, &fp_input.value) {
            rollback_db(created_new_blob);
            return Err(err);
        }
        st.fixed_pool.insert(
            pool_key,
            LoadedFixed {
                input: fp_input,
                shape,
                blob_id,
                format: CUBE_FORMAT,
            },
        );
        true
    } else {
        false
    };

    let inserted_ephemeral = if created_new_blob && !st.ephemeral_fixed_blobs.contains_key(&hash) {
        st.ephemeral_fixed_blobs.insert(
            hash,
            EphemeralBlobOrigin {
                created_in_session: true,
            },
        );
        true
    } else {
        if let Some(origin) = st.ephemeral_fixed_blobs.get_mut(&hash) {
            origin.created_in_session = true;
        }
        false
    };

    let cleanup_on_err = |st: &mut super::State| {
        if inserted_into_pool && let Some(removed) = st.fixed_pool.remove(&pool_key) {
            st.cache.unregister_external(&removed.input.value);
            settle(st);
        }
        if inserted_ephemeral {
            st.ephemeral_fixed_blobs.remove(&hash);
        }
        rollback_db(created_new_blob);
    };

    let mut g = st.session.head().to_graph();
    let role = DocRole::Fixed { hash };
    let decode = DecodeOptions::default();
    let lut_input_id = if let Some(slot) = g
        .inputs
        .iter()
        .find(|s| s.role == role && s.decode == decode)
    {
        slot.id
    } else {
        let next_num = g.inputs.iter().map(|s| s.id.0).max().map_or(0, |m| m + 1);
        let id = InputId(next_num);
        g.inputs.push(InputSlot { id, role, decode });
        id
    };
    let Some(out_slot) = g.outputs.iter().position(|o| o.id == st.output) else {
        cleanup_on_err(st);
        return Err(EditorError::Failed("出力スロットが見つかりません".into()));
    };
    let prev_port = g.outputs[out_slot].from;
    let node_id = NodeId(g.next_id);
    let Some(next_id) = g.next_id.checked_add(1) else {
        cleanup_on_err(st);
        return Err(EditorError::Failed("ノード ID が上限に達しました".into()));
    };
    g.next_id = next_id;
    g.nodes.push(Node {
        id: node_id,
        op: "adjust.lut_3d".into(),
        v: 1,
        params: json!({
            "intensity": 100.0,
            "colorSpace": cs,
        }),
        inputs: vec![prev_port, PortRef::Input { id: lut_input_id }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.outputs[out_slot].from = PortRef::Node { id: node_id };

    let head_before = st.session.head_rev();
    if let Err(err) = editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, Edit::Replace { graph: g }, CommitMode::Step))
    {
        cleanup_on_err(st);
        return Err(EditorError::from_engine(
            "3D LUT ノードを追加できません",
            err,
        ));
    }

    let draft_wants_head = !editor.autosave.is_off()
        && (st.session.is_dirty() || st.saving.is_some_and(|s| s.kind != SaveKind::Revert));
    let mut head_protected_by_draft = false;
    let mut ensure_res: Result<(), EditorError> = Ok(());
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
                        editor.schedule_draft_immediate(st);
                        head_protected_by_draft = true;
                    }
                }
                Err(err) => {
                    ensure_res = Err(err);
                }
            }
        } else {
            editor.schedule_draft_immediate(st);
        }
    }
    layers::merge::release_unreferenced_ephemeral_blobs(env.library, st, !head_protected_by_draft);
    ensure_res?;

    let view = editor.render(st, vp, &ticket)?;
    let ivp = vp.image();
    let sel = selection::sync_after_step(&editor, st, &ivp);
    Ok(StepOutcome {
        status: Editor::status(st),
        created: vec![node_id],
        rejected: None,
        doc: Editor::report_doc(st),
        view,
        notices: Vec::new(),
        selection: sel,
    })
}

/// 現在の確定頭を `.cube` 3D LUT として書き出せるか検査する。
pub fn check_lut_exportable(
    env: &EditorEnv<'_>,
    session: &str,
) -> Result<LutExportCheck, EditorError> {
    let editor = editor_of(env, session)?;
    let guard = editor.lock_state();
    let st = guard.as_ref().ok_or(EditorError::NoSession)?;
    if st.audio.is_some() {
        return Ok(LutExportCheck {
            exportable: false,
            blocking_ops: vec!["audio".to_string()],
        });
    }
    let graph = st.session.head().to_graph();
    match kura_engine::lut_export::check_lut_exportable(&graph) {
        Ok(()) => Ok(LutExportCheck {
            exportable: true,
            blocking_ops: Vec::new(),
        }),
        Err(blocking_ops) => Ok(LutExportCheck {
            exportable: false,
            blocking_ops,
        }),
    }
}

/// 現在の確定頭を `.cube` 3D LUT ファイルへ原子的に書き出す。
pub fn export_lut_cube(
    env: &EditorEnv<'_>,
    session: &str,
    dest_path: &Path,
    size: u32,
    title: Option<&str>,
) -> Result<LutExportResult, EditorError> {
    if !EXPORT_LUT_SIZES.contains(&size) {
        return Err(EditorError::Invalid {
            message: format!("3D LUT の書き出しサイズは 17・33・65 のいずれかです（{size}）"),
            issues: Vec::new(),
        });
    }
    let dest = check_export_path(env.library, dest_path)?;
    let editor = editor_of(env, session)?;

    let (graph, wcs, fixed_inputs) = {
        let guard = editor.lock_state();
        let st = guard.as_ref().ok_or(EditorError::NoSession)?;
        if st.needs_reopen {
            return Err(EditorError::Conflict(
                "版に戻したので、エディタを開き直してください".into(),
            ));
        }
        if st.audio.is_some() {
            return Err(EditorError::Invalid {
                message: "音声のエディタからは 3D LUT を書き出せません".into(),
                issues: Vec::new(),
            });
        }
        if st.session.is_provisional() {
            return Err(EditorError::Conflict(
                "操作の途中で 3D LUT は書き出せません".into(),
            ));
        }
        let head = st.session.head();
        let graph = head.to_graph();
        let wcs = head.working_color_space();
        let mut fixed_inputs: BTreeMap<InputId, FingerprintedInput> = BTreeMap::new();
        for slot in &graph.inputs {
            if let DocRole::Fixed { hash } = slot.role {
                let opt_digest = anchors::options_digest(&slot.decode)?;
                if let Some(loaded) = st.fixed_pool.get(&(hash, opt_digest)) {
                    fixed_inputs.insert(slot.id, loaded.input.clone());
                }
            }
        }
        (graph, wcs, fixed_inputs)
    };

    let cube_est = u64::from(size)
        .saturating_mul(u64::from(size))
        .saturating_mul(u64::from(size))
        .saturating_mul(48)
        .max(1 << 20);
    let _lease = editor
        .runtime
        .budget()
        .acquire(cube_est, Class::Interactive, editor.cancel.as_ref())
        .map_err(|e| EditorError::from_engine("3D LUT 書き出しのメモリを確保できません", e))?;

    let text = editor
        .runtime
        .preview(|engine| {
            export_graph_to_cube(
                engine,
                &graph,
                &fixed_inputs,
                wcs,
                size,
                title,
                editor.cancel.as_ref(),
            )
        })
        .map_err(|e| EditorError::from_engine("3D LUT (.cube) を書き出せません", e))?;

    let bytes = text.as_bytes();
    write_cube_atomic(&dest, bytes)?;
    Ok(LutExportResult {
        path: dest,
        size_bytes: bytes.len() as u64,
        size,
    })
}
