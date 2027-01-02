//! Core ML モデル管理のファイルシステム操作・ハッシュ検証・ディレクトリ同期・安全パス結合。

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use kura_fs_os::open_flags;
use walkdir::WalkDir;

use super::manifest::{ModelManifest, ModelPackageFormat};
use super::sha256::Sha256;
use super::transport::ModelError;
use super::types::is_canceled;

/// UNIX エポックからの現在ミリ秒（`kura-core::time` に依存しない純 `std` 実装）。
pub(super) fn now_ms_utc() -> i64 {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(ms).unwrap_or(i64::MAX)
}

pub(super) fn open_regular_nofollow(path: &Path) -> Result<File, ModelError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(open_flags::O_NOFOLLOW | open_flags::O_NONBLOCK)
        .open(path)
        .map_err(|e| {
            if e.raw_os_error() == Some(open_flags::ELOOP_RAW) {
                ModelError::Invalid(format!(
                    "シンボリックリンクは読み込めません: {}",
                    path.display()
                ))
            } else {
                ModelError::Io(e)
            }
        })?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(ModelError::Invalid(format!(
            "通常ファイルではありません: {}",
            path.display()
        )));
    }
    Ok(file)
}

pub(super) fn sha256_file_bounded(
    path: &Path,
    expected_len: u64,
    cancel: Option<&AtomicBool>,
) -> Result<String, ModelError> {
    sha256_file_bounded_mon(path, expected_len, cancel, None)
}

pub(super) fn sha256_file_bounded_mon(
    path: &Path,
    expected_len: u64,
    cancel: Option<&AtomicBool>,
    mon: Option<&dyn kura_engine::Monitor>,
) -> Result<String, ModelError> {
    let mut file = open_regular_nofollow(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 << 10];
    let mut total = 0u64;
    loop {
        if is_canceled(cancel) || mon.is_some_and(|m| m.canceled()) {
            return Err(ModelError::Canceled);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > expected_len {
            return Err(ModelError::Limit(format!(
                "ファイルサイズが想定上限（{expected_len} バイト）を超えました"
            )));
        }
        hasher.update(&buf[..n]);
    }
    if total != expected_len {
        return Err(ModelError::Corrupt(format!(
            "ファイルサイズが一致しません（期待 {expected_len}、実測 {total} バイト）"
        )));
    }
    Ok(hasher.finalize_hex())
}

/// ローカル読込元ディレクトリからマニフェスト全ファイルを解決できる基準ディレクトリを探す（シンボリックリンク非追従）。
pub(super) fn resolve_manifest_base(
    source_path: &Path,
    m: &ModelManifest,
) -> Result<PathBuf, ModelError> {
    let has_all_regular = |root: &Path| {
        m.files.iter().all(|f| {
            safe_join_rel(root, f.rel_path).is_ok_and(|p| {
                fs::symlink_metadata(&p).is_ok_and(|meta| meta.file_type().is_file())
            })
        })
    };
    // ケース 1: `source_path` が直接全 rel_path を含む親フォルダ
    if has_all_regular(source_path) {
        return Ok(source_path.to_path_buf());
    }
    // ケース 2: 単一バンドルの場合、`source_path` 自体が `<bundle>.mlpackage` または `<bundle>.mlmodelc`
    if m.bundles.len() == 1 {
        let expected_top = match m.format {
            ModelPackageFormat::MlPackageCompile => m.bundles[0].source_mlpackage,
            ModelPackageFormat::PrecompiledMlModelC => Some(m.bundles[0].compiled_name),
        };
        if let Some(top) = expected_top
            && source_path.file_name().and_then(|n| n.to_str()) == Some(top)
            && let Some(parent) = source_path.parent()
            && has_all_regular(parent)
        {
            return Ok(parent.to_path_buf());
        }
    }
    let expected_names: Vec<&str> = match m.format {
        ModelPackageFormat::MlPackageCompile => m
            .bundles
            .iter()
            .filter_map(|b| b.source_mlpackage)
            .collect(),
        ModelPackageFormat::PrecompiledMlModelC => {
            m.bundles.iter().map(|b| b.compiled_name).collect()
        }
    };
    Err(ModelError::Invalid(format!(
        "{} の検証可能なソースフォルダが見つかりません（期待: {}）",
        m.display_name,
        expected_names.join(" / ")
    )))
}

pub(super) fn copy_file_with_sha256(
    src: &Path,
    dst: &Path,
    expected_len: u64,
    cancel: &AtomicBool,
) -> Result<String, ModelError> {
    let mut reader = open_regular_nofollow(src)?;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dst)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 << 10];
    let mut total = 0u64;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(ModelError::Canceled);
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > expected_len {
            return Err(ModelError::Limit(format!(
                "読込ファイルが想定サイズ（{expected_len} バイト）を超えました"
            )));
        }
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n])?;
    }
    if total != expected_len {
        return Err(ModelError::Invalid(format!(
            "読込サイズが一致しません（期待 {expected_len}、実測 {total} バイト）"
        )));
    }
    writer.sync_all()?;
    Ok(hasher.finalize_hex())
}

/// 相対パスを厳格に検証して結合する（`..`・絶対パス・`\`・NUL を禁止）。
pub(crate) fn safe_join_rel(root: &Path, rel: &str) -> Result<PathBuf, ModelError> {
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') || rel.starts_with('/') {
        return Err(ModelError::Invalid(format!("不正な相対パスです: {rel}")));
    }
    let mut out = root.to_path_buf();
    let mut count = 0usize;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(part) => {
                out.push(part);
                count += 1;
            }
            _ => {
                return Err(ModelError::Invalid(format!(
                    "相対パスに許可されない要素が含まれています: {rel}"
                )));
            }
        }
    }
    if count == 0 {
        return Err(ModelError::Invalid(format!("空の相対パスです: {rel}")));
    }
    Ok(out)
}

pub(super) fn check_no_symlinks_between(base: &Path, target: &Path) -> Result<(), String> {
    let rel = target
        .strip_prefix(base)
        .map_err(|_| "対象パスが基準ディレクトリ外です".to_string())?;
    let mut cur = base.to_path_buf();
    if let Ok(m) = fs::symlink_metadata(&cur)
        && m.file_type().is_symlink()
    {
        return Err("基準ディレクトリがシンボリックリンクです".into());
    }
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => {
                cur.push(part);
                if let Ok(m) = fs::symlink_metadata(&cur)
                    && m.file_type().is_symlink()
                {
                    return Err(format!(
                        "経路上にシンボリックリンクが含まれています: {}",
                        part.to_string_lossy()
                    ));
                }
            }
            _ => return Err("不正なパス要素です".into()),
        }
    }
    Ok(())
}

pub(super) fn ensure_no_symlinks_under(root: &Path) -> Result<(), ModelError> {
    let rmeta = fs::symlink_metadata(root)?;
    if !rmeta.file_type().is_dir() {
        return Err(ModelError::Corrupt(format!(
            "{} が通常ディレクトリではありません",
            root.display()
        )));
    }
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(|e| match e.io_error() {
            Some(ioe)
                if !matches!(
                    ioe.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                ModelError::Io(std::io::Error::new(ioe.kind(), e.to_string()))
            }
            _ => ModelError::Corrupt(format!("モデルディレクトリ検証失敗: {e}")),
        })?;
        if entry.file_type().is_symlink() {
            return Err(ModelError::Corrupt(format!(
                "モデル内にシンボリックリンクが含まれています: {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

/// ディレクトリ配下の全通常ファイルのソート済み `(相対パス, SHA-256, サイズ)` から決定的な SHA-256 を算出する。
pub(super) fn hash_directory_tree_cancellable(
    root: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<String, ModelError> {
    hash_directory_tree_mon(root, cancel, None)
}

pub(super) fn hash_directory_tree_mon(
    root: &Path,
    cancel: Option<&AtomicBool>,
    mon: Option<&dyn kura_engine::Monitor>,
) -> Result<String, ModelError> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in WalkDir::new(root).follow_links(false) {
        if is_canceled(cancel) || mon.is_some_and(|m| m.canceled()) {
            return Err(ModelError::Canceled);
        }
        let entry = entry.map_err(|e| ModelError::Corrupt(format!("ディレクトリ走査失敗: {e}")))?;
        if entry.file_type().is_symlink() {
            return Err(ModelError::Corrupt(
                "モデル内にシンボリックリンクが含まれています".into(),
            ));
        }
        if entry.file_type().is_file() {
            let rel = entry
                .path()
                .strip_prefix(root)
                .map_err(|_| ModelError::Corrupt("相対パス解決失敗".into()))?
                .to_string_lossy()
                .into_owned();
            files.push((rel, entry.path().to_path_buf()));
        }
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 << 10];
    for (rel, path) in files {
        if is_canceled(cancel) || mon.is_some_and(|m| m.canceled()) {
            return Err(ModelError::Canceled);
        }
        let mut f = open_regular_nofollow(&path)?;
        let expected_size = f.metadata()?.len();
        let mut fh = Sha256::new();
        let mut read_bytes = 0u64;
        loop {
            if is_canceled(cancel) || mon.is_some_and(|m| m.canceled()) {
                return Err(ModelError::Canceled);
            }
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            read_bytes = read_bytes.saturating_add(n as u64);
            fh.update(&buf[..n]);
        }
        if read_bytes != expected_size {
            return Err(ModelError::Corrupt(format!(
                "ファイル {rel} の読込サイズが変化しました"
            )));
        }
        let file_sha = fh.finalize_hex();
        hasher.update(rel.as_bytes());
        hasher.update(b"\t");
        hasher.update(file_sha.as_bytes());
        hasher.update(b"\t");
        hasher.update(read_bytes.to_string().as_bytes());
        hasher.update(b"\n");
    }
    Ok(hasher.finalize_hex())
}

pub(super) fn dir_tree_size(root: &Path) -> Result<u64, ModelError> {
    let mut total = 0u64;
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(|e| match e.io_error() {
            Some(ioe)
                if !matches!(
                    ioe.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                ModelError::Io(std::io::Error::new(ioe.kind(), e.to_string()))
            }
            _ => ModelError::Corrupt(format!("サイズ集計に失敗しました: {e}")),
        })?;
        if entry.file_type().is_symlink() {
            return Err(ModelError::Corrupt(
                "モデル内にシンボリックリンクが含まれています".into(),
            ));
        }
        if entry.file_type().is_file() {
            let len = entry
                .metadata()
                .map_err(|e| match e.io_error() {
                    Some(ioe)
                        if !matches!(
                            ioe.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) =>
                    {
                        ModelError::Io(std::io::Error::new(ioe.kind(), e.to_string()))
                    }
                    _ => ModelError::Corrupt(format!("ファイル情報取得失敗: {e}")),
                })?
                .len();
            total = total.saturating_add(len);
        }
    }
    Ok(total)
}

/// ステージング内の全ファイルとディレクトリを `fsync` して電源断時の整合性（`NFR-08`）を担保する。
pub(super) fn fsync_tree(root: &Path, cancel: Option<&AtomicBool>) -> Result<(), ModelError> {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for entry in WalkDir::new(root).follow_links(false) {
        if is_canceled(cancel) {
            return Err(ModelError::Canceled);
        }
        let entry = entry.map_err(|e| ModelError::Corrupt(format!("永続化走査失敗: {e}")))?;
        if entry.file_type().is_symlink() {
            return Err(ModelError::Corrupt(
                "ステージング内にシンボリックリンクが含まれています".into(),
            ));
        }
        if entry.file_type().is_file() {
            files.push(entry.path().to_path_buf());
        } else if entry.file_type().is_dir() {
            dirs.push(entry.path().to_path_buf());
        }
    }
    for file_path in files {
        if is_canceled(cancel) {
            return Err(ModelError::Canceled);
        }
        let f = open_regular_nofollow(&file_path)?;
        f.sync_all()?;
    }
    // 深いディレクトリから親へ向かって同期する
    dirs.reverse();
    for dir_path in dirs {
        if is_canceled(cancel) {
            return Err(ModelError::Canceled);
        }
        sync_dir_best_effort(&dir_path);
    }
    Ok(())
}

pub(super) fn create_dir_0700(path: &Path) -> std::io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)
}

pub(super) fn create_dirs_0700_no_symlink(base: &Path, target: &Path) -> Result<(), ModelError> {
    let rel = target
        .strip_prefix(base)
        .map_err(|_| ModelError::Invalid("作成先が作業ディレクトリ外です".into()))?;
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(part) = comp else {
            return Err(ModelError::Invalid("不正なパス要素です".into()));
        };
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => {
                return Err(ModelError::Invalid(format!(
                    "経路 {} が通常ディレクトリではありません",
                    cur.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match create_dir_0700(&cur) {
                Ok(()) => {}
                Err(ae) if ae.kind() == std::io::ErrorKind::AlreadyExists => {
                    let meta = fs::symlink_metadata(&cur)?;
                    if !meta.file_type().is_dir() {
                        return Err(ModelError::Invalid(format!(
                            "経路 {} が通常ディレクトリではありません",
                            cur.display()
                        )));
                    }
                }
                Err(err) => return Err(ModelError::Io(err)),
            },
            Err(e) => return Err(ModelError::Io(e)),
        }
    }
    Ok(())
}

pub(super) fn clean_prefix_children(dir: &Path, prefix: &str) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.starts_with(prefix) && remove_path_no_follow(&entry.path()).is_ok() {
            count += 1;
        }
    }
    count
}

pub(super) fn slug_needs_staging_cleanup(slug_dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(slug_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.starts_with(".tmp-") || s.starts_with(".old-") {
            return true;
        }
    }
    false
}

pub(super) fn remove_path_no_follow(path: &Path) -> std::io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() || meta.file_type().is_file() {
        fs::remove_file(path)
    } else if meta.file_type().is_dir() {
        remove_dir_no_follow(path)
    } else {
        fs::remove_file(path)
    }
}

pub(super) fn remove_dir_no_follow(dir: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        remove_path_no_follow(&entry.path())?;
    }
    fs::remove_dir(dir)
}

pub(super) fn sync_dir_best_effort(dir: &Path) {
    if let Ok(f) = OpenOptions::new()
        .read(true)
        .custom_flags(open_flags::O_NOFOLLOW | open_flags::O_NONBLOCK)
        .open(dir)
    {
        let _ = f.sync_all();
    }
}
