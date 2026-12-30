//! 独立・有界の未使用素材参照スキャナー（M31a。ADR-284）。
//!
//! - 高速プロジェクト走査（`project/walk.rs`・`NFR-18`）とは完全に分離し、明示要求時のみ実行する。
//! - プロジェクトのフォルダ配下に対して厳密に読み取り専用（一切の書き込み・改名・削除を行わない）。
//! - 1 ファイル上限 [`MAX_SCAN_FILE_BYTES`]・最大読込件数 [`MAX_SCAN_FILES`]・総読込上限 [`MAX_SCAN_TOTAL_BYTES`]、
//!   シンボリックリンク非追従（`symlink_metadata` ＋ `O_NOFOLLOW`）、VCS／キャッシュ除外、および中断フラグ（`AtomicBool`）を守る。
//! - Unity は `ProjectSettings/EditorSettings.asset` の `m_SerializationMode == 2`（Force Text）を最初に検証し、
//!   それ以外（Mixed / Force Binary / 欠落 / 読込不可）は即座に `AbortedBinarySerialization` で中断して誤検出を出さない。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::Connection;

use super::sync_status::{OpenRegular, open_regular_nofollow};
use super::{Engine, get as get_project, walk};
use crate::db::Db;
use crate::error::{CoreError, Result};
use crate::import::{classify, is_package_name};

/// 1 ファイルあたりの最大読込バイト数（4 MiB）。
pub const MAX_SCAN_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// 1 回のスキャンで内容を読む参照ファイル数の上限。
pub const MAX_SCAN_FILES: usize = 50_000;
/// 1 回のスキャンで読む総バイト数の上限（256 MiB）。
pub const MAX_SCAN_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// 動的ロード警告の保持上限。
pub const MAX_DYNAMIC_LOAD_WARNINGS: usize = 200;
/// ディレクトリ走査で訪問するエントリ総数の安全上限。
const MAX_WALKED_ENTRIES: usize = 200_000;

/// VCS・ビルド・キャッシュなど常にスキップするディレクトリ名（大小文字非区別で照合）。
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".godot",
    ".kura",
    "library",
    "temp",
    "obj",
    "logs",
    "build",
    "builds",
    "node_modules",
    "usersettings",
    "memorycaptures",
];

/// Godot 4 で参照抽出対象とする拡張子（小文字）。
const GODOT_TEXT_EXTS: &[&str] = &[
    "tscn", "tres", "import", "uid", "gd", "cs", "gdshader", "cfg", "json",
];

/// Unity（Force Text）で GUID 参照抽出対象とする YAML 拡張子（小文字）。
const UNITY_YAML_EXTS: &[&str] = &[
    "unity",
    "prefab",
    "mat",
    "asset",
    "controller",
    "overridecontroller",
    "anim",
    "playable",
    "rendertexture",
    "lighting",
    "mixer",
    "terrainlayer",
    "guiskin",
    "fontsettings",
    "spriteatlas",
    "spriteatlasv2",
    "inputactions",
    "shadergraph",
    "vfx",
];

/// スキャンの網羅率・打ち切り情報。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanCoverage {
    pub scanned_files: u64,
    pub unreadable_files: u64,
    pub skipped_large_files: u64,
    pub truncated: bool,
    pub complete: bool,
}

impl ScanCoverage {
    fn finalize(&mut self) {
        self.complete =
            self.unreadable_files == 0 && self.skipped_large_files == 0 && !self.truncated;
    }
}

/// 未使用素材スキャンの完了状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnusedScanStatus {
    /// スキャンを完了した（網羅性は `coverage.complete` を確認）。
    Completed,
    /// Unity の `m_SerializationMode != 2` のため誤検出防止のため即時中断した。
    AbortedBinarySerialization,
    /// Godot 4 / Unity 以外のプロジェクト種別。
    UnsupportedEngine,
    /// プロジェクトのフォルダが見つからない。
    RootMissing,
}

/// 未参照候補の素材 1 件（削除操作は提供しない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusedCandidate {
    pub rel_path: String,
    pub item_id: Option<i64>,
    pub item_title: Option<String>,
    pub size_bytes: u64,
}

/// 動的ロード領域（Unity `Resources` / `StreamingAssets`、Godot `addons`）配下の素材 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicRootAsset {
    pub rel_path: String,
    pub item_id: Option<i64>,
    pub item_title: Option<String>,
    pub size_bytes: u64,
    pub reason: String,
}

/// スクリプト内の動的ロード呼び出し警告 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicLoadWarning {
    pub rel_path: String,
    pub line: u32,
    pub kind: String,
    pub snippet: String,
}

/// 未使用素材スキャンの結果レポート。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectUnusedReport {
    pub project_id: i64,
    pub project_root: String,
    pub engine: Engine,
    pub status: UnusedScanStatus,
    pub serialization_mode: Option<i32>,
    pub status_reason: Option<String>,
    pub unreferenced_candidates: Vec<UnusedCandidate>,
    pub dynamic_roots: Vec<DynamicRootAsset>,
    pub dynamic_load_warnings: Vec<DynamicLoadWarning>,
    pub dynamic_load_warnings_truncated: bool,
    pub coverage: ScanCoverage,
}

/// スキャン上限（テスト用に差し替え可能）。
#[derive(Debug, Clone, Copy)]
pub struct ScanLimits {
    pub max_file_bytes: u64,
    pub max_files: usize,
    pub max_total_bytes: u64,
    pub max_warnings: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: MAX_SCAN_FILE_BYTES,
            max_files: MAX_SCAN_FILES,
            max_total_bytes: MAX_SCAN_TOTAL_BYTES,
            max_warnings: MAX_DYNAMIC_LOAD_WARNINGS,
        }
    }
}

struct KnownProjectFile {
    item_id: Option<i64>,
    item_title: Option<String>,
}

struct UnusedScanInput {
    project_id: i64,
    project_root: String,
    db_engine: Engine,
    known_files: HashMap<String, KnownProjectFile>,
}

fn load_scan_input(conn: &Connection, project_id: i64) -> Result<UnusedScanInput> {
    let project = get_project(conn, project_id)?;
    let mut stmt = conn.prepare_cached(
        "SELECT f.path,
                CASE WHEN i.trashed_at IS NULL THEN f.item_id ELSE NULL END,
                CASE WHEN i.trashed_at IS NULL THEN i.title ELSE NULL END
           FROM project_files f
           LEFT JOIN items i ON i.id = f.item_id
          WHERE f.project_id = ?1",
    )?;
    let rows = stmt.query_map([project_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            KnownProjectFile {
                item_id: r.get(1)?,
                item_title: r.get(2)?,
            },
        ))
    })?;
    let mut known_files = HashMap::new();
    for row in rows {
        let (path, info) = row?;
        known_files.insert(path, info);
    }
    Ok(UnusedScanInput {
        project_id: project.id,
        project_root: project.root,
        db_engine: project.engine,
        known_files,
    })
}

/// 接続経由で未使用素材をスキャンする（既定の上限・キャンセルなし）。
pub fn scan_project_unused(conn: &Connection, project_id: i64) -> Result<ProjectUnusedReport> {
    let cancel = AtomicBool::new(false);
    scan_project_unused_with(conn, project_id, ScanLimits::default(), &cancel)
}

/// 上限・中断フラグ付きで未使用素材をスキャンする（テスト・詳細制御用）。
pub fn scan_project_unused_with(
    conn: &Connection,
    project_id: i64,
    limits: ScanLimits,
    cancel: &AtomicBool,
) -> Result<ProjectUnusedReport> {
    let input = load_scan_input(conn, project_id)?;
    run_scan(input, limits, cancel)
}

/// `Db` プール経由で未使用素材をスキャンする（ファイル走査中に DB ロックを持たない）。
pub fn scan_project_unused_db(
    db: &Db,
    project_id: i64,
    cancel: &AtomicBool,
) -> Result<ProjectUnusedReport> {
    let input = db.read(move |conn| load_scan_input(conn, project_id))?;
    run_scan(input, ScanLimits::default(), cancel)
}

fn should_skip_dir(name: &str) -> bool {
    name.starts_with('.')
        || is_package_name(name)
        || SKIP_DIRS.iter().any(|s| s.eq_ignore_ascii_case(name))
}

fn ext_lower(name: &str) -> Option<String> {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())
}

fn is_media_asset_name(name: &str) -> bool {
    let Some(ext) = ext_lower(name) else {
        return false;
    };
    classify(&ext).is_some()
}

fn is_godot_text_file(name: &str) -> bool {
    if name.eq_ignore_ascii_case("project.godot") {
        return true;
    }
    ext_lower(name).is_some_and(|e| GODOT_TEXT_EXTS.contains(&e.as_str()))
}

fn is_unity_yaml_file(name: &str) -> bool {
    ext_lower(name).is_some_and(|e| UNITY_YAML_EXTS.contains(&e.as_str()))
}

struct ReadBudget {
    limits: ScanLimits,
    total_bytes: u64,
    coverage: ScanCoverage,
}

impl ReadBudget {
    fn new(limits: ScanLimits) -> Self {
        Self {
            limits,
            total_bytes: 0,
            coverage: ScanCoverage::default(),
        }
    }

    fn read_bounded(&mut self, root: &Path, rel_path: &str) -> Option<Vec<u8>> {
        if self.coverage.scanned_files as usize >= self.limits.max_files
            || self.total_bytes >= self.limits.max_total_bytes
        {
            self.coverage.truncated = true;
            return None;
        }
        match open_regular_nofollow(root, rel_path) {
            OpenRegular::Opened(file, size) => {
                if size > self.limits.max_file_bytes {
                    self.coverage.skipped_large_files += 1;
                    return None;
                }
                if self.total_bytes.saturating_add(size) > self.limits.max_total_bytes {
                    self.coverage.truncated = true;
                    return None;
                }
                let cap = usize::try_from(size.min(self.limits.max_file_bytes)).unwrap_or(0);
                let mut buf = Vec::with_capacity(cap);
                let mut limited = file.take(self.limits.max_file_bytes.saturating_add(1));
                if limited.read_to_end(&mut buf).is_err() {
                    self.coverage.unreadable_files += 1;
                    return None;
                }
                if buf.len() as u64 > self.limits.max_file_bytes {
                    self.coverage.skipped_large_files += 1;
                    return None;
                }
                self.total_bytes = self.total_bytes.saturating_add(buf.len() as u64);
                self.coverage.scanned_files += 1;
                Some(buf)
            }
            OpenRegular::Missing | OpenRegular::SymlinkOrNonRegular => None,
            OpenRegular::Unreadable(_) => {
                self.coverage.unreadable_files += 1;
                None
            }
        }
    }
}

fn check_canceled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(CoreError::Canceled);
    }
    Ok(())
}

fn run_scan(
    input: UnusedScanInput,
    limits: ScanLimits,
    cancel: &AtomicBool,
) -> Result<ProjectUnusedReport> {
    check_canceled(cancel)?;
    let root = Path::new(&input.project_root);
    if !std::fs::metadata(root).is_ok_and(|m| m.is_dir()) {
        return Ok(ProjectUnusedReport {
            project_id: input.project_id,
            project_root: input.project_root,
            engine: input.db_engine,
            status: UnusedScanStatus::RootMissing,
            serialization_mode: None,
            status_reason: Some("プロジェクトのフォルダが見つかりません".into()),
            unreferenced_candidates: Vec::new(),
            dynamic_roots: Vec::new(),
            dynamic_load_warnings: Vec::new(),
            dynamic_load_warnings_truncated: false,
            coverage: ScanCoverage::default(),
        });
    }

    // ルート上の実体でエンジンを再確認（登録後に変更されていた場合も安全に判定）
    let engine = match walk::detect(root) {
        Engine::Folder => input.db_engine,
        detected => detected,
    };

    match engine {
        Engine::Godot => scan_godot(&input, root, limits, cancel),
        Engine::Unity => scan_unity(&input, root, limits, cancel),
        Engine::Folder => Ok(ProjectUnusedReport {
            project_id: input.project_id,
            project_root: input.project_root,
            engine: Engine::Folder,
            status: UnusedScanStatus::UnsupportedEngine,
            serialization_mode: None,
            status_reason: Some(
                "未使用素材の参照スキャンは Godot 4 および Unity プロジェクトのみ対応しています"
                    .into(),
            ),
            unreferenced_candidates: Vec::new(),
            dynamic_roots: Vec::new(),
            dynamic_load_warnings: Vec::new(),
            dynamic_load_warnings_truncated: false,
            coverage: ScanCoverage::default(),
        }),
    }
}

/// 指定サブディレクトリ配下を安全に走査（シンボリックリンク非追従・隠し/キャッシュ除外）。
fn walk_tree<F>(
    start_dir: &Path,
    start_prefix: &str,
    cancel: &AtomicBool,
    coverage: &mut ScanCoverage,
    mut on_file: F,
) -> Result<()>
where
    F: FnMut(String, &str, u64),
{
    let first = match std::fs::read_dir(start_dir) {
        Ok(rd) => rd,
        Err(_) => {
            coverage.unreadable_files += 1;
            return Ok(());
        }
    };
    let mut stack: Vec<(std::fs::ReadDir, String, PathBuf)> =
        vec![(first, start_prefix.to_string(), start_dir.to_path_buf())];
    let mut visited = 0usize;

    while let Some((mut rd, prefix, dir_path)) = stack.pop() {
        let Some(entry_res) = rd.next() else {
            continue;
        };
        stack.push((rd, prefix.clone(), dir_path.clone()));
        visited += 1;
        if visited.is_multiple_of(256) {
            check_canceled(cancel)?;
        }
        if visited > MAX_WALKED_ENTRIES {
            coverage.truncated = true;
            break;
        }
        let Ok(entry) = entry_res else {
            coverage.unreadable_files += 1;
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Ok(ft) = entry.file_type() else {
            coverage.unreadable_files += 1;
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if should_skip_dir(&name) {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let next_path = dir_path.join(&name);
            match std::fs::read_dir(&next_path) {
                Ok(sub) => stack.push((sub, rel, next_path)),
                Err(_) => coverage.unreadable_files += 1,
            }
            continue;
        }
        if !ft.is_file() || name.starts_with('.') {
            continue;
        }
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        on_file(rel, &name, size);
    }
    Ok(())
}

/// POSIX 相対パスを正規化（`./`・`..` を畳み、プロジェクト外へ抜ける場合は `None`）。
fn normalize_posix_rel(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.contains('\0') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// `base_file_rel` と同じディレクトリを基準に相対パス `rel` を解決する。
fn resolve_relative_to_file(base_file_rel: &str, rel: &str) -> Option<String> {
    let parent = base_file_rel
        .rsplit_once('/')
        .map(|(dir, _)| dir)
        .unwrap_or("");
    let combined = if parent.is_empty() {
        rel.to_string()
    } else {
        format!("{parent}/{rel}")
    };
    normalize_posix_rel(&combined)
}

fn push_warning(
    warnings: &mut Vec<DynamicLoadWarning>,
    truncated: &mut bool,
    max_warnings: usize,
    rel_path: &str,
    line: usize,
    kind: &str,
    raw_line: &str,
) {
    if warnings.len() >= max_warnings {
        *truncated = true;
        return;
    }
    let trimmed = raw_line.trim();
    let snippet: String = trimmed.chars().take(120).collect();
    warnings.push(DynamicLoadWarning {
        rel_path: rel_path.to_string(),
        line: u32::try_from(line).unwrap_or(u32::MAX),
        kind: kind.to_string(),
        snippet,
    });
}

// ===== Godot 4 スキャナー =====

fn is_uid_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn extract_uids(text: &str, mut f: impl FnMut(String)) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while let Some(pos) = text[i..].find("uid://") {
        let start = i + pos + "uid://".len();
        let mut end = start;
        while end < bytes.len() && is_uid_char(bytes[end]) {
            end += 1;
        }
        if end > start {
            f(format!("uid://{}", &text[start..end]));
        }
        i = end.max(i + pos + 6);
    }
}

fn extract_res_paths(text: &str, mut f: impl FnMut(String)) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while let Some(pos) = text[i..].find("res://") {
        let abs = i + pos;
        let start = abs + "res://".len();
        // 直前がクォートなら対応クォートまで読む（空白を含むファイル名にも対応）
        let quote = if abs > 0 && (bytes[abs - 1] == b'"' || bytes[abs - 1] == b'\'') {
            Some(bytes[abs - 1])
        } else {
            None
        };
        let mut end = start;
        while end < bytes.len() {
            let c = bytes[end];
            if let Some(q) = quote {
                if c == q || c == b'\n' || c == b'\r' {
                    break;
                }
            } else if c.is_ascii_whitespace()
                || matches!(
                    c,
                    b'"' | b'\'' | b')' | b']' | b'}' | b',' | b';' | b'>' | b'<'
                )
            {
                break;
            }
            end += 1;
        }
        if end > start
            && let Some(norm) = normalize_posix_rel(&text[start..end])
        {
            f(norm);
        }
        i = end.max(start);
    }
}

/// シーン・スクリプト内の相対参照（`"./..."`・`"../..."`・既知素材拡張子付き相対パス）を抽出する。
fn extract_relative_refs(base_file_rel: &str, text: &str, mut f: impl FnMut(String)) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'"' || c == b'\'' {
            let q = c;
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != q && bytes[end] != b'\n' && bytes[end] != b'\r'
            {
                if bytes[end] == b'\\' && end + 1 < bytes.len() {
                    end += 2;
                    continue;
                }
                end += 1;
            }
            if end < bytes.len() && bytes[end] == q && end > start {
                let s = &text[start..end];
                if !s.contains("://") && !s.starts_with('/') {
                    let is_explicit_rel = s.starts_with("./") || s.starts_with("../");
                    let has_asset_ext = s.rsplit('/').next().is_some_and(is_media_asset_name);
                    if (is_explicit_rel || has_asset_ext)
                        && let Some(resolved) = resolve_relative_to_file(base_file_rel, s)
                    {
                        f(resolved);
                    }
                }
            }
            i = end + 1;
            continue;
        }
        i += 1;
    }
}

/// Godot `.import` ファイルを解析する：`uid -> source_file` を登録し、`[params]` 内の外部参照のみ返す。
fn parse_godot_import(
    rel_path: &str,
    text: &str,
    uid_to_path: &mut HashMap<String, String>,
    referenced_paths: &mut HashSet<String>,
    referenced_uids: &mut HashSet<String>,
) {
    let fallback_target = rel_path
        .strip_suffix(".import")
        .or_else(|| rel_path.strip_suffix(".IMPORT"))
        .and_then(normalize_posix_rel);

    let mut own_uid: Option<String> = None;
    let mut source_file: Option<String> = None;
    let mut section = "";

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed;
            continue;
        }
        if section == "[remap]" && own_uid.is_none() && trimmed.starts_with("uid") {
            extract_uids(trimmed, |u| {
                if own_uid.is_none() {
                    own_uid = Some(u);
                }
            });
        } else if section == "[deps]" && source_file.is_none() && trimmed.starts_with("source_file")
        {
            extract_res_paths(trimmed, |p| {
                if source_file.is_none() {
                    source_file = Some(p);
                }
            });
        }
    }

    let target = source_file.or(fallback_target);
    if let (Some(uid), Some(target_path)) = (&own_uid, &target) {
        uid_to_path.insert(uid.clone(), target_path.clone());
    }

    // `[params]` 内の外部参照（自己参照・自己 UID を除く）だけを参照として拾う
    let mut in_params = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_params = trimmed == "[params]";
            continue;
        }
        if !in_params {
            continue;
        }
        extract_res_paths(trimmed, |p| {
            if target.as_deref() != Some(p.as_str()) {
                referenced_paths.insert(p);
            }
        });
        extract_uids(trimmed, |u| {
            if own_uid.as_deref() != Some(u.as_str()) {
                referenced_uids.insert(u);
            }
        });
    }
}

fn strip_line_comment<'a>(line: &'a str, marker: &str) -> &'a str {
    let bytes = line.as_bytes();
    let mbytes = marker.as_bytes();
    let mut in_quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = in_quote {
            if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if c == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'"' || c == b'\'' {
            in_quote = Some(c);
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(mbytes) {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn extract_first_call_arg(after_open_paren: &str) -> &str {
    let bytes = after_open_paren.as_bytes();
    let mut depth = 0i32;
    let mut in_quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = in_quote {
            if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if c == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' | b'\'' => in_quote = Some(c),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                if depth == 0 {
                    return &after_open_paren[..i];
                }
                depth -= 1;
            }
            b',' if depth == 0 => return &after_open_paren[..i],
            _ => {}
        }
        i += 1;
    }
    after_open_paren
}

/// 単一の純粋な文字列リテラルか（結合・format・補間文字列・変数は `false`）。
fn is_pure_static_string_literal(arg: &str) -> bool {
    let s = arg.trim();
    if s.len() < 2 {
        return false;
    }
    let bytes = s.as_bytes();
    let q = bytes[0];
    if (q != b'"' && q != b'\'') || bytes[bytes.len() - 1] != q {
        return false;
    }
    let mut i = 1;
    while i + 1 < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == q {
            // 途中で閉じたあとに `+ "..."` 等が続いている
            return false;
        }
        i += 1;
    }
    true
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn scan_godot_script_dynamic_loads(
    rel_path: &str,
    text: &str,
    is_cs: bool,
    warnings: &mut Vec<DynamicLoadWarning>,
    truncated: &mut bool,
    max_warnings: usize,
) {
    let comment_marker = if is_cs { "//" } else { "#" };
    let patterns: &[(&str, bool, bool)] = &[
        // (token, requires_non_dot_boundary, always_warn)
        ("ResourceLoader.load(", false, false),
        ("ResourceLoader.Load(", false, false),
        ("DirAccess.open(", false, true),
        ("DirAccess.Open(", false, true),
        ("FileAccess.open(", false, false),
        ("FileAccess.Open(", false, false),
        ("preload(", true, false),
        ("load(", true, false),
    ];

    for (idx, raw_line) in text.lines().enumerate() {
        let code = strip_line_comment(raw_line, comment_marker);
        if code.trim().is_empty() {
            continue;
        }
        let mut matched_line = false;
        for &(pat, require_standalone, always_warn) in patterns {
            let mut search_from = 0;
            while let Some(rel_pos) = code[search_from..].find(pat) {
                let pos = search_from + rel_pos;
                search_from = pos + pat.len();
                let before = &code[..pos];
                if let Some(&prev) = before.as_bytes().last() {
                    if is_ident_byte(prev) {
                        continue;
                    }
                    if require_standalone && prev == b'.' {
                        continue;
                    }
                }
                // `func load(` のような関数定義は除外
                if require_standalone && before.trim_end().ends_with("func") {
                    continue;
                }
                let after = &code[pos + pat.len()..];
                let first_arg = extract_first_call_arg(after);
                if always_warn || !is_pure_static_string_literal(first_arg) {
                    let kind = pat.trim_end_matches('(');
                    push_warning(
                        warnings,
                        truncated,
                        max_warnings,
                        rel_path,
                        idx + 1,
                        kind,
                        raw_line,
                    );
                    matched_line = true;
                    break;
                }
            }
            if matched_line {
                break;
            }
        }
    }
}

fn is_godot_dynamic_root(rel_path: &str) -> Option<&'static str> {
    if rel_path
        .split('/')
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case("addons"))
    {
        Some("addons")
    } else {
        None
    }
}

fn scan_godot(
    input: &UnusedScanInput,
    root: &Path,
    limits: ScanLimits,
    cancel: &AtomicBool,
) -> Result<ProjectUnusedReport> {
    let mut budget = ReadBudget::new(limits);
    let mut media_assets: BTreeMap<String, u64> = BTreeMap::new();
    let mut text_files: Vec<String> = Vec::new();

    walk_tree(root, "", cancel, &mut budget.coverage, |rel, name, size| {
        if is_godot_text_file(name) {
            text_files.push(rel);
        } else if is_media_asset_name(name) {
            media_assets.insert(rel, size);
        }
    })?;
    text_files.sort();

    let mut uid_to_path: HashMap<String, String> = HashMap::new();
    let mut referenced_paths: HashSet<String> = HashSet::new();
    let mut referenced_uids: HashSet<String> = HashSet::new();
    let mut warnings: Vec<DynamicLoadWarning> = Vec::new();
    let mut warnings_truncated = false;

    for (idx, rel_path) in text_files.iter().enumerate() {
        if idx.is_multiple_of(64) {
            check_canceled(cancel)?;
        }
        let Some(bytes) = budget.read_bounded(root, rel_path) else {
            if budget.coverage.truncated {
                break;
            }
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let ext = ext_lower(rel_path).unwrap_or_default();

        if ext == "uid" {
            if let Some(target) = rel_path
                .strip_suffix(".uid")
                .or_else(|| rel_path.strip_suffix(".UID"))
                .and_then(normalize_posix_rel)
            {
                extract_uids(&text, |uid| {
                    uid_to_path.insert(uid, target.clone());
                });
            }
            continue;
        }

        if ext == "import" {
            parse_godot_import(
                rel_path,
                &text,
                &mut uid_to_path,
                &mut referenced_paths,
                &mut referenced_uids,
            );
            continue;
        }

        extract_res_paths(&text, |p| {
            referenced_paths.insert(p);
        });
        extract_uids(&text, |u| {
            referenced_uids.insert(u);
        });
        if matches!(ext.as_str(), "tscn" | "tres" | "gd" | "cs" | "gdshader") {
            extract_relative_refs(rel_path, &text, |p| {
                referenced_paths.insert(p);
            });
        }
        if ext == "gd" || ext == "cs" {
            scan_godot_script_dynamic_loads(
                rel_path,
                &text,
                ext == "cs",
                &mut warnings,
                &mut warnings_truncated,
                limits.max_warnings,
            );
        }
    }

    for uid in &referenced_uids {
        if let Some(path) = uid_to_path.get(uid) {
            referenced_paths.insert(path.clone());
        }
    }

    let mut unreferenced_candidates = Vec::new();
    let mut dynamic_roots = Vec::new();

    for (rel_path, size_bytes) in media_assets {
        let known = input.known_files.get(&rel_path);
        let item_id = known.and_then(|k| k.item_id);
        let item_title = known.and_then(|k| k.item_title.clone());
        if let Some(reason) = is_godot_dynamic_root(&rel_path) {
            dynamic_roots.push(DynamicRootAsset {
                rel_path,
                item_id,
                item_title,
                size_bytes,
                reason: reason.to_string(),
            });
            continue;
        }
        if !referenced_paths.contains(&rel_path) {
            unreferenced_candidates.push(UnusedCandidate {
                rel_path,
                item_id,
                item_title,
                size_bytes,
            });
        }
    }

    budget.coverage.finalize();
    Ok(ProjectUnusedReport {
        project_id: input.project_id,
        project_root: input.project_root.clone(),
        engine: Engine::Godot,
        status: UnusedScanStatus::Completed,
        serialization_mode: None,
        status_reason: None,
        unreferenced_candidates,
        dynamic_roots,
        dynamic_load_warnings: warnings,
        dynamic_load_warnings_truncated: warnings_truncated,
        coverage: budget.coverage,
    })
}

// ===== Unity スキャナー =====

/// `ProjectSettings/EditorSettings.asset` から `m_SerializationMode` を読み取る。
/// バイナリ（NUL 含む／非 UTF-8）やキー欠落なら `None`。
fn parse_unity_serialization_mode(bytes: &[u8]) -> Option<i32> {
    if bytes.contains(&0) {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("m_SerializationMode:") {
            let val = rest.split('#').next().unwrap_or("").trim();
            if let Ok(mode) = val.parse::<i32>() {
                return Some(mode);
            }
        }
    }
    None
}

fn unity_binary_abort_reason(mode: Option<i32>) -> String {
    match mode {
        Some(0) => "Unity のシリアライズ形式が Mixed（m_SerializationMode: 0）のためスキャンを中止しました。Force Text（2）へ変更すると未使用素材を検出できます。".into(),
        Some(1) => "Unity のシリアライズ形式が Force Binary（m_SerializationMode: 1）のためスキャンを中止しました。Force Text（2）へ変更すると未使用素材を検出できます。".into(),
        Some(other) => format!(
            "Unity のシリアライズ形式（m_SerializationMode: {other}）が Force Text（2）ではないためスキャンを中止しました。"
        ),
        None => "ProjectSettings/EditorSettings.asset をテキスト YAML として読み取れないか m_SerializationMode が見つからないため、誤検出防止のためスキャンを中止しました。".into(),
    }
}

/// テキスト YAML 内の `guid: <32-hex>` をすべて小文字 32 桁で抽出する（O(N)・非バックトラック）。
fn extract_unity_guids(text: &str, mut f: impl FnMut(String)) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i + 5 <= len {
        // case-insensitive "guid:"
        if (bytes[i] == b'g' || bytes[i] == b'G')
            && (bytes[i + 1] == b'u' || bytes[i + 1] == b'U')
            && (bytes[i + 2] == b'i' || bytes[i + 2] == b'I')
            && (bytes[i + 3] == b'd' || bytes[i + 3] == b'D')
            && bytes[i + 4] == b':'
            && (i == 0 || !is_ident_byte(bytes[i - 1]))
        {
            let mut j = i + 5;
            while j < len && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            if j + 32 <= len
                && bytes[j..j + 32].iter().all(u8::is_ascii_hexdigit)
                && (j + 32 == len || !bytes[j + 32].is_ascii_hexdigit())
            {
                let guid = text[j..j + 32].to_ascii_lowercase();
                f(guid);
                i = j + 32;
                continue;
            }
        }
        i += 1;
    }
}

/// Unity `.meta` のトップレベル `guid:` を返す。
fn parse_meta_own_guid(text: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("guid:") {
            let trimmed = rest.trim();
            if trimmed.len() >= 32
                && trimmed.as_bytes()[..32].iter().all(u8::is_ascii_hexdigit)
                && (trimmed.len() == 32 || !trimmed.as_bytes()[32].is_ascii_hexdigit())
            {
                return Some(trimmed[..32].to_ascii_lowercase());
            }
        }
    }
    None
}

fn is_unity_dynamic_root(rel_path: &str) -> Option<&'static str> {
    let mut parts = rel_path.split('/');
    let first = parts.next()?;
    if !first.eq_ignore_ascii_case("Assets") {
        return None;
    }
    let rest: Vec<&str> = parts.collect();
    if rest.len() < 2 {
        return None;
    }
    // 最後の要素はファイル名、それより前のディレクトリセグメントを見る
    let dirs = &rest[..rest.len() - 1];
    if dirs[0].eq_ignore_ascii_case("StreamingAssets") {
        return Some("StreamingAssets");
    }
    if dirs.iter().any(|d| d.eq_ignore_ascii_case("Resources")) {
        return Some("Resources");
    }
    None
}

fn scan_unity_cs_dynamic_loads(
    rel_path: &str,
    text: &str,
    warnings: &mut Vec<DynamicLoadWarning>,
    truncated: &mut bool,
    max_warnings: usize,
) {
    let patterns: &[(&str, &str)] = &[
        ("Resources.Load", "Resources.Load"),
        ("Addressables.LoadAsset", "Addressables.LoadAsset"),
        ("AssetBundle.LoadFrom", "AssetBundle.LoadFrom"),
        ("StreamingAssets", "StreamingAssets"),
        ("streamingAssetsPath", "StreamingAssets"),
    ];
    for (idx, raw_line) in text.lines().enumerate() {
        let code = strip_line_comment(raw_line, "//");
        if code.trim().is_empty() {
            continue;
        }
        for &(needle, kind) in patterns {
            if code.contains(needle) {
                push_warning(
                    warnings,
                    truncated,
                    max_warnings,
                    rel_path,
                    idx + 1,
                    kind,
                    raw_line,
                );
                break;
            }
        }
    }
}

fn scan_unity(
    input: &UnusedScanInput,
    root: &Path,
    limits: ScanLimits,
    cancel: &AtomicBool,
) -> Result<ProjectUnusedReport> {
    check_canceled(cancel)?;
    // CRITICAL ゲート：Assets 走査より先に EditorSettings.asset の m_SerializationMode == 2 を確認する
    let mut budget = ReadBudget::new(limits);
    let editor_settings = budget.read_bounded(root, "ProjectSettings/EditorSettings.asset");
    let serialization_mode = editor_settings
        .as_deref()
        .and_then(parse_unity_serialization_mode);
    if serialization_mode != Some(2) {
        budget.coverage.finalize();
        return Ok(ProjectUnusedReport {
            project_id: input.project_id,
            project_root: input.project_root.clone(),
            engine: Engine::Unity,
            status: UnusedScanStatus::AbortedBinarySerialization,
            serialization_mode,
            status_reason: Some(unity_binary_abort_reason(serialization_mode)),
            unreferenced_candidates: Vec::new(),
            dynamic_roots: Vec::new(),
            dynamic_load_warnings: Vec::new(),
            dynamic_load_warnings_truncated: false,
            coverage: budget.coverage,
        });
    }

    let mut media_assets: BTreeMap<String, u64> = BTreeMap::new();
    let mut meta_files: Vec<String> = Vec::new();
    let mut yaml_files: Vec<String> = Vec::new();
    let mut cs_files: Vec<String> = Vec::new();

    let assets_dir = root.join("Assets");
    if std::fs::symlink_metadata(&assets_dir)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
    {
        walk_tree(
            &assets_dir,
            "Assets",
            cancel,
            &mut budget.coverage,
            |rel, name, size| {
                let ext = ext_lower(name).unwrap_or_default();
                if ext == "meta" {
                    meta_files.push(rel);
                } else if ext == "cs" {
                    cs_files.push(rel);
                } else if is_unity_yaml_file(name) {
                    yaml_files.push(rel);
                } else if is_media_asset_name(name) {
                    media_assets.insert(rel, size);
                }
            },
        )?;
    }

    let settings_dir = root.join("ProjectSettings");
    if std::fs::symlink_metadata(&settings_dir)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
    {
        walk_tree(
            &settings_dir,
            "ProjectSettings",
            cancel,
            &mut budget.coverage,
            |rel, name, _| {
                if rel != "ProjectSettings/EditorSettings.asset" && is_unity_yaml_file(name) {
                    yaml_files.push(rel);
                }
            },
        )?;
    }

    meta_files.sort();
    yaml_files.sort();
    cs_files.sort();

    let mut asset_to_guid: HashMap<String, String> = HashMap::new();
    let mut referenced_guids: HashSet<String> = HashSet::new();

    // 1. *.meta を読んで GUID -> アセット対応表を構築（自身の GUID は参照として数えない）
    for (idx, meta_rel) in meta_files.iter().enumerate() {
        if idx.is_multiple_of(64) {
            check_canceled(cancel)?;
        }
        let Some(bytes) = budget.read_bounded(root, meta_rel) else {
            if budget.coverage.truncated {
                break;
            }
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let target_rel = meta_rel
            .strip_suffix(".meta")
            .or_else(|| meta_rel.strip_suffix(".META"))
            .unwrap_or(meta_rel);
        let own_guid = parse_meta_own_guid(&text);
        if let Some(ref guid) = own_guid {
            asset_to_guid.insert(target_rel.to_string(), guid.clone());
        }
        // `.meta` 内の secondaryTextures / externalObjects など他アセットへの参照 GUID だけ拾う
        extract_unity_guids(&text, |guid| {
            if own_guid.as_deref() != Some(guid.as_str()) {
                referenced_guids.insert(guid);
            }
        });
    }

    // 2. EditorSettings.asset 自体の参照 GUID + 全 YAML アセットの参照 GUID を抽出
    if let Some(bytes) = editor_settings.as_deref() {
        let text = String::from_utf8_lossy(bytes);
        extract_unity_guids(&text, |g| {
            referenced_guids.insert(g);
        });
    }
    for (idx, yaml_rel) in yaml_files.iter().enumerate() {
        if idx.is_multiple_of(64) {
            check_canceled(cancel)?;
        }
        let Some(bytes) = budget.read_bounded(root, yaml_rel) else {
            if budget.coverage.truncated {
                break;
            }
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let self_guid = asset_to_guid.get(yaml_rel).map(String::as_str);
        extract_unity_guids(&text, |guid| {
            if self_guid != Some(guid.as_str()) {
                referenced_guids.insert(guid);
            }
        });
    }

    // 3. C# スクリプトの動的ロード警告を走査
    let mut warnings = Vec::new();
    let mut warnings_truncated = false;
    for (idx, cs_rel) in cs_files.iter().enumerate() {
        if idx.is_multiple_of(64) {
            check_canceled(cancel)?;
        }
        let Some(bytes) = budget.read_bounded(root, cs_rel) else {
            if budget.coverage.truncated {
                break;
            }
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        scan_unity_cs_dynamic_loads(
            cs_rel,
            &text,
            &mut warnings,
            &mut warnings_truncated,
            limits.max_warnings,
        );
    }

    // 4. 素材を dynamic_roots / referenced / unreferenced_candidates へ分類
    let mut unreferenced_candidates = Vec::new();
    let mut dynamic_roots = Vec::new();
    for (rel_path, size_bytes) in media_assets {
        let known = input.known_files.get(&rel_path);
        let item_id = known.and_then(|k| k.item_id);
        let item_title = known.and_then(|k| k.item_title.clone());
        if let Some(reason) = is_unity_dynamic_root(&rel_path) {
            dynamic_roots.push(DynamicRootAsset {
                rel_path,
                item_id,
                item_title,
                size_bytes,
                reason: reason.to_string(),
            });
            continue;
        }
        let is_referenced = asset_to_guid
            .get(&rel_path)
            .is_some_and(|guid| referenced_guids.contains(guid));
        if !is_referenced {
            unreferenced_candidates.push(UnusedCandidate {
                rel_path,
                item_id,
                item_title,
                size_bytes,
            });
        }
    }

    budget.coverage.finalize();
    Ok(ProjectUnusedReport {
        project_id: input.project_id,
        project_root: input.project_root.clone(),
        engine: Engine::Unity,
        status: UnusedScanStatus::Completed,
        serialization_mode: Some(2),
        status_reason: None,
        unreferenced_candidates,
        dynamic_roots,
        dynamic_load_warnings: warnings,
        dynamic_load_warnings_truncated: warnings_truncated,
        coverage: budget.coverage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_conn;
    use crate::project::{Engine, add as add_project};
    use rusqlite::params;

    fn write_file(root: &Path, rel: &str, body: &[u8]) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn godot_scanner_resolves_res_uid_import_dynamic_warnings_symlinks_and_coverage() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("godot_game");
        write_file(
            &root,
            "project.godot",
            b"[application]\nconfig/icon=\"res://icon.png\"\n",
        );
        // 参照される素材（res://, .uid, .import, .gdshader）
        write_file(&root, "icon.png", b"icon");
        write_file(&root, "sprites/hero.png", b"hero");
        write_file(&root, "sprites/uid_only.png", b"uid_only");
        write_file(&root, "sprites/uid_only.png.uid", b"uid://hero12345\n");
        write_file(&root, "audio/bgm.ogg", b"bgm");
        write_file(
            &root,
            "audio/bgm.ogg.import",
            b"[remap]\nuid=\"uid://bgm999\"\n[deps]\nsource_file=\"res://audio/bgm.ogg\"\n",
        );
        write_file(&root, "shaders/noise.png", b"noise");
        // 未参照素材（.import だけあっても未参照候補に入る！）
        write_file(&root, "sprites/unused.png", b"unused_bytes");
        write_file(
            &root,
            "sprites/unused.png.import",
            b"[remap]\nuid=\"uid://unused777\"\n[deps]\nsource_file=\"res://sprites/unused.png\"\n",
        );
        // addons/ 配下は dynamic_roots
        write_file(&root, "addons/plugin/logo.png", b"logo");
        // .godot/ キャッシュやシンボリックリンクはスキップ
        write_file(&root, ".godot/imported/cache.png", b"cache");
        let outside = dir.path().join("outside.png");
        std::fs::write(&outside, b"outside").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sprites/ext_link.png")).unwrap();

        // シーン・スクリプト・シェーダー
        write_file(
            &root,
            "scenes/main.tscn",
            b"[ext_resource type=\"Texture2D\" path=\"res://sprites/hero.png\" id=\"1\"]\n\
              [ext_resource type=\"Texture2D\" uid=\"uid://hero12345\" id=\"2\"]\n\
              [ext_resource type=\"AudioStream\" uid=\"uid://bgm999\" id=\"3\"]\n",
        );
        write_file(
            &root,
            "shaders/water.gdshader",
            b"shader_type canvas_item;\n// uses \"res://shaders/noise.png\"\n",
        );
        write_file(
            &root,
            "scripts/loader.gd",
            b"extends Node\n\
              const STATIC_TEX = preload(\"res://sprites/hero.png\")\n\
              func load_level(name):\n\
                  var a = load(\"res://levels/\" + name + \".png\")\n\
                  var b = ResourceLoader.load(name)\n\
                  var d = DirAccess.open(\"res://sprites\")\n",
        );

        let root_c = std::fs::canonicalize(&root).unwrap();
        let conn = test_conn();
        let project_id =
            add_project(&conn, root_c.to_str().unwrap(), Engine::Godot, None, 1).unwrap();
        // unused.png を items / project_files へ紐付けて item_id / item_title が付くことも検証
        let unused_hash = *blake3::hash(b"unused_bytes").as_bytes();
        conn.execute(
            "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
             VALUES (?1, 'png', 'image', 12, 'UnusedHero', 'unused.png', 1, 1)",
            params![&unused_hash[..]],
        )
        .unwrap();
        let item_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_files (project_id, path, size_bytes, mtime_ns, hash, item_id, matched, seen_at)
             VALUES (?1, 'sprites/unused.png', 12, 1, ?2, ?3, 'current', 1)",
            params![project_id, &unused_hash[..], item_id],
        )
        .unwrap();

        let report = scan_project_unused(&conn, project_id).unwrap();
        assert_eq!(report.status, UnusedScanStatus::Completed);
        assert_eq!(report.engine, Engine::Godot);
        assert!(report.coverage.complete);
        assert_eq!(report.unreferenced_candidates.len(), 1);
        assert_eq!(
            report.unreferenced_candidates[0].rel_path,
            "sprites/unused.png"
        );
        assert_eq!(report.unreferenced_candidates[0].item_id, Some(item_id));
        assert_eq!(
            report.unreferenced_candidates[0].item_title.as_deref(),
            Some("UnusedHero")
        );
        assert_eq!(report.dynamic_roots.len(), 1);
        assert_eq!(report.dynamic_roots[0].rel_path, "addons/plugin/logo.png");
        assert_eq!(report.dynamic_roots[0].reason, "addons");
        // 静的 preload は警告にならず、動的 3 呼び出しだけ警告される
        assert_eq!(report.dynamic_load_warnings.len(), 3);
        assert_eq!(report.dynamic_load_warnings[0].line, 4);
        assert_eq!(report.dynamic_load_warnings[0].kind, "load");
        assert_eq!(report.dynamic_load_warnings[1].line, 5);
        assert_eq!(report.dynamic_load_warnings[1].kind, "ResourceLoader.load");
        assert_eq!(report.dynamic_load_warnings[2].line, 6);
        assert_eq!(report.dynamic_load_warnings[2].kind, "DirAccess.open");

        // MAX_SCAN_FILE_BYTES 超過ファイルを置くと skipped_large_files > 0 かつ complete == false
        write_file(&root_c, "scripts/huge.json", &vec![b' '; 2048]);
        let tight = ScanLimits {
            max_file_bytes: 512,
            ..ScanLimits::default()
        };
        let cancel = AtomicBool::new(false);
        let limited = scan_project_unused_with(&conn, project_id, tight, &cancel).unwrap();
        assert_eq!(limited.coverage.skipped_large_files, 1);
        assert!(!limited.coverage.complete);

        // 中断フラグが true なら即 Canceled
        let canceled = AtomicBool::new(true);
        assert!(matches!(
            scan_project_unused_with(&conn, project_id, ScanLimits::default(), &canceled),
            Err(CoreError::Canceled)
        ));
    }

    #[test]
    fn unity_scanner_force_text_guid_matching_dynamic_roots_and_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("unity_game");
        write_file(
            &root,
            "ProjectSettings/ProjectVersion.txt",
            b"m_EditorVersion: 6000.0\n",
        );
        write_file(
            &root,
            "ProjectSettings/EditorSettings.asset",
            b"%YAML 1.1\n--- !u!159 &1\nEditorSettings:\n  m_SerializationMode: 2\n",
        );

        let guid_scene = "11111111111111111111111111111111";
        let guid_prefab = "22222222222222222222222222222222";
        let guid_mat = "33333333333333333333333333333333";
        let guid_unused = "44444444444444444444444444444444";
        let guid_res = "55555555555555555555555555555555";
        let guid_stream = "66666666666666666666666666666666";

        write_file(&root, "Assets/Sprites/used_in_scene.png", b"a");
        write_file(
            &root,
            "Assets/Sprites/used_in_scene.png.meta",
            format!("fileFormatVersion: 2\nguid: {guid_scene}\n").as_bytes(),
        );
        write_file(&root, "Assets/Sprites/used_in_prefab.png", b"b");
        write_file(
            &root,
            "Assets/Sprites/used_in_prefab.png.meta",
            format!("fileFormatVersion: 2\nguid: {guid_prefab}\n").as_bytes(),
        );
        write_file(&root, "Assets/Textures/used_in_mat.png", b"c");
        write_file(
            &root,
            "Assets/Textures/used_in_mat.png.meta",
            format!("fileFormatVersion: 2\nguid: {guid_mat}\n").as_bytes(),
        );
        write_file(&root, "Assets/Sprites/orphan.png", b"orphan");
        write_file(
            &root,
            "Assets/Sprites/orphan.png.meta",
            format!("fileFormatVersion: 2\nguid: {guid_unused}\n").as_bytes(),
        );
        // Resources / StreamingAssets は dynamic_roots に入り未参照候補には入らない
        write_file(&root, "Assets/UI/Resources/popup.png", b"res");
        write_file(
            &root,
            "Assets/UI/Resources/popup.png.meta",
            format!("fileFormatVersion: 2\nguid: {guid_res}\n").as_bytes(),
        );
        write_file(&root, "Assets/StreamingAssets/intro.mp4", b"stream");
        write_file(
            &root,
            "Assets/StreamingAssets/intro.mp4.meta",
            format!("fileFormatVersion: 2\nguid: {guid_stream}\n").as_bytes(),
        );
        // Library/ キャッシュは無視
        write_file(&root, "Library/ArtifactDB/junk.png", b"junk");

        write_file(
            &root,
            "Assets/Scenes/Main.unity",
            format!("m_Sprite: {{fileID: 21300000, guid: {guid_scene}, type: 3}}\n").as_bytes(),
        );
        write_file(
            &root,
            "Assets/Prefabs/Hero.prefab",
            format!("m_Texture: {{fileID: 2800000, guid: {guid_prefab}, type: 3}}\n").as_bytes(),
        );
        write_file(
            &root,
            "Assets/Materials/Wall.mat",
            format!("m_Texture: {{fileID: 2800000, guid: {guid_mat}, type: 3}}\n").as_bytes(),
        );
        write_file(
            &root,
            "Assets/Scripts/Loader.cs",
            b"using UnityEngine;\n\
              public class Loader {\n\
                  // Resources.Load commented out\n\
                  void Run() {\n\
                      var x = Resources.Load<Sprite>(\"popup\");\n\
                      var y = Addressables.LoadAssetAsync<AudioClip>(\"bgm\");\n\
                      var z = AssetBundle.LoadFromFile(Application.streamingAssetsPath);\n\
                  }\n\
              }\n",
        );

        let root_c = std::fs::canonicalize(&root).unwrap();
        let conn = test_conn();
        let project_id =
            add_project(&conn, root_c.to_str().unwrap(), Engine::Unity, None, 1).unwrap();
        let report = scan_project_unused(&conn, project_id).unwrap();

        assert_eq!(report.status, UnusedScanStatus::Completed);
        assert_eq!(report.serialization_mode, Some(2));
        assert!(report.coverage.complete);
        assert_eq!(report.unreferenced_candidates.len(), 1);
        assert_eq!(
            report.unreferenced_candidates[0].rel_path,
            "Assets/Sprites/orphan.png"
        );
        assert_eq!(report.dynamic_roots.len(), 2);
        let dyn_map: BTreeMap<&str, &str> = report
            .dynamic_roots
            .iter()
            .map(|d| (d.rel_path.as_str(), d.reason.as_str()))
            .collect();
        assert_eq!(
            dyn_map.get("Assets/UI/Resources/popup.png"),
            Some(&"Resources")
        );
        assert_eq!(
            dyn_map.get("Assets/StreamingAssets/intro.mp4"),
            Some(&"StreamingAssets")
        );
        assert_eq!(report.dynamic_load_warnings.len(), 3);
        assert_eq!(report.dynamic_load_warnings[0].kind, "Resources.Load");
        assert_eq!(
            report.dynamic_load_warnings[1].kind,
            "Addressables.LoadAsset"
        );
        assert_eq!(report.dynamic_load_warnings[2].kind, "AssetBundle.LoadFrom");
    }

    #[test]
    fn unity_scanner_aborts_immediately_on_non_text_serialization_mode_and_unsupported_engine() {
        let dir = tempfile::tempdir().unwrap();
        let conn = test_conn();

        for (name, editor_settings, expected_mode) in [
            (
                "unity_mixed",
                Some(&b"%YAML 1.1\nEditorSettings:\n  m_SerializationMode: 0\n"[..]),
                Some(0),
            ),
            (
                "unity_binary",
                Some(&b"%YAML 1.1\nEditorSettings:\n  m_SerializationMode: 1\n"[..]),
                Some(1),
            ),
            (
                "unity_raw_bin",
                Some(&b"\x00\x01UnityFS\x00binary"[..]),
                None,
            ),
            ("unity_missing_settings", None, None),
        ] {
            let root = dir.path().join(name);
            write_file(
                &root,
                "ProjectSettings/ProjectVersion.txt",
                b"m_EditorVersion: 6000.0\n",
            );
            write_file(&root, "Assets/orphan.png", b"must-not-report");
            if let Some(body) = editor_settings {
                write_file(&root, "ProjectSettings/EditorSettings.asset", body);
            }
            let root_c = std::fs::canonicalize(&root).unwrap();
            let pid = add_project(
                &conn,
                root_c.to_str().unwrap(),
                Engine::Unity,
                Some(name),
                1,
            )
            .unwrap();
            let report = scan_project_unused(&conn, pid).unwrap();
            assert_eq!(
                report.status,
                UnusedScanStatus::AbortedBinarySerialization,
                "{name}"
            );
            assert_eq!(report.serialization_mode, expected_mode, "{name}");
            assert!(
                report.unreferenced_candidates.is_empty(),
                "バイナリ Unity プロジェクトで誤候補を返してはいけない: {name}"
            );
            assert!(report.status_reason.is_some());
        }

        // Folder エンジンは UnsupportedEngine
        let plain = dir.path().join("plain_folder");
        write_file(&plain, "a.png", b"a");
        let plain_c = std::fs::canonicalize(&plain).unwrap();
        let pid = add_project(
            &conn,
            plain_c.to_str().unwrap(),
            Engine::Folder,
            Some("Plain"),
            1,
        )
        .unwrap();
        let report = scan_project_unused(&conn, pid).unwrap();
        assert_eq!(report.status, UnusedScanStatus::UnsupportedEngine);
        assert!(report.unreferenced_candidates.is_empty());
    }
}
