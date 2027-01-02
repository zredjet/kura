//! IPC コマンド登録の単一ソース（SSOT。ADR-304・SPEC-IPC-001・SPEC-IPC-004）。
//!
//! 新しい Tauri コマンドを追加するときは、下の `with_ipc_commands!` へ
//! `("ドメイン名", commands内モジュール名, コマンド関数名),` を 1 行だけ足す。
//! これにより `specta_builder()` の `collect_commands![]` と
//! `ipc_split::domains::command_domain()` の両方が単一宣言から自動展開される。
//! ドメイン内コマンド順は `SPEC-IPC-004` の決定論ハッシュ維持のため既存順を保持する。

macro_rules! with_ipc_commands {
    ($callback:ident) => {
        $callback! {
            ("appearance", appearance, appearance_get),
            ("appearance", appearance, appearance_set_theme),
            ("bench", bench, bench_report),
            ("library", library, library_check_location),
            ("library", library, library_create),
            ("library", library, library_open),
            ("library", library, library_restore),
            ("library", library, library_info),
            ("library", library, library_recent_list),
            ("library", library, library_recent_pin),
            ("library", library, library_recent_remove),
            ("library", library, backups_list),
            ("library", library, backup_now),
            ("library", library, reveal_path),
            ("library", library, library_usage),
            ("library", library, library_cache_usage),
            ("library", library, library_check),
            ("export", export, export_start),
            ("export", export, export_formats),
            ("export", export, export_preview),
            ("export", export, export_png_sequence),
            ("import", import, import_preview),
            ("import", import, import_start),
            ("items", items, items_get),
            ("items", items, item_detail),
            ("asset", asset, item_asset_get),
            ("asset", asset, item_asset_settings_set),
            ("asset", asset, item_anim_get),
            ("asset", asset, item_model_details_get),
            ("edit", edit, edit_open),
            ("edit", edit, edit_open_recipe),
            ("edit", edit, edit_step),
            ("edit", edit, edit_view),
            ("edit", edit, edit_compare_view),
            ("edit", edit, edit_selection_op),
            ("edit", edit, edit_mask_view),
            ("edit", edit, edit_layer_thumb),
            ("edit", edit, edit_sample),
            ("edit", edit, edit_histogram),
            ("edit", edit, edit_detect_horizon),
            ("edit", edit, edit_snap),
            ("edit", edit, edit_find_loop_points),
            ("edit", edit, edit_audio_auto_trim_silence),
            ("edit", edit, edit_eq_curve),
            ("edit", edit, edit_eq_match_compute),
            ("edit", edit, edit_eq_match_cancel),
            ("edit", edit, edit_measure),
            ("edit", edit, edit_spec_average),
            ("edit", edit, edit_formats),
            ("edit", edit, edit_close),
            ("edit", edit, edit_cancel_open),
            ("edit", edit, edit_save),
            ("edit", edit, edit_export_psd),
            ("edit", edit, edit_cancel_export_psd),
            ("edit", edit, edit_attach_lut_3d),
            ("edit", edit, edit_check_lut_exportable),
            ("edit", edit, edit_export_lut_cube),
            ("edit", edit, edit_ml_select),
            ("edit", edit, edit_ml_sam_select),
            ("edit", edit, edit_ml_sam_end),
            ("edit", edit, edit_ml_remove_background),
            ("edit", edit, edit_ml_regenerate_mask),
            ("edit", edit, edit_ml_inpaint),
            ("edit", edit, edit_ml_regenerate_patch),
            ("edit", edit, edit_cancel_ml),
            ("edit", edit, edit_versions),
            ("edit", edit, edit_pending_saves),
            ("edit", edit, edit_draft_discard),
            ("items", items, library_counts),
            ("items", items, triage_snapshot),
            ("items", items, items_selection_info),
            ("items", items, items_update),
            ("items", items, entries_update),
            ("items", items, items_trash),
            ("items", items, items_restore),
            ("items", items, trash_empty),
            ("jobs", jobs, jobs_list),
            ("jobs", jobs, job_cancel),
            ("jobs", jobs, job_pause),
            ("jobs", jobs, job_resume),
            ("jobs", jobs, job_retry),
            ("jobs", jobs, job_prioritize),
            ("jobs", jobs, job_log),
            ("downloads", downloads, download_detect),
            ("downloads", downloads, download_defaults),
            ("downloads", downloads, download_enqueue),
            ("downloads", downloads, downloads_list),
            ("downloads", downloads, download_prefs_get),
            ("downloads", downloads, download_prefs_set),
            ("downloads", downloads, tools_status),
            ("downloads", downloads, tools_set_path),
            ("downloads", downloads, tools_update),
            ("downloads", downloads, download_archives),
            ("downloads", downloads, download_archive_clear),
            ("capture", capture, capture_rules_list),
            ("capture", capture, capture_rule_save),
            ("capture", capture, capture_rule_delete),
            ("capture", capture, capture_rules_reorder),
            ("capture", capture, capture_run),
            ("capture", capture, capture_login),
            ("capture", capture, capture_login_status),
            ("capture", capture, capture_login_snapshot),
            ("capture", capture, capture_login_close),
            ("capture", capture, browser_open),
            ("capture", capture, browser_status),
            ("capture", capture, browser_close),
            ("capture", capture, browser_snapshot),
            ("folders", folders, folders_tree),
            ("folders", folders, folder_create),
            ("folders", folders, folder_update),
            ("folders", folders, folder_move),
            ("folders", folders, folder_delete),
            ("folders", folders, items_set_folders),
            ("tags", tags, tags_suggest),
            ("tags", tags, tag_resolve),
            ("tags", tags, tags_list),
            ("tags", tags, tag_detail),
            ("tags", tags, tag_update),
            ("tags", tags, tag_merge),
            ("tags", tags, tag_delete),
            ("units", units, units_get),
            ("units", units, unit_detail),
            ("units", units, units_list),
            ("units", units, unit_create_set),
            ("units", units, unit_create_folder),
            ("units", units, unit_update),
            ("units", units, unit_add_items),
            ("units", units, unit_remove_items),
            ("units", units, unit_reorder),
            ("units", units, unit_set_folders),
            ("units", units, unit_delete),
            ("search", search, query_parse),
            ("search", search, query_suggest),
            ("search", search, smart_folders_list),
            ("search", search, smart_folder_save),
            ("search", search, smart_folder_update),
            ("search", search, smart_folder_delete),
            ("player", player, playback_support_set),
            ("player", player, play_queue),
            ("player", player, playback_report),
            ("player", player, proxy_request),
            ("analysis", analysis, request_analysis),
            ("analysis", analysis, retry_analysis),
            ("player", player, open_external),
            ("player", player, player_prefs_get),
            ("player", player, player_prefs_set),
            ("playlists", playlists, playlists_list),
            ("playlists", playlists, playlist_get),
            ("playlists", playlists, playlist_create),
            ("playlists", playlists, playlist_update),
            ("playlists", playlists, playlist_delete),
            ("playlists", playlists, playlists_reorder),
            ("playlists", playlists, playlist_set_granularity),
            ("playlists", playlists, playlist_contents),
            ("playlists", playlists, playlist_add),
            ("playlists", playlists, playlist_move),
            ("playlists", playlists, playlist_remove),
            ("playlists", playlists, playlist_snapshot_to_files),
            ("playlists", playlists, playlist_restore_entries),
            ("playlists", playlists, playlist_regenerate),
            ("playlists", playlists, playlist_save_state),
            ("credits", credits, licenses_list),
            ("credits", credits, license_create),
            ("credits", credits, license_update),
            ("credits", credits, license_delete),
            ("credits", credits, item_credit_get),
            ("credits", credits, item_credits_summary),
            ("credits", credits, item_credits_set),
            ("credits", credits, credits_collect),
            ("credits", credits, credits_render),
            ("credits", credits, credits_save),
            ("projects", projects, projects_list),
            ("projects", projects, project_add),
            ("projects", projects, project_rename),
            ("projects", projects, project_relocate),
            ("projects", projects, project_remove),
            ("projects", projects, projects_scan),
            ("projects", projects, project_items),
            ("projects", projects, item_projects),
            ("projects", projects, project_settings),
            ("projects", projects, project_settings_set),
            ("projects", projects, project_sync_status),
            ("projects", projects, project_sync_adopt),
            ("projects", projects, project_sync_unlink),
            ("projects", projects, project_sync_apply),
            ("projects", projects, project_sync_last_result),
            ("projects", projects, project_unused_scan),
            ("projects", projects, project_unused_cancel),
            ("nearDup", near_dup, near_dup_status),
            ("nearDup", near_dup, near_dup_start_backfill),
            ("nearDup", near_dup, near_dup_groups),
            ("nearDup", near_dup, near_dup_dismiss),
            ("nearDup", near_dup, near_dup_keep_best_trash_rest),
            ("recipes", recipes, recipes_list),
            ("recipes", recipes, recipe_get),
            ("recipes", recipes, recipe_create),
            ("recipes", recipes, recipe_replace),
            ("recipes", recipes, recipe_rename),
            ("recipes", recipes, recipe_describe),
            ("recipes", recipes, recipes_reorder),
            ("recipes", recipes, recipe_duplicate),
            ("recipes", recipes, recipe_delete),
            ("recipes", recipes, recipe_export),
            ("recipes", recipes, recipe_import),
            ("recipes", recipes, recipes_list_starters),
            ("recipes", recipes, recipes_import_starter),
            ("batch", batch, batch_precheck),
            ("batch", batch, batch_precheck_cancel),
            ("batch", batch, batch_start),
            ("batch", batch, batch_result),
            ("batch", batch, batch_rows),
            ("batch", batch, batch_undo),
            ("batch", batch, merge_precheck),
            ("batch", batch, merge_start),
            ("projects", projects, project_for_dest),
            ("credits", credits, item_credit_preview),
            ("dragout", dragout, dragout_start),
            ("dragout", dragout, dragout_target),
            ("dragout", dragout, dragout_target_set),
            ("fonts", fonts, fonts_list_system),
            ("fonts", fonts, fonts_import_system),
            ("fonts", fonts, fonts_list_library),
            ("mlModels", ml_models, ml_models_list),
            ("mlModels", ml_models, ml_models_download),
            ("mlModels", ml_models, ml_models_cancel),
            ("mlModels", ml_models, ml_models_import_local),
            ("mlModels", ml_models, ml_models_delete),
        }
    };
}

macro_rules! emit_collect_commands {
    ($(($domain:literal, $module:ident, $func:ident),)*) => {
        pub(crate) fn collect_commands() -> tauri_specta::Commands<tauri::Wry> {
            tauri_specta::collect_commands![
                $(crate::commands::$module::$func,)*
            ]
        }
    };
}

with_ipc_commands!(emit_collect_commands);

#[cfg(any(debug_assertions, test))]
macro_rules! emit_command_domain_match {
    ($(($domain:literal, $module:ident, $func:ident),)*) => {
        pub(crate) fn command_domain(rust_name: &str) -> Option<&'static str> {
            match rust_name {
                $(stringify!($func) => Some($domain),)*
                _ => None,
            }
        }
    };
}

#[cfg(any(debug_assertions, test))]
with_ipc_commands!(emit_command_domain_match);

#[cfg(test)]
macro_rules! emit_registered_commands_const {
    ($(($domain:literal, $module:ident, $func:ident),)*) => {
        pub(crate) const REGISTERED_COMMANDS: &[(&'static str, &'static str)] = &[
            $(($domain, stringify!($func)),)*
        ];
    };
}

#[cfg(test)]
with_ipc_commands!(emit_registered_commands_const);

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{REGISTERED_COMMANDS, command_domain};

    #[test]
    fn registry_has_no_duplicates_valid_domains_and_no_raw_overlap() {
        let mut seen = BTreeSet::new();
        for &(domain, name) in REGISTERED_COMMANDS {
            assert!(seen.insert(name), "重複した IPC コマンド登録: {name}");
            assert_eq!(command_domain(name), Some(domain));
            assert!(
                crate::ipc_split::domains::is_valid_command_domain(domain),
                "コマンド用 IPC ドメインとして不正です: {domain} ({name})"
            );
            assert!(
                !crate::RAW_COMMANDS.contains(&name),
                "RAW_COMMANDS と重複するコマンド登録: {name}"
            );
        }
        assert!(!seen.is_empty());
    }
}
