//! 独立・有界の未使用素材参照スキャナー（M31a。ADR-284）。
//!
//! - 高速プロジェクト走査（`project/walk.rs`・`NFR-18`）とは完全に分離し、明示要求時のみ実行する。
//! - プロジェクトのフォルダ配下に対して厳密に読み取り専用（一切の書き込み・改名・削除を行わない）。
//! - 1 ファイル上限 [`MAX_SCAN_FILE_BYTES`]・最大読込件数 [`MAX_SCAN_FILES`]・総読込上限 [`MAX_SCAN_TOTAL_BYTES`]、
//!   シンボリックリンク非追従（`symlink_metadata` ＋ `O_NOFOLLOW | O_NONBLOCK`）、ルート直下限定エンジン別除外
//!   （`walk::excluded_at_root` 準拠）、および中断フラグ（`AtomicBool` / コールバック）を守る。
//! - Unity は `ProjectSettings/EditorSettings.asset` の `m_SerializationMode == 2`（Force Text）を最初に検証し、
//!   それ以外（Mixed / Force Binary / 欠落 / 重複矛盾 / パース不能 / バイナリ）は即座に `AbortedBinarySerialization`
//!   で中断して誤検出を出さない。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::Connection;

use super::sync_status::{OpenRegular, open_regular_nofollow, probe_project_root};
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

/// Godot 4 で参照抽出対象とする拡張子（小文字）。
const GODOT_TEXT_EXTS: &[&str] = &[
    "tscn",
    "tres",
    "import",
    "uid",
    "gd",
    "cs",
    "gdshader",
    "gdshaderinc",
    "gdextension",
    "cfg",
    "json",
];

/// Godot 4 でバイナリのため静的解析できない参照ファイル拡張子（`unscanned_references` へ計上）。
const GODOT_BINARY_REF_EXTS: &[&str] = &["scn", "res"];

/// Unity（Force Text）で GUID・パス参照抽出対象とするテキスト拡張子（小文字）。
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
    "shadersubgraph",
    "vfx",
    "uxml",
    "uss",
    "preset",
    "scenetemplate",
    "shader",
    "cginc",
    "hlsl",
    "physicmaterial",
    "physicsmaterial2d",
    "signal",
    "flare",
    "cubemap",
    "brush",
];

/// スキャンの網羅率・打ち切り情報。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanCoverage {
    pub scanned_files: u64,
    pub unreadable_files: u64,
    pub skipped_large_files: u64,
    /// バイナリ `.scn`/`.res`・NUL 含む Unity `.asset`・シンボリックリンク参照・欠損 `.meta` 等、
    /// 静的解析しきれなかった参照要素の件数。
    pub unscanned_references: u64,
    pub truncated: bool,
    pub complete: bool,
}

impl ScanCoverage {
    fn finalize(&mut self) {
        self.complete = self.unreadable_files == 0
            && self.skipped_large_files == 0
            && self.unscanned_references == 0
            && !self.truncated;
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

/// `.meta` 欠落・破損等により参照判定できない素材 1 件（`unreferenced_candidates` へ誤分類しない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedAsset {
    pub rel_path: String,
    pub item_id: Option<i64>,
    pub item_title: Option<String>,
    pub size_bytes: u64,
    pub reason: String,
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
    pub unresolved_assets: Vec<UnresolvedAsset>,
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
    run_scan(input, limits, &|| cancel.load(Ordering::Relaxed))
}

/// `Db` プール経由で未使用素材をスキャンする（ファイル走査中に DB ロックを持たない）。
pub fn scan_project_unused_db(
    db: &Db,
    project_id: i64,
    cancel: &AtomicBool,
) -> Result<ProjectUnusedReport> {
    scan_project_unused_db_cancellable(db, project_id, &|| cancel.load(Ordering::Relaxed))
}

/// 中断コールバック対応の `Db` プール経由未使用素材スキャン（セッション終了＋要求単位中断の合成用）。
pub fn scan_project_unused_db_cancellable(
    db: &Db,
    project_id: i64,
    is_canceled: &dyn Fn() -> bool,
) -> Result<ProjectUnusedReport> {
    if is_canceled() {
        return Err(CoreError::Canceled);
    }
    let input = db.read(move |conn| load_scan_input(conn, project_id))?;
    run_scan(input, ScanLimits::default(), is_canceled)
}

fn should_skip_dir(engine: Engine, prefix: &str, name: &str) -> bool {
    // 隠しディレクトリ（.git・.godot・.kura 等）、macOS パッケージ、node_modules は全階層で除外
    if name.starts_with('.') || is_package_name(name) || name.eq_ignore_ascii_case("node_modules") {
        return true;
    }
    // エンジン固有キャッシュ／ビルド出力は walk::excluded_at_root と揃えてルート直下限定で除外する
    // （Assets/Build/・Assets/Library/・scenes/build/ 等を誤除外しない）
    prefix.is_empty()
        && walk::excluded_at_root(engine)
            .iter()
            .any(|excluded| excluded.eq_ignore_ascii_case(name))
}

fn ext_lower(name: &str) -> Option<String> {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())
}

/// ASCII 拡張子サフィックスを大小混在（`.Meta` 等）でもバイト長ベースで安全に除去する。
fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if s.len() >= suffix.len()
        && s.is_char_boundary(s.len() - suffix.len())
        && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
    {
        Some(&s[..s.len() - suffix.len()])
    } else {
        None
    }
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

fn is_godot_binary_ref_file(name: &str) -> bool {
    ext_lower(name).is_some_and(|e| GODOT_BINARY_REF_EXTS.contains(&e.as_str()))
}

fn is_unity_yaml_file(name: &str) -> bool {
    ext_lower(name).is_some_and(|e| UNITY_YAML_EXTS.contains(&e.as_str()))
}

fn is_unity_ref_file(name: &str) -> bool {
    let ext = ext_lower(name).unwrap_or_default();
    ext == "meta" || ext == "cs" || UNITY_YAML_EXTS.contains(&ext.as_str())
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
        if self.coverage.truncated
            || self.coverage.scanned_files as usize >= self.limits.max_files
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
            OpenRegular::Missing => None,
            OpenRegular::SymlinkOrNonRegular => {
                self.coverage.unscanned_references += 1;
                None
            }
            OpenRegular::Unreadable(_) => {
                self.coverage.unreadable_files += 1;
                None
            }
        }
    }
}

fn check_canceled(is_canceled: &dyn Fn() -> bool) -> Result<()> {
    if is_canceled() {
        return Err(CoreError::Canceled);
    }
    Ok(())
}

fn run_scan(
    input: UnusedScanInput,
    limits: ScanLimits,
    is_canceled: &dyn Fn() -> bool,
) -> Result<ProjectUnusedReport> {
    check_canceled(is_canceled)?;
    let root = Path::new(&input.project_root);
    if !probe_project_root(root)? {
        return Ok(ProjectUnusedReport {
            project_id: input.project_id,
            project_root: input.project_root,
            engine: input.db_engine,
            status: UnusedScanStatus::RootMissing,
            serialization_mode: None,
            status_reason: Some("プロジェクトのフォルダが見つかりません".into()),
            unreferenced_candidates: Vec::new(),
            unresolved_assets: Vec::new(),
            dynamic_roots: Vec::new(),
            dynamic_load_warnings: Vec::new(),
            dynamic_load_warnings_truncated: false,
            coverage: ScanCoverage::default(),
        });
    }

    let engine = match walk::detect(root) {
        Engine::Folder => input.db_engine,
        detected => detected,
    };

    match engine {
        Engine::Godot => scan_godot(&input, root, limits, is_canceled),
        Engine::Unity => scan_unity(&input, root, limits, is_canceled),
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
            unresolved_assets: Vec::new(),
            dynamic_roots: Vec::new(),
            dynamic_load_warnings: Vec::new(),
            dynamic_load_warnings_truncated: false,
            coverage: ScanCoverage::default(),
        }),
    }
}

/// 指定サブディレクトリ配下を安全に走査（シンボリックリンク非追従・ルート直下限定エンジン別除外）。
fn walk_tree<F, S>(
    engine: Engine,
    start_dir: &Path,
    start_prefix: &str,
    is_canceled: &dyn Fn() -> bool,
    coverage: &mut ScanCoverage,
    mut is_ref_name: S,
    mut on_file: F,
) -> Result<()>
where
    S: FnMut(&str) -> bool,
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
            check_canceled(is_canceled)?;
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
            // 非 UTF-8 ファイル名は未走査（不完全網羅）として必ず計上する
            coverage.unreadable_files += 1;
            continue;
        };
        let Ok(ft) = entry.file_type() else {
            coverage.unreadable_files += 1;
            continue;
        };
        if ft.is_symlink() {
            // 非隠しシンボリックリンクが参照ファイル・ディレクトリ（ドット入りフォルダ名含む）・リンク切れなら網羅率を不完全にする
            if !name.starts_with('.') {
                let target_is_dir_or_unknown = std::fs::metadata(entry.path())
                    .map(|m| m.is_dir())
                    .unwrap_or(true);
                if is_ref_name(&name) || target_is_dir_or_unknown {
                    coverage.unscanned_references += 1;
                }
            }
            continue;
        }
        if ft.is_dir() {
            if should_skip_dir(engine, &prefix, &name) {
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
        let size = match entry.metadata() {
            Ok(m) => m.len(),
            Err(_) => {
                coverage.unreadable_files += 1;
                continue;
            }
        };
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

/// コメント除去モード（行番号を保つため改行 `\n` は常に残す）。
#[derive(Clone, Copy)]
enum CommentStyle {
    /// `# ...` 行コメント（GDScript / cfg / project.godot / gdextension）。
    Hash,
    /// `// ...` 行コメント ＋ `/* ... */` ブロックコメント（C# / gdshader / gdshaderinc）。
    CStyle,
}

/// 文字列リテラルの種別（C# 逐語文字列・GDScript raw 文字列・複数行トリプルクォート対応）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum StringKind {
    /// 通常の単一行文字列（`"` / `'`、`\` エスケープあり）。
    Normal(u8),
    /// GDScript raw 単一行文字列（`r"..."` / `r'...'`、`\` はリテラル）。
    Raw(u8),
    /// C# 逐語文字列（`@"..."` / `$@"..."` / `@$"..."`、`\` はリテラル、`""` でエスケープ、複数行可）。
    VerbatimCSharp,
    /// 複数行トリプルクォート文字列（`"""..."""` / `'''...'''`、`raw` 時は `\` エスケープなし）。
    Triple { quote: u8, raw: bool },
}

/// `bytes[i]` が `"` または `'` のとき、直前のプレフィックスと後続バイトから文字列リテラル種別と開始長を判定する。
fn detect_string_open(bytes: &[u8], i: usize) -> Option<(StringKind, usize)> {
    let ch = bytes[i];
    if ch != b'"' && ch != b'\'' {
        return None;
    }
    if ch == b'"' {
        let is_verbatim = (i >= 1 && bytes[i - 1] == b'@')
            || (i >= 2 && bytes[i - 2] == b'@' && bytes[i - 1] == b'$');
        if is_verbatim {
            return Some((StringKind::VerbatimCSharp, 1));
        }
    }
    let is_gd_raw = i >= 1 && bytes[i - 1] == b'r' && (i == 1 || !is_ident_byte(bytes[i - 2]));
    if i + 2 < bytes.len() && bytes[i + 1] == ch && bytes[i + 2] == ch {
        return Some((
            StringKind::Triple {
                quote: ch,
                raw: is_gd_raw,
            },
            3,
        ));
    }
    if is_gd_raw {
        Some((StringKind::Raw(ch), 1))
    } else {
        Some((StringKind::Normal(ch), 1))
    }
}

/// 文字列リテラル内の現在位置 `i` から 1 ステップ進め、次の `(状態, 次の文字境界)` を返す。
fn step_in_string(text: &str, i: usize, kind: StringKind) -> (Option<StringKind>, usize) {
    let bytes = text.as_bytes();
    let ch = bytes[i];
    match kind {
        StringKind::Normal(q) => {
            if ch == b'\\' && i + 1 < bytes.len() {
                (Some(kind), next_char_boundary(text, i + 1))
            } else if ch == q || ch == b'\n' {
                (None, i + 1)
            } else {
                (Some(kind), next_char_boundary(text, i))
            }
        }
        StringKind::Raw(q) => {
            if ch == q || ch == b'\n' {
                (None, i + 1)
            } else {
                (Some(kind), next_char_boundary(text, i))
            }
        }
        StringKind::VerbatimCSharp => {
            if ch == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    (Some(kind), i + 2)
                } else {
                    (None, i + 1)
                }
            } else {
                (Some(kind), next_char_boundary(text, i))
            }
        }
        StringKind::Triple { quote, raw } => {
            if !raw && ch == b'\\' && i + 1 < bytes.len() {
                (Some(kind), next_char_boundary(text, i + 1))
            } else if i + 2 < bytes.len()
                && ch == quote
                && bytes[i + 1] == quote
                && bytes[i + 2] == quote
            {
                (None, i + 3)
            } else {
                (Some(kind), next_char_boundary(text, i))
            }
        }
    }
}

/// 1 行ぶん走査した後の複数行文字列リテラル状態を返す（単一行文字列は行末で閉じる）。
fn advance_string_state_for_line(
    line: &str,
    mut in_string: Option<StringKind>,
) -> Option<StringKind> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(kind) = in_string {
            let (next_state, next_i) = step_in_string(line, i, kind);
            in_string = next_state;
            i = next_i;
            continue;
        }
        if let Some((kind, open_len)) = detect_string_open(bytes, i) {
            in_string = Some(kind);
            i += open_len;
            continue;
        }
        i = next_char_boundary(line, i);
    }
    match in_string {
        Some(StringKind::Normal(_) | StringKind::Raw(_)) => None,
        other => other,
    }
}

/// 文字列リテラル（C# `@"..."`・GDScript `r"..."`・`"""..."""` 含む）を保護したままコメントのみ除去する（`\n` を保持し行番号を崩さない）。
fn strip_comments(text: &str, style: CommentStyle) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_string: Option<StringKind> = None;

    while i < bytes.len() {
        if let Some(kind) = in_string {
            let (next_state, next_i) = step_in_string(text, i, kind);
            out.push_str(&text[i..next_i]);
            in_string = next_state;
            i = next_i;
            continue;
        }

        if let Some((kind, open_len)) = detect_string_open(bytes, i) {
            in_string = Some(kind);
            out.push_str(&text[i..i + open_len]);
            i += open_len;
            continue;
        }

        let ch = bytes[i];
        match style {
            CommentStyle::Hash if ch == b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            CommentStyle::CStyle if ch == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            CommentStyle::CStyle if ch == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                        i += 2;
                        break;
                    }
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    } else {
                        out.push(' ');
                    }
                    i = next_char_boundary(text, i);
                }
                continue;
            }
            _ => {}
        }

        let end = next_char_boundary(text, i);
        out.push_str(&text[i..end]);
        i = end;
    }
    out
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut next = idx + 1;
    while next < s.len() && !s.is_char_boundary(next) {
        next += 1;
    }
    next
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

/// 引用符状態（`@"..."`・`r"..."`・`"""..."""` 含む）を追跡しながら `res://...` を抽出する（`"*res://my scripts/auto.gd"` 等も途切れない）。
fn extract_res_paths(text: &str, mut f: impl FnMut(String)) {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut in_string: Option<StringKind> = None;

    while i < bytes.len() {
        if let Some(kind) = in_string {
            if bytes[i..].starts_with(b"res://") {
                let start = i + "res://".len();
                let mut end = start;
                while end < bytes.len() && bytes[end] != b'\n' && bytes[end] != b'\r' {
                    let b = bytes[end];
                    match kind {
                        StringKind::Normal(q) => {
                            if b == q || (b == b'\\' && end + 1 < bytes.len()) {
                                break;
                            }
                        }
                        StringKind::Raw(q) => {
                            if b == q {
                                break;
                            }
                        }
                        StringKind::VerbatimCSharp => {
                            if b == b'"' {
                                break;
                            }
                        }
                        StringKind::Triple { quote, raw } => {
                            if (!raw && b == b'\\' && end + 1 < bytes.len())
                                || b == b'"'
                                || b == b'\''
                                || (end + 2 < bytes.len()
                                    && b == quote
                                    && bytes[end + 1] == quote
                                    && bytes[end + 2] == quote)
                            {
                                break;
                            }
                        }
                    }
                    end += 1;
                }
                if end > start
                    && let Some(norm) = normalize_posix_rel(&text[start..end])
                {
                    f(norm);
                }
                i = end.max(start);
                continue;
            }
            let (next_state, next_i) = step_in_string(text, i, kind);
            in_string = next_state;
            i = next_i;
            continue;
        }

        if let Some((kind, open_len)) = detect_string_open(bytes, i) {
            in_string = Some(kind);
            i += open_len;
            continue;
        }

        if bytes[i..].starts_with(b"res://") {
            let start = i + "res://".len();
            let mut end = start;
            while end < bytes.len() {
                let b = bytes[end];
                if b.is_ascii_whitespace()
                    || matches!(
                        b,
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
            continue;
        }
        i = next_char_boundary(text, i);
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
    let fallback_target = strip_suffix_ci(rel_path, ".import").and_then(normalize_posix_rel);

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

    // `[params]` 内の外部参照（自己参照・自己 UID を除く）だけを参照として取得する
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

fn extract_first_call_arg(after_open_paren: &str) -> &str {
    let bytes = after_open_paren.as_bytes();
    let mut depth = 0i32;
    let mut in_string: Option<StringKind> = None;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(kind) = in_string {
            let (next_state, next_i) = step_in_string(after_open_paren, i, kind);
            in_string = next_state;
            i = next_i;
            continue;
        }
        if let Some((kind, open_len)) = detect_string_open(bytes, i) {
            in_string = Some(kind);
            i += open_len;
            continue;
        }
        match bytes[i] {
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
        i = next_char_boundary(after_open_paren, i);
    }
    after_open_paren
}

/// 単一の純粋な文字列リテラルか（結合・format・補間文字列 `$`・変数は `false`）。
fn is_pure_static_string_literal(arg: &str) -> bool {
    let s = arg.trim();
    if s.len() < 2 {
        return false;
    }
    let bytes = s.as_bytes();
    // 補間文字列（$"...", $@"...", @$"..."）は静的リテラルではない
    if bytes[0] == b'$' || (bytes.len() >= 2 && bytes[0] == b'@' && bytes[1] == b'$') {
        return false;
    }
    // 開始クォート位置（`"..."`, `'...'`, `r"..."`, `@"..."`, `"""..."""` 等）
    let quote_idx = if (bytes[0] == b'@' && bytes.get(1) == Some(&b'"'))
        || (bytes[0] == b'r' && matches!(bytes.get(1), Some(b'"' | b'\'')))
    {
        1
    } else if bytes[0] == b'"' || bytes[0] == b'\'' {
        0
    } else {
        return false;
    };
    let Some((kind, open_len)) = detect_string_open(bytes, quote_idx) else {
        return false;
    };
    let mut i = quote_idx + open_len;
    let mut state = Some(kind);
    while i < bytes.len() {
        let Some(cur) = state else {
            // リテラルが終端前に閉じた（`"a" + "b"` 等の結合式）
            return false;
        };
        let (next_state, next_i) = step_in_string(s, i, cur);
        state = next_state;
        i = next_i;
    }
    state.is_none()
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `line` 内の文字列リテラル外の位置で `stem` の全呼び出し（任意の C# ジェネリック `<...>` を許容）の
/// 開始 `(` の直後の位置をすべて列挙する。
fn for_each_call_after_open_paren(
    line: &str,
    stem: &str,
    require_standalone: bool,
    allow_generic: bool,
    mut in_string: Option<StringKind>,
    mut on_match: impl FnMut(usize) -> bool,
) {
    let bytes = line.as_bytes();
    let sbytes = stem.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if let Some(kind) = in_string {
            let (next_state, next_i) = step_in_string(line, i, kind);
            in_string = next_state;
            i = next_i;
            continue;
        }
        if let Some((kind, open_len)) = detect_string_open(bytes, i) {
            in_string = Some(kind);
            i += open_len;
            continue;
        }
        if bytes[i..].starts_with(sbytes) {
            let before_ok = match i.checked_sub(1).map(|p| bytes[p]) {
                None => true,
                Some(prev) if is_ident_byte(prev) => false,
                Some(b'.') if require_standalone => false,
                Some(_) => true,
            };
            let not_func_def = !require_standalone || !line[..i].trim_end().ends_with("func");
            if before_ok && not_func_def {
                let mut j = i + sbytes.len();
                while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                    j += 1;
                }
                if allow_generic && j < bytes.len() && bytes[j] == b'<' {
                    let mut depth = 0i32;
                    while j < bytes.len() {
                        match bytes[j] {
                            b'<' => depth += 1,
                            b'>' => {
                                depth -= 1;
                                if depth == 0 {
                                    j += 1;
                                    break;
                                }
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                        j += 1;
                    }
                }
                if j < bytes.len() && bytes[j] == b'(' {
                    if !on_match(j + 1) {
                        return;
                    }
                    i = j + 1;
                    continue;
                }
            }
        }
        i = next_char_boundary(line, i);
    }
}

fn scan_godot_script_dynamic_loads(
    rel_path: &str,
    stripped_text: &str,
    raw_text: &str,
    warnings: &mut Vec<DynamicLoadWarning>,
    truncated: &mut bool,
    max_warnings: usize,
) {
    // (stem, require_standalone, allow_generic, always_warn)
    let patterns: &[(&str, bool, bool, bool)] = &[
        ("ResourceLoader.load_threaded_request", false, false, false),
        ("ResourceLoader.LoadThreadedRequest", false, false, false),
        ("ResourceLoader.load", false, false, false),
        ("ResourceLoader.Load", false, true, false),
        ("GD.Load", false, true, false),
        ("DirAccess.open", false, false, true),
        ("DirAccess.Open", false, false, true),
        ("FileAccess.open", false, false, false),
        ("FileAccess.Open", false, false, false),
        ("preload", true, false, false),
        ("load", true, false, false),
    ];

    let mut line_string_state: Option<StringKind> = None;
    for (idx, (code_line, raw_line)) in stripped_text.lines().zip(raw_text.lines()).enumerate() {
        let start_state = line_string_state;
        line_string_state = advance_string_state_for_line(code_line, start_state);
        if code_line.trim().is_empty() {
            continue;
        }
        'pat: for &(stem, require_standalone, allow_generic, always_warn) in patterns {
            let mut warned = false;
            for_each_call_after_open_paren(
                code_line,
                stem,
                require_standalone,
                allow_generic,
                start_state,
                |arg_start| {
                    let first_arg = extract_first_call_arg(&code_line[arg_start..]);
                    if always_warn || !is_pure_static_string_literal(first_arg) {
                        push_warning(
                            warnings,
                            truncated,
                            max_warnings,
                            rel_path,
                            idx + 1,
                            stem,
                            raw_line,
                        );
                        warned = true;
                        return false;
                    }
                    true
                },
            );
            if warned {
                break 'pat;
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
    is_canceled: &dyn Fn() -> bool,
) -> Result<ProjectUnusedReport> {
    let mut budget = ReadBudget::new(limits);
    let mut media_assets: BTreeMap<String, u64> = BTreeMap::new();
    let mut text_files: Vec<String> = Vec::new();
    let mut binary_ref_count = 0u64;

    walk_tree(
        Engine::Godot,
        root,
        "",
        is_canceled,
        &mut budget.coverage,
        |name| is_godot_text_file(name) || is_godot_binary_ref_file(name),
        |rel, name, size| {
            if is_godot_text_file(name) {
                text_files.push(rel);
            } else if is_godot_binary_ref_file(name) {
                binary_ref_count += 1;
            } else if is_media_asset_name(name) {
                media_assets.insert(rel, size);
            }
        },
    )?;
    budget.coverage.unscanned_references += binary_ref_count;
    text_files.sort();

    let mut uid_to_path: HashMap<String, String> = HashMap::new();
    let mut referenced_paths: HashSet<String> = HashSet::new();
    let mut referenced_uids: HashSet<String> = HashSet::new();
    let mut warnings: Vec<DynamicLoadWarning> = Vec::new();
    let mut warnings_truncated = false;

    for (idx, rel_path) in text_files.iter().enumerate() {
        if idx.is_multiple_of(64) {
            check_canceled(is_canceled)?;
        }
        let Some(bytes) = budget.read_bounded(root, rel_path) else {
            if budget.coverage.truncated {
                break;
            }
            continue;
        };
        if bytes.contains(&0) {
            budget.coverage.unscanned_references += 1;
            continue;
        }
        let raw_text = String::from_utf8_lossy(&bytes);
        let ext = ext_lower(rel_path).unwrap_or_default();

        if ext == "uid" {
            if let Some(target) = strip_suffix_ci(rel_path, ".uid").and_then(normalize_posix_rel) {
                extract_uids(&raw_text, |uid| {
                    uid_to_path.insert(uid, target.clone());
                });
            }
            continue;
        }

        if ext == "import" {
            parse_godot_import(
                rel_path,
                &raw_text,
                &mut uid_to_path,
                &mut referenced_paths,
                &mut referenced_uids,
            );
            continue;
        }

        let cleaned: std::borrow::Cow<'_, str> = if rel_path.eq_ignore_ascii_case("project.godot")
            || matches!(ext.as_str(), "gd" | "cfg" | "gdextension")
        {
            std::borrow::Cow::Owned(strip_comments(&raw_text, CommentStyle::Hash))
        } else if matches!(ext.as_str(), "cs" | "gdshader" | "gdshaderinc") {
            std::borrow::Cow::Owned(strip_comments(&raw_text, CommentStyle::CStyle))
        } else {
            std::borrow::Cow::Borrowed(raw_text.as_ref())
        };

        extract_res_paths(&cleaned, |p| {
            referenced_paths.insert(p);
        });
        extract_uids(&cleaned, |u| {
            referenced_uids.insert(u);
        });
        if matches!(
            ext.as_str(),
            "tscn" | "tres" | "gd" | "cs" | "gdshader" | "gdshaderinc"
        ) {
            extract_relative_refs(rel_path, &cleaned, |p| {
                referenced_paths.insert(p);
            });
        }
        if ext == "gd" || ext == "cs" {
            scan_godot_script_dynamic_loads(
                rel_path,
                &cleaned,
                &raw_text,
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
        // 上限で打ち切った場合は参照ファイルを読み切れていないため未参照候補を出さない（誤分類防止）
        if !budget.coverage.truncated && !referenced_paths.contains(&rel_path) {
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
        unresolved_assets: Vec::new(),
        dynamic_roots,
        dynamic_load_warnings: warnings,
        dynamic_load_warnings_truncated: warnings_truncated,
        coverage: budget.coverage,
    })
}

// ===== Unity スキャナー =====

/// `ProjectSettings/EditorSettings.asset` から `m_SerializationMode` を読み取る（fail-closed）。
/// バイナリ（NUL 含む／非 UTF-8）・パース不能値・矛盾する重複定義・キー欠落はいずれも `None`。
fn parse_unity_serialization_mode(bytes: &[u8]) -> Option<i32> {
    if bytes.contains(&0) {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let mut found: Option<i32> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("m_SerializationMode:") {
            let val = rest.split('#').next().unwrap_or("").trim();
            let parsed = val.parse::<i32>().ok()?;
            if let Some(prev) = found
                && prev != parsed
            {
                return None;
            }
            found = Some(parsed);
        }
    }
    found
}

fn unity_binary_abort_reason(mode: Option<i32>) -> String {
    match mode {
        Some(0) => "Unity のシリアライズ形式が Mixed（m_SerializationMode: 0）のためスキャンを中止しました。Force Text（2）へ変更すると未使用素材を検出できます。".into(),
        Some(1) => "Unity のシリアライズ形式が Force Binary（m_SerializationMode: 1）のためスキャンを中止しました。Force Text（2）へ変更すると未使用素材を検出できます。".into(),
        Some(other) => format!(
            "Unity のシリアライズ形式（m_SerializationMode: {other}）が Force Text（2）ではないためスキャンを中止しました。"
        ),
        None => "ProjectSettings/EditorSettings.asset をテキスト YAML として読み取れないか m_SerializationMode が確認できないため、誤検出防止のためスキャンを中止しました。".into(),
    }
}

/// テキスト YAML / JSON / UXML / USS 内の GUID 参照をすべて小文字 32 桁で抽出する（O(N)・非バックトラック）。
/// `guid: <hex>`・`m_GUID: <hex>`・`m_AssetGUID: <hex>`・`"guid":"<hex>"`・`\"guid\":\"<hex>\"`・`guid=<hex>` を網羅。
fn extract_unity_guids(text: &str, mut f: impl FnMut(String)) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i + 4 < len {
        // case-insensitive "guid"
        if (bytes[i] == b'g' || bytes[i] == b'G')
            && (bytes[i + 1] == b'u' || bytes[i + 1] == b'U')
            && (bytes[i + 2] == b'i' || bytes[i + 2] == b'I')
            && (bytes[i + 3] == b'd' || bytes[i + 3] == b'D')
        {
            let after_key = i + 4;
            // `guide` のような別単語の途中は除外（直後は識別子文字であってはならない）
            if after_key < len && is_ident_byte(bytes[after_key]) {
                i += 1;
                continue;
            }
            let mut j = after_key;
            // 任意のエスケープ・引用符・空白を読み飛ばして区切り（`:` または `=`）を探す
            while j < len && matches!(bytes[j], b'\\' | b'"' | b'\'' | b' ' | b'\t') {
                j += 1;
            }
            if j < len && (bytes[j] == b':' || bytes[j] == b'=') {
                j += 1;
                while j < len && matches!(bytes[j], b'\\' | b'"' | b'\'' | b' ' | b'\t') {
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
        }
        i += 1;
    }
}

/// UI Toolkit（`.uxml` / `.uss`）等の `project://database/Assets/...` パス参照を抽出する。
fn extract_unity_project_database_paths(text: &str, mut f: impl FnMut(String)) {
    let needle = "project://database/";
    let bytes = text.as_bytes();
    let mut i = 0;
    while let Some(pos) = text[i..].find(needle) {
        let start = i + pos + needle.len();
        let mut end = start;
        while end < bytes.len()
            && !matches!(
                bytes[end],
                b'?' | b'#' | b'&' | b'"' | b'\'' | b')' | b'>' | b'<' | b'\n' | b'\r'
            )
        {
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
    let dirs = &rest[..rest.len() - 1];
    if dirs[0].eq_ignore_ascii_case("StreamingAssets") {
        return Some("StreamingAssets");
    }
    if dirs.iter().any(|d| d.eq_ignore_ascii_case("Resources")) {
        return Some("Resources");
    }
    None
}

/// `code_line` の文字列リテラル外（C# `@"..."` / `$@"..."` / `@$"..."` / 複数行文字列対応）で `needle` が出現するか検査する。
fn contains_outside_quotes(
    code_line: &str,
    needle: &str,
    mut in_string: Option<StringKind>,
) -> bool {
    let bytes = code_line.as_bytes();
    let nbytes = needle.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(kind) = in_string {
            let (next_state, next_i) = step_in_string(code_line, i, kind);
            in_string = next_state;
            i = next_i;
            continue;
        }
        if let Some((kind, open_len)) = detect_string_open(bytes, i) {
            in_string = Some(kind);
            i += open_len;
            continue;
        }
        if bytes[i..].starts_with(nbytes) {
            return true;
        }
        i = next_char_boundary(code_line, i);
    }
    false
}

fn scan_unity_cs_dynamic_loads(
    rel_path: &str,
    stripped_text: &str,
    raw_text: &str,
    warnings: &mut Vec<DynamicLoadWarning>,
    truncated: &mut bool,
    max_warnings: usize,
) {
    let patterns: &[(&str, &str)] = &[
        ("Resources.Load", "Resources.Load"),
        ("Addressables.LoadAsset", "Addressables.LoadAsset"),
        (
            "Addressables.InstantiateAsync",
            "Addressables.InstantiateAsync",
        ),
        ("Addressables.LoadSceneAsync", "Addressables.LoadSceneAsync"),
        ("AssetBundle.LoadFrom", "AssetBundle.LoadFrom"),
        (
            "AssetDatabase.LoadAssetAtPath",
            "AssetDatabase.LoadAssetAtPath",
        ),
        ("streamingAssetsPath", "StreamingAssets"),
        ("StreamingAssets", "StreamingAssets"),
    ];
    let mut line_string_state: Option<StringKind> = None;
    for (idx, (code_line, raw_line)) in stripped_text.lines().zip(raw_text.lines()).enumerate() {
        let start_state = line_string_state;
        line_string_state = advance_string_state_for_line(code_line, start_state);
        if code_line.trim().is_empty() {
            continue;
        }
        for &(needle, kind) in patterns {
            if contains_outside_quotes(code_line, needle, start_state) {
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
    is_canceled: &dyn Fn() -> bool,
) -> Result<ProjectUnusedReport> {
    check_canceled(is_canceled)?;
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
            unresolved_assets: Vec::new(),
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
    match std::fs::symlink_metadata(&assets_dir) {
        Ok(m) if m.file_type().is_symlink() => {
            budget.coverage.unscanned_references += 1;
        }
        Ok(m) if m.is_dir() => {
            walk_tree(
                Engine::Unity,
                &assets_dir,
                "Assets",
                is_canceled,
                &mut budget.coverage,
                is_unity_ref_file,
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
        _ => {}
    }

    let settings_dir = root.join("ProjectSettings");
    match std::fs::symlink_metadata(&settings_dir) {
        Ok(m) if m.file_type().is_symlink() => {
            budget.coverage.unscanned_references += 1;
        }
        Ok(m) if m.is_dir() => {
            walk_tree(
                Engine::Unity,
                &settings_dir,
                "ProjectSettings",
                is_canceled,
                &mut budget.coverage,
                is_unity_ref_file,
                |rel, name, _| {
                    if rel != "ProjectSettings/EditorSettings.asset" && is_unity_yaml_file(name) {
                        yaml_files.push(rel);
                    }
                },
            )?;
        }
        _ => {}
    }

    meta_files.sort();
    yaml_files.sort();
    cs_files.sort();

    let mut asset_to_guid: HashMap<String, String> = HashMap::new();
    let mut broken_meta_targets: HashSet<String> = HashSet::new();
    let mut referenced_guids: HashSet<String> = HashSet::new();
    let mut referenced_asset_paths: HashSet<String> = HashSet::new();

    // 1. *.meta を読んで GUID -> アセット対応表を構築（自身の GUID は参照として数えない）
    for (idx, meta_rel) in meta_files.iter().enumerate() {
        if idx.is_multiple_of(64) {
            check_canceled(is_canceled)?;
        }
        let target_rel = strip_suffix_ci(meta_rel, ".meta").unwrap_or(meta_rel);
        let Some(bytes) = budget.read_bounded(root, meta_rel) else {
            broken_meta_targets.insert(target_rel.to_string());
            if budget.coverage.truncated {
                break;
            }
            continue;
        };
        if bytes.contains(&0) {
            budget.coverage.unscanned_references += 1;
            broken_meta_targets.insert(target_rel.to_string());
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let own_guid = parse_meta_own_guid(&text);
        if let Some(ref guid) = own_guid {
            asset_to_guid.insert(target_rel.to_string(), guid.clone());
        } else {
            broken_meta_targets.insert(target_rel.to_string());
        }
        extract_unity_guids(&text, |guid| {
            if own_guid.as_deref() != Some(guid.as_str()) {
                referenced_guids.insert(guid);
            }
        });
    }

    // 2. EditorSettings.asset 自体の参照 GUID + 全 YAML / UXML / USS / ShaderGraph の参照を抽出
    if let Some(bytes) = editor_settings.as_deref() {
        let text = String::from_utf8_lossy(bytes);
        extract_unity_guids(&text, |g| {
            referenced_guids.insert(g);
        });
    }
    for (idx, yaml_rel) in yaml_files.iter().enumerate() {
        if idx.is_multiple_of(64) {
            check_canceled(is_canceled)?;
        }
        let Some(bytes) = budget.read_bounded(root, yaml_rel) else {
            if budget.coverage.truncated {
                break;
            }
            continue;
        };
        // Force Text プロジェクトでも LightingData.asset 等の一部アセットはバイナリになり得る → 未解析参照に計上
        if bytes.contains(&0) {
            budget.coverage.unscanned_references += 1;
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let self_guid = asset_to_guid.get(yaml_rel).map(String::as_str);
        extract_unity_guids(&text, |guid| {
            if self_guid != Some(guid.as_str()) {
                referenced_guids.insert(guid);
            }
        });
        extract_unity_project_database_paths(&text, |path| {
            referenced_asset_paths.insert(path);
        });
    }

    // 3. C# スクリプトの動的ロード警告を走査（コメント・文字列リテラルを除外）
    let mut warnings = Vec::new();
    let mut warnings_truncated = false;
    for (idx, cs_rel) in cs_files.iter().enumerate() {
        if idx.is_multiple_of(64) {
            check_canceled(is_canceled)?;
        }
        let Some(bytes) = budget.read_bounded(root, cs_rel) else {
            if budget.coverage.truncated {
                break;
            }
            continue;
        };
        if bytes.contains(&0) {
            budget.coverage.unscanned_references += 1;
            continue;
        }
        let raw_text = String::from_utf8_lossy(&bytes);
        let stripped = strip_comments(&raw_text, CommentStyle::CStyle);
        scan_unity_cs_dynamic_loads(
            cs_rel,
            &stripped,
            &raw_text,
            &mut warnings,
            &mut warnings_truncated,
            limits.max_warnings,
        );
    }

    // 4. 素材を dynamic_roots / unresolved_assets / referenced / unreferenced_candidates へ分類
    let mut unreferenced_candidates = Vec::new();
    let mut unresolved_assets = Vec::new();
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
        if referenced_asset_paths.contains(&rel_path) {
            continue;
        }
        match asset_to_guid.get(&rel_path) {
            Some(guid) => {
                if !budget.coverage.truncated && !referenced_guids.contains(guid) {
                    unreferenced_candidates.push(UnusedCandidate {
                        rel_path,
                        item_id,
                        item_title,
                        size_bytes,
                    });
                }
            }
            None => {
                // 走査打ち切りで `.meta` を読み終えていない場合は未解決バケットへ誤投入しない
                if !budget.coverage.truncated {
                    // `.meta` が欠落・破損・読込不可の素材は未参照候補へ混ぜず判定不能バケットへ分離する
                    let reason = if broken_meta_targets.contains(&rel_path) {
                        "invalid_meta"
                    } else {
                        "missing_meta"
                    };
                    budget.coverage.unscanned_references += 1;
                    unresolved_assets.push(UnresolvedAsset {
                        rel_path,
                        item_id,
                        item_title,
                        size_bytes,
                        reason: reason.to_string(),
                    });
                }
            }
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
        unresolved_assets,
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
    fn godot_scanner_resolves_res_uid_import_comments_build_dir_csharp_and_coverage() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("godot_game");
        write_file(
            &root,
            "project.godot",
            b"[application]\n\
              config/icon=\"res://icon.png\"\n\
              [autoload]\n\
              MyAuto=\"*res://my scripts/auto.gd\"\n",
        );
        // 参照される素材（res://, .uid 大小混在 .Uid, .import, .gdshader 実コード, scenes/build/ 配下）
        write_file(&root, "icon.png", b"icon");
        write_file(&root, "sprites/hero.png", b"hero");
        write_file(&root, "sprites/uid_only.png", b"uid_only");
        write_file(&root, "sprites/uid_only.png.Uid", b"uid://hero12345\n");
        write_file(&root, "audio/bgm.ogg", b"bgm");
        write_file(
            &root,
            "audio/bgm.ogg.Import",
            b"[remap]\nuid=\"uid://bgm999\"\n[deps]\nsource_file=\"res://audio/bgm.ogg\"\n",
        );
        write_file(&root, "shaders/noise.png", b"noise");
        write_file(&root, "sprites/commented_out.png", b"commented");
        write_file(&root, "sprites/in_build_scene.png", b"build_scene");
        write_file(&root, "sprites/from_autoload.png", b"auto");
        // 未参照素材（.import だけあっても未参照候補に入る）
        write_file(&root, "sprites/unused.png", b"unused_bytes");
        write_file(
            &root,
            "sprites/unused.png.import",
            b"[remap]\nuid=\"uid://unused777\"\n[deps]\nsource_file=\"res://sprites/unused.png\"\n",
        );
        // addons/ 配下は dynamic_roots
        write_file(&root, "addons/plugin/logo.png", b"logo");
        // .godot/ キャッシュは除外
        write_file(&root, ".godot/imported/cache.png", b"cache");

        // scenes/build/menu.tscn（ルート直下以外の build ディレクトリは誤除外しない！）
        write_file(
            &root,
            "scenes/build/menu.tscn",
            b"[ext_resource type=\"Texture2D\" path=\"res://sprites/in_build_scene.png\" id=\"1\"]\n",
        );
        write_file(
            &root,
            "scenes/main.tscn",
            b"[ext_resource type=\"Texture2D\" path=\"res://sprites/hero.png\" id=\"1\"]\n\
              [ext_resource type=\"Texture2D\" uid=\"uid://hero12345\" id=\"2\"]\n\
              [ext_resource type=\"AudioStream\" uid=\"uid://bgm999\" id=\"3\"]\n",
        );
        // スペース入りオートロード先
        write_file(
            &root,
            "my scripts/auto.gd",
            b"const A = preload(\"res://sprites/from_autoload.png\")\n",
        );
        // シェーダ：コメント内の res:// は無視、実コード（#include 等）の res:// は参照扱い
        write_file(
            &root,
            "shaders/water.gdshader",
            b"shader_type canvas_item;\n\
              // old \"res://sprites/commented_out.png\"\n\
              /* block \"res://sprites/commented_out.png\" */\n\
              #include \"res://shaders/noise.png\"\n",
        );
        write_file(
            &root,
            "scripts/loader.gd",
            b"extends Node\n\
              const STATIC_TEX = preload(\"res://sprites/hero.png\")\n\
              # const IGNORED = preload(\"res://sprites/commented_out.png\")\n\
              var doc_msg = \"never call load(path_var) here\"\n\
              func load_level(name):\n\
                  var a = load(\"res://levels/\" + name + \".png\")\n\
                  var b = ResourceLoader.load(name)\n\
                  var c = ResourceLoader.load_threaded_request(name)\n\
                  var d = DirAccess.open(\"res://sprites\")\n",
        );
        write_file(
            &root,
            "scripts/CsLoader.cs",
            b"using Godot;\n\
              public class CsLoader {\n\
                  /* GD.Load<Texture2D>(ignored); */\n\
                  void Run(string p) {\n\
                      var t = GD.Load<Texture2D>(p);\n\
                      var s = ResourceLoader.Load<AudioStream>(p);\n\
                  }\n\
              }\n",
        );

        let root_c = std::fs::canonicalize(&root).unwrap();
        let conn = test_conn();
        let project_id =
            add_project(&conn, root_c.to_str().unwrap(), Engine::Godot, None, 1).unwrap();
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

        let unref_paths: Vec<&str> = report
            .unreferenced_candidates
            .iter()
            .map(|c| c.rel_path.as_str())
            .collect();
        // commented_out.png はコメント内にしかないため未参照、in_build_scene.png と from_autoload.png は参照済み！
        assert_eq!(
            unref_paths,
            vec!["sprites/commented_out.png", "sprites/unused.png"]
        );
        let unused_entry = report
            .unreferenced_candidates
            .iter()
            .find(|c| c.rel_path == "sprites/unused.png")
            .unwrap();
        assert_eq!(unused_entry.item_id, Some(item_id));
        assert_eq!(unused_entry.item_title.as_deref(), Some("UnusedHero"));
        assert_eq!(report.dynamic_roots.len(), 1);
        assert_eq!(report.dynamic_roots[0].rel_path, "addons/plugin/logo.png");

        // 文字列リテラル内・コメント内は警告せず、動的 6 呼び出しのみ検出（C# GD.Load<T> / ResourceLoader.Load<T> 含む）
        let kinds: Vec<&str> = report
            .dynamic_load_warnings
            .iter()
            .map(|w| w.kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            vec![
                "GD.Load",
                "ResourceLoader.Load",
                "load",
                "ResourceLoader.load",
                "ResourceLoader.load_threaded_request",
                "DirAccess.open",
            ]
        );

        // バイナリ .scn を追加すると unscanned_references > 0 かつ complete == false
        write_file(&root_c, "scenes/binary.scn", b"RSRC\x00binary");
        let with_bin = scan_project_unused(&conn, project_id).unwrap();
        assert_eq!(with_bin.coverage.unscanned_references, 1);
        assert!(!with_bin.coverage.complete);

        // MAX_SCAN_FILE_BYTES 超過 → skipped_large_files == 1 & complete == false
        write_file(&root_c, "scripts/huge.json", &vec![b' '; 2048]);
        let tight = ScanLimits {
            max_file_bytes: 512,
            ..ScanLimits::default()
        };
        let cancel = AtomicBool::new(false);
        let limited = scan_project_unused_with(&conn, project_id, tight, &cancel).unwrap();
        assert_eq!(limited.coverage.skipped_large_files, 1);
        assert!(!limited.coverage.complete);

        // max_files で打ち切られた場合は誤って unreferenced_candidates を出さない
        let trunc_limits = ScanLimits {
            max_files: 1,
            ..ScanLimits::default()
        };
        let truncated = scan_project_unused_with(&conn, project_id, trunc_limits, &cancel).unwrap();
        assert!(truncated.coverage.truncated);
        assert!(!truncated.coverage.complete);
        assert!(truncated.unreferenced_candidates.is_empty());

        // 中断フラグが true なら即 Canceled
        let canceled = AtomicBool::new(true);
        assert!(matches!(
            scan_project_unused_with(&conn, project_id, ScanLimits::default(), &canceled),
            Err(CoreError::Canceled)
        ));
    }

    #[test]
    fn unity_scanner_extended_guids_subdirs_unresolved_meta_and_binary_assets() {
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

        let g_build_scene = "11111111111111111111111111111111";
        let g_m_guid = "22222222222222222222222222222222";
        let g_asset_guid = "33333333333333333333333333333333";
        let g_shadergraph = "44444444444444444444444444444444";
        let g_uxml = "55555555555555555555555555555555";
        let g_unused = "66666666666666666666666666666666";
        let g_res = "77777777777777777777777777777777";
        let g_stream = "88888888888888888888888888888888";

        // Assets/Library/ と Assets/Build/ はルート直下ではないため誤除外されない！
        write_file(&root, "Assets/Library/used_in_build.png", b"a");
        write_file(
            &root,
            "Assets/Library/used_in_build.png.Meta",
            format!("fileFormatVersion: 2\nguid: {g_build_scene}\n").as_bytes(),
        );
        write_file(&root, "Assets/Sprites/m_guid_tex.png", b"b");
        write_file(
            &root,
            "Assets/Sprites/m_guid_tex.png.meta",
            format!("fileFormatVersion: 2\nguid: {g_m_guid}\n").as_bytes(),
        );
        write_file(&root, "Assets/Sprites/addr_tex.png", b"c");
        write_file(
            &root,
            "Assets/Sprites/addr_tex.png.meta",
            format!("fileFormatVersion: 2\nguid: {g_asset_guid}\n").as_bytes(),
        );
        write_file(&root, "Assets/Textures/sg_tex.png", b"d");
        write_file(
            &root,
            "Assets/Textures/sg_tex.png.meta",
            format!("fileFormatVersion: 2\nguid: {g_shadergraph}\n").as_bytes(),
        );
        write_file(&root, "Assets/UI/uxml_tex.png", b"e");
        write_file(
            &root,
            "Assets/UI/uxml_tex.png.meta",
            format!("fileFormatVersion: 2\nguid: {g_uxml}\n").as_bytes(),
        );
        write_file(&root, "Assets/UI/uss_path_only.png", b"f");
        write_file(
            &root,
            "Assets/UI/uss_path_only.png.meta",
            b"fileFormatVersion: 2\nguid: 99999999999999999999999999999999\n",
        );
        write_file(&root, "Assets/Sprites/orphan.png", b"orphan");
        write_file(
            &root,
            "Assets/Sprites/orphan.png.meta",
            format!("fileFormatVersion: 2\nguid: {g_unused}\n").as_bytes(),
        );
        // .meta が欠落している素材 → unresolved_assets に入り unreferenced_candidates へ混ぜない
        write_file(&root, "Assets/Sprites/no_meta.png", b"nometa");
        // Resources / StreamingAssets → dynamic_roots
        write_file(&root, "Assets/UI/Resources/popup.png", b"res");
        write_file(
            &root,
            "Assets/UI/Resources/popup.png.meta",
            format!("fileFormatVersion: 2\nguid: {g_res}\n").as_bytes(),
        );
        write_file(&root, "Assets/StreamingAssets/intro.mp4", b"stream");
        write_file(
            &root,
            "Assets/StreamingAssets/intro.mp4.meta",
            format!("fileFormatVersion: 2\nguid: {g_stream}\n").as_bytes(),
        );
        // ルート直下の Library/ キャッシュは無視
        write_file(&root, "Library/ArtifactDB/junk.png", b"junk");

        // Assets/Build/Main.unity（ルート直下以外の Build ディレクトリは走査される）
        write_file(
            &root,
            "Assets/Build/Main.unity",
            format!(
                "m_Sprite: {{fileID: 21300000, guid: {g_build_scene}, type: 3}}\n\
                 m_GUID: {g_m_guid}\n\
                 m_AssetGUID: {g_asset_guid}\n"
            )
            .as_bytes(),
        );
        // ShaderGraph JSON (escaped \"guid\":\"<hex>\")
        write_file(
            &root,
            "Assets/Shaders/Hero.shadergraph",
            format!(r#"{{"m_Texture": "{{\"guid\":\"{g_shadergraph}\"}}"}}"#).as_bytes(),
        );
        // UI Toolkit .uxml & .uss (guid= と project://database/Assets/...)
        write_file(
            &root,
            "Assets/UI/Hud.uxml",
            format!(
                "<ui:VisualElement style=\"background-image: url('project://database/Assets/UI/uxml_tex.png?fileID=2800000&guid={g_uxml}&type=3');\" />\n"
            )
            .as_bytes(),
        );
        write_file(
            &root,
            "Assets/UI/Theme.uss",
            b".bg { background-image: url('project://database/Assets/UI/uss_path_only.png'); }\n",
        );
        // Force Text プロジェクト内のバイナリ .asset（LightingData.asset 等）→ unscanned_references に計上
        write_file(&root, "Assets/LightingData.asset", b"\x00UnityFS\x00bin");

        write_file(
            &root,
            "Assets/Scripts/Loader.cs",
            b"using UnityEngine;\n\
              public class Loader {\n\
                  // Resources.Load commented out\n\
                  /* Addressables.InstantiateAsync(\"ignored\"); */\n\
                  string msg = \"Resources.Load inside string\";\n\
                  void Run() {\n\
                      var x = Resources.Load<Sprite>(\"popup\");\n\
                      var y = Addressables.InstantiateAsync(\"hero\");\n\
                      var z = AssetDatabase.LoadAssetAtPath<Texture2D>(\"Assets/a.png\");\n\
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
        // LightingData.asset（バイナリ）+ no_meta.png（.meta 欠落）で unscanned_references >= 2 & complete == false
        assert!(!report.coverage.complete);
        assert!(report.coverage.unscanned_references >= 2);
        // orphan.png のみ未参照（Build/Library/m_GUID/m_AssetGUID/ShaderGraph/UXML/USS すべて参照済み！）
        assert_eq!(report.unreferenced_candidates.len(), 1);
        assert_eq!(
            report.unreferenced_candidates[0].rel_path,
            "Assets/Sprites/orphan.png"
        );
        // no_meta.png は unresolved_assets へ分離
        assert_eq!(report.unresolved_assets.len(), 1);
        assert_eq!(
            report.unresolved_assets[0].rel_path,
            "Assets/Sprites/no_meta.png"
        );
        assert_eq!(report.unresolved_assets[0].reason, "missing_meta");

        // dynamic_roots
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

        // コメント・文字列リテラル内は除外し、実コードの 3 呼び出しだけ警告
        let kinds: Vec<&str> = report
            .dynamic_load_warnings
            .iter()
            .map(|w| w.kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            vec![
                "Resources.Load",
                "Addressables.InstantiateAsync",
                "AssetDatabase.LoadAssetAtPath",
            ]
        );
    }

    #[test]
    fn unity_scanner_aborts_fail_closed_on_binary_malformed_contradictory_and_unsupported() {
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
                "unity_malformed_mode",
                Some(&b"%YAML 1.1\nEditorSettings:\n  m_SerializationMode: invalid\n"[..]),
                None,
            ),
            (
                "unity_contradictory_mode",
                Some(
                    &b"%YAML 1.1\nEditorSettings:\n  m_SerializationMode: 2\n  m_SerializationMode: 1\n"[..],
                ),
                None,
            ),
            ("unity_raw_bin", Some(&b"\x00\x01UnityFS\x00binary"[..]), None),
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
            let pid =
                add_project(&conn, root_c.to_str().unwrap(), Engine::Unity, Some(name), 1).unwrap();
            let report = scan_project_unused(&conn, pid).unwrap();
            assert_eq!(
                report.status,
                UnusedScanStatus::AbortedBinarySerialization,
                "{name}"
            );
            assert_eq!(report.serialization_mode, expected_mode, "{name}");
            assert!(report.unreferenced_candidates.is_empty(), "{name}");
            assert!(report.status_reason.is_some());
        }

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

    #[test]
    fn verbatim_raw_multiline_same_line_calls_symlink_dotdir_uxml_amp_and_godot_nul() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Godot：raw 文字列 r"..."・複数行 """..."""・同一行複数 load()・NUL 含有テキスト・ドット入りシンボリックリンクディレクトリ
        let g_root = dir.path().join("godot_edge");
        write_file(&g_root, "project.godot", b"[application]\n");
        write_file(&g_root, "sprites/hero.png", b"hero");
        write_file(&g_root, "sprites/after_raw.png", b"raw");
        write_file(&g_root, "sprites/after_verbatim.png", b"verb");
        write_file(&g_root, "sprites/orphan.png", b"orphan");
        write_file(
            &g_root,
            "scripts/edge.gd",
            b"extends Node\n\
              const RAW_DIR = r\"C:\\assets\\\"\n\
              const AFTER_RAW = \"res://sprites/after_raw.png\"\n\
              const DOC = \"\"\"\n\
              load(fake_in_multiline)\n\
              # not a comment\n\
              \"\"\"\n\
              func run(dynamic_path):\n\
                  var arr = [load(\"res://sprites/hero.png\"), load(dynamic_path)]\n\
                  return arr\n",
        );
        write_file(
            &g_root,
            "scripts/EdgeCs.cs",
            b"using Godot;\n\
              public class EdgeCs {\n\
                  string path = @\"C:\\assets\\\"; string res = \"res://sprites/after_verbatim.png\";\n\
                  string escaped = @\"quote \"\"here\"\"\\\";\n\
                  void Run(string p) { var a = GD.Load<Texture2D>(\"res://sprites/hero.png\"); var b = GD.Load<Texture2D>(p); }\n\
              }\n",
        );
        // NUL バイトを含むテキスト拡張子ファイル → unscanned_references に計上
        write_file(&g_root, "data/corrupt.json", b"{\"a\":\x00}");

        // ドット入り非隠しシンボリックリンクディレクトリ（scenes.v2）→ unscanned_references に計上
        #[cfg(unix)]
        {
            let ext_dir = dir.path().join("external_scenes");
            std::fs::create_dir_all(&ext_dir).unwrap();
            std::os::unix::fs::symlink(&ext_dir, g_root.join("scenes.v2")).unwrap();
        }

        let g_root_c = std::fs::canonicalize(&g_root).unwrap();
        let conn = test_conn();
        let g_pid = add_project(&conn, g_root_c.to_str().unwrap(), Engine::Godot, None, 1).unwrap();
        let g_report = scan_project_unused(&conn, g_pid).unwrap();
        assert_eq!(g_report.status, UnusedScanStatus::Completed);
        // hero / after_raw / after_verbatim はすべて参照解決され、orphan のみ未参照
        let g_unref: Vec<&str> = g_report
            .unreferenced_candidates
            .iter()
            .map(|c| c.rel_path.as_str())
            .collect();
        assert_eq!(g_unref, vec!["sprites/orphan.png"]);
        // 同一行の 2 番目の load(dynamic_path) と GD.Load<Texture2D>(p) のみ警告（複数行 """ 内は非警告）
        let g_warn_kinds: Vec<(&str, &str)> = g_report
            .dynamic_load_warnings
            .iter()
            .map(|w| (w.rel_path.as_str(), w.kind.as_str()))
            .collect();
        assert_eq!(
            g_warn_kinds,
            vec![
                ("scripts/EdgeCs.cs", "GD.Load"),
                ("scripts/edge.gd", "load"),
            ]
        );
        // NUL 含有 .json（+ Unix の scenes.v2 symlink dir）で unscanned_references > 0 & complete == false
        #[cfg(unix)]
        assert!(g_report.coverage.unscanned_references >= 2);
        #[cfg(not(unix))]
        assert!(g_report.coverage.unscanned_references >= 1);
        assert!(!g_report.coverage.complete);

        // 2. Unity：C# @"..." / $@"..." / @$"..." 後ろの Resources.Load、複数行 @"..." 内の非警告、UXML &quot; 終端
        let u_root = dir.path().join("unity_edge");
        write_file(
            &u_root,
            "ProjectSettings/ProjectVersion.txt",
            b"m_EditorVersion: 6000.0\n",
        );
        write_file(
            &u_root,
            "ProjectSettings/EditorSettings.asset",
            b"%YAML 1.1\nEditorSettings:\n  m_SerializationMode: 2\n",
        );
        write_file(&u_root, "Assets/UI/xml_esc.png", b"img");
        write_file(
            &u_root,
            "Assets/UI/xml_esc.png.meta",
            b"fileFormatVersion: 2\nguid: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
        );
        write_file(
            &u_root,
            "Assets/UI/Panel.uxml",
            b"<ui:VisualElement style=\"background-image: url(&quot;project://database/Assets/UI/xml_esc.png&quot;);\" />\n",
        );
        write_file(
            &u_root,
            "Assets/Scripts/VerbatimLoader.cs",
            b"using UnityEngine;\n\
              public class VerbatimLoader {\n\
                  string multi = @\"line1\n\
              Resources.Load(\"\"ignored_multiline\"\");\n\
              \";\n\
                  void A() { var d = @\"C:\\assets\\\"; var x = Resources.Load<Sprite>(\"a\"); }\n\
                  void B(string n) { var d = $@\"C:\\assets\\{n}\\\"; var y = Addressables.LoadAssetAsync<Sprite>(n); }\n\
                  void C(string n) { var d = @$\"C:\\assets\\{n}\\\"; var z = AssetBundle.LoadFromFile(d); }\n\
              }\n",
        );

        let u_root_c = std::fs::canonicalize(&u_root).unwrap();
        let u_pid = add_project(&conn, u_root_c.to_str().unwrap(), Engine::Unity, None, 1).unwrap();
        let u_report = scan_project_unused(&conn, u_pid).unwrap();
        assert_eq!(u_report.status, UnusedScanStatus::Completed);
        // &quot; で終端された project://database/Assets/UI/xml_esc.png が正しく参照解決される
        assert!(u_report.unreferenced_candidates.is_empty());
        // 複数行 @"..." 内は無視され、@"C:\assets\" / $@"..." / @$"..." の後ろの 3 呼び出しがすべて検出される
        let u_warn_kinds: Vec<&str> = u_report
            .dynamic_load_warnings
            .iter()
            .map(|w| w.kind.as_str())
            .collect();
        assert_eq!(
            u_warn_kinds,
            vec![
                "Resources.Load",
                "Addressables.LoadAsset",
                "AssetBundle.LoadFrom",
            ]
        );
    }
}
