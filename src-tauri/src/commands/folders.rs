//! 仮想フォルダ：ツリー・作成・改名・色・移動・削除・アイテムの所属。

use kura_core::folders::{self, FolderPatch};
use kura_core::time::now_ms;
use tauri::State;

use super::blocking;
use super::items::session_for;
use crate::dto::{FolderNodeDto, FolderPatchDto};
use crate::error::AppError;
use crate::state::AppState;

/// すべての仮想フォルダ（ツリーはフロントで組み立てる）。`with_counts` なら件数も数える。
#[tauri::command]
#[specta::specta]
pub async fn folders_tree(
    state: State<'_, AppState>,
    with_counts: Option<bool>,
) -> Result<Vec<FolderNodeDto>, AppError> {
    let session = state.session()?;
    blocking(move || {
        let (nodes, counts) = session.library().db().read(|conn| {
            let nodes = folders::tree(conn)?;
            let counts = if with_counts.unwrap_or(false) {
                Some(folders::item_counts(conn)?)
            } else {
                None
            };
            Ok((nodes, counts))
        })?;
        Ok(nodes
            .into_iter()
            .map(|node| {
                let id = node.id;
                let mut dto = FolderNodeDto::from(node);
                dto.count = counts.as_ref().map(|c| c.get(&id).copied().unwrap_or(0));
                dto
            })
            .collect())
    })
    .await
}

/// フォルダを作る（`parent_id` がなければいちばん上）。作ったフォルダの ID を返す。
/// `session_id` が指定された場合は現在のライブラリセッションと一致しなければ `Conflict` を返す。
#[tauri::command]
#[specta::specta]
pub async fn folder_create(
    state: State<'_, AppState>,
    parent_id: Option<i64>,
    name: String,
    session_id: Option<u64>,
) -> Result<i64, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || {
        let now = now_ms();
        Ok(session
            .library()
            .db()
            .write(move |tx| folders::create(tx, parent_id, &name, now))?)
    })
    .await
}

/// 名前・色を変える。
#[tauri::command]
#[specta::specta]
pub async fn folder_update(
    state: State<'_, AppState>,
    id: i64,
    patch: FolderPatchDto,
) -> Result<(), AppError> {
    let session = state.session()?;
    let patch: FolderPatch = patch.into();
    blocking(move || {
        Ok(session
            .library()
            .db()
            .write(move |tx| folders::update(tx, id, &patch))?)
    })
    .await
}

/// フォルダを `parent_id` の下の `before_id` の前（なければ最後）へ移す。
#[tauri::command]
#[specta::specta]
pub async fn folder_move(
    state: State<'_, AppState>,
    id: i64,
    parent_id: Option<i64>,
    before_id: Option<i64>,
) -> Result<(), AppError> {
    let session = state.session()?;
    blocking(move || {
        Ok(session
            .library()
            .db()
            .write(move |tx| folders::move_to(tx, id, parent_id, before_id))?)
    })
    .await
}

/// フォルダと中のフォルダを消す（アイテムは残る）。消したフォルダの数を返す。
/// `session_id` が指定された場合は現在のライブラリセッションと一致しなければ `Conflict` を返す。
#[tauri::command]
#[specta::specta]
pub async fn folder_delete(
    state: State<'_, AppState>,
    id: i64,
    session_id: Option<u64>,
) -> Result<u32, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || {
        let n = session
            .library()
            .db()
            .write(move |tx| folders::delete(tx, id))?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    })
    .await
}

/// アイテムを `add` のフォルダに入れ、`remove` のフォルダから外す。
/// `session_id` が指定された場合は現在のライブラリセッションと一致しなければ `Conflict` を返す。
#[tauri::command]
#[specta::specta]
pub async fn items_set_folders(
    state: State<'_, AppState>,
    item_ids: Vec<i64>,
    add: Vec<i64>,
    remove: Vec<i64>,
    session_id: Option<u64>,
) -> Result<(), AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || {
        Ok(session
            .library()
            .db()
            .write(move |tx| folders::set_items(tx, &item_ids, &add, &remove))?)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AppErrorCode;
    use crate::state::LibraryTarget;
    use kura_core::library::Services;
    use kura_core::media::NoBackend;
    use std::sync::Arc;

    #[test]
    fn folder_mutations_reject_mismatched_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("app.json"));
        let (id_a, _) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("lib-a")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)),
                false,
            )
            .unwrap();
        let (id_b, _) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("lib-b")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)),
                false,
            )
            .unwrap();
        assert_eq!(
            session_for(&state, Some(id_a)).err().unwrap().code,
            AppErrorCode::Conflict
        );
        assert!(session_for(&state, Some(id_b)).is_ok());
        assert!(session_for(&state, None).is_ok());
    }
}
