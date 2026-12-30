//! Core ML モデルの導入・ローカル読込・削除・一覧取得コマンド（M32b-1。ADR-288）。
//!
//! - ネットワーク通信は利用者が明示的に `ml_models_download` を呼んだときのみ実行する。
//! - ダウンロード進捗は 100 ms 間隔（段階切替・終了時は即時）で `ml-model-progress` イベントへ通知する。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kura_core::ml_models::{
    MlModelId, MlModelManager, MlModelStatus, ModelError, ModelManifest, ModelProgress,
    ModelProgressPhase, all_manifests, manifest,
};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::State;

use super::blocking;
use crate::error::{AppError, AppErrorCode};
use crate::state::AppState;

/// 進捗イベントの間引き間隔（ダウンロード中の連発を抑える）。
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(100);

/// ビルトイン Apple Vision の状態（OS 標準・追加ダウンロード不要）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinVisionStatusDto {
    pub available: bool,
    pub display_name: String,
    pub summary: String,
}

/// Core ML モデルの導入状態。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum MlModelStatusDto {
    NotInstalled,
    Downloading {
        bytes_downloaded: u64,
        total_bytes: u64,
        current_file: String,
    },
    Compiling {
        step: String,
    },
    Ready {
        size_bytes: u64,
        manifest_digest: String,
        installed_at: i64,
        source: String,
    },
    Corrupt {
        reason: String,
    },
}

impl From<MlModelStatus> for MlModelStatusDto {
    fn from(status: MlModelStatus) -> Self {
        match status {
            MlModelStatus::NotInstalled => Self::NotInstalled,
            MlModelStatus::Downloading {
                bytes_downloaded,
                total_bytes,
                current_file,
            } => Self::Downloading {
                bytes_downloaded,
                total_bytes,
                current_file,
            },
            MlModelStatus::Compiling { step } => Self::Compiling { step },
            MlModelStatus::Ready {
                path: _,
                size_bytes,
                manifest_digest,
                installed_at,
                source,
            } => Self::Ready {
                size_bytes,
                manifest_digest,
                installed_at,
                source: source.as_str().to_string(),
            },
            MlModelStatus::Corrupt { reason } => Self::Corrupt { reason },
        }
    }
}

/// 1 つの Core ML モデルのメタデータと現在状態。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct MlModelEntryDto {
    pub id: String,
    pub display_name: String,
    pub summary: String,
    pub license: String,
    pub license_notice: Option<String>,
    pub upstream_repo: String,
    pub commit_sha: String,
    pub download_bytes: u64,
    pub estimated_disk_bytes: u64,
    pub status: MlModelStatusDto,
}

/// 設定画面「AIモデル」タブへ返す一覧スナップショット。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct MlModelsSnapshotDto {
    pub vision: BuiltinVisionStatusDto,
    pub models: Vec<MlModelEntryDto>,
    pub total_installed_bytes: u64,
    pub models_dir: String,
}

/// `ml-model-progress` イベントの段階。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum MlModelProgressPhaseDto {
    Downloading,
    Verifying,
    Compiling,
    Completed,
    Canceled,
    Failed,
}

impl From<ModelProgressPhase> for MlModelProgressPhaseDto {
    fn from(p: ModelProgressPhase) -> Self {
        match p {
            ModelProgressPhase::Downloading => Self::Downloading,
            ModelProgressPhase::Verifying => Self::Verifying,
            ModelProgressPhase::Compiling => Self::Compiling,
            ModelProgressPhase::Completed => Self::Completed,
            ModelProgressPhase::Canceled => Self::Canceled,
            ModelProgressPhase::Failed => Self::Failed,
        }
    }
}

/// Core ML モデルのダウンロード／検証／コンパイル進捗イベント（イベント名 `ml-model-progress`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
#[tauri_specta(event_name = "ml-model-progress")]
pub struct MlModelProgressEvent {
    pub model_id: String,
    pub phase: MlModelProgressPhaseDto,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub current_file: Option<String>,
    pub message: Option<String>,
}

impl From<ModelProgress> for MlModelProgressEvent {
    fn from(p: ModelProgress) -> Self {
        Self {
            model_id: p.model_id.id().to_string(),
            phase: p.phase.into(),
            bytes_downloaded: p.bytes_downloaded,
            total_bytes: p.total_bytes,
            current_file: p.current_file,
            message: p.message,
        }
    }
}

fn parse_model_id(raw: &str) -> Result<MlModelId, AppError> {
    MlModelId::parse(raw).ok_or_else(|| {
        AppError::new(
            AppErrorCode::Invalid,
            format!("未知の AI モデル ID です: {raw}"),
        )
    })
}

fn map_model_error(err: ModelError) -> AppError {
    let code = match &err {
        ModelError::Unsupported(_) | ModelError::Invalid(_) => AppErrorCode::Invalid,
        ModelError::Busy(_) => AppErrorCode::Busy,
        ModelError::Canceled => AppErrorCode::Conflict,
        ModelError::Limit(_) => AppErrorCode::TooLarge,
        ModelError::Io(_) => AppErrorCode::Io,
        ModelError::Network(_)
        | ModelError::DigestMismatch { .. }
        | ModelError::CompileFailed(_)
        | ModelError::Corrupt(_) => AppErrorCode::ToolFailed,
    };
    AppError::new(code, err.to_string())
}

fn entry_dto(manager: &MlModelManager, m: &ModelManifest) -> MlModelEntryDto {
    MlModelEntryDto {
        id: m.id.id().to_string(),
        display_name: m.display_name.to_string(),
        summary: m.summary.to_string(),
        license: m.license.to_string(),
        license_notice: m.license_notice.map(ToString::to_string),
        upstream_repo: m.upstream_repo.to_string(),
        commit_sha: m.commit_sha.to_string(),
        download_bytes: m.total_download_bytes(),
        estimated_disk_bytes: m.estimated_disk_bytes,
        status: manager.status(m.id).into(),
    }
}

pub(crate) fn snapshot_dto(manager: &MlModelManager) -> MlModelsSnapshotDto {
    let models: Vec<MlModelEntryDto> = all_manifests()
        .iter()
        .map(|m| entry_dto(manager, m))
        .collect();
    let total_installed_bytes = models
        .iter()
        .map(|entry| match &entry.status {
            MlModelStatusDto::Ready { size_bytes, .. } => *size_bytes,
            _ => 0,
        })
        .fold(0u64, u64::saturating_add);
    MlModelsSnapshotDto {
        vision: BuiltinVisionStatusDto {
            available: cfg!(target_os = "macos"),
            display_name: "Apple Vision（被写体・人物選択）".into(),
            summary: "OS 標準フレームワークを使用（追加ダウンロード不要・0 MB）".into(),
        },
        models,
        total_installed_bytes,
        models_dir: manager.models_dir().to_string_lossy().into_owned(),
    }
}

/// ビルトイン Vision と全 Core ML モデルの一覧・導入状態・合計容量を返す。
#[tauri::command]
#[specta::specta]
pub async fn ml_models_list(state: State<'_, AppState>) -> Result<MlModelsSnapshotDto, AppError> {
    let manager = Arc::clone(state.ml_models());
    blocking(move || Ok(snapshot_dto(&manager))).await
}

/// 指定 Core ML モデルのダウンロードをバックグラウンドスレッドで開始する。
/// 進捗と完了／中止／失敗は `ml-model-progress` イベントで通知する。
#[tauri::command]
#[specta::specta]
pub async fn ml_models_download(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    model_id: String,
) -> Result<(), AppError> {
    let id = parse_model_id(&model_id)?;
    let manager = Arc::clone(state.ml_models());
    let reservation = manager.reserve_download(id).map_err(map_model_error)?;
    let thread_name = format!("kura-ml-dl-{}", id.slug());
    std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            let mut last_emit: Option<Instant> = None;
            let mut last_phase: Option<ModelProgressPhase> = None;
            let res = manager.run_reserved_download(reservation, |ev| {
                let now = Instant::now();
                let phase_changed = last_phase != Some(ev.phase);
                let is_terminal = matches!(
                    ev.phase,
                    ModelProgressPhase::Completed
                        | ModelProgressPhase::Canceled
                        | ModelProgressPhase::Failed
                );
                let elapsed_ok =
                    last_emit.is_none_or(|prev| now.duration_since(prev) >= PROGRESS_EMIT_INTERVAL);
                if phase_changed || is_terminal || elapsed_ok {
                    last_phase = Some(ev.phase);
                    last_emit = Some(now);
                    let payload = MlModelProgressEvent::from(ev);
                    if let Err(err) = tauri_specta::Event::emit(&payload, &app) {
                        tracing::warn!(%err, "AI モデル進捗イベントを送れませんでした");
                    }
                }
            });
            if let Err(err) = res {
                match err {
                    ModelError::Canceled => {
                        tracing::info!(model = id.id(), "AI モデルのダウンロードを中止しました");
                    }
                    other => {
                        tracing::warn!(model = id.id(), %other, "AI モデルの導入に失敗しました");
                    }
                }
            }
        })
        .map_err(|err| {
            AppError::internal(format!("ダウンロードスレッドを起動できません: {err}"))
        })?;
    Ok(())
}

/// 進行中の Core ML モデルダウンロードを中止する。
#[tauri::command]
#[specta::specta]
pub async fn ml_models_cancel(
    state: State<'_, AppState>,
    model_id: String,
) -> Result<(), AppError> {
    let id = parse_model_id(&model_id)?;
    let _ = state.ml_models().cancel(id);
    Ok(())
}

/// オフラインのローカルフォルダから Core ML モデルを検証・導入して更新後のモデル情報を返す。
#[tauri::command]
#[specta::specta]
pub async fn ml_models_import_local(
    state: State<'_, AppState>,
    model_id: String,
    path: String,
) -> Result<MlModelEntryDto, AppError> {
    let id = parse_model_id(&model_id)?;
    let manager = Arc::clone(state.ml_models());
    let source_path = PathBuf::from(path);
    blocking(move || {
        manager
            .import_local(id, &source_path)
            .map_err(map_model_error)?;
        Ok(entry_dto(&manager, manifest(id)))
    })
    .await
}

/// 導入済み Core ML モデルを削除する（ダウンロード中・推論中は `Busy` を返す）。
#[tauri::command]
#[specta::specta]
pub async fn ml_models_delete(
    state: State<'_, AppState>,
    model_id: String,
) -> Result<(), AppError> {
    let id = parse_model_id(&model_id)?;
    let manager = Arc::clone(state.ml_models());
    blocking(move || manager.delete(id).map_err(map_model_error)).await
}

#[cfg(test)]
mod tests {
    use kura_core::ml_models::{NoopModelCompiler, NoopModelDownloader};

    use super::*;

    #[test]
    fn snapshot_lists_vision_and_all_three_coreml_models_with_birefnet_notice() {
        let dir = tempfile::tempdir().unwrap();
        let manager = MlModelManager::new(
            dir.path().join("models"),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        );
        let snap = snapshot_dto(&manager);
        assert_eq!(snap.vision.available, cfg!(target_os = "macos"));
        assert_eq!(snap.models.len(), 3);
        assert_eq!(snap.total_installed_bytes, 0);
        assert_eq!(snap.models[0].id, "coreml.lama/1");
        assert_eq!(snap.models[0].license, "Apache-2.0");
        assert!(snap.models[0].license_notice.is_none());
        assert_eq!(snap.models[1].id, "coreml.sam2/1");
        assert_eq!(snap.models[1].license, "Apache-2.0");
        assert_eq!(snap.models[2].id, "coreml.birefnet/1");
        assert_eq!(snap.models[2].license, "MIT");
        assert!(snap.models[2].license_notice.is_some());
    }

    #[test]
    fn invalid_model_id_and_local_import_delete_dto_round_trip() {
        let err = parse_model_id("coreml.unknown/1").unwrap_err();
        assert_eq!(err.code, AppErrorCode::Invalid);

        let dir = tempfile::tempdir().unwrap();
        let manager = MlModelManager::new(
            dir.path().join("models"),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        );
        let src = tempfile::tempdir().unwrap();
        let bundle = src.path().join("LaMa512.mlmodelc");
        std::fs::create_dir_all(bundle.join("weights")).unwrap();
        std::fs::write(bundle.join("coremldata.bin"), b"coreml").unwrap();
        std::fs::write(bundle.join("model.mil"), b"program(1.3) {}").unwrap();
        std::fs::write(bundle.join("weights/weight.bin"), b"weights").unwrap();

        manager.import_local(MlModelId::Lama, &bundle).unwrap();
        let entry = entry_dto(&manager, manifest(MlModelId::Lama));
        assert!(matches!(entry.status, MlModelStatusDto::Ready { .. }));
        let snap = snapshot_dto(&manager);
        assert!(snap.total_installed_bytes > 0);

        manager.delete(MlModelId::Lama).unwrap();
        let after = entry_dto(&manager, manifest(MlModelId::Lama));
        assert_eq!(after.status, MlModelStatusDto::NotInstalled);
    }

    #[test]
    fn progress_event_serializes_in_camel_case() {
        let ev = MlModelProgressEvent::from(ModelProgress {
            model_id: MlModelId::Lama,
            phase: ModelProgressPhase::Downloading,
            bytes_downloaded: 50,
            total_bytes: 100,
            current_file: Some("LaMa512.mlpackage/Manifest.json".into()),
            message: None,
        });
        let val = serde_json::to_value(&ev).unwrap();
        assert_eq!(
            val,
            serde_json::json!({
                "modelId": "coreml.lama/1",
                "phase": "downloading",
                "bytesDownloaded": 50,
                "totalBytes": 100,
                "currentFile": "LaMa512.mlpackage/Manifest.json",
                "message": null,
            })
        );
    }
}
