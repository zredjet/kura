//! IPC コマンド・定数・明示型アンカーのドメイン割り当て表（26 ドメイン＋定数 2 ファイル）。

pub(super) fn command_domain(rust_name: &str) -> Option<&'static str> {
    match rust_name {
        // analysis
        "request_analysis" | "retry_analysis" => Some("analysis"),
        // appearance
        "appearance_get" | "appearance_set_theme" => Some("appearance"),
        // asset
        "item_asset_get"
        | "item_asset_settings_set"
        | "item_anim_get"
        | "item_model_details_get" => Some("asset"),
        // batch
        "batch_precheck"
        | "batch_precheck_cancel"
        | "batch_start"
        | "batch_result"
        | "batch_rows"
        | "batch_undo"
        | "merge_precheck"
        | "merge_start" => Some("batch"),
        // bench
        "bench_report" => Some("bench"),
        // capture
        "capture_rules_list"
        | "capture_rule_save"
        | "capture_rule_delete"
        | "capture_rules_reorder"
        | "capture_run"
        | "capture_login"
        | "capture_login_status"
        | "capture_login_snapshot"
        | "capture_login_close"
        | "browser_open"
        | "browser_status"
        | "browser_close"
        | "browser_snapshot" => Some("capture"),
        // credits
        "licenses_list"
        | "license_create"
        | "license_update"
        | "license_delete"
        | "item_credit_get"
        | "item_credits_summary"
        | "item_credits_set"
        | "credits_collect"
        | "credits_render"
        | "credits_save"
        | "item_credit_preview" => Some("credits"),
        // downloads
        "download_detect"
        | "download_defaults"
        | "download_enqueue"
        | "downloads_list"
        | "download_prefs_get"
        | "download_prefs_set"
        | "tools_status"
        | "tools_set_path"
        | "tools_update"
        | "download_archives"
        | "download_archive_clear" => Some("downloads"),
        // dragout
        "dragout_start" | "dragout_target" | "dragout_target_set" => Some("dragout"),
        // edit
        "edit_open"
        | "edit_open_recipe"
        | "edit_step"
        | "edit_view"
        | "edit_compare_view"
        | "edit_selection_op"
        | "edit_mask_view"
        | "edit_layer_thumb"
        | "edit_sample"
        | "edit_histogram"
        | "edit_detect_horizon"
        | "edit_snap"
        | "edit_find_loop_points"
        | "edit_audio_auto_trim_silence"
        | "edit_eq_curve"
        | "edit_eq_match_compute"
        | "edit_eq_match_cancel"
        | "edit_measure"
        | "edit_spec_average"
        | "edit_formats"
        | "edit_close"
        | "edit_cancel_open"
        | "edit_save"
        | "edit_export_psd"
        | "edit_cancel_export_psd"
        | "edit_attach_lut_3d"
        | "edit_check_lut_exportable"
        | "edit_export_lut_cube"
        | "edit_ml_select"
        | "edit_ml_sam_select"
        | "edit_ml_sam_end"
        | "edit_ml_remove_background"
        | "edit_ml_regenerate_mask"
        | "edit_ml_inpaint"
        | "edit_ml_regenerate_patch"
        | "edit_cancel_ml"
        | "edit_versions"
        | "edit_pending_saves"
        | "edit_draft_discard" => Some("edit"),
        // export
        "export_start" | "export_formats" | "export_preview" | "export_png_sequence" => {
            Some("export")
        }
        // folders
        "folders_tree" | "folder_create" | "folder_update" | "folder_move" | "folder_delete"
        | "items_set_folders" => Some("folders"),
        // fonts
        "fonts_list_system" | "fonts_import_system" | "fonts_list_library" => Some("fonts"),
        // import
        "import_preview" | "import_start" => Some("import"),
        // items
        "items_get"
        | "item_detail"
        | "library_counts"
        | "triage_snapshot"
        | "items_selection_info"
        | "items_update"
        | "entries_update"
        | "items_trash"
        | "items_restore"
        | "trash_empty" => Some("items"),
        // jobs
        "jobs_list" | "job_cancel" | "job_pause" | "job_resume" | "job_retry"
        | "job_prioritize" | "job_log" => Some("jobs"),
        // library
        "library_check_location"
        | "library_create"
        | "library_open"
        | "library_restore"
        | "library_info"
        | "library_recent_list"
        | "library_recent_pin"
        | "library_recent_remove"
        | "backups_list"
        | "backup_now"
        | "reveal_path"
        | "library_usage"
        | "library_cache_usage"
        | "library_check" => Some("library"),
        // mlModels
        "ml_models_list"
        | "ml_models_download"
        | "ml_models_cancel"
        | "ml_models_import_local"
        | "ml_models_delete" => Some("mlModels"),
        // nearDup
        "near_dup_status"
        | "near_dup_start_backfill"
        | "near_dup_groups"
        | "near_dup_dismiss"
        | "near_dup_keep_best_trash_rest" => Some("nearDup"),
        // player
        "playback_support_set"
        | "play_queue"
        | "playback_report"
        | "proxy_request"
        | "open_external"
        | "player_prefs_get"
        | "player_prefs_set" => Some("player"),
        // playlists
        "playlists_list"
        | "playlist_get"
        | "playlist_create"
        | "playlist_update"
        | "playlist_delete"
        | "playlists_reorder"
        | "playlist_set_granularity"
        | "playlist_contents"
        | "playlist_add"
        | "playlist_move"
        | "playlist_remove"
        | "playlist_snapshot_to_files"
        | "playlist_restore_entries"
        | "playlist_regenerate"
        | "playlist_save_state" => Some("playlists"),
        // projects
        "projects_list"
        | "project_add"
        | "project_rename"
        | "project_relocate"
        | "project_remove"
        | "projects_scan"
        | "project_items"
        | "item_projects"
        | "project_settings"
        | "project_settings_set"
        | "project_sync_status"
        | "project_sync_adopt"
        | "project_sync_unlink"
        | "project_sync_apply"
        | "project_sync_last_result"
        | "project_unused_scan"
        | "project_unused_cancel"
        | "project_for_dest" => Some("projects"),
        // recipes
        "recipes_list"
        | "recipe_get"
        | "recipe_create"
        | "recipe_replace"
        | "recipe_rename"
        | "recipe_describe"
        | "recipes_reorder"
        | "recipe_duplicate"
        | "recipe_delete"
        | "recipe_export"
        | "recipe_import"
        | "recipes_list_starters"
        | "recipes_import_starter" => Some("recipes"),
        // search
        "query_parse"
        | "query_suggest"
        | "smart_folders_list"
        | "smart_folder_save"
        | "smart_folder_update"
        | "smart_folder_delete" => Some("search"),
        // tags
        "tags_suggest" | "tag_resolve" | "tags_list" | "tag_detail" | "tag_update"
        | "tag_merge" | "tag_delete" => Some("tags"),
        // units
        "units_get" | "unit_detail" | "units_list" | "unit_create_set" | "unit_create_folder"
        | "unit_update" | "unit_add_items" | "unit_remove_items" | "unit_reorder"
        | "unit_set_folders" | "unit_delete" => Some("units"),
        _ => None,
    }
}

/// 定数の出力先（`EDIT_OPS` / `EQ_LIMITS` は起動チャンクから分離するため `editConstants` へ）。
pub(super) fn constant_target(name: &str) -> Option<&'static str> {
    match name {
        "EDIT_OPS" | "EQ_LIMITS" => Some("editConstants"),
        "ANALYSIS_ERROR_CODES"
        | "ITEM_KINDS"
        | "QUERY_FIELD_NAMES"
        | "QUERY_KIND_WORDS"
        | "QUERY_SYMBOLS" => Some("constants"),
        _ => None,
    }
}

/// `EXPLICIT_TYPE_ANCHORS` が指せる有効モジュール名一覧（タイポによる黙殺をフェイルクローズで防ぐ）。
pub(super) fn is_valid_module(name: &str) -> bool {
    matches!(
        name,
        "common"
            | "constants"
            | "editConstants"
            | "events"
            | "analysis"
            | "appearance"
            | "asset"
            | "batch"
            | "bench"
            | "capture"
            | "credits"
            | "downloads"
            | "dragout"
            | "edit"
            | "export"
            | "folders"
            | "fonts"
            | "import"
            | "items"
            | "jobs"
            | "library"
            | "mlModels"
            | "nearDup"
            | "player"
            | "playlists"
            | "projects"
            | "recipes"
            | "search"
            | "tags"
            | "units"
    )
}

/// `.typ::<T>()` 登録型や specta がコマンド署名へインライン展開した型の明示アンカー。
/// これらと `_Serialize` / `_Deserialize` 親自動継承により、全 478 型の欠落 0 を保証する。
pub(super) const EXPLICIT_TYPE_ANCHORS: &[(&str, &str)] = &[
    // 共通エラー型（src/ipc/result.ts から直接参照）
    ("AppError", "common"),
    ("AppErrorCode", "common"),
    // .typ::<T>() 登録型
    ("ImportResultDto", "import"),
    ("ExportResultDto", "export"),
    ("ItemKindInfoDto", "constants"),
    ("QueryFieldNameDto", "constants"),
    ("QueryKindWordDto", "constants"),
    ("QuerySymbolDto", "constants"),
    ("OpDescriptor", "editConstants"),
    ("OpDescriptor", "edit"),
    ("EditEqLimitsDto", "editConstants"),
    ("EditEqLimitsDto", "edit"),
    ("EditEqDynamicLimitsDto", "editConstants"),
    ("EditEqDynamicLimitsDto", "edit"),
    // specta がコマンド署名へインライン展開した DTO
    ("JobFilterDto", "jobs"),
    ("ProjectSyncApplySummaryDto", "projects"),
    ("EditAudioAutoTrimSilenceRequestDto", "edit"),
    ("EditDocDeltaDto", "edit"),
    ("EditHistogramDto", "edit"),
    ("EditHistogramTargetDto", "edit"),
    ("EditHorizonDto", "edit"),
    ("EditMeasureTargetDto", "edit"),
    ("EditRecipeDto", "edit"),
    ("EditSampleDto", "edit"),
    ("Graph", "edit"),
    ("SubgraphNode", "edit"),
    ("DecodeOptions", "edit"),
    // ファサード側で直接型 re-export しているドメイン補助アンカー
    ("ExportPresetDto", "export"),
    ("ItemViewDto", "items"),
    ("MlModelProgressPhaseDto", "mlModels"),
    ("UnitKindDto", "items"),
    ("ItemKindDto", "constants"),
    ("EditSpecChannelDto", "edit"),
];
