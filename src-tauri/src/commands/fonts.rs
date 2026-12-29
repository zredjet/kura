//! OS システムフォント列挙・単一ファイル重複排除同期取り込み・ライブラリ内フォント一覧（M25 段 4。docs/editing.md §25.5）。

use std::path::PathBuf;
use std::sync::Arc;

use kura_core::import::{ImportedFont, LibraryFontEntry, import_font_file, list_library_fonts};
use kura_core::library::hex;
use kura_engine::codec::CodecSet;
use kura_mac::{SystemFontEntry, list_system_fonts};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::State;

use super::blocking;
use crate::error::AppError;
use crate::state::AppState;

/// OS にインストールされたシステムフォント 1 書体の DTO（`fonts_list_system`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SystemFontDto {
    /// 書体ファミリー名（例：`"Hiragino Sans"`・`"Helvetica Neue"`）。
    pub family: String,
    /// ウェイト・スタイル名（例：`"Regular"`・`"W6"`・`"Bold Italic"`）。
    pub style: String,
    /// PostScript 名（書体識別子）。
    pub postscript_name: String,
    /// フォントファイルの絶対パス。
    pub path: String,
    /// TTC 等のフォントコレクション内の 0 始まり書体番号。
    pub face_index: u32,
    /// 検出されたフォント形式名（`"ttf"` / `"otf"` / `"ttc"` / `"woff"` / `"woff2"` 等）。
    pub format: String,
    /// 文字レイヤー（`font-kura-dec/1`）で利用可能か。
    pub supported: bool,
    /// 利用不可時の日本語案内理由（利用可能時は `null`）。
    pub unsupported_reason: Option<String>,
}

impl From<SystemFontEntry> for SystemFontDto {
    fn from(e: SystemFontEntry) -> Self {
        Self {
            family: e.family,
            style: e.style,
            postscript_name: e.postscript_name,
            path: e.path,
            face_index: e.face_index,
            format: e.format,
            supported: e.supported,
            unsupported_reason: e.unsupported_reason,
        }
    }
}

/// OS フォント単一ファイル同期取り込みの結果 DTO（`fonts_import_system`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ImportedFontDto {
    /// 取り込み（または既存再利用・復元）されたライブラリ内アイテム ID。
    pub item_id: i64,
    /// コンテンツの BLAKE3 ハッシュ（小文字 16 進 64 桁）。
    pub hash: String,
    /// ライブラリに格納されたファイル拡張子。
    pub ext: String,
    /// 同一 BLAKE3 ハッシュの既存アイテムを再利用（またはゴミ箱から復元）したなら `true`。
    pub already_existed: bool,
}

impl From<ImportedFont> for ImportedFontDto {
    fn from(f: ImportedFont) -> Self {
        Self {
            item_id: f.item_id,
            hash: hex(&f.hash),
            ext: f.ext,
            already_existed: f.already_existed,
        }
    }
}

/// ライブラリ内フォント 1 件の DTO（`fonts_list_library`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFontDto {
    /// ライブラリ内アイテム ID。
    pub item_id: i64,
    /// コンテンツの BLAKE3 ハッシュ（小文字 16 進 64 桁）。
    pub hash: String,
    /// ファイル拡張子（小文字）。
    pub ext: String,
    /// ライブラリ上の表示タイトル。
    pub title: String,
    /// ファイルサイズ（バイト）。
    pub size_bytes: u64,
    /// 書体ファミリー名（メタデータ未取得時は `null`）。
    pub family: Option<String>,
    /// ウェイト・スタイル名（メタデータ未取得時は `null`）。
    pub style: Option<String>,
    /// フルネーム（メタデータ未取得時は `null`）。
    pub full_name: Option<String>,
    /// PostScript 名（メタデータ未取得時は `null`）。
    pub postscript_name: Option<String>,
    /// 含まれる書体数（TTC 等で複数、通常 1）。
    pub faces: u32,
    /// 可変フォント（`fvar` 軸あり）か。
    pub variable: bool,
    /// 文字レイヤー（`font-kura-dec/1`）で利用可能か。
    pub supported: bool,
    /// 利用不可時の日本語案内理由（利用可能時は `null`）。
    pub unsupported_reason: Option<String>,
}

impl From<LibraryFontEntry> for LibraryFontDto {
    fn from(e: LibraryFontEntry) -> Self {
        Self {
            item_id: e.item_id,
            hash: hex(&e.hash),
            ext: e.ext,
            title: e.title,
            size_bytes: e.size_bytes,
            family: e.family,
            style: e.style,
            full_name: e.full_name,
            postscript_name: e.postscript_name,
            faces: e.faces,
            variable: e.variable,
            supported: e.supported,
            unsupported_reason: e.unsupported_reason,
        }
    }
}

/// CoreText で利用可能な OS システムフォント一覧を決定的な順で返す（非 macOS では空配列）。
#[tauri::command]
#[specta::specta]
pub async fn fonts_list_system() -> Result<Vec<SystemFontDto>, AppError> {
    blocking(|| Ok(list_system_fonts().into_iter().map(Into::into).collect())).await
}

/// 指定パスの OS フォント 1 ファイルを検証・重複排除してライブラリへ同期取り込みする（M25 段 4）。
#[tauri::command]
#[specta::specta]
pub async fn fonts_import_system(
    state: State<'_, AppState>,
    path: String,
) -> Result<ImportedFontDto, AppError> {
    let session = state.session()?;
    blocking(move || {
        let codecs = session
            .engine()
            .map(|e| e.codecs())
            .unwrap_or_else(|| Arc::new(CodecSet::pinned()));
        let backend = kura_mac::media_backend();
        let imported = import_font_file(
            session.library(),
            session.jobs(),
            &codecs,
            backend.as_ref(),
            &PathBuf::from(path),
        )?;
        Ok(imported.into())
    })
    .await
}

/// 開いているライブラリ内のフォントアイテム一覧と文字レイヤー対応可否を返す（M25 段 4・段 5）。
#[tauri::command]
#[specta::specta]
pub async fn fonts_list_library(
    state: State<'_, AppState>,
) -> Result<Vec<LibraryFontDto>, AppError> {
    let session = state.session()?;
    blocking(move || {
        let codecs = session
            .engine()
            .map(|e| e.codecs())
            .unwrap_or_else(|| Arc::new(CodecSet::pinned()));
        let list = list_library_fonts(session.library(), &codecs)?;
        Ok(list.into_iter().map(Into::into).collect())
    })
    .await
}
