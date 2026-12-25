//! フォントの値（M25 段 1。docs/editing.md §25.1）。
//!
//! ライブラリ内のフォントファイル（TTF・OTF・TTC・展開済み WOFF 1.0）を、
//! `Arc<[u8]>` 共有バイト列と face 数・形式種別として保持する。
//! OS フォント DB へは一切アクセスせず、同一バイト列から決定的に文字を描画する。

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::EngineError;

/// デコード済みフォントのコンテナ種別。
///
/// WOFF 1.0 は `FontCodec`（`font-kura-dec/1`）のデコード時に単一の決定的 SFNT バイト列へ展開され、
/// SFNT フレーバに応じて [`FontFormat::Ttf`] または [`FontFormat::Otf`] として保持する。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FontFormat {
    /// TrueType アウトライン SFNT（`0x00010000` / `true`）。
    Ttf,
    /// OpenType CFF/CFF2 アウトライン SFNT（`OTTO`）。
    Otf,
    /// TrueType / OpenType コレクション（`ttcf`、複数 face）。
    Ttc,
}

/// エンジン内で扱うフォントデータ（`Value::Font(Arc<FontData>)` の中身）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontData {
    /// 検証済みの SFNT / TTC バイト列（空でない）。
    bytes: Arc<[u8]>,
    /// 含まれる face の数（1 以上。TTF/OTF は 1、TTC は 1 以上）。
    faces: u32,
    /// コンテナ形式。
    format: FontFormat,
}

impl FontData {
    /// 検証済みのバイト列・face 数・形式から [`FontData`] を作る。
    ///
    /// 空バイト列または `faces == 0` は [`EngineError::Internal`] を返す。
    pub fn new(bytes: Arc<[u8]>, faces: u32, format: FontFormat) -> Result<Self, EngineError> {
        if bytes.is_empty() {
            return Err(EngineError::Internal("フォントのバイト列が空です".into()));
        }
        if faces == 0 {
            return Err(EngineError::Internal("フォントの face 数が 0 です".into()));
        }
        Ok(Self {
            bytes,
            faces,
            format,
        })
    }

    /// SFNT / TTC バイト列スライス。
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// 共有バイト列の `Arc`。
    #[inline]
    pub fn bytes_arc(&self) -> &Arc<[u8]> {
        &self.bytes
    }

    /// バイト長。
    #[inline]
    pub fn byte_len(&self) -> u64 {
        self.bytes.len() as u64
    }

    /// 含まれる face 数（1 以上）。
    #[inline]
    pub fn faces(&self) -> u32 {
        self.faces
    }

    /// コンテナ形式。
    #[inline]
    pub fn format(&self) -> FontFormat {
        self.format
    }

    /// キャッシュ・予算の重複排除計上用チャンク `(実体先頭アドレス, バイト長)`。
    #[inline]
    pub(crate) fn chunk(&self) -> (usize, u64) {
        (self.bytes.as_ptr() as usize, self.bytes.len() as u64)
    }
}
