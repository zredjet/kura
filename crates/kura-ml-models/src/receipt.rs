//! `installed.json` 領収書および `.mlmodelc` バンドル構造の検証。

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

use super::fs_ops::{
    check_no_symlinks_between, dir_tree_size, ensure_no_symlinks_under, open_regular_nofollow,
    safe_join_rel,
};
use super::manifest::{ModelManifest, ModelPackageFormat};
use super::transport::ModelError;
use super::types::InstalledReceipt;

/// 導入済みモデルの領収書ファイル名。
pub(super) const RECEIPT_FILE: &str = "installed.json";

/// `installed.json` の最大読込バイト数（1 MiB）。
pub(super) const MAX_RECEIPT_BYTES: u64 = 1 << 20;

/// 領収書検証エラーの分類（起動時 `.old-*` 掃除で一過性 I/O エラーと確定破損を厳密に区別する）。
#[derive(Debug)]
pub(super) enum ReceiptError {
    /// 欠落・シンボリックリンク・JSON 不整合・サイズ／バンドル構造不正など確定的な破損。
    Corrupt(String),
    /// 権限不足・`EMFILE`・`EIO` など一過性の I/O 障害（有効なバックアップを削除してはならない）。
    Io(io::Error),
}

impl ReceiptError {
    pub(super) fn into_message(self) -> String {
        match self {
            Self::Corrupt(msg) => msg,
            Self::Io(err) => format!("モデルファイルの読み取りに失敗しました: {err}"),
        }
    }

    pub(super) fn is_corrupt(&self) -> bool {
        matches!(self, Self::Corrupt(_))
    }
}

fn classify_metadata_err(err: io::Error, missing_msg: impl FnOnce() -> String) -> ReceiptError {
    if matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    ) {
        ReceiptError::Corrupt(missing_msg())
    } else {
        ReceiptError::Io(err)
    }
}

fn classify_model_err(err: ModelError) -> ReceiptError {
    match err {
        ModelError::Io(e)
            if !matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            ReceiptError::Io(e)
        }
        other => ReceiptError::Corrupt(other.to_string()),
    }
}

pub(super) fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn read_and_validate_receipt(
    models_dir: &Path,
    target: &Path,
    m: &ModelManifest,
) -> Result<InstalledReceipt, ReceiptError> {
    check_no_symlinks_between(models_dir, target).map_err(ReceiptError::Corrupt)?;
    let receipt_path = target.join(RECEIPT_FILE);
    let rmeta = fs::symlink_metadata(&receipt_path)
        .map_err(|e| classify_metadata_err(e, || "installed.json が見つかりません".to_string()))?;
    if !rmeta.file_type().is_file() {
        return Err(ReceiptError::Corrupt(
            "installed.json が通常ファイルではありません".into(),
        ));
    }
    if rmeta.len() == 0 || rmeta.len() > MAX_RECEIPT_BYTES {
        return Err(ReceiptError::Corrupt(
            "installed.json のサイズが不正です".into(),
        ));
    }
    let rf = open_regular_nofollow(&receipt_path).map_err(classify_model_err)?;
    let mut raw = Vec::new();
    rf.take(MAX_RECEIPT_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(ReceiptError::Io)?;
    if raw.is_empty() || (raw.len() as u64) > MAX_RECEIPT_BYTES {
        return Err(ReceiptError::Corrupt(
            "installed.json のサイズが上限を超えています".into(),
        ));
    }

    let receipt: InstalledReceipt = serde_json::from_slice(&raw)
        .map_err(|e| ReceiptError::Corrupt(format!("installed.json が壊れています: {e}")))?;
    if receipt.model_id != m.id.id() {
        return Err(ReceiptError::Corrupt(
            "installed.json のモデル ID が一致しません".into(),
        ));
    }
    if receipt.manifest_digest != m.manifest_digest() {
        return Err(ReceiptError::Corrupt(
            "installed.json のマニフェストバージョンが一致しません".into(),
        ));
    }
    if receipt.compiled_artifacts.len() != m.bundles.len() {
        return Err(ReceiptError::Corrupt(
            "導入済みバンドル数が一致しません".into(),
        ));
    }
    let mut seen_names = BTreeSet::new();
    for art in &receipt.compiled_artifacts {
        if !is_valid_sha256_hex(&art.sha256) {
            return Err(ReceiptError::Corrupt(format!(
                "{} の検証ダイジェスト形式が不正です",
                art.name
            )));
        }
        if !seen_names.insert(art.name.as_str()) {
            return Err(ReceiptError::Corrupt(format!(
                "{} の検証記録が重複しています",
                art.name
            )));
        }
    }

    let mut actual_total_size = 0u64;
    for bundle in m.bundles {
        if !seen_names.contains(bundle.compiled_name) {
            return Err(ReceiptError::Corrupt(format!(
                "{} の検証記録が欠けています",
                bundle.compiled_name
            )));
        }
        let bundle_dir = target.join(bundle.compiled_name);
        let bmeta = fs::symlink_metadata(&bundle_dir).map_err(|e| {
            classify_metadata_err(e, || format!("{} が見つかりません", bundle.compiled_name))
        })?;
        if !bmeta.file_type().is_dir() {
            return Err(ReceiptError::Corrupt(format!(
                "{} が通常ディレクトリではありません",
                bundle.compiled_name
            )));
        }
        ensure_no_symlinks_under(&bundle_dir).map_err(classify_model_err)?;
        validate_compiled_bundle_structure(&bundle_dir, bundle.compiled_name)
            .map_err(classify_model_err)?;
        actual_total_size = actual_total_size
            .saturating_add(dir_tree_size(&bundle_dir).map_err(classify_model_err)?);
    }

    if actual_total_size != receipt.size_bytes {
        return Err(ReceiptError::Corrupt(format!(
            "導入済みモデルの総サイズが領収書と一致しません（期待 {}、実測 {} バイト）",
            receipt.size_bytes, actual_total_size
        )));
    }

    if m.format == ModelPackageFormat::PrecompiledMlModelC {
        for f in m.files {
            let fp = safe_join_rel(target, f.rel_path).map_err(classify_model_err)?;
            let fmeta = fs::symlink_metadata(&fp).map_err(|e| {
                classify_metadata_err(e, || format!("{} が見つかりません", f.rel_path))
            })?;
            if !fmeta.file_type().is_file() {
                return Err(ReceiptError::Corrupt(format!(
                    "{} が通常ファイルではありません",
                    f.rel_path
                )));
            }
            if fmeta.len() != f.size_bytes {
                return Err(ReceiptError::Corrupt(format!(
                    "{} のファイルサイズが一致しません",
                    f.rel_path
                )));
            }
        }
    }

    Ok(receipt)
}

fn probe_nonempty_regular_file(path: &Path) -> Result<bool, ModelError> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(m.file_type().is_file() && m.len() > 0),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(ModelError::Io(e)),
    }
}

/// コンパイル済み `.mlmodelc` バンドルとして最低限必要なファイル構造（グラフ＋重み）を検証する。
pub(super) fn validate_compiled_bundle_structure(
    bundle_dir: &Path,
    label: &str,
) -> Result<(), ModelError> {
    let coremldata = bundle_dir.join("coremldata.bin");
    let cmeta = fs::symlink_metadata(&coremldata).map_err(|e| {
        if matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        ) {
            ModelError::Corrupt(format!("{label} に coremldata.bin が見つかりません"))
        } else {
            ModelError::Io(e)
        }
    })?;
    if !cmeta.file_type().is_file() || cmeta.len() == 0 {
        return Err(ModelError::Corrupt(format!(
            "{label}/coremldata.bin が不正または空です"
        )));
    }
    let mut has_graph = false;
    for name in ["model.mil", "model.espresso.net"] {
        if probe_nonempty_regular_file(&bundle_dir.join(name))? {
            has_graph = true;
            break;
        }
    }
    if !has_graph {
        return Err(ModelError::Corrupt(format!(
            "{label} にモデルグラフ定義（model.mil 等）が見つかりません"
        )));
    }
    let mut has_weights = false;
    for rel in ["weights/weight.bin", "model.espresso.weights"] {
        let p = safe_join_rel(bundle_dir, rel)?;
        if probe_nonempty_regular_file(&p)? {
            has_weights = true;
            break;
        }
    }
    if !has_weights {
        return Err(ModelError::Corrupt(format!(
            "{label} にモデル重みファイル（weights/weight.bin 等）が見つかりません"
        )));
    }
    Ok(())
}
