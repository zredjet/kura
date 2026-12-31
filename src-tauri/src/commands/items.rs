//! 一覧（ID 先取り）と、表示範囲の詳細、アイテムの編集とゴミ箱。

use std::sync::atomic::{AtomicBool, Ordering};

use kura_core::entries::{self, EntryPatch};
use kura_core::items::{
    self, ItemPatch, ItemQuery, ItemView, TRIAGE_SNAPSHOT_LIMIT, detail, query_ids, recent_since,
    summaries, triage_snapshot as core_triage_snapshot,
};
use kura_core::query::{QueryContext, parse};
use kura_core::time::now_ms;
use tauri::State;
use tauri::ipc::Response;

use super::blocking;
use crate::dto::{
    EntriesUpdatedDto, EntryPatchDto, ItemDetailDto, ItemPatchDto, ItemSortDto, ItemSummaryDto,
    ItemViewDto, LibraryCountsDto, SelectionInfoDto, TrashEmptiedDto, TriageScopeDto,
    TriageSnapshotDto,
};
use crate::error::{AppError, AppErrorCode};
use crate::state::AppState;

/// 一覧の種類にする（「最近の取り込み」の起点は今の時刻から決める）。
pub(crate) fn to_view(view: ItemViewDto, now: i64) -> ItemView {
    match view {
        ItemViewDto::All => ItemView::All,
        ItemViewDto::Recent => ItemView::Recent {
            since: recent_since(now),
        },
        ItemViewDto::Unsorted => ItemView::Unsorted,
        ItemViewDto::Untagged => ItemView::Untagged,
        ItemViewDto::Random { seed } => ItemView::Random { seed },
        ItemViewDto::Trash => ItemView::Trash,
        ItemViewDto::Folder { id } => ItemView::Folder { id },
        ItemViewDto::Unit { id } => ItemView::Unit { id },
        ItemViewDto::Smart { id } => ItemView::Smart { id },
        ItemViewDto::Project { id } => ItemView::Project { id },
    }
}

static FIRST_IDS: AtomicBool = AtomicBool::new(true);
static FIRST_GET: AtomicBool = AtomicBool::new(true);

/// 条件に合う ID・縦横比・日付のグループを生バイトで返す（形式は docs/architecture.md §3）。
/// 生バイトを返すため tauri-specta を通さずに登録している（フロントは `src/ipc/items.ts` で読む）。
#[tauri::command]
pub async fn items_query_ids(
    state: State<'_, AppState>,
    utc_offset_minutes: i32,
    view: Option<ItemViewDto>,
    collapse_units: Option<bool>,
    query: Option<String>,
    sort: Option<ItemSortDto>,
) -> Result<Response, AppError> {
    let session = state.session()?;
    let bytes = blocking(move || {
        let now = now_ms();
        let filter = match query.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
            Some(text) => Some(
                parse(text)
                    .map_err(|e| AppError::new(AppErrorCode::InvalidQuery, e.message))?
                    .expr,
            ),
            None => None,
        };
        let query = ItemQuery {
            view: to_view(view.unwrap_or(ItemViewDto::All), now),
            collapse_units: collapse_units.unwrap_or(false),
            filter,
            sort: sort.map(Into::into).unwrap_or_default(),
        };
        let ctx = QueryContext {
            now_ms: now,
            utc_offset_minutes,
        };
        let list = session
            .library()
            .db()
            .read(|conn| query_ids(conn, &query, &ctx))?;
        if FIRST_IDS.swap(false, Ordering::Relaxed) {
            tracing::info!(
                items = list.ids.len(),
                since_start_ms = crate::since_start_ms(),
                "起動から一覧の ID を返すまで"
            );
        }
        Ok(list.encode())
    })
    .await?;
    Ok(Response::new(bytes))
}

/// 表示範囲の詳細（最大 200 件、渡した順）。
#[tauri::command]
#[specta::specta]
pub async fn items_get(
    state: State<'_, AppState>,
    ids: Vec<i64>,
) -> Result<Vec<ItemSummaryDto>, AppError> {
    let session = state.session()?;
    blocking(move || {
        let items = session.library().db().read(|conn| summaries(conn, &ids))?;
        if FIRST_GET.swap(false, Ordering::Relaxed) {
            // upgraded：この起動で DB を新しいバージョンにした（更新後の初回。NFR-01 の外として分けて記録する）
            let migration = session.library().migration();
            tracing::info!(
                items = items.len(),
                since_start_ms = crate::since_start_ms(),
                upgraded = migration.upgraded(),
                upgrade_ms = migration.total_ms(),
                "起動から最初のタイルの詳細を返すまで"
            );
        }
        Ok(items.into_iter().map(Into::into).collect())
    })
    .await
}

/// インスペクタ用の詳細（タグ・フォルダ・ユニットを含む）。
#[tauri::command]
#[specta::specta]
pub async fn item_detail(state: State<'_, AppState>, id: i64) -> Result<ItemDetailDto, AppError> {
    let session = state.session()?;
    blocking(move || Ok(session.library().db().read(|conn| detail(conn, id))?.into())).await
}

/// トリアージ（未整理の仕分け）のキューを原子的にスナップショット取得する（M28-1）。
/// `session_id` が現在のライブラリセッションと一致しない場合は `Conflict` を返す。
#[tauri::command]
#[specta::specta]
pub async fn triage_snapshot(
    state: State<'_, AppState>,
    session_id: u64,
    scope: TriageScopeDto,
    limit: Option<u32>,
) -> Result<TriageSnapshotDto, AppError> {
    let session = session_matching(&state, session_id)?;
    let bounded = limit
        .map(|n| usize::try_from(n).unwrap_or(TRIAGE_SNAPSHOT_LIMIT))
        .unwrap_or(TRIAGE_SNAPSHOT_LIMIT)
        .min(TRIAGE_SNAPSHOT_LIMIT);
    blocking(move || {
        Ok(session
            .library()
            .db()
            .read(|conn| core_triage_snapshot(conn, scope.into(), bounded))?
            .into())
    })
    .await
}

/// サイドバーの「ライブラリ」の件数。
#[tauri::command]
#[specta::specta]
pub async fn library_counts(state: State<'_, AppState>) -> Result<LibraryCountsDto, AppError> {
    let session = state.session()?;
    blocking(move || {
        let since = recent_since(now_ms());
        Ok(session
            .library()
            .db()
            .read(|conn| items::counts(conn, since))?
            .into())
    })
    .await
}

/// タイトル（1 件のとき）・評価・メモを変える。
/// `session_id` が指定された場合は現在のライブラリセッションと一致しなければ `Conflict` を返す。
#[tauri::command]
#[specta::specta]
pub async fn items_update(
    state: State<'_, AppState>,
    ids: Vec<i64>,
    patch: ItemPatchDto,
    session_id: Option<u64>,
) -> Result<(), AppError> {
    let session = session_for(&state, session_id)?;
    let patch: ItemPatch = patch.into();
    blocking(move || {
        let now = now_ms();
        Ok(session
            .library()
            .db()
            .write(move |tx| items::update(tx, &ids, &patch, now))?)
    })
    .await
}

/// アイテムとユニットに評価・メモ・タグをまとめて付け外しする（ユニットはメンバー全員にも）。
/// `session_id` が指定された場合は現在のライブラリセッションと一致しなければ `Conflict` を返す。
#[tauri::command]
#[specta::specta]
pub async fn entries_update(
    state: State<'_, AppState>,
    item_ids: Vec<i64>,
    unit_ids: Vec<i64>,
    patch: EntryPatchDto,
    session_id: Option<u64>,
) -> Result<EntriesUpdatedDto, AppError> {
    let session = session_for(&state, session_id)?;
    let patch: EntryPatch = patch.into();
    blocking(move || {
        let now = now_ms();
        let done = session
            .library()
            .db()
            .write(move |tx| entries::update(tx, &item_ids, &unit_ids, &patch, now))?;
        Ok(done.into())
    })
    .await
}

/// ゴミ箱に入れる。入れた件数を返す。
/// `session_id` が指定された場合は現在のライブラリセッションと一致しなければ `Conflict` を返す。
#[tauri::command]
#[specta::specta]
pub async fn items_trash(
    state: State<'_, AppState>,
    ids: Vec<i64>,
    session_id: Option<u64>,
) -> Result<u32, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || {
        let now = now_ms();
        let n = session
            .library()
            .db()
            .write(move |tx| items::trash(tx, &ids, now))?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    })
    .await
}

/// ゴミ箱から戻す。戻した件数を返す。
/// `session_id` が指定された場合は現在のライブラリセッションと一致しなければ `Conflict` を返す。
#[tauri::command]
#[specta::specta]
pub async fn items_restore(
    state: State<'_, AppState>,
    ids: Vec<i64>,
    session_id: Option<u64>,
) -> Result<u32, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || {
        let now = now_ms();
        let n = session
            .library()
            .db()
            .write(move |tx| items::restore(tx, &ids, now))?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    })
    .await
}

/// ゴミ箱を空にする（実ファイルも消す。確認はフロントで行う）。
/// `session_id` が指定された場合は現在のライブラリセッションと一致しなければ `Conflict` を返す。
#[tauri::command]
#[specta::specta]
pub async fn trash_empty(
    state: State<'_, AppState>,
    session_id: Option<u64>,
) -> Result<TrashEmptiedDto, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || empty_trash_for_session(&session)).await
}

fn empty_trash_for_session(
    session: &kura_core::library::LibrarySession,
) -> Result<TrashEmptiedDto, AppError> {
    let result = session.library().empty_trash()?;
    tracing::info!(
        items = result.items,
        bytes = result.bytes,
        failed = result.failed,
        "ゴミ箱を空にしました"
    );
    Ok(result.into())
}

/// 複数選択のインスペクタに出す集計（評価・メモ・タグ・フォルダ）。
#[tauri::command]
#[specta::specta]
pub async fn items_selection_info(
    state: State<'_, AppState>,
    ids: Vec<i64>,
) -> Result<SelectionInfoDto, AppError> {
    let session = state.session()?;
    blocking(move || {
        Ok(session
            .library()
            .db()
            .read(|conn| items::selection_info(conn, &ids))?
            .into())
    })
    .await
}

/// トリアージのスナップショットや変更コマンドで `session_id` を検証して返す（テストしやすいよう分離）。
pub(crate) fn session_matching(
    state: &AppState,
    session_id: u64,
) -> Result<std::sync::Arc<kura_core::library::LibrarySession>, AppError> {
    let (current_id, session) = state.session_with_id()?;
    if current_id != session_id {
        return Err(AppError::new(
            AppErrorCode::Conflict,
            "ライブラリが切り替わったため操作を実行できませんでした",
        ));
    }
    Ok(session)
}

/// `session_id` が指定されていれば現在のセッションと一致するか検証する（`None` は後方互換で現在のセッションを返す）。
pub(crate) fn session_for(
    state: &AppState,
    session_id: Option<u64>,
) -> Result<std::sync::Arc<kura_core::library::LibrarySession>, AppError> {
    match session_id {
        Some(id) => session_matching(state, id),
        None => state.session(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::LibraryTarget;
    use kura_core::library::Services;
    use kura_core::media::NoBackend;
    use std::sync::Arc;

    #[test]
    fn triage_snapshot_rejects_mismatched_library_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("app.json"));
        assert_eq!(
            session_matching(&state, 1).err().unwrap().code,
            AppErrorCode::NotFound
        );
        let (id_a, _) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("lib-a")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)),
                false,
            )
            .unwrap();
        assert!(session_matching(&state, id_a).is_ok());
        assert!(session_for(&state, None).is_ok());
        assert!(session_for(&state, Some(id_a)).is_ok());
        assert_eq!(
            session_matching(&state, id_a + 1).err().unwrap().code,
            AppErrorCode::Conflict
        );
        assert_eq!(
            session_for(&state, Some(id_a + 1)).err().unwrap().code,
            AppErrorCode::Conflict
        );

        let (id_b, _) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("lib-b")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)),
                false,
            )
            .unwrap();
        assert_ne!(id_a, id_b);
        assert_eq!(
            session_matching(&state, id_a).err().unwrap().code,
            AppErrorCode::Conflict
        );
        assert_eq!(
            session_for(&state, Some(id_a)).err().unwrap().code,
            AppErrorCode::Conflict
        );
        assert!(session_matching(&state, id_b).is_ok());
        assert!(session_for(&state, Some(id_b)).is_ok());
    }

    #[test]
    fn trash_empty_rejects_mismatched_session_id() {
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

        let err = session_for(&state, Some(id_a)).err().unwrap();
        assert_eq!(err.code, AppErrorCode::Conflict);

        let session_b = session_for(&state, Some(id_b)).unwrap();
        let emptied = empty_trash_for_session(&session_b).unwrap();
        assert_eq!(emptied.items, 0);
    }
}
