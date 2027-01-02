//! エディタおよび編集共有処理のエラー型（ADR-301）。
//!
//! `CoreError` および `JobId` を内包するため `kura-core` 側に配置し、`kura-core` と
//! `kura-editor-runtime` の双方から同一型として利用する。

use kura_engine::{EngineError, Issue};

pub use kura_edit_contract::{Problem, ProblemCode};

use crate::CoreError;
use crate::jobs::JobId;

/// エディタのエラー（src-tauri が `AppError` の code に変換する）。
#[derive(Debug, thiserror::Error)]
pub enum EditorError {
    /// エディタがない（閉じた・別のアイテムを開いた・開いている途中）。
    #[error("エディタがありません（閉じたか、別のアイテムを開きました）")]
    NoSession,
    /// エンジンを使えない。
    #[error("エンジンを使えません: {0}")]
    Unavailable(String),
    /// 必要な Core ML モデルが未導入または破損している（UI が設定画面「AIモデル」へ誘導する）。
    #[error("{message}")]
    ModelUnavailable {
        model_id: String,
        corrupt: bool,
        message: String,
    },
    #[error("見つかりません: {0}")]
    NotFound(String),
    /// 編集操作・文書・入力が正しくない（指摘はノード・引数つき）。
    #[error("{message}")]
    Invalid { message: String, issues: Vec<Issue> },
    /// 大きすぎる（メモリの予算の全体を超える。やり直しても同じ）。
    #[error("大きすぎます: {0}")]
    TooLarge(String),
    /// 混んでいる（予算が今は空いていない・前の保存が終わっていない。待ってやり直せば通りうる）。
    #[error("混んでいます: {0}")]
    Busy(String),
    /// 外部ツールがない（名前）。
    #[error("{0} が見つかりません。外部ツールの欄の案内に従って入れてください")]
    ToolMissing(String),
    #[error("競合しています: {0}")]
    Conflict(String),
    /// 記録と食い違う（アンカーが使えず、元を記録のデコーダで読み直した値が違う）。
    #[error("記録と食い違います: {0}")]
    Mismatch(String),
    /// 開いている途中で閉じた・ほかのアイテムを開いた。
    #[error("中止しました（エディタを閉じたか、ほかのアイテムを開きました）")]
    Canceled,
    /// 読めない・描けない。
    #[error("{0}")]
    Failed(String),
    /// 同じアイテムの前の保存が終わっていないので開かない（ADR-189）。終わる（中止する）と開ける。
    #[error("前の保存（ジョブ {job}）が終わっていません")]
    SavePending { job: JobId },
    /// 文書の出力の形式をこの環境では書けない（MP3 で ffmpeg がない、など。M13 段 3）。`fallback` は代わりの既定（音声は
    /// Ogg Vorbis）。保存を投入前に拒否する（保存する形式を選び直す）。
    #[error("{}", format_unavailable_message(.format, .fallback.as_deref()))]
    FormatUnavailable {
        format: String,
        fallback: Option<String>,
    },
    #[error(transparent)]
    Core(#[from] CoreError),
}

/// [`EditorError::FormatUnavailable`] の文。
fn format_unavailable_message(format: &str, fallback: Option<&str>) -> String {
    match fallback {
        Some(f) => format!(
            "この環境では {format} に書けません。保存する形式を選び直してください（既定は {f}）"
        ),
        None => format!("この環境では {format} に書けません。保存する形式を選び直してください"),
    }
}

impl EditorError {
    /// エンジンのエラーから（`what` は何をしようとしたか）。
    pub fn from_engine(what: &str, e: EngineError) -> Self {
        let message = format!("{what}：{e}");
        match e.root() {
            EngineError::Invalid(issues) => Self::Invalid {
                message,
                issues: issues.0.clone(),
            },
            EngineError::Limit(_) => Self::TooLarge(message),
            EngineError::CodecMissing { tool } => Self::ToolMissing(tool.clone()),
            EngineError::Canceled => Self::Canceled,
            EngineError::Mismatch(_) => Self::Mismatch(message),
            EngineError::Unsupported(_)
            | EngineError::Decode { .. }
            | EngineError::Encode { .. }
            | EngineError::Io(_)
            | EngineError::Internal(_)
            | EngineError::AtNode { .. } => Self::Failed(message),
        }
    }

    /// 結果に入れる形（編集操作の拒否・表示の失敗）。
    pub fn problem(&self) -> Problem {
        let code = match self {
            Self::Invalid { .. } | Self::NotFound(_) | Self::Failed(_) => ProblemCode::Invalid,
            Self::TooLarge(_) => ProblemCode::TooLarge,
            Self::Busy(_) | Self::SavePending { .. } => ProblemCode::Busy,
            Self::ToolMissing(_) => ProblemCode::ToolMissing,
            Self::ModelUnavailable { .. } => ProblemCode::ModelUnavailable,
            Self::Conflict(_) | Self::Mismatch(_) | Self::Canceled | Self::NoSession => {
                ProblemCode::Conflict
            }
            Self::Unavailable(_) | Self::Core(_) | Self::FormatUnavailable { .. } => {
                ProblemCode::Failed
            }
        };
        let issues = match self {
            Self::Invalid { issues, .. } => issues.clone(),
            _ => Vec::new(),
        };
        Problem {
            code,
            message: self.to_string(),
            issues,
        }
    }
}
