//! Core ML モデルの起動時ステージング掃除・`.old-*` 復元・ディスク状態検査。

use std::fs;
use std::path::{Path, PathBuf};

use super::fs_ops::{
    clean_prefix_children, remove_path_no_follow, slug_needs_staging_cleanup, sync_dir_best_effort,
};
use super::locks::{
    try_acquire_model_exclusive_lock, try_acquire_models_exclusive_lock,
    try_acquire_models_shared_lock_nonblocking,
};
use super::manager::MlModelManager;
use super::manifest::{MlModelId, ModelManifest, manifest};
use super::receipt::{ReceiptError, read_and_validate_receipt};
use super::transport::ModelError;
use super::types::MlModelStatus;

impl MlModelManager {
    /// 起動時に中断残骸（`.tmp-*`・`.old-*`）を安全に掃除し、2 段階置換途中で落ちた `.old-*` を復元する。
    ///
    /// - Level 1（`<models_dir>/.kura-models.lock`）の非ブロッキング排他ロック（`flock(LOCK_EX | LOCK_NB)`）を
    ///   実取得できたときだけルート `.tmp-*` を掃除し、各モデルディレクトリの掃除・復元へ進む。
    /// - Level 1 排他が `Busy` のときは他プロセスが特定モデルを変更中（Level 1 共有保持中）の可能性があるため、
    ///   非ブロッキング Level 1 共有ロックへフォールバックし、ルート `.tmp-*` はスキップしつつ未競合モデルの
    ///   Level 2 排他掃除・`.old-*` 復元のみを実行する（常に `Level 1 → Level 2` 順序を厳守）。
    /// - 各 `<slug>` は事前に残骸（`.tmp-*` / `.old-*`）の有無を軽量確認し、
    ///   残骸のないモデルには不要な Level 2 排他ロックを取らない。
    /// - `flock` 非対応ファイルシステム（`Ok(None)`）では警告を出して破壊的掃除を安全に見送る。
    pub fn cleanup_stale_staging(&self) -> usize {
        if !self.lock_state().active.is_empty() {
            return 0;
        }
        match fs::symlink_metadata(&self.models_dir) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => {
                tracing::warn!(
                    models_dir = %self.models_dir.display(),
                    "モデル保存先が通常ディレクトリではないため起動時掃除を見送ります"
                );
                return 0;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return 0,
            Err(err) => {
                tracing::warn!(
                    %err,
                    models_dir = %self.models_dir.display(),
                    "モデル保存先の状態確認に失敗したため起動時掃除を見送ります"
                );
                return 0;
            }
        }
        let (_root_lock, can_clean_root_tmp) =
            match try_acquire_models_exclusive_lock(&self.models_dir) {
                Ok(Some(guard)) => (guard, true),
                Ok(None) => {
                    tracing::warn!(
                        models_dir = %self.models_dir.display(),
                        "flock 非対応ファイルシステムのため AI モデル起動時掃除を見送ります"
                    );
                    return 0;
                }
                Err(ModelError::Busy(_)) => {
                    match try_acquire_models_shared_lock_nonblocking(&self.models_dir) {
                        Ok(Some(guard)) => (guard, false),
                        Ok(None) => {
                            tracing::warn!(
                                models_dir = %self.models_dir.display(),
                                "flock 非対応ファイルシステムのため AI モデル起動時掃除を見送ります"
                            );
                            return 0;
                        }
                        Err(ModelError::Busy(_)) => return 0,
                        Err(err) => {
                            tracing::warn!(
                                %err,
                                models_dir = %self.models_dir.display(),
                                "AI モデルルートロック取得失敗のため起動時掃除を見送ります"
                            );
                            return 0;
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        %err,
                        models_dir = %self.models_dir.display(),
                        "AI モデルルートロック取得失敗のため起動時掃除を見送ります"
                    );
                    return 0;
                }
            };
        let mut cleaned = 0usize;
        if can_clean_root_tmp {
            cleaned += clean_prefix_children(&self.models_dir, ".tmp-");
        }
        for id in MlModelId::ALL {
            {
                let st = self.lock_state();
                if st.active.contains_key(&id)
                    || st.inference_leases.get(&id).copied().unwrap_or(0) > 0
                {
                    continue;
                }
            }
            let m = manifest(id);
            let slug_dir = self.models_dir.join(id.slug());
            if let Ok(sm) = fs::symlink_metadata(&slug_dir)
                && sm.file_type().is_dir()
                && slug_needs_staging_cleanup(&slug_dir)
            {
                match try_acquire_model_exclusive_lock(&self.models_dir, id) {
                    Ok(Some(_model_excl)) => {
                        cleaned += self.cleanup_slug_staging(&slug_dir, m);
                    }
                    Ok(None) => {
                        tracing::warn!(
                            model = id.id(),
                            models_dir = %self.models_dir.display(),
                            "flock 非対応ファイルシステムのためモデル別起動時掃除を見送ります"
                        );
                    }
                    Err(ModelError::Busy(_)) => {}
                    Err(err) => {
                        tracing::warn!(
                            %err,
                            model = id.id(),
                            models_dir = %self.models_dir.display(),
                            "モデル別ロック取得失敗のため起動時掃除を見送ります"
                        );
                    }
                }
            }
        }
        cleaned
    }

    fn cleanup_slug_staging(&self, slug_dir: &Path, m: &ModelManifest) -> usize {
        let mut cleaned = clean_prefix_children(slug_dir, ".tmp-");
        let Ok(entries) = fs::read_dir(slug_dir) else {
            return cleaned;
        };
        let mut olds: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".old-"))
            .map(|e| e.path())
            .collect();
        if olds.is_empty() {
            return cleaned;
        }
        // 新しい連番を優先して検査するため降順ソート
        olds.sort_unstable_by(|a, b| b.cmp(a));

        let target = self.install_target_dir(m);
        match fs::symlink_metadata(&target) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // 2 段階置換（target -> .old-* の直後にクラッシュ）を検知したら有効な .old-* を target へ復元する。
                // 復元に失敗した場合や一過性 I/O エラー時は、復元可能な唯一のバックアップを絶対に削除しない。
                let mut restored_idx: Option<usize> = None;
                let mut removable_if_unrestored = vec![false; olds.len()];
                for (i, cand) in olds.iter().enumerate() {
                    match read_and_validate_receipt(&self.models_dir, cand, m) {
                        Ok(_) => match fs::rename(cand, &target) {
                            Ok(()) => {
                                sync_dir_best_effort(slug_dir);
                                restored_idx = Some(i);
                                break;
                            }
                            Err(err) => {
                                tracing::warn!(
                                    %err,
                                    backup = %cand.display(),
                                    target = %target.display(),
                                    "有効な AI モデル退避ディレクトリの復元に失敗したため削除せず保持します"
                                );
                            }
                        },
                        Err(ReceiptError::Io(err)) => {
                            tracing::warn!(
                                %err,
                                backup = %cand.display(),
                                "AI モデル退避ディレクトリの検証中に一時 I/O エラーが発生したため削除せず保持します"
                            );
                        }
                        Err(ReceiptError::Corrupt(_)) => {
                            removable_if_unrestored[i] = true;
                        }
                    }
                }
                for (i, old_path) in olds.iter().enumerate() {
                    if Some(i) == restored_idx {
                        continue;
                    }
                    if restored_idx.is_none() && !removable_if_unrestored[i] {
                        continue;
                    }
                    if remove_path_no_follow(old_path).is_ok() {
                        cleaned += 1;
                    }
                }
            }
            Ok(_) => {
                let target_valid = read_and_validate_receipt(&self.models_dir, &target, m).is_ok();
                for old_path in &olds {
                    let is_definitively_corrupt = !target_valid
                        && matches!(
                            read_and_validate_receipt(&self.models_dir, old_path, m),
                            Err(e) if e.is_corrupt()
                        );
                    if (target_valid || is_definitively_corrupt)
                        && remove_path_no_follow(old_path).is_ok()
                    {
                        cleaned += 1;
                    }
                }
            }
            Err(_) => {}
        }
        cleaned
    }

    pub(super) fn inspect_disk_status(&self, id: MlModelId) -> MlModelStatus {
        let m = manifest(id);
        match fs::symlink_metadata(&self.models_dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return MlModelStatus::Corrupt {
                    reason: "モデル保存先がシンボリックリンクです".into(),
                };
            }
            Ok(meta) if !meta.file_type().is_dir() => {
                return MlModelStatus::Corrupt {
                    reason: "モデル保存先が通常ディレクトリではありません".into(),
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return MlModelStatus::NotInstalled;
            }
            Err(e) => {
                return MlModelStatus::Corrupt {
                    reason: format!("モデル保存先を読めません: {e}"),
                };
            }
            Ok(_) => {}
        }

        let slug_dir = self.models_dir.join(id.slug());
        match fs::symlink_metadata(&slug_dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return MlModelStatus::Corrupt {
                    reason: "モデルフォルダがシンボリックリンクです".into(),
                };
            }
            Ok(meta) if !meta.file_type().is_dir() => {
                return MlModelStatus::Corrupt {
                    reason: "モデルフォルダが通常ディレクトリではありません".into(),
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return MlModelStatus::NotInstalled;
            }
            Err(e) => {
                return MlModelStatus::Corrupt {
                    reason: format!("モデルフォルダを読めません: {e}"),
                };
            }
            Ok(_) => {}
        }

        let target = self.install_target_dir(m);
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return MlModelStatus::Corrupt {
                    reason: "導入先ディレクトリがシンボリックリンクです".into(),
                };
            }
            Ok(meta) if !meta.file_type().is_dir() => {
                return MlModelStatus::Corrupt {
                    reason: "導入先が通常ディレクトリではありません".into(),
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let has_non_temp = fs::read_dir(&slug_dir)
                    .ok()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .any(|e| {
                        let n = e.file_name();
                        let s = n.to_string_lossy();
                        !s.starts_with(".tmp-") && !s.starts_with(".old-")
                    });
                return if has_non_temp {
                    MlModelStatus::Corrupt {
                        reason: "古いバージョンまたは不完全なモデルファイルが残っています".into(),
                    }
                } else {
                    MlModelStatus::NotInstalled
                };
            }
            Err(e) => {
                return MlModelStatus::Corrupt {
                    reason: format!("導入先を読めません: {e}"),
                };
            }
            Ok(_) => {}
        }

        match read_and_validate_receipt(&self.models_dir, &target, m) {
            Ok(receipt) => MlModelStatus::Ready {
                path: target,
                size_bytes: receipt.size_bytes,
                manifest_digest: receipt.manifest_digest,
                installed_at: receipt.installed_at,
                source: receipt.source,
            },
            Err(err) => MlModelStatus::Corrupt {
                reason: err.into_message(),
            },
        }
    }
}
