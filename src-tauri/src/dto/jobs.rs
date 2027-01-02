//! ジョブ一覧・絞り込み・進捗イベント関連の DTO。

use serde::{Deserialize, Serialize};
use specta::Type;

use kura_core::jobs::{JobEvent, JobFilter, JobKind, JobRecord, JobState};

/// ジョブの種類（analyze は M11 の解析。取り込み・サムネイル・保存に譲る。edit は M12 の編集の保存、gc は M12 の段 3 の
/// 置き換えたバージョンのファイルの片付け、batch は M14 の一括加工）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum JobKindDto {
    Import,
    Thumbnail,
    Proxy,
    Download,
    Capture,
    Export,
    Analyze,
    Edit,
    Gc,
    Batch,
    /// プロジェクトの再照合（M15 段 2）。
    Project,
    /// 退役する読み取り側の記録をアンカーへ移す（M16 段 5）。
    Retire,
    /// 知覚ハッシュ計算のバックフィル（M30）。
    Phash,
}

impl From<JobKind> for JobKindDto {
    fn from(k: JobKind) -> Self {
        match k {
            JobKind::Import => Self::Import,
            JobKind::Thumbnail => Self::Thumbnail,
            JobKind::Proxy => Self::Proxy,
            JobKind::Download => Self::Download,
            JobKind::Capture => Self::Capture,
            JobKind::Export => Self::Export,
            JobKind::Analyze => Self::Analyze,
            JobKind::Edit => Self::Edit,
            JobKind::Gc => Self::Gc,
            JobKind::Batch => Self::Batch,
            JobKind::Project => Self::Project,
            JobKind::Retire => Self::Retire,
            JobKind::Phash => Self::Phash,
        }
    }
}

impl From<JobKindDto> for JobKind {
    fn from(k: JobKindDto) -> Self {
        match k {
            JobKindDto::Import => Self::Import,
            JobKindDto::Thumbnail => Self::Thumbnail,
            JobKindDto::Proxy => Self::Proxy,
            JobKindDto::Download => Self::Download,
            JobKindDto::Capture => Self::Capture,
            JobKindDto::Export => Self::Export,
            JobKindDto::Analyze => Self::Analyze,
            JobKindDto::Edit => Self::Edit,
            JobKindDto::Gc => Self::Gc,
            JobKindDto::Batch => Self::Batch,
            JobKindDto::Project => Self::Project,
            JobKindDto::Retire => Self::Retire,
            JobKindDto::Phash => Self::Phash,
        }
    }
}

/// ジョブの状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum JobStateDto {
    Queued,
    Running,
    Paused,
    Done,
    Failed,
    Canceled,
}

impl From<JobState> for JobStateDto {
    fn from(s: JobState) -> Self {
        match s {
            JobState::Queued => Self::Queued,
            JobState::Running => Self::Running,
            JobState::Paused => Self::Paused,
            JobState::Done => Self::Done,
            JobState::Failed => Self::Failed,
            JobState::Canceled => Self::Canceled,
        }
    }
}

impl From<JobStateDto> for JobState {
    fn from(s: JobStateDto) -> Self {
        match s {
            JobStateDto::Queued => Self::Queued,
            JobStateDto::Running => Self::Running,
            JobStateDto::Paused => Self::Paused,
            JobStateDto::Done => Self::Done,
            JobStateDto::Failed => Self::Failed,
            JobStateDto::Canceled => Self::Canceled,
        }
    }
}

/// ジョブ 1 件。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct JobDto {
    pub id: i64,
    pub kind: JobKindDto,
    pub state: JobStateDto,
    pub progress: Option<f64>,
    pub message: Option<String>,
    pub error_code: Option<String>,
    pub result_json: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

impl From<JobRecord> for JobDto {
    fn from(r: JobRecord) -> Self {
        Self {
            id: r.id,
            kind: r.kind.into(),
            state: r.state.into(),
            progress: r.progress,
            message: r.message,
            error_code: r.error_code,
            result_json: r.result_json,
            created_at: r.created_at,
            started_at: r.started_at,
            finished_at: r.finished_at,
        }
    }
}

/// ジョブ一覧の絞り込み。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct JobFilterDto {
    pub kinds: Vec<JobKindDto>,
    pub states: Vec<JobStateDto>,
    pub limit: Option<u32>,
}

impl From<JobFilterDto> for JobFilter {
    fn from(f: JobFilterDto) -> Self {
        Self {
            kinds: f.kinds.into_iter().map(Into::into).collect(),
            states: f.states.into_iter().map(Into::into).collect(),
            limit: f.limit,
        }
    }
}

/// ジョブの進捗（イベント `job://progress`）。
#[derive(Debug, Clone, Serialize, Deserialize, Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
#[tauri_specta(event_name = "job://progress")]
pub struct JobProgress {
    pub id: i64,
    /// この進捗イベントを発行したライブラリセッションの単調増加 ID。
    pub session_id: u64,
    pub kind: JobKindDto,
    pub state: JobStateDto,
    pub progress: Option<f64>,
    pub message: Option<String>,
    pub result_json: Option<String>,
}

impl JobProgress {
    /// セッション ID を付けて進捗イベント DTO を組み立てる。
    pub fn from_event(e: JobEvent, session_id: u64) -> Self {
        Self {
            id: e.id,
            session_id,
            kind: e.kind.into(),
            state: e.state.into(),
            progress: e.progress,
            message: e.message,
            result_json: e.result_json,
        }
    }
}
