//! Kura の Tauri アプリ本体。コマンドは薄く保ち、ロジックは `kura-core` / `kura-mac` に置く。

mod commands;
mod config;
mod dto;
mod engine;
mod error;
#[cfg(any(debug_assertions, test))]
mod ipc_split;
mod logging;
mod navigation;
mod protocol;
mod shortcut;
mod state;

pub use error::{AppError, AppErrorCode};

#[cfg(any(debug_assertions, test))]
use std::path::Path;
use std::process::ExitCode;
use std::sync::OnceLock;
#[cfg(any(debug_assertions, test))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

#[cfg(any(debug_assertions, test))]
use specta_typescript::Typescript;
use tauri::Manager;
use tauri_specta::{Builder, collect_commands, collect_events};

use crate::state::AppState;

/// 起動した時刻（起動時間の計測に使う）。
static STARTED: OnceLock<Instant> = OnceLock::new();

/// 起動からの経過ミリ秒。
pub(crate) fn since_start_ms() -> u64 {
    STARTED
        .get()
        .map(|t| u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// 型生成を通さずに登録するコマンド（生バイトを返すもの）。
const RAW_COMMANDS: [&str; 1] = ["items_query_ids"];

/// 型生成を通さないコマンドのハンドラー。
fn raw_handler() -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![commands::items::items_query_ids]
}

/// フロント用のドメイン分割型定義の出力先ディレクトリ（`src/ipc/generated/`）。
#[cfg(any(debug_assertions, test))]
const GENERATED_BINDINGS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../src/ipc/generated");

/// コマンドとイベントを登録した tauri-specta のビルダー。コマンドを増やしたらここに足す。
fn specta_builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new()
        .commands(collect_commands![
            commands::appearance::appearance_get,
            commands::appearance::appearance_set_theme,
            commands::bench::bench_report,
            commands::library::library_check_location,
            commands::library::library_create,
            commands::library::library_open,
            commands::library::library_restore,
            commands::library::library_info,
            commands::library::library_recent_list,
            commands::library::library_recent_pin,
            commands::library::library_recent_remove,
            commands::library::backups_list,
            commands::library::backup_now,
            commands::library::reveal_path,
            commands::library::library_usage,
            commands::library::library_cache_usage,
            commands::library::library_check,
            commands::export::export_start,
            commands::export::export_formats,
            commands::export::export_preview,
            commands::export::export_png_sequence,
            commands::import::import_preview,
            commands::import::import_start,
            commands::items::items_get,
            commands::items::item_detail,
            commands::asset::item_asset_get,
            commands::asset::item_asset_settings_set,
            commands::asset::item_anim_get,
            commands::asset::item_model_details_get,
            commands::edit::edit_open,
            commands::edit::edit_open_recipe,
            commands::edit::edit_step,
            commands::edit::edit_view,
            commands::edit::edit_compare_view,
            commands::edit::edit_selection_op,
            commands::edit::edit_mask_view,
            commands::edit::edit_layer_thumb,
            commands::edit::edit_sample,
            commands::edit::edit_histogram,
            commands::edit::edit_detect_horizon,
            commands::edit::edit_snap,
            commands::edit::edit_find_loop_points,
            commands::edit::edit_audio_auto_trim_silence,
            commands::edit::edit_eq_curve,
            commands::edit::edit_eq_match_compute,
            commands::edit::edit_eq_match_cancel,
            commands::edit::edit_measure,
            commands::edit::edit_spec_average,
            commands::edit::edit_formats,
            commands::edit::edit_close,
            commands::edit::edit_cancel_open,
            commands::edit::edit_save,
            commands::edit::edit_export_psd,
            commands::edit::edit_cancel_export_psd,
            commands::edit::edit_attach_lut_3d,
            commands::edit::edit_check_lut_exportable,
            commands::edit::edit_export_lut_cube,
            commands::edit::edit_ml_select,
            commands::edit::edit_ml_sam_select,
            commands::edit::edit_ml_sam_end,
            commands::edit::edit_ml_remove_background,
            commands::edit::edit_ml_regenerate_mask,
            commands::edit::edit_ml_inpaint,
            commands::edit::edit_ml_regenerate_patch,
            commands::edit::edit_cancel_ml,
            commands::edit::edit_versions,
            commands::edit::edit_pending_saves,
            commands::edit::edit_draft_discard,
            commands::items::library_counts,
            commands::items::triage_snapshot,
            commands::items::items_selection_info,
            commands::items::items_update,
            commands::items::entries_update,
            commands::items::items_trash,
            commands::items::items_restore,
            commands::items::trash_empty,
            commands::jobs::jobs_list,
            commands::jobs::job_cancel,
            commands::jobs::job_pause,
            commands::jobs::job_resume,
            commands::jobs::job_retry,
            commands::jobs::job_prioritize,
            commands::jobs::job_log,
            commands::downloads::download_detect,
            commands::downloads::download_defaults,
            commands::downloads::download_enqueue,
            commands::downloads::downloads_list,
            commands::downloads::download_prefs_get,
            commands::downloads::download_prefs_set,
            commands::downloads::tools_status,
            commands::downloads::tools_set_path,
            commands::downloads::tools_update,
            commands::downloads::download_archives,
            commands::downloads::download_archive_clear,
            commands::capture::capture_rules_list,
            commands::capture::capture_rule_save,
            commands::capture::capture_rule_delete,
            commands::capture::capture_rules_reorder,
            commands::capture::capture_run,
            commands::capture::capture_login,
            commands::capture::capture_login_status,
            commands::capture::capture_login_snapshot,
            commands::capture::capture_login_close,
            commands::capture::browser_open,
            commands::capture::browser_status,
            commands::capture::browser_close,
            commands::capture::browser_snapshot,
            commands::folders::folders_tree,
            commands::folders::folder_create,
            commands::folders::folder_update,
            commands::folders::folder_move,
            commands::folders::folder_delete,
            commands::folders::items_set_folders,
            commands::tags::tags_suggest,
            commands::tags::tag_resolve,
            commands::tags::tags_list,
            commands::tags::tag_detail,
            commands::tags::tag_update,
            commands::tags::tag_merge,
            commands::tags::tag_delete,
            commands::units::units_get,
            commands::units::unit_detail,
            commands::units::units_list,
            commands::units::unit_create_set,
            commands::units::unit_create_folder,
            commands::units::unit_update,
            commands::units::unit_add_items,
            commands::units::unit_remove_items,
            commands::units::unit_reorder,
            commands::units::unit_set_folders,
            commands::units::unit_delete,
            commands::search::query_parse,
            commands::search::query_suggest,
            commands::search::smart_folders_list,
            commands::search::smart_folder_save,
            commands::search::smart_folder_update,
            commands::search::smart_folder_delete,
            commands::player::playback_support_set,
            commands::player::play_queue,
            commands::player::playback_report,
            commands::player::proxy_request,
            commands::analysis::request_analysis,
            commands::analysis::retry_analysis,
            commands::player::open_external,
            commands::player::player_prefs_get,
            commands::player::player_prefs_set,
            commands::playlists::playlists_list,
            commands::playlists::playlist_get,
            commands::playlists::playlist_create,
            commands::playlists::playlist_update,
            commands::playlists::playlist_delete,
            commands::playlists::playlists_reorder,
            commands::playlists::playlist_set_granularity,
            commands::playlists::playlist_contents,
            commands::playlists::playlist_add,
            commands::playlists::playlist_move,
            commands::playlists::playlist_remove,
            commands::playlists::playlist_snapshot_to_files,
            commands::playlists::playlist_restore_entries,
            commands::playlists::playlist_regenerate,
            commands::playlists::playlist_save_state,
            commands::credits::licenses_list,
            commands::credits::license_create,
            commands::credits::license_update,
            commands::credits::license_delete,
            commands::credits::item_credit_get,
            commands::credits::item_credits_summary,
            commands::credits::item_credits_set,
            commands::credits::credits_collect,
            commands::credits::credits_render,
            commands::credits::credits_save,
            commands::projects::projects_list,
            commands::projects::project_add,
            commands::projects::project_rename,
            commands::projects::project_relocate,
            commands::projects::project_remove,
            commands::projects::projects_scan,
            commands::projects::project_items,
            commands::projects::item_projects,
            commands::projects::project_settings,
            commands::projects::project_settings_set,
            commands::projects::project_sync_status,
            commands::projects::project_sync_adopt,
            commands::projects::project_sync_unlink,
            commands::projects::project_sync_apply,
            commands::projects::project_sync_last_result,
            commands::projects::project_unused_scan,
            commands::projects::project_unused_cancel,
            commands::near_dup::near_dup_status,
            commands::near_dup::near_dup_start_backfill,
            commands::near_dup::near_dup_groups,
            commands::near_dup::near_dup_dismiss,
            commands::near_dup::near_dup_keep_best_trash_rest,
            commands::recipes::recipes_list,
            commands::recipes::recipe_get,
            commands::recipes::recipe_create,
            commands::recipes::recipe_replace,
            commands::recipes::recipe_rename,
            commands::recipes::recipe_describe,
            commands::recipes::recipes_reorder,
            commands::recipes::recipe_duplicate,
            commands::recipes::recipe_delete,
            commands::recipes::recipe_export,
            commands::recipes::recipe_import,
            commands::recipes::recipes_list_starters,
            commands::recipes::recipes_import_starter,
            commands::batch::batch_precheck,
            commands::batch::batch_precheck_cancel,
            commands::batch::batch_start,
            commands::batch::batch_result,
            commands::batch::batch_rows,
            commands::batch::batch_undo,
            commands::batch::merge_precheck,
            commands::batch::merge_start,
            commands::projects::project_for_dest,
            commands::credits::item_credit_preview,
            commands::dragout::dragout_start,
            commands::dragout::dragout_target,
            commands::dragout::dragout_target_set,
            commands::fonts::fonts_list_system,
            commands::fonts::fonts_import_system,
            commands::fonts::fonts_list_library,
            commands::ml_models::ml_models_list,
            commands::ml_models::ml_models_download,
            commands::ml_models::ml_models_cancel,
            commands::ml_models::ml_models_import_local,
            commands::ml_models::ml_models_delete,
        ])
        .events(collect_events![
            dto::JobProgress,
            dto::LoginShotEvent,
            dto::LibraryUpgradeEvent,
            commands::batch::BatchPrecheckProgress,
            commands::dragout::DragOutEnded,
            commands::ml_models::MlModelProgressEvent
        ])
        // ジョブの結果（resultJson）を読むための型
        .typ::<dto::ImportResultDto>()
        .typ::<dto::ExportResultDto>()
        // 種類の表（順・キューに入るか・プロキシ・長さ）。フロントの src/ipc/kinds.ts はこれを読む
        .typ::<dto::ItemKindInfoDto>()
        .constant("ITEM_KINDS", dto::item_kinds())
        // 検索の表（フィールドの名前・種類の語・半角と同じに扱う記号）。フロントの clauses.ts・ruleRows.ts・
        // kinds.ts はこれを読み、`透過:あり` を名前空間付きのタグとして扱わない（docs/search-query.md §3）
        .typ::<dto::QueryFieldNameDto>()
        .constant("QUERY_FIELD_NAMES", dto::query_field_names())
        .typ::<dto::QueryKindWordDto>()
        .constant("QUERY_KIND_WORDS", dto::query_kind_words())
        .typ::<dto::QuerySymbolDto>()
        .constant("QUERY_SYMBOLS", dto::query_symbols())
        // 解析の失敗の理由（`AssetFactsDto.errorCode`）。フロントの describe.test.ts が理由ごとの文言と照合する
        .constant("ANALYSIS_ERROR_CODES", dto::analysis_error_codes())
        // 編集の操作のカタログ（今のバージョンの操作の ID・バージョン・入力・引数の記述と表示の条件。エディタの「操作を追加」と引数パネルは
        // これを読む。docs/editing.md §7.2・§7.3）
        .typ::<kura_engine::op::OpDescriptor>()
        .constant("EDIT_OPS", commands::edit::edit_ops())
        // イコライザの範囲と既定（スペクトルの面・バンドの表。M17 段 5）
        .typ::<commands::edit::EditEqLimitsDto>()
        .typ::<commands::edit::EditEqDynamicLimitsDto>()
        .constant("EQ_LIMITS", commands::edit::eq_limits())
        // ID・ミリ秒・バイト数は 2^53 を超えないので number として扱う
        .dangerously_cast_bigints_to_number()
}

#[cfg(any(debug_assertions, test))]
static BINDINGS_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(any(debug_assertions, test))]
/// 型定義を `src/ipc/generated/*.ts`（2 層 DAG ドメイン分割）へ書き出す。
/// 内容が変わったファイルだけ同じディレクトリに一時ファイルを作って `rename` で原子的に置き換える。
fn export_bindings(builder: &Builder<tauri::Wry>) -> Result<(), BindingsError> {
    let temp = std::env::temp_dir().join(format!(
        "kura-bindings-{}-{}.ts",
        std::process::id(),
        BINDINGS_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let exported = builder.export(Typescript::default(), &temp);
    if let Err(err) = exported {
        let _ = std::fs::remove_file(&temp);
        return Err(err.into());
    }
    let rendered = std::fs::read_to_string(&temp);
    let _ = std::fs::remove_file(&temp);
    let rendered = rendered?;

    let split = ipc_split::split_bindings(&rendered)?;
    let updated = ipc_split::write_generated_dir(Path::new(GENERATED_BINDINGS_DIR), &split)?;
    if updated > 0 {
        tracing::info!(updated, "型定義（src/ipc/generated/）を更新しました");
    }
    Ok(())
}

#[cfg(any(debug_assertions, test))]
/// 内容が変わったときだけ `target` と同じディレクトリに一時ファイルを作って `rename` で
/// 原子的に置き換える（別ファイルシステム間の `EXDEV` を避ける）。
fn write_if_changed(target: &Path, rendered: &str) -> std::io::Result<bool> {
    match std::fs::read_to_string(target) {
        Ok(current) if current == rendered => return Ok(false),
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    replace_atomically(target, rendered)?;
    Ok(true)
}

#[cfg(any(debug_assertions, test))]
/// `target` と同じディレクトリに一時ファイルを作って `rename` で原子的に置き換える。
/// 書き込みや `rename` に失敗したら一時ファイルを消す。
fn replace_atomically(target: &Path, rendered: &str) -> std::io::Result<()> {
    let parent = target.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "書き出し先に親ディレクトリがありません",
        )
    })?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("bindings.ts");
    let staged = parent.join(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        BINDINGS_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(err) =
        std::fs::write(&staged, rendered).and_then(|()| std::fs::rename(&staged, target))
    {
        let _ = std::fs::remove_file(&staged);
        return Err(err);
    }
    Ok(())
}

#[cfg(any(debug_assertions, test))]
#[derive(Debug, thiserror::Error)]
enum BindingsError {
    #[error(transparent)]
    Export(#[from] specta_typescript::Error),
    #[error(transparent)]
    Split(#[from] ipc_split::SplitError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// アプリを起動し、終了まで待つ。
pub fn run() -> ExitCode {
    let _ = STARTED.set(Instant::now());
    let context = tauri::generate_context!();
    let _log_guard = logging::init(logging::log_dir(&context.config().identifier).as_deref());

    let builder = specta_builder();

    #[cfg(debug_assertions)]
    if let Err(err) = export_bindings(&builder) {
        tracing::warn!(%err, "型定義（src/ipc/generated/）の書き出しに失敗しました");
    }

    let typed = builder.invoke_handler();
    let raw = raw_handler();
    // kura:// の ACAO と main の移動の制限に使う、アプリのページの origin（docs/architecture.md §4.1・§11）
    let origin = kura_core::serve::AppOrigin::new(
        tauri::is_dev(),
        context
            .config()
            .build
            .dev_url
            .as_ref()
            .map(tauri::Url::as_str),
    );
    let main_origin = origin.clone();
    tracing::debug!(origin = origin.as_str(), "アプリの origin");
    let app = tauri::Builder::<tauri::Wry>::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .invoke_handler(move |invoke: tauri::ipc::Invoke<tauri::Wry>| {
            if RAW_COMMANDS.contains(&invoke.message.command()) {
                raw(invoke)
            } else {
                typed(invoke)
            }
        })
        .register_asynchronous_uri_scheme_protocol("kura", move |ctx, request, responder| {
            // ラベル・Origin・メソッドの判定は、ファイルに触る前（スレッドを起動する前）に行う
            let head = match protocol::gate(ctx.webview_label(), &request, &origin) {
                protocol::Gate::Done(response) => {
                    responder.respond(response);
                    return;
                }
                protocol::Gate::Serve { head } => head,
            };
            let app = ctx.app_handle().clone();
            let origin = origin.clone();
            tauri::async_runtime::spawn_blocking(move || {
                responder.respond(protocol::respond(&app, &request, &origin, head));
            });
        })
        .setup(move |app| {
            builder.mount_events(app);
            let config_path = app.path().app_config_dir()?.join("app.json");
            let state = AppState::new(config_path);
            let initial_theme = state.theme();
            app.manage(state);
            // キャプチャ用の Google Chrome は PATH にないので、アプリの場所を既定にする
            if let Some(chrome) = kura_mac::find_chrome() {
                kura_core::tools::set_default_location(kura_core::capture::CHROME_TOOL, chrome);
            }
            // フルスクリーンを抜けたあとも、キー（シアターの esc など）が WebView に届くように（ADR-128）
            kura_mac::keep_webview_focus_on_fullscreen();
            // main のウインドウは tauri.conf.json では作らず（create: false）、移動の制限とテーマ設定を付けてここで作る（§11）。
            // 状態を manage したあとなので、ページの最初の invoke から AppState がある
            navigation::create_main_window(app, main_origin, initial_theme)?;
            tracing::info!(version = env!("CARGO_PKG_VERSION"), "Kura を起動しました");
            Ok(())
        })
        .build(context);

    match app {
        Ok(app) => {
            app.run(|handle, event| {
                if let tauri::RunEvent::Exit = event {
                    // 実行中のジョブを止めて DB を閉じる（取り込みは次回の起動で続きから）
                    if let Some(state) = handle.try_state::<AppState>() {
                        // ログイン用の Chrome も閉じる（DevTools のポートを開いたままにしない。ADR-111）
                        state.close_login();
                        // 進行中の AI モデルダウンロードを中止する（M32b-1）
                        state.cancel_ml_downloads();
                        state.close();
                    }
                }
            });
            ExitCode::SUCCESS
        }
        Err(err) => {
            tracing::error!(%err, "アプリの実行に失敗しました");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    /// `cargo test` でも型定義を書き出す（GUI を起動せずに bindings.ts を更新できる）。
    #[test]
    fn export_bindings() {
        super::export_bindings(&super::specta_builder()).unwrap();
    }

    /// `write_if_changed` は内容が変わったときだけ同じディレクトリの `.tmp` から原子的に置き換え、
    /// 失敗時も含めて一時ファイルを残さない。
    #[test]
    fn write_if_changed_replaces_atomically_without_leaving_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("bindings.ts");

        assert!(super::write_if_changed(&target, "v1").unwrap());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "v1");
        assert!(!super::write_if_changed(&target, "v1").unwrap());
        assert!(super::write_if_changed(&target, "v2").unwrap());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "v2");

        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["bindings.ts"]);

        // `read_to_string` のエラー（NotFound 以外）もそのまま返し、一時ファイルを残さない。
        // また `rename` が失敗する場合（置き換え先がディレクトリ）も `.tmp-*` を消す
        let fail_dir = tempfile::tempdir().unwrap();
        let blocked = fail_dir.path().join("blocked");
        std::fs::create_dir(&blocked).unwrap();
        assert!(super::write_if_changed(&blocked, "v3").is_err());
        assert!(super::replace_atomically(&blocked, "v3").is_err());
        let fail_entries: Vec<_> = std::fs::read_dir(fail_dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(fail_entries, vec!["blocked"]);
    }

    /// 型定義に、引数の記述のフラグ（`origin`・`binds`）と新しい引数の種類（余白・キャンバスの長さ）が出る（M14 段 1）。
    /// `EDIT_OPS` の各引数にも同じ項目が入る。
    #[test]
    fn bindings_describe_param_origin_and_binds() {
        let temp =
            std::env::temp_dir().join(format!("kura-bindings-origin-{}.ts", std::process::id()));
        super::specta_builder()
            .export(super::Typescript::default(), &temp)
            .unwrap();
        let ts = std::fs::read_to_string(&temp).unwrap();
        std::fs::remove_file(&temp).unwrap();
        for needle in [
            "export type Origin = ",
            "\"free\" | ",
            "\"ratio\" | ",
            "\"source\";",
            "export type BindKind = ",
            "\"frameMs\" | ",
            "origin: Origin,",
            "binds: BindKind[],",
            "hidden: boolean,",
            "{ type: \"margin\" }",
            "{ type: \"canvasLength\" }",
            "\"binds\":[],",
            "\"origin\":\"free\",",
            "\"hidden\":false,",
            "\"hidden\":true,",
        ] {
            assert!(ts.contains(needle), "bindings に {needle} がありません");
        }
    }
}
