//! キャプチャルール・撮影結果・イベント関連の DTO（docs/architecture.md §10）。

use serde::{Deserialize, Serialize};
use specta::Type;

simple_enum!(CaptureModeDto, kura_core::capture::CaptureMode, { Element, FullPage, Viewport });

/// キャプチャのルール。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CaptureRuleDto {
    pub id: i64,
    pub name: String,
    pub url_pattern: String,
    pub mode: CaptureModeDto,
    pub target_selector: Option<String>,
    pub hide_selectors: Vec<String>,
    pub viewport_width: i64,
    pub scroll_times: i64,
    pub wait_ms: i64,
    pub dest_folder_id: Option<i64>,
    pub enabled: bool,
    pub last_run_at: Option<i64>,
    /// `ok` / `failed`。
    pub last_status: Option<String>,
}

impl From<kura_core::capture::CaptureRule> for CaptureRuleDto {
    fn from(r: kura_core::capture::CaptureRule) -> Self {
        Self {
            id: r.id,
            name: r.name,
            url_pattern: r.url_pattern,
            mode: r.mode.into(),
            target_selector: r.target_selector,
            hide_selectors: r.hide_selectors,
            viewport_width: r.viewport_width,
            scroll_times: r.scroll_times,
            wait_ms: r.wait_ms,
            dest_folder_id: r.dest_folder_id,
            enabled: r.enabled,
            last_run_at: r.last_run_at,
            last_status: r.last_status,
        }
    }
}

/// ルールを作る・変えるときの内容。
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CaptureRuleInputDto {
    pub name: String,
    pub url_pattern: String,
    pub mode: CaptureModeDto,
    pub target_selector: Option<String>,
    pub hide_selectors: Vec<String>,
    pub viewport_width: i64,
    pub scroll_times: i64,
    pub wait_ms: i64,
    pub dest_folder_id: Option<i64>,
    pub enabled: bool,
}

impl From<CaptureRuleInputDto> for kura_core::capture::RuleInput {
    fn from(r: CaptureRuleInputDto) -> Self {
        Self {
            name: r.name,
            url_pattern: r.url_pattern,
            mode: r.mode.into(),
            target_selector: r.target_selector,
            hide_selectors: r.hide_selectors,
            viewport_width: r.viewport_width,
            scroll_times: r.scroll_times,
            wait_ms: r.wait_ms,
            dest_folder_id: r.dest_folder_id,
            enabled: r.enabled,
        }
    }
}

/// 見たままキャプチャ・ログイン用の Chrome の撮影の結果。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotResultDto {
    pub title: String,
    pub url: String,
    pub item_ids: Vec<i64>,
    pub added: u64,
    /// 使ったキャプチャのルール（URL が一致したとき）。
    pub rule_name: Option<String>,
    /// 長いページのため途中まで。
    pub truncated: bool,
}

/// ⌃⌥⌘C（ログイン用の Chrome を見ながら撮る）の結果（イベント `capture://login-shot`。ADR-112）。
#[derive(Debug, Clone, Serialize, Deserialize, Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
#[tauri_specta(event_name = "capture://login-shot")]
pub struct LoginShotEvent {
    pub ok: bool,
    /// 撮れなかったときの理由。
    pub message: String,
    pub result: Option<SnapshotResultDto>,
}
