//! エディタの表示のタイルを配る（kura:// の `/edit/{session}/{rev}/{level}/{frame}/{tx}/{ty}`。docs/editing.md §12.13、
//! docs/architecture.md §4）。
//!
//! - 応答するのは、エディタが表示した今か直前の表示（`published`）と rev・レベルが同じで、そのタイルが有効なときだけ（ほかは 404）。
//!   描いている途中のロックを待たない（表示をコピーして読む。タイルは `Arc` で共有しているのでコピーするのは軽い）。
//! - (session, rev, レベル, フレーム, タイル) の内容は変わらない（rev はセッションの中で内容ごとに振る）ので、長く保持してよい
//!   （`Cache-Control: immutable`。src-tauri が付ける）。
//! - 内容はどの画素の形式でも RGBA8（ストレート。16 ビットは四捨五入、パレットは色に）。非圧縮（行を詰めた `w × h × 4`。
//!   `w`・`h` はタイルの大きさで、右端・下端のタイルは小さい）か PNG（`.png`。速い圧縮）。どちらにするかは段 5 で WebKit で
//!   測って決める。

use std::sync::Arc;

use kura_engine::doc::WorkingColorSpace;
use kura_engine::geom::IRect;
use kura_engine::imaging::color::standard_icc;
use kura_engine::imaging::convert::for_each_rgba8_key;
use kura_engine::imaging::pixels::down16;
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster};
use kura_engine::{EngineError, NoMonitor, Value};

use super::TILE;
use super::view::{DisplayColorSpace, display_color_space_with_working};
use crate::edit::EngineServices;

/// タイルの内容の形。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileFormat {
    /// 行を詰めた RGBA8（非圧縮）。
    Rgba,
    /// PNG（RGBA8・速い圧縮）。
    Png,
}

/// タイルの要求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileRequest<'a> {
    pub session: &'a str,
    pub rev: u64,
    pub level: u8,
    pub frame: u32,
    pub tx: u32,
    pub ty: u32,
    pub format: TileFormat,
}

/// 比較表示タイルの要求（M19 段 7。`/edit/{session}/compare/{key}/{level}/{frame}/{tx}/{ty}`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompareTileRequest<'a> {
    pub session: &'a str,
    pub key: &'a str,
    pub level: u8,
    pub frame: u32,
    pub tx: u32,
    pub ty: u32,
    pub format: TileFormat,
}

/// 選択範囲マスクタイルの要求（M21 段 4。`/edit/{session}/selection/{gen}/{level}/{tx}/{ty}`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionTileRequest<'a> {
    pub session: &'a str,
    pub generation: u64,
    pub level: u8,
    pub tx: u32,
    pub ty: u32,
}

/// 確定済みマスクブランチタイルの要求（M21 段 4・段 6。`/edit/{session}/mask/{key}/{level}/{tx}/{ty}`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaskTileRequest<'a> {
    pub session: &'a str,
    pub key: &'a str,
    pub level: u8,
    pub tx: u32,
    pub ty: u32,
}

/// レイヤーサムネイルタイルの要求（M22 段 2。`/edit/{session}/layer/{key}/{level}/{tx}/{ty}`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerTileRequest<'a> {
    pub session: &'a str,
    pub key: &'a str,
    pub level: u8,
    pub tx: u32,
    pub ty: u32,
}

/// タイルを返せない理由。
#[derive(Debug, thiserror::Error)]
pub enum TileError {
    /// エディタ・表示・タイルがない（閉じた・古い rev やレベル・有効でないタイル）。
    #[error("タイルがありません: {0}")]
    NotFound(String),
    /// エンジンを使えない。
    #[error("エンジンを使えません: {0}")]
    Unavailable(String),
    /// 内容を作れない。
    #[error("タイルを作れません: {0}")]
    Failed(String),
}

impl TileError {
    /// HTTP の状態（404・503・500）。
    pub fn status(&self) -> u16 {
        match self {
            Self::NotFound(_) => 404,
            Self::Unavailable(_) => 503,
            Self::Failed(_) => 500,
        }
    }
}

/// 表示の値のタイルを、RGBA8 の行（`w × h × 4`）にする。
pub(super) fn tile_rgba(
    value: &kura_engine::render::region::PartialValue,
    frame: u32,
    tx: u32,
    ty: u32,
) -> Result<(u32, u32, Vec<u8>), TileError> {
    let missing = || TileError::NotFound(format!("フレーム {frame} のタイル {tx},{ty}"));
    let rect = value.frame_rect(frame).ok_or_else(missing)?;
    let valid = value.valid(frame).ok_or_else(missing)?;
    if !valid.contains(tx, ty) {
        return Err(missing());
    }
    let r = tile_rect(rect.w, rect.h, tx, ty).ok_or_else(missing)?;
    let bytes = value
        .tile(frame, tx, ty)
        .map_err(|e| TileError::Failed(e.to_string()))?;
    let fmt = value.format().unwrap_or(PixelFormat::Rgba8);
    let palette = value.palette().map(|p| p.colors.as_slice());
    let n = (r.w as usize)
        .checked_mul(r.h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| TileError::Failed("タイルが大きすぎます".into()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(n)
        .map_err(|_| TileError::Failed("タイルを確保できません".into()))?;
    for_each_rgba8_key(fmt, palette, bytes, |key| {
        out.extend_from_slice(&key.to_be_bytes());
        true
    })
    .map_err(|e| TileError::Failed(e.to_string()))?;
    if out.len() != n {
        return Err(TileError::Failed(format!(
            "タイルの大きさが合いません（{} バイト。{n} バイトのはず）",
            out.len()
        )));
    }
    Ok((r.w, r.h, out))
}

/// フレームの画像（`w × h`）のタイル `tx, ty` の矩形（範囲の外は None）。
fn tile_rect(w: u32, h: u32, tx: u32, ty: u32) -> Option<IRect> {
    let x = tx.checked_mul(TILE)?;
    let y = ty.checked_mul(TILE)?;
    if x >= w || y >= h {
        return None;
    }
    Some(IRect::new(
        i64::from(x),
        i64::from(y),
        TILE.min(w - x),
        TILE.min(h - y),
    ))
}

/// 表示の値から 1 タイルを RGBA8 または PNG（Display P3 のときは `iCCP` 埋め込み）へ符号化する共通本体。
/// `working == Some(WorkingColorSpace::DisplayP3)` かつ `icc == None` の RGB 系出力（`image.blank` 根等）では
/// `standard_icc(DisplayP3)` へフォールバックする（docs/editing.md §26.4）。
fn serve_value(
    engine: &EngineServices,
    editor: &super::Editor,
    value: &kura_engine::render::region::PartialValue,
    working: Option<WorkingColorSpace>,
    coord: (u32, u32, u32),
    format: TileFormat,
) -> Result<Vec<u8>, TileError> {
    let (frame, tx, ty) = coord;
    let (w, h, rgba) = tile_rgba(value, frame, tx, ty)?;
    match format {
        TileFormat::Rgba => Ok(rgba),
        TileFormat::Png => {
            let runtime = engine
                .runtime_if_built()
                .ok_or_else(|| TileError::Unavailable("実行コンテキストがありません".into()))?;
            let codecs = editor.codecs();
            let icc_arc = value.image_meta().and_then(|m| m.icc.clone());
            let tile_icc = if display_color_space_with_working(
                value.format(),
                icc_arc.as_deref().map(Vec::as_slice),
                working,
            ) == DisplayColorSpace::DisplayP3
            {
                Some(icc_arc.unwrap_or_else(|| standard_icc(WorkingColorSpace::DisplayP3.into())))
            } else {
                None
            };
            runtime
                .preview(|_| -> Result<Vec<u8>, EngineError> {
                    let px = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &rgba)?;
                    let v = Value::Image(Arc::new(Image {
                        px,
                        meta: ImageMeta {
                            icc: tile_icc,
                            ..ImageMeta::default()
                        },
                    }));
                    Ok(codecs
                        .encode_bytes(
                            &v,
                            "png",
                            &serde_json::json!({ "compression": "fast" }),
                            &NoMonitor,
                        )?
                        .0)
                })
                .map_err(|e| TileError::Failed(e.to_string()))
        }
    }
}

/// タイルを返す（モジュールの説明）。PNG はエディタのプレビューのプールで書く。
pub fn serve(engine: &EngineServices, req: &TileRequest<'_>) -> Result<Vec<u8>, TileError> {
    let editor = engine
        .editor_for(req.session)
        .ok_or_else(|| TileError::NotFound(format!("エディタ {}", req.session)))?;
    let (value, working) = editor
        .published_value_with_wcs(req.rev, req.level)
        .ok_or_else(|| {
            TileError::NotFound(format!("rev {}・レベル {} の表示", req.rev, req.level))
        })?;
    serve_value(
        engine,
        &editor,
        &value,
        working,
        (req.frame, req.tx, req.ty),
        req.format,
    )
}

/// 比較表示のタイルを返す（M19 段 7。Display P3 時の PNG `iCCP` 埋め込みも通常タイルと共通）。
pub fn serve_compare(
    engine: &EngineServices,
    req: &CompareTileRequest<'_>,
) -> Result<Vec<u8>, TileError> {
    let editor = engine
        .editor_for(req.session)
        .ok_or_else(|| TileError::NotFound(format!("エディタ {}", req.session)))?;
    let (value, working) = editor
        .published_compare_tile_with_wcs(req.key, req.level, req.frame, req.tx, req.ty)
        .ok_or_else(|| {
            TileError::NotFound(format!(
                "比較 {}・レベル {}・タイル {},{} の表示",
                req.key, req.level, req.tx, req.ty
            ))
        })?;
    serve_value(
        engine,
        &editor,
        &value,
        working,
        (req.frame, req.tx, req.ty),
        req.format,
    )
}

/// マスク値（`Gray8` または `Gray16`）から 1 タイルを `Gray8` 生バイト列（最大 256×256 = 64 KiB）として読む。
/// 範囲外・無効・`Tile::Zero`・全画素 0 のタイルは 404（[`TileError::NotFound`]）を返す。
fn tile_mask_gray8(
    value: &kura_engine::render::region::PartialValue,
    tx: u32,
    ty: u32,
) -> Result<Vec<u8>, TileError> {
    let missing = || TileError::NotFound(format!("マスクタイル {tx},{ty}"));
    let rect = value.frame_rect(0).ok_or_else(missing)?;
    let valid = value.valid(0).ok_or_else(missing)?;
    if !valid.contains(tx, ty) || value.is_zero_tile(0, tx, ty) {
        return Err(missing());
    }
    let r = tile_rect(rect.w, rect.h, tx, ty).ok_or_else(missing)?;
    let bytes = value
        .tile(0, tx, ty)
        .map_err(|e| TileError::Failed(e.to_string()))?;
    let n = (r.w as usize)
        .checked_mul(r.h as usize)
        .ok_or_else(|| TileError::Failed("タイルが大きすぎます".into()))?;
    let fmt = value.format().unwrap_or(PixelFormat::Gray8);
    match fmt {
        PixelFormat::Gray8 => {
            if bytes.len() != n {
                return Err(TileError::Failed(format!(
                    "マスクタイルの大きさが合いません（{} バイト。{n} バイトのはず）",
                    bytes.len()
                )));
            }
            if bytes.iter().all(|&b| b == 0) {
                return Err(missing());
            }
            Ok(bytes.to_vec())
        }
        PixelFormat::Gray16 => {
            let need = n
                .checked_mul(2)
                .ok_or_else(|| TileError::Failed("タイルが大きすぎます".into()))?;
            if bytes.len() != need {
                return Err(TileError::Failed(format!(
                    "16 ビットマスクタイルの大きさが合いません（{} バイト。{need} バイトのはず）",
                    bytes.len()
                )));
            }
            let mut out = Vec::new();
            out.try_reserve_exact(n)
                .map_err(|_| TileError::Failed("マスクタイルを確保できません".into()))?;
            let mut any = false;
            for px in bytes.as_chunks::<2>().0 {
                let v = down16(u32::from(u16::from_le_bytes(*px))) as u8;
                if v > 0 {
                    any = true;
                }
                out.push(v);
            }
            if !any {
                return Err(missing());
            }
            Ok(out)
        }
        other => Err(TileError::Failed(format!(
            "マスクの形式が Gray8/Gray16 ではありません: {other:?}"
        ))),
    }
}

/// 選択範囲マスクのタイルを返す（M21 段 4。`/edit/{session}/selection/{gen}/{level}/{tx}/{ty}`）。
/// 描いている途中のロック（`Editor::state`）を待たず、公開ストア（`Published`）だけから生 `Gray8` を返す。
pub fn serve_selection(
    engine: &EngineServices,
    req: &SelectionTileRequest<'_>,
) -> Result<Vec<u8>, TileError> {
    let editor = engine
        .editor_for(req.session)
        .ok_or_else(|| TileError::NotFound(format!("エディタ {}", req.session)))?;
    let value = editor
        .published_selection_value(req.generation, req.level)
        .ok_or_else(|| {
            TileError::NotFound(format!(
                "選択範囲 世代 {}・レベル {}",
                req.generation, req.level
            ))
        })?;
    tile_mask_gray8(&value, req.tx, req.ty)
}

/// 確定済みマスクブランチプレビューのタイルを返す（M21 段 4・段 6。`/edit/{session}/mask/{key}/{level}/{tx}/{ty}`）。
pub fn serve_mask(
    engine: &EngineServices,
    req: &MaskTileRequest<'_>,
) -> Result<Vec<u8>, TileError> {
    let editor = engine
        .editor_for(req.session)
        .ok_or_else(|| TileError::NotFound(format!("エディタ {}", req.session)))?;
    let value = editor
        .published_mask_value(req.key, req.level)
        .ok_or_else(|| TileError::NotFound(format!("マスク {}・レベル {}", req.key, req.level)))?;
    tile_mask_gray8(&value, req.tx, req.ty)
}

/// レイヤーサムネイルのタイルを返す（M22 段 2。`/edit/{session}/layer/{key}/{level}/{tx}/{ty}`）。
/// 描いている途中のロック（`Editor::state`）を待たず、公開 LRU（`Published.layer_thumbs`）だけから生 RGBA8 を返す。
/// アルファ付き形式（または透過パレット 0 の `Indexed8`）の全透明タイルは 404 を返すが、
/// 不透明形式（`Rgb*` / `Gray*`）の `Tile::Zero` は不透明黒 `[0, 0, 0, 255]` の 200 応答を返す。
pub fn serve_layer(
    engine: &EngineServices,
    req: &LayerTileRequest<'_>,
) -> Result<Vec<u8>, TileError> {
    let editor = engine
        .editor_for(req.session)
        .ok_or_else(|| TileError::NotFound(format!("エディタ {}", req.session)))?;
    let value = editor
        .published_layer_thumb_value(req.key, req.level)
        .ok_or_else(|| {
            TileError::NotFound(format!(
                "レイヤーサムネイル {}・レベル {}",
                req.key, req.level
            ))
        })?;
    let missing = || TileError::NotFound(format!("レイヤータイル {},{}", req.tx, req.ty));
    let fmt = value.format().unwrap_or(PixelFormat::Rgba8);
    let zero_is_transparent = match fmt {
        PixelFormat::Rgba8 | PixelFormat::Rgba16 | PixelFormat::GrayA8 | PixelFormat::GrayA16 => {
            true
        }
        PixelFormat::Indexed8 => value
            .palette()
            .and_then(|p| p.colors.first())
            .is_some_and(|c| c[3] == 0),
        PixelFormat::Rgb8 | PixelFormat::Rgb16 | PixelFormat::Gray8 | PixelFormat::Gray16 => false,
    };
    if zero_is_transparent && value.is_zero_tile(0, req.tx, req.ty) {
        return Err(missing());
    }
    let (_, _, rgba) = tile_rgba(&value, 0, req.tx, req.ty)?;
    if zero_is_transparent && rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 0) {
        return Err(missing());
    }
    Ok(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_rects_shrink_at_the_edges() {
        assert_eq!(tile_rect(600, 300, 0, 0), Some(IRect::new(0, 0, 256, 256)));
        assert_eq!(
            tile_rect(600, 300, 2, 1),
            Some(IRect::new(512, 256, 88, 44))
        );
        assert_eq!(tile_rect(600, 300, 3, 0), None);
        assert_eq!(tile_rect(600, 300, 0, 2), None);
        assert_eq!(tile_rect(600, 300, u32::MAX, 0), None);
        assert_eq!(TileError::NotFound(String::new()).status(), 404);
        assert_eq!(TileError::Unavailable(String::new()).status(), 503);
        assert_eq!(TileError::Failed(String::new()).status(), 500);
    }
}
