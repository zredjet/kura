//! OS フォント等の単一ファイル同期取り込みとライブラリ内フォント一覧（M25 段 4。docs/editing.md §25.5）。
//!
//! - [`import_font_file`]：文字レイヤーのフォントピッカー「この Mac」タブで選ばれた 1 ファイルだけを、
//!   セキュリティ検証（絶対パス・ライブラリ外・通常ファイル・サイズ `<= 128 MiB`・`FontCodec` 実復号確認）のうえ
//!   既存の `ingest_guard` ＋ APFS `reflink_or_copy` ステージング ＋ BLAKE3 `find_owner` 重複排除を通して同期取り込みする。
//!   同一ファイルを何度選んでも重複アイテムを作らず、元のファイルは一切変更しない。
//! - [`list_library_fonts`]：ライブラリ内のゴミ箱外 `kind = 'font'` アイテム一覧と、各ファイルの文字レイヤー対応可否を返す。

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kura_engine::codec::CodecSet;
use kura_engine::doc::DecodeOptions;
use kura_engine::monitor::NoMonitor;
use kura_engine::{EngineError, Limits, Shape, Value};
use rusqlite::Connection;
use serde::Deserialize;

use super::kind::{MediaKind, format_id, mime_for};
use super::place::{Placed, place, stage};
use super::store::{NewItem, OwnerRole, find_owner, insert_item, restore_item};
use crate::jobs::{JobKind, JobManager};
use crate::library::{Library, ledger};
use crate::media::{FontInfo, MediaBackend, MediaInfo};
use crate::text::nfc;
use crate::time::now_ms;
use crate::{CoreError, Result};

static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// 単一フォントファイル同期取り込みの結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedFont {
    /// 取り込み（または既存再利用・復元）されたライブラリ内アイテム ID。
    pub item_id: i64,
    /// コンテンツの BLAKE3 ハッシュ（32 バイト）。
    pub hash: [u8; 32],
    /// ライブラリに格納されたファイル拡張子（`"ttf"` / `"otf"` / `"ttc"` / `"woff"` 等）。
    pub ext: String,
    /// 同一 BLAKE3 ハッシュの既存アイテムを再利用（またはゴミ箱から復元）したなら `true`。
    pub already_existed: bool,
}

/// ライブラリ内フォント 1 件の情報（文字ツール「ライブラリ」タブ向け）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryFontEntry {
    /// ライブラリ内アイテム ID。
    pub item_id: i64,
    /// コンテンツの BLAKE3 ハッシュ（32 バイト）。
    pub hash: [u8; 32],
    /// ファイル拡張子（小文字）。
    pub ext: String,
    /// ライブラリ上の表示タイトル。
    pub title: String,
    /// ファイルサイズ（バイト）。
    pub size_bytes: u64,
    /// 書体ファミリー名（メタデータ未取得時は `None`）。
    pub family: Option<String>,
    /// ウェイト・スタイル名（メタデータ未取得時は `None`）。
    pub style: Option<String>,
    /// フルネーム（メタデータ未取得時は `None`）。
    pub full_name: Option<String>,
    /// PostScript 名（メタデータ未取得時は `None`）。
    pub postscript_name: Option<String>,
    /// 含まれる書体数（TTC 等で複数、通常 1）。
    pub faces: u32,
    /// 可変フォント（`fvar` 軸あり）か。
    pub variable: bool,
    /// 文字レイヤー（`font-kura-dec/1`）で利用可能か。
    pub supported: bool,
    /// 利用不可時の日本語案内理由（利用可能時は `None`）。
    pub unsupported_reason: Option<String>,
}

/// 終了時に staging の一時コピーが残っていれば削除するガード。
struct StagingGuard(PathBuf);

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_file(&self.0)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%err, path = %self.0.display(), "フォント取り込み一時ファイルを消せませんでした");
        }
    }
}

/// 先頭 4 バイトのマジックからフォント形式名を判定する（対応 4 種または `woff2`）。
fn detect_font_magic(path: &Path) -> Result<Option<&'static str>> {
    let mut head = [0u8; 4];
    let mut f = File::open(path)?;
    match f.read_exact(&mut head) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    Ok(match &head {
        b"\x00\x01\x00\x00" | b"true" => Some("ttf"),
        b"OTTO" => Some("otf"),
        b"ttcf" => Some("ttc"),
        b"wOFF" => Some("woff"),
        b"wOF2" => Some("woff2"),
        _ => None,
    })
}

fn title_from_filename(name: &str) -> String {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(name);
    nfc(stem)
}

fn map_font_engine_error(err: EngineError) -> CoreError {
    match err.root() {
        EngineError::Unsupported(msg) => CoreError::Unsupported(msg.clone()),
        EngineError::Limit(msg) => CoreError::TooLarge(msg.clone()),
        EngineError::Invalid(issues) => CoreError::Invalid(issues.to_string()),
        other => CoreError::Unsupported(format!("フォントファイルを読めません: {other}")),
    }
}

/// 指定パス `path` のフォント 1 ファイルを検証し、重複排除のうえライブラリへ同期取り込みする（M25 段 4）。
///
/// 1. 絶対パス・ライブラリ外・通常ファイル・サイズ `1..=128 MiB`・対応マジック（TTF/OTF/TTC/WOFF）を事前検査する。
/// 2. `staging/` へ APFS クローン／コピーして BLAKE3 ハッシュを算出し（元ファイル非接触）、
///    **コピー側**を `FontCodec`（`font-kura-dec/1`）で実復号検証して TOCTOU と非フォント偽装を完全に防ぐ。
/// 3. `library.ingest_guard()` の下で `find_owner` 重複排除を行い、既存があればアイテム ID を再利用（ゴミ箱内なら復元）、
///    新規なら `files/` へ原子配置＋`items` 登録＋サムネイルジョブ投入を行う。
pub fn import_font_file(
    library: &Library,
    jobs: &JobManager,
    codecs: &CodecSet,
    backend: &dyn MediaBackend,
    path: &Path,
) -> Result<ImportedFont> {
    if !path.is_absolute() {
        return Err(CoreError::Invalid(
            "フォントファイルの絶対パスを指定してください".into(),
        ));
    }
    let canon = std::fs::canonicalize(path).map_err(|_| {
        CoreError::NotFound(format!(
            "フォントファイルが見つかりません: {}",
            path.display()
        ))
    })?;
    if let Ok(lib_root) = std::fs::canonicalize(library.layout().root())
        && canon.starts_with(&lib_root)
    {
        return Err(CoreError::Invalid(
            "ライブラリ内のファイルは直接取り込めません".into(),
        ));
    }
    let meta = std::fs::metadata(&canon)?;
    if !meta.is_file() {
        return Err(CoreError::Invalid(
            "通常ファイルではないため取り込めません".into(),
        ));
    }
    let limits = Limits::default();
    let len = meta.len();
    if len == 0 {
        return Err(CoreError::Invalid("フォントファイルが空です".into()));
    }
    if len > limits.max_font_bytes {
        return Err(CoreError::TooLarge(format!(
            "フォントファイルが上限（{} MiB）を超えています",
            limits.max_font_bytes / (1024 * 1024)
        )));
    }

    let magic = detect_font_magic(&canon)?;
    let fmt = match magic {
        Some("woff2") => {
            return Err(CoreError::Unsupported(
                "WOFF2 形式は文字レイヤーでは使えません（TTF / OTF / TTC / WOFF に対応）".into(),
            ));
        }
        Some(f @ ("ttf" | "otf" | "ttc" | "woff")) => f,
        _ => {
            return Err(CoreError::Unsupported(
                "文字レイヤーで使えるフォントファイル（TTF / OTF / TTC / WOFF）ではありません"
                    .into(),
            ));
        }
    };

    // 元のファイル名を保存（シンボリックリンク時は呼び出し側が指定したパス側のファイル名を優先）
    let original_name = path
        .file_name()
        .or_else(|| canon.file_name())
        .and_then(|s| s.to_str())
        .map(nfc)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("font.{fmt}"));

    // staging へコピー＋BLAKE3 算出（元ファイルには一切書かない）
    let layout = library.layout();
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging_path = layout
        .staging_dir()
        .join(format!("font-import-{}-{seq}.{fmt}", std::process::id()));
    let staged = stage(&canon, &staging_path)?;
    let _stage_guard = StagingGuard(staged.path.clone());

    if staged.size == 0 || staged.size > limits.max_font_bytes {
        return Err(CoreError::TooLarge(format!(
            "フォントファイルが上限（{} MiB）を超えています",
            limits.max_font_bytes / (1024 * 1024)
        )));
    }

    // コピー側を FontCodec で実復号して改ざん・偽装・ビットマップ専用・破損を完全に排除する（TOCTOU 対策）
    let (decoded_val, _) = codecs
        .decode_path(
            &staged.path,
            fmt,
            &DecodeOptions::default(),
            &limits,
            &NoMonitor,
        )
        .map_err(map_font_engine_error)?;
    let Value::Font(font_data) = decoded_val else {
        return Err(CoreError::Unsupported(
            "フォントファイルとして解釈できません".into(),
        ));
    };

    // メディア情報を取得（非 macOS 環境では最小情報へフォールバック）
    let probed_info = match backend.probe(&staged.path, MediaKind::Font) {
        Ok(info) => info,
        Err(_) => MediaInfo {
            codec: Some(fmt.to_string()),
            font: Some(FontInfo {
                faces: font_data.faces(),
                ..FontInfo::default()
            }),
            ..MediaInfo::default()
        },
    };
    drop(font_data);

    let title = title_from_filename(&original_name);
    let orig_path_str = canon.to_string_lossy().into_owned();
    let hash = staged.hash;
    let size = staged.size;

    let _ingest = library.ingest_guard();
    let db = library.db();

    // 1. 同一ハッシュの現行アイテムが既にあれば配置せず再利用（ゴミ箱内なら復元）
    let existing = db.read(|c| {
        if let Some(owner) = find_owner(c, &hash)?
            && owner.role == OwnerRole::Current
        {
            let kind_str: String =
                c.query_row("SELECT kind FROM items WHERE id = ?1", [owner.id], |r| {
                    r.get(0)
                })?;
            return Ok(Some((owner, kind_str)));
        }
        Ok(None)
    })?;
    if let Some((owner, kind_str)) = existing {
        let ext_ok =
            format_id(&owner.ext).is_some_and(|f| matches!(f, "ttf" | "otf" | "ttc" | "woff"));
        if kind_str != MediaKind::Font.as_str() || !ext_ok {
            return Err(CoreError::Conflict(format!(
                "同一内容の既存アイテム（{}）がフォント形式ではないため取り込めません",
                owner.id
            )));
        }
        if owner.trashed {
            let id = owner.id;
            db.write(move |tx| restore_item(tx, id, now_ms()))?;
        }
        return Ok(ImportedFont {
            item_id: owner.id,
            hash,
            ext: owner.ext,
            already_existed: true,
        });
    }

    // 2. 新規配置：クラッシュ回復のため配置前に `PendingKind::Place` を予告し、
    //    `place` → `insert_item` ＋ `clear_pending` を原子的に完了させる（merge.rs と同一手順）
    let kept_ext = db.read(|c| ledger::ext_of(c, &hash))?;
    let use_ext = kept_ext.as_deref().unwrap_or(fmt).to_string();
    let use_ext_for_announce = use_ext.clone();
    let pending_id = db.write(move |tx| {
        ledger::announce(
            tx,
            &hash,
            &use_ext_for_announce,
            ledger::PendingKind::Place,
            None,
            now_ms(),
        )
    })?;

    let final_path = layout.content_path(&hash, &use_ext);
    let placed = match place(&staged, &final_path) {
        Ok(p) => p,
        Err(err) => {
            // `place` 失敗時は `final_path` を自分が新規配置していないため絶対に削除しない
            // （既存台帳ファイルや並走インポートの CAS ファイルを誤削除しない）。`staged.path` は `_stage_guard` が削除する。
            let _ = db.write(move |tx| ledger::clear_pending(tx, &[pending_id]).map(|_| ()));
            return Err(err);
        }
    };

    let use_ext_for_insert = use_ext.clone();
    let inserted = db.write(move |tx| {
        let now = now_ms();
        // `ingest_guard()` は共有ロックのため、並走する同一フォント取り込みの先着を書き込みトランザクション先頭で再照合する
        if let Some(owner) = find_owner(tx, &hash)?
            && owner.role == OwnerRole::Current
        {
            let kind_str: String =
                tx.query_row("SELECT kind FROM items WHERE id = ?1", [owner.id], |r| {
                    r.get(0)
                })?;
            let ext_ok =
                format_id(&owner.ext).is_some_and(|f| matches!(f, "ttf" | "otf" | "ttc" | "woff"));
            if kind_str != MediaKind::Font.as_str() || !ext_ok {
                return Err(CoreError::Conflict(format!(
                    "同一内容の既存アイテム（{}）がフォント形式ではないため取り込めません",
                    owner.id
                )));
            }
            if owner.trashed {
                restore_item(tx, owner.id, now)?;
            }
            ledger::clear_pending(tx, &[pending_id])?;
            return Ok((owner.id, owner.ext, true));
        }
        let id = insert_item(
            tx,
            &NewItem {
                hash: &hash,
                ext: &use_ext_for_insert,
                kind: MediaKind::Font,
                mime: mime_for(&use_ext_for_insert),
                size,
                title: &title,
                original_name: &original_name,
                original_path: &orig_path_str,
                info: Some(&probed_info),
                source_site: "local",
                source_url: None,
                captured_at: None,
                now,
            },
        )?;
        ledger::clear_pending(tx, &[pending_id])?;
        Ok((id, use_ext_for_insert, false))
    });
    let (item_id, final_ext, already_existed) = match inserted {
        Ok(res) => res,
        Err(err) => {
            if placed == Placed::New {
                let listed = db
                    .read(|c| ledger::id_of(c, &hash))
                    .ok()
                    .flatten()
                    .is_some();
                if !listed {
                    let _ = std::fs::remove_file(&final_path);
                }
            }
            let _ = db.write(move |tx| ledger::clear_pending(tx, &[pending_id]).map(|_| ()));
            return Err(err);
        }
    };

    if !already_existed && let Err(err) = jobs.ensure_queued(JobKind::Thumbnail, "{}") {
        tracing::warn!(%err, item_id, "フォントサムネイルのジョブを投入できませんでした");
    }

    Ok(ImportedFont {
        item_id,
        hash,
        ext: final_ext,
        already_existed,
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct StoredCodecInfo {
    font: Option<FontInfo>,
}

/// ライブラリ内のゴミ箱外 `kind = 'font'` アイテム一覧と文字レイヤー対応可否を返す（M25 段 4・段 5）。
pub fn list_library_fonts(library: &Library, codecs: &CodecSet) -> Result<Vec<LibraryFontEntry>> {
    struct Row {
        id: i64,
        hash: [u8; 32],
        ext: String,
        title: String,
        size_bytes: u64,
        codec_info: Option<String>,
    }

    let rows: Vec<Row> = library.db().read(|conn: &Connection| {
        let mut stmt = conn.prepare_cached(
            "SELECT id, hash, ext, title, size_bytes, codec_info
               FROM items
              WHERE kind = 'font' AND trashed_at IS NULL
              ORDER BY title COLLATE NOCASE ASC, id ASC",
        )?;
        let iter = stmt.query_map([], |r| {
            let hash_blob: Vec<u8> = r.get(1)?;
            let size_i64: i64 = r.get(4)?;
            Ok((
                r.get::<_, i64>(0)?,
                hash_blob,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                size_i64,
                r.get::<_, Option<String>>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (id, hash_blob, ext, title, size_i64, codec_info) = item?;
            let Ok(hash) = <[u8; 32]>::try_from(hash_blob.as_slice()) else {
                continue;
            };
            out.push(Row {
                id,
                hash,
                ext,
                title,
                size_bytes: u64::try_from(size_i64).unwrap_or(0),
                codec_info,
            });
        }
        Ok(out)
    })?;

    let layout = library.layout();
    let limits = Limits::default();
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        let font_info = row
            .codec_info
            .as_deref()
            .and_then(|s| serde_json::from_str::<StoredCodecInfo>(s).ok())
            .and_then(|c| c.font);
        let file_path = layout.content_path(&row.hash, &row.ext);
        let (supported, shape_faces, unsupported_reason) =
            check_library_font_support(codecs, &file_path, &row.ext, row.size_bytes, &limits);
        let faces = font_info
            .as_ref()
            .map(|f| f.faces)
            .filter(|&n| n > 0)
            .or(shape_faces)
            .unwrap_or(1);
        entries.push(LibraryFontEntry {
            item_id: row.id,
            hash: row.hash,
            ext: row.ext,
            title: row.title,
            size_bytes: row.size_bytes,
            family: font_info.as_ref().and_then(|f| f.family.clone()),
            style: font_info.as_ref().and_then(|f| f.style.clone()),
            full_name: font_info.as_ref().and_then(|f| f.full_name.clone()),
            postscript_name: font_info.as_ref().and_then(|f| f.postscript_name.clone()),
            faces,
            variable: font_info.as_ref().is_some_and(|f| f.variable),
            supported,
            unsupported_reason,
        });
    }
    Ok(entries)
}

fn check_library_font_support(
    codecs: &CodecSet,
    path: &Path,
    ext: &str,
    size_bytes: u64,
    limits: &Limits,
) -> (bool, Option<u32>, Option<String>) {
    let ext_lower = ext.to_ascii_lowercase();
    if ext_lower == "woff2" {
        return (
            false,
            None,
            Some("WOFF2 形式は文字レイヤーでは使えません（TTF / OTF / TTC / WOFF に対応）".into()),
        );
    }
    if size_bytes == 0 {
        return (false, None, Some("フォントファイルが空です".into()));
    }
    if size_bytes > limits.max_font_bytes {
        return (
            false,
            None,
            Some(format!(
                "ファイルサイズが上限（{} MiB）を超えています",
                limits.max_font_bytes / (1024 * 1024)
            )),
        );
    }
    let Some(fmt) = format_id(&ext_lower).filter(|f| matches!(*f, "ttf" | "otf" | "ttc" | "woff"))
    else {
        return (
            false,
            None,
            Some(
                "文字レイヤーで対応していないフォント形式です（TTF / OTF / TTC / WOFF に対応）"
                    .into(),
            ),
        );
    };
    match codecs.shape_path(path, fmt, &DecodeOptions::default(), limits) {
        Ok((Shape::Font { faces, .. }, _)) => (true, Some(faces), None),
        Ok(_) => (
            false,
            None,
            Some("フォントファイルとして解釈できません".into()),
        ),
        Err(err) => {
            let reason = match err.root() {
                EngineError::Unsupported(msg) | EngineError::Limit(msg) => msg.clone(),
                other => format!("フォントファイルを読み込めません（{other}）"),
            };
            (false, None, Some(reason))
        }
    }
}
