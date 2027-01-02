//! IPC コマンド・定数・明示型アンカーのドメイン割り当て表（26 ドメイン＋定数 2 ファイル）。
//!
//! コマンド→ドメイン対応は `src-tauri/src/ipc_registry.rs` の単一ソースから自動生成される（ADR-304）。

pub(super) fn command_domain(rust_name: &str) -> Option<&'static str> {
    crate::ipc_registry::command_domain(rust_name)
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

/// コマンドが所属できる 26 ドメイン名のみを許可する（予約モジュール `common`/`constants`/`editConstants`/`events`/`runtime` を除外）。
pub(crate) fn is_valid_command_domain(name: &str) -> bool {
    matches!(
        name,
        "analysis"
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

/// `EXPLICIT_TYPE_ANCHORS` が指せる有効モジュール名一覧（タイポによる黙殺をフェイルクローズで防ぐ）。
pub(crate) fn is_valid_module(name: &str) -> bool {
    matches!(name, "common" | "constants" | "editConstants" | "events")
        || is_valid_command_domain(name)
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
