//! 連番 PNG 書き出し（M29-2）：アニメーション画像（Aseprite / GIF / WebP / APNG）と
//! 格子設定されたスプライトシートを、1 コマずつの可逆 PNG ファイル群と任意の JSON サイドカー
//! （Godot / Unity 向け）へ安全かつ原子的に書き出す。
//!
//! - **ファイル名サニタイズ**：セグメント単位で禁止文字・制御文字・`..`・先頭/末尾ドットと空白を除去し、
//!   UTF-8 文字境界で長さを制限し、衝突するタグ名（`a/b` と `a_b`、APFS の大小文字差など）を `_2` 以降で一意化する。
//! - **境界と上限**：書き出し先が実ディレクトリ（シンボリックリンク不可・ライブラリ外。サブフォルダ含む）であること、
//!   全出力先が `out_dir` の直接の子ファイルであることを検証し、[`MAX_SEQUENCE_FRAMES`] と `MemoryBudget`
//!   （シェイプ検査の段階を含む）で過大な展開を遮断する。
//! - **ストリーミング書き出し・衝突検知・原子的ロールバック**：1 バイトも書く前に全出力先を確定・衝突確認し、
//!   Phase 1 では 1 コマ／1 セルずつ一時ファイル（`.kura-seq-*.part`）へ PNG エンコードして即座に `Raster` を解放する。
//!   Phase 2 では `overwrite == false` に `hard_link`（非置換・TOCTOU 排除）、`overwrite == true` に `.kura-seq-*.bak`
//!   退避＋置換を用い、途中失敗時は新規作成ファイルを削除し退避ファイルを元のパスへ完全復元する。

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kura_engine::budget::{Class, Lease, MemoryBudget};
use kura_engine::codec::CodecSet;
use kura_engine::doc::DecodeOptions;
use kura_engine::geom::{IPoint, IRect, Size};
use kura_engine::imaging::bounds::opaque_bounds;
use kura_engine::imaging::convert::to_rgba8_rows;
use kura_engine::imaging::pixels::{is_16, read_rgba};
use kura_engine::ops::sprite::split_grid::cells_on_axis;
use kura_engine::value::{
    AnimTag, Frame, Frames, Image, ImageMeta, PixelFormat, Raster, TagDirection, Value,
};
use kura_engine::{Dim, EngineError, Limits, NoMonitor, Shape};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::asset::{GridSetting, grid_from_json, validate_grid};
use crate::edit::EngineServices;
use crate::import::{MediaKind, format_id};
use crate::library::{Layout, parse_hex32};
use crate::text::nfc;
use crate::{CoreError, Result};

/// 1 回の連番 PNG 書き出しで許可する最大フレーム数。
pub const MAX_SEQUENCE_FRAMES: usize = 2_000;

/// コマの表示時間が 0 ms または未設定のときに使う既定値（ms）。
pub const DEFAULT_FRAME_DURATION_MS: u32 = 100;

/// JSON サイドカーのスキーマバージョン。
pub const SIDECAR_SCHEMA_VERSION: u32 = 1;

/// ゼロ埋め桁数の範囲。
pub const MIN_DIGITS: u8 = 1;
pub const MAX_DIGITS: u8 = 6;

/// ファイル名 1 セグメント（接頭辞・タグ名）の最大 UTF-8 バイト長。
/// `<prefix>_<tag>_<6桁>.png` でも APFS 上限（255 バイト）に必ず収まる値にする。
pub const MAX_SEGMENT_BYTES: usize = 100;

/// APFS / HFS+ のファイル名最大バイト長。
const MAX_FILENAME_BYTES: usize = 255;

/// 一時ファイル名の連番。
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// アニメーション連番書き出しの対象範囲。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum SequenceScope {
    /// すべてのフレーム。
    AllFrames,
    /// 指定した Aseprite タグのみ。
    Tag { name: String },
    /// すべての Aseprite タグ（タグごとの連番で一括書き出し）。
    AllTags,
}

/// タグの再生方向（順方向・逆方向・往復・逆往復）の展開方針。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TagFrameOrder {
    /// タグの再生方向に従ってフレーム列を展開して書き出す。
    #[default]
    ExpandDirection,
    /// タグの範囲（`from..=to`）を元フレーム番号の昇順で書き出す。
    SourceOrder,
}

/// 連番 PNG 書き出しの入力モード。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PngSequenceMode {
    /// 複数フレームを持つアニメーション画像（Aseprite / GIF / WebP / APNG）。
    Animated {
        scope: SequenceScope,
        #[serde(default)]
        tag_order: TagFrameOrder,
    },
    /// 格子が設定されたスプライトシート。
    Grid {
        #[serde(default)]
        skip_empty_cells: bool,
    },
}

/// 連番 PNG 書き出しの入力パラメータ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PngSequenceRequest {
    pub item_id: i64,
    pub dest_dir: PathBuf,
    pub prefix: String,
    /// ゼロ埋め桁数（1〜6）。
    pub digits: u8,
    /// 書き出し先の中に `<prefix>/` サブフォルダを作るか。
    pub create_subfolder: bool,
    /// 同名ファイルがすでにあるとき上書きするか（false なら中止）。
    pub overwrite: bool,
    /// Godot / Unity 向け JSON サイドカー（`<prefix>.json`）を書き出すか。
    pub write_json_sidecar: bool,
    pub mode: PngSequenceMode,
}

/// 連番 PNG 書き出しの完了結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PngSequenceResult {
    pub output_dir: PathBuf,
    pub written_files: Vec<String>,
    pub frame_count: u32,
    pub skipped_empty_count: u32,
    pub sidecar_path: Option<PathBuf>,
}

/// Godot / Unity 向け JSON サイドカー。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequenceSidecar {
    pub schema: u32,
    pub source_name: String,
    pub width: u32,
    pub height: u32,
    pub frame_count: u32,
    pub fps: f64,
    pub frames: Vec<SidecarFrame>,
    pub tags: Vec<SidecarTag>,
}

/// JSON サイドカーの 1 フレーム情報。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SidecarFrame {
    pub index: u32,
    pub file: String,
    pub duration_ms: u32,
    pub source_frame: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
}

/// JSON サイドカーのタグ情報。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SidecarTag {
    pub name: String,
    pub from: u32,
    pub to: u32,
    pub direction: TagDirection,
}

/// DB から読み出した書き出し対象アイテムの情報。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceItem {
    pub item_id: i64,
    pub hash: String,
    pub ext: String,
    pub kind: MediaKind,
    pub source_name: String,
    pub trashed: bool,
    pub grid: Option<GridSetting>,
    pub frame_ms: Option<u32>,
}

/// DB からアイテムと格子設定を読み出す。見つからなければ `NotFound`。
pub fn load_item(conn: &Connection, item_id: i64) -> Result<SequenceItem> {
    let mut stmt = conn.prepare_cached(
        "SELECT i.hash, i.ext, i.kind, i.original_name, i.title, i.trashed_at IS NOT NULL,
                s.grid_json, s.frame_ms
         FROM items i
         LEFT JOIN asset_settings s ON s.item_id = i.id
         WHERE i.id = ?1",
    )?;
    let found = stmt
        .query_row([item_id], |row| {
            let hash: Vec<u8> = row.get(0)?;
            let original_name: String = row.get(3)?;
            let title: String = row.get(4)?;
            let source_name = if original_name.trim().is_empty() {
                title
            } else {
                original_name
            };
            Ok(SequenceItem {
                item_id,
                hash: crate::library::hex(&hash),
                ext: row.get(1)?,
                kind: row.get(2)?,
                source_name,
                trashed: row.get(5)?,
                grid: row
                    .get::<_, Option<String>>(6)?
                    .as_deref()
                    .and_then(grid_from_json),
                frame_ms: row
                    .get::<_, Option<i64>>(7)?
                    .and_then(|v| u32::try_from(v).ok()),
            })
        })
        .optional()?;
    found.ok_or_else(|| CoreError::NotFound(format!("アイテム {item_id}")))
}

/// UTF-8 の文字境界を壊さずに `max_bytes` バイト以内へ切り詰める。
fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// 単一ファイル名セグメント（接頭辞・タグ名・サブフォルダ名）を厳格にサニタイズする。
///
/// - NFC 正規化
/// - `/`, `\`, `:`, `*`, `?`, `"`, `<`, `>`, `|`, NUL, 制御文字を `_` に置換
/// - `..` を含む連続ドットを `_` に潰す
/// - 先頭・末尾の空白と `.` を除去（隠しファイルや `.` / `..` セグメントを禁止）
/// - UTF-8 文字境界で `max_bytes` 以内へ切り詰め、切り詰め後の末尾ドット・空白も除去
/// - 空または `_` / `.` のみになった場合は `fallback` を返す
pub fn sanitize_segment(raw: &str, fallback: &str, max_bytes: usize) -> String {
    let normalized = nfc(raw);
    let mut mapped = String::with_capacity(normalized.len());
    for c in normalized.chars() {
        if matches!(
            c,
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'
        ) || c.is_control()
        {
            mapped.push('_');
        } else {
            mapped.push(c);
        }
    }

    let trimmed_outer = mapped.trim_matches(|c: char| c.is_whitespace() || c == '.');

    // 2 つ以上連続するドット（`..`, `...` 等）を `_` に潰してパストラバーサル片を根絶する
    let mut collapsed = String::with_capacity(trimmed_outer.len());
    let mut dot_run = 0usize;
    for c in trimmed_outer.chars() {
        if c == '.' {
            dot_run += 1;
        } else {
            if dot_run == 1 {
                collapsed.push('.');
            } else if dot_run >= 2 {
                collapsed.push('_');
            }
            dot_run = 0;
            collapsed.push(c);
        }
    }
    if dot_run == 1 {
        collapsed.push('.');
    } else if dot_run >= 2 {
        collapsed.push('_');
    }

    let trimmed = collapsed.trim_matches(|c: char| c.is_whitespace() || c == '.');
    let capped = truncate_utf8_bytes(trimmed, max_bytes)
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.');

    if capped.is_empty()
        || capped == "."
        || capped == ".."
        || capped.chars().all(|c| c == '_' || c == '.')
    {
        return fallback.to_string();
    }
    capped.to_string()
}

/// 複数のタグ名をサニタイズし、衝突（大文字小文字差を含む：APFS 対策）を `_2`, `_3`, … で一意化する。
pub fn deduplicate_tag_segments<'a>(
    names: impl IntoIterator<Item = &'a str>,
    max_bytes: usize,
) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for raw in names {
        let base = sanitize_segment(raw, "tag", max_bytes);
        let key = base.to_lowercase();
        if seen.insert(key) {
            out.push(base);
            continue;
        }
        let mut n: u32 = 2;
        loop {
            let suffix = format!("_{n}");
            let room = max_bytes.saturating_sub(suffix.len());
            let head = truncate_utf8_bytes(&base, room)
                .trim_end_matches(|c: char| c.is_whitespace() || c == '.');
            let head = if head.is_empty() { "tag" } else { head };
            let candidate = format!("{head}{suffix}");
            if seen.insert(candidate.to_lowercase()) {
                out.push(candidate);
                break;
            }
            n = n.saturating_add(1);
        }
    }
    out
}

/// 出力ファイル名が `out_dir` の厳格な直接の子ファイル名であることを検証する。
pub fn is_strict_child_filename(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_FILENAME_BYTES {
        return false;
    }
    if name.starts_with('.') || name.ends_with('.') || name.ends_with(' ') || name.contains("..") {
        return false;
    }
    if name
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '\0') || c.is_control())
    {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(Component::Normal(_)), None)
    )
}

/// タグの範囲と向きから、書き出す元フレーム番号（0 始まり）の列を返す。
/// ピンポンは両端を重ねない（`timeline.ts` の `sequence` と同一規則）。
pub fn expand_tag_frames(frame_count: usize, tag: &AnimTag, order: TagFrameOrder) -> Vec<usize> {
    if frame_count == 0 {
        return Vec::new();
    }
    let lo = (tag.from.min(tag.to) as usize).min(frame_count - 1);
    let hi = (tag.from.max(tag.to) as usize).min(frame_count - 1);
    let up: Vec<usize> = (lo..=hi).collect();
    if order == TagFrameOrder::SourceOrder {
        return up;
    }
    match tag.direction {
        TagDirection::Forward => up,
        TagDirection::Reverse => up.into_iter().rev().collect(),
        TagDirection::PingPong => {
            if up.len() <= 2 {
                up
            } else {
                let mut out = up.clone();
                out.extend(up[1..up.len() - 1].iter().rev().copied());
                out
            }
        }
        TagDirection::PingPongReverse => {
            let mut down: Vec<usize> = up.iter().rev().copied().collect();
            if down.len() > 2 {
                down.extend(up[1..up.len() - 1].iter().copied());
            }
            down
        }
    }
}

fn effective_duration_ms(ms: u32) -> u32 {
    if ms == 0 {
        DEFAULT_FRAME_DURATION_MS
    } else {
        ms
    }
}

fn map_engine_err(err: EngineError) -> CoreError {
    match err {
        EngineError::Limit(m) => CoreError::TooLarge(m),
        EngineError::Unsupported(m) => CoreError::Unsupported(m),
        EngineError::Canceled => CoreError::Canceled,
        other => CoreError::Invalid(other.to_string()),
    }
}

fn try_zeroed(len: usize) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(len)
        .map_err(|_| CoreError::TooLarge(format!("{len} バイトの領域を確保できません")))?;
    buf.resize(len, 0);
    Ok(buf)
}

fn blit_bytes(
    dst: &mut [u8],
    dst_w: usize,
    (dx, dy): (usize, usize),
    src: &[u8],
    src_w: usize,
    (w, h): (usize, usize),
    bpp: usize,
) -> Result<()> {
    let row_bytes = w
        .checked_mul(bpp)
        .ok_or_else(|| CoreError::TooLarge("画像サイズが大きすぎます".into()))?;
    for y in 0..h {
        let s = (y * src_w)
            .checked_mul(bpp)
            .ok_or_else(|| CoreError::TooLarge("画像サイズが大きすぎます".into()))?;
        let d = ((dy + y) * dst_w + dx)
            .checked_mul(bpp)
            .ok_or_else(|| CoreError::TooLarge("画像サイズが大きすぎます".into()))?;
        let from = src
            .get(s..s + row_bytes)
            .ok_or_else(|| CoreError::Invalid("フレームの画素範囲が不正です".into()))?;
        dst.get_mut(d..d + row_bytes)
            .ok_or_else(|| CoreError::Invalid("フレームがキャンバスからはみ出しています".into()))?
            .copy_from_slice(from);
    }
    Ok(())
}

/// 1 フレームをキャンバス全体サイズの `Raster` へ正規化する。
/// キャンバスいっぱいのフレームは元 `Raster`（RGBA8 / Gray8 / Indexed8 等）を無変換でそのまま返す。
fn frame_to_canvas_raster(frame: &Frame, canvas: Size) -> Result<Raster> {
    if frame.offset == (IPoint { x: 0, y: 0 })
        && frame.px.width() == canvas.w
        && frame.px.height() == canvas.h
    {
        return Ok(frame.px.clone());
    }
    let ox = usize::try_from(frame.offset.x)
        .map_err(|_| CoreError::Invalid("フレームの位置が負です".into()))?;
    let oy = usize::try_from(frame.offset.y)
        .map_err(|_| CoreError::Invalid("フレームの位置が負です".into()))?;
    let (cw, ch) = (canvas.w as usize, canvas.h as usize);
    let (fw, fh) = (frame.px.width() as usize, frame.px.height() as usize);
    if ox.saturating_add(fw) > cw || oy.saturating_add(fh) > ch {
        return Err(CoreError::Invalid(
            "フレームがキャンバスからはみ出しています".into(),
        ));
    }

    let fmt = frame.px.format();
    if fmt.has_alpha() {
        let bpp = fmt.bytes_per_pixel();
        let len = cw
            .checked_mul(ch)
            .and_then(|p| p.checked_mul(bpp))
            .ok_or_else(|| CoreError::TooLarge("キャンバスが大きすぎます".into()))?;
        let mut out = try_zeroed(len)?;
        let src = frame.px.to_rows().map_err(map_engine_err)?;
        blit_bytes(&mut out, cw, (ox, oy), &src, fw, (fw, fh), bpp)?;
        return Raster::from_rows(canvas.w, canvas.h, fmt, None, &out).map_err(map_engine_err);
    }

    if fmt == PixelFormat::Indexed8
        && let Some(pal) = frame.px.palette()
        && let Some(trans_idx) = pal.colors.iter().position(|c| c[3] == 0)
        && let Ok(fill) = u8::try_from(trans_idx)
    {
        let len = cw
            .checked_mul(ch)
            .ok_or_else(|| CoreError::TooLarge("キャンバスが大きすぎます".into()))?;
        let mut out = Vec::new();
        out.try_reserve_exact(len)
            .map_err(|_| CoreError::TooLarge(format!("{len} バイトの領域を確保できません")))?;
        out.resize(len, fill);
        let src = frame.px.to_rows().map_err(map_engine_err)?;
        blit_bytes(&mut out, cw, (ox, oy), &src, fw, (fw, fh), 1)?;
        return Raster::from_rows(
            canvas.w,
            canvas.h,
            PixelFormat::Indexed8,
            Some(pal.as_ref().clone()),
            &out,
        )
        .map_err(map_engine_err);
    }

    if is_16(fmt) {
        let len = cw
            .checked_mul(ch)
            .and_then(|p| p.checked_mul(8))
            .ok_or_else(|| CoreError::TooLarge("キャンバスが大きすぎます".into()))?;
        let mut out = try_zeroed(len)?;
        let src_rows = frame.px.to_rows().map_err(map_engine_err)?;
        let bpp = fmt.bytes_per_pixel();
        let palette = frame.px.palette().map(|p| p.colors.as_slice());
        let src_row_bytes = fw
            .checked_mul(bpp)
            .ok_or_else(|| CoreError::TooLarge("フレームが大きすぎます".into()))?;
        for y in 0..fh {
            let src_off = y * src_row_bytes;
            let src_row = src_rows
                .get(src_off..src_off + src_row_bytes)
                .ok_or_else(|| CoreError::Invalid("フレームの画素範囲が不正です".into()))?;
            let dst_off = ((oy + y) * cw + ox) * 8;
            let dst_row = out.get_mut(dst_off..dst_off + fw * 8).ok_or_else(|| {
                CoreError::Invalid("フレームがキャンバスからはみ出しています".into())
            })?;
            let (dst_pixels, _) = dst_row.as_chunks_mut::<8>();
            for (src_px, dst_px) in src_row.chunks_exact(bpp).zip(dst_pixels.iter_mut()) {
                let rgba = read_rgba(fmt, palette, src_px).map_err(map_engine_err)?;
                for (ch_i, v) in rgba.into_iter().enumerate() {
                    let sample = u16::try_from(v).map_err(|_| {
                        CoreError::Invalid(format!("16 ビット画素値が範囲外です: {v}"))
                    })?;
                    dst_px[ch_i * 2..ch_i * 2 + 2].copy_from_slice(&sample.to_le_bytes());
                }
            }
        }
        return Raster::from_rows(canvas.w, canvas.h, PixelFormat::Rgba16, None, &out)
            .map_err(map_engine_err);
    }

    let len = cw
        .checked_mul(ch)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| CoreError::TooLarge("キャンバスが大きすぎます".into()))?;
    let mut out = try_zeroed(len)?;
    let src = to_rgba8_rows(&frame.px).map_err(map_engine_err)?;
    blit_bytes(&mut out, cw, (ox, oy), &src, fw, (fw, fh), 4)?;
    Raster::from_rows(canvas.w, canvas.h, PixelFormat::Rgba8, None, &out).map_err(map_engine_err)
}

/// 書き出し予定の 1 フレームの軽量記述（`Raster` は Phase 1 で 1 枚ずつ生成・即解放する）。
enum FrameSource {
    Animated { src_idx: usize },
    Grid { src_idx: usize, rect: IRect },
}

impl FrameSource {
    fn source_frame(&self) -> u32 {
        let idx = match *self {
            Self::Animated { src_idx } | Self::Grid { src_idx, .. } => src_idx,
        };
        u32::try_from(idx).unwrap_or(u32::MAX)
    }

    fn rect(&self) -> Option<IRect> {
        match *self {
            Self::Animated { .. } => None,
            Self::Grid { rect, .. } => Some(rect),
        }
    }
}

struct PlannedFrame {
    file_name: String,
    source: FrameSource,
    duration_ms: u32,
}

/// 書き出し全体の軽量計画（画素データを保持しない）。
struct SequencePlan {
    width: u32,
    height: u32,
    meta: ImageMeta,
    frames: Vec<PlannedFrame>,
    tags: Vec<SidecarTag>,
    skipped_empty_count: u32,
}

/// Phase 1 で 1 フレームずつ画素を取り出すための元データ参照。
enum RasterSource<'a> {
    Animated(&'a Frames),
    Grid(Raster),
}

impl RasterSource<'_> {
    fn extract(&self, source: &FrameSource) -> Result<Raster> {
        match (self, source) {
            (Self::Animated(fr), FrameSource::Animated { src_idx }) => {
                frame_to_canvas_raster(&fr.frames()[*src_idx], fr.canvas())
            }
            (Self::Grid(src_px), FrameSource::Grid { rect, .. }) => slice_grid_cell(src_px, *rect),
            _ => Err(CoreError::Invalid(
                "書き出し元データの種類が一致しません".into(),
            )),
        }
    }
}

fn slice_grid_cell(src_px: &Raster, rect: IRect) -> Result<Raster> {
    src_px
        .derive(rect.w, rect.h, &NoMonitor, |tile, out| {
            src_px.read_rect(
                IRect::new(rect.x + tile.x, rect.y + tile.y, tile.w, tile.h),
                out,
            )
        })
        .map_err(map_engine_err)
}

/// 格子セルの矩形を行優先で最大 `limit`（上限 [`MAX_SEQUENCE_FRAMES`]）件だけ生成する。
/// 全セル配列を先に確保しないため、`4096×4096` の `1×1` 格子＋`count: Some(1)` でもメモリを浪費しない。
fn take_grid_rects(grid: &GridSetting, w: u32, h: u32, limit: usize) -> Vec<IRect> {
    let g = grid.engine_grid();
    let nx = cells_on_axis(u64::from(w), g.offset_x, g.cell_w, g.gap_x);
    let ny = cells_on_axis(u64::from(h), g.offset_y, g.cell_h, g.gap_y);
    let (px, py) = (
        i64::from(g.cell_w) + i64::from(g.gap_x),
        i64::from(g.cell_h) + i64::from(g.gap_y),
    );
    let cap = limit.min(MAX_SEQUENCE_FRAMES);
    let mut out = Vec::with_capacity(cap);
    'rows: for y in 0..ny as i64 {
        for x in 0..nx as i64 {
            if out.len() >= cap {
                break 'rows;
            }
            out.push(IRect::new(
                i64::from(g.offset_x) + x * px,
                i64::from(g.offset_y) + y * py,
                g.cell_w,
                g.cell_h,
            ));
        }
    }
    out
}

fn single_frame_meta(base: &ImageMeta) -> ImageMeta {
    ImageMeta {
        icc: base.icc.clone(),
        dpi: base.dpi,
        ..ImageMeta::default()
    }
}

fn format_frame_filename(
    prefix: &str,
    tag: Option<&str>,
    index_1based: usize,
    digits: u8,
) -> String {
    let width = usize::from(digits.clamp(MIN_DIGITS, MAX_DIGITS));
    match tag {
        Some(tag_seg) => format!("{prefix}_{tag_seg}_{index_1based:0width$}.png"),
        None => format!("{prefix}_{index_1based:0width$}.png"),
    }
}

fn build_animated_plan(
    fr: &Frames,
    prefix: &str,
    digits: u8,
    scope: &SequenceScope,
    tag_order: TagFrameOrder,
) -> Result<SequencePlan> {
    let total_src = fr.frames().len();
    if total_src == 0 {
        return Err(CoreError::Invalid("書き出すフレームがありません".into()));
    }
    let canvas = fr.canvas();
    let frame_meta = single_frame_meta(&fr.meta);
    let mut planned = Vec::new();
    let mut sidecar_tags = Vec::new();

    match scope {
        SequenceScope::AllFrames => {
            if total_src > MAX_SEQUENCE_FRAMES {
                return Err(CoreError::TooLarge(format!(
                    "書き出すフレーム数（{total_src}）が上限（{MAX_SEQUENCE_FRAMES}）を超えています"
                )));
            }
            planned.reserve(total_src);
            for (i, frame) in fr.frames().iter().enumerate() {
                planned.push(PlannedFrame {
                    file_name: format_frame_filename(prefix, None, i + 1, digits),
                    source: FrameSource::Animated { src_idx: i },
                    duration_ms: effective_duration_ms(frame.duration_ms),
                });
            }
            let max_idx = u32::try_from(total_src.saturating_sub(1)).unwrap_or(u32::MAX);
            for tag in &fr.meta.tags {
                let from = tag.from.min(tag.to).min(max_idx);
                let to = tag.from.max(tag.to).min(max_idx);
                sidecar_tags.push(SidecarTag {
                    name: tag.name.clone(),
                    from,
                    to,
                    direction: tag.direction,
                });
            }
        }
        SequenceScope::Tag { name } => {
            let tag = fr
                .meta
                .tags
                .iter()
                .find(|t| t.name == *name)
                .ok_or_else(|| CoreError::Invalid(format!("タグ「{name}」が見つかりません")))?;
            let indices = expand_tag_frames(total_src, tag, tag_order);
            if indices.is_empty() {
                return Err(CoreError::Invalid(
                    "タグに書き出すフレームがありません".into(),
                ));
            }
            if indices.len() > MAX_SEQUENCE_FRAMES {
                return Err(CoreError::TooLarge(format!(
                    "書き出すフレーム数（{}）が上限（{MAX_SEQUENCE_FRAMES}）を超えています",
                    indices.len()
                )));
            }
            let tag_seg = sanitize_segment(&tag.name, "tag", MAX_SEGMENT_BYTES);
            planned.reserve(indices.len());
            for (i, src_idx) in indices.iter().copied().enumerate() {
                let frame = &fr.frames()[src_idx];
                planned.push(PlannedFrame {
                    file_name: format_frame_filename(prefix, Some(&tag_seg), i + 1, digits),
                    source: FrameSource::Animated { src_idx },
                    duration_ms: effective_duration_ms(frame.duration_ms),
                });
            }
            sidecar_tags.push(SidecarTag {
                name: tag.name.clone(),
                from: 0,
                to: u32::try_from(planned.len() - 1).unwrap_or(u32::MAX),
                direction: match tag_order {
                    TagFrameOrder::ExpandDirection => TagDirection::Forward,
                    TagFrameOrder::SourceOrder => tag.direction,
                },
            });
        }
        SequenceScope::AllTags => {
            if fr.meta.tags.is_empty() {
                return Err(CoreError::Invalid(
                    "このファイルには書き出せるタグがありません".into(),
                ));
            }
            let tag_segments = deduplicate_tag_segments(
                fr.meta.tags.iter().map(|t| t.name.as_str()),
                MAX_SEGMENT_BYTES,
            );
            let mut planned_total = 0usize;
            let mut per_tag: Vec<(&AnimTag, &str, Vec<usize>)> =
                Vec::with_capacity(fr.meta.tags.len());
            for (tag, seg) in fr.meta.tags.iter().zip(tag_segments.iter()) {
                let indices = expand_tag_frames(total_src, tag, tag_order);
                planned_total = planned_total.saturating_add(indices.len());
                if planned_total > MAX_SEQUENCE_FRAMES {
                    return Err(CoreError::TooLarge(format!(
                        "書き出すフレーム数が上限（{MAX_SEQUENCE_FRAMES}）を超えています"
                    )));
                }
                per_tag.push((tag, seg.as_str(), indices));
            }
            if planned_total == 0 {
                return Err(CoreError::Invalid("書き出すフレームがありません".into()));
            }
            planned.reserve(planned_total);
            for (tag, seg, indices) in per_tag {
                let start_idx = planned.len();
                for (local_i, src_idx) in indices.iter().copied().enumerate() {
                    let frame = &fr.frames()[src_idx];
                    planned.push(PlannedFrame {
                        file_name: format_frame_filename(prefix, Some(seg), local_i + 1, digits),
                        source: FrameSource::Animated { src_idx },
                        duration_ms: effective_duration_ms(frame.duration_ms),
                    });
                }
                if !indices.is_empty() {
                    sidecar_tags.push(SidecarTag {
                        name: tag.name.clone(),
                        from: u32::try_from(start_idx).unwrap_or(u32::MAX),
                        to: u32::try_from(planned.len() - 1).unwrap_or(u32::MAX),
                        direction: match tag_order {
                            TagFrameOrder::ExpandDirection => TagDirection::Forward,
                            TagFrameOrder::SourceOrder => tag.direction,
                        },
                    });
                }
            }
        }
    }

    Ok(SequencePlan {
        width: canvas.w,
        height: canvas.h,
        meta: frame_meta,
        frames: planned,
        tags: sidecar_tags,
        skipped_empty_count: 0,
    })
}

fn build_grid_plan(
    value: &Value,
    grid: &GridSetting,
    frame_ms: Option<u32>,
    prefix: &str,
    digits: u8,
    skip_empty_cells: bool,
) -> Result<(SequencePlan, Raster)> {
    let (src_px, src_meta) = match value {
        Value::Image(img) => (img.px.clone(), img.meta.clone()),
        Value::Frames(fr) => (
            frame_to_canvas_raster(fr.first(), fr.canvas())?,
            fr.meta.clone(),
        ),
        Value::Audio(_) | Value::Font(_) | Value::Lut(_) => {
            return Err(CoreError::Invalid("画像ではありません".into()));
        }
    };
    let (w, h) = (src_px.width(), src_px.height());
    validate_grid(grid, Some((w, h))).map_err(CoreError::Invalid)?;

    let total_cells = grid.cells(w, h);
    let limit = grid.count.map_or(total_cells, u64::from).min(total_cells);
    if limit == 0 {
        return Err(CoreError::Invalid("格子にセルが 1 つもありません".into()));
    }
    if limit > MAX_SEQUENCE_FRAMES as u64 {
        return Err(CoreError::TooLarge(format!(
            "書き出すセル数（{limit}）が上限（{MAX_SEQUENCE_FRAMES}）を超えています"
        )));
    }

    let rects = take_grid_rects(grid, w, h, limit as usize);
    let duration_ms = effective_duration_ms(frame_ms.unwrap_or(0));
    let mut planned = Vec::with_capacity(rects.len());
    let mut skipped_empty_count: u32 = 0;

    for (src_idx, rect) in rects.into_iter().enumerate() {
        if skip_empty_cells {
            // 1 セルだけ切り出して透明判定し、即座にドロップしてメモリ消費を抑える
            let cell_px = slice_grid_cell(&src_px, rect)?;
            let is_empty = opaque_bounds(&cell_px, 0, &NoMonitor)
                .map_err(map_engine_err)?
                .is_none();
            drop(cell_px);
            if is_empty {
                skipped_empty_count = skipped_empty_count.saturating_add(1);
                continue;
            }
        }
        let out_idx = planned.len() + 1;
        planned.push(PlannedFrame {
            file_name: format_frame_filename(prefix, None, out_idx, digits),
            source: FrameSource::Grid { src_idx, rect },
            duration_ms,
        });
    }

    if planned.is_empty() {
        return Err(CoreError::Invalid(
            "すべてのセルが透明のため書き出すフレームがありません".into(),
        ));
    }

    Ok((
        SequencePlan {
            width: grid.cell_w,
            height: grid.cell_h,
            meta: single_frame_meta(&src_meta),
            frames: planned,
            tags: Vec::new(),
            skipped_empty_count,
        },
        src_px,
    ))
}

/// 書き出し前の形から上限とメモリ見積もりを確認する（デコード前に極端な格子を遮断する）。
fn precheck_shape(shape: &Shape, mode: &PngSequenceMode, grid: Option<&GridSetting>) -> Result<()> {
    let side = |d: Dim| {
        u32::try_from(d.max()).map_err(|_| CoreError::TooLarge(format!("{} 画素", d.max())))
    };
    match mode {
        PngSequenceMode::Grid { .. } => {
            let Some(g) = grid else {
                return Err(CoreError::Invalid("格子が設定されていません".into()));
            };
            let (w, h) = match shape {
                Shape::Image { w, h, .. } | Shape::Frames { w, h, .. } => (side(*w)?, side(*h)?),
                Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => {
                    return Err(CoreError::Invalid("画像ではありません".into()));
                }
            };
            validate_grid(g, Some((w, h))).map_err(CoreError::Invalid)?;
            let total_cells = g.cells(w, h);
            let limit = g.count.map_or(total_cells, u64::from).min(total_cells);
            if limit > MAX_SEQUENCE_FRAMES as u64 {
                return Err(CoreError::TooLarge(format!(
                    "書き出すセル数（{limit}）が上限（{MAX_SEQUENCE_FRAMES}）を超えています"
                )));
            }
            Ok(())
        }
        PngSequenceMode::Animated { scope, .. } => match shape {
            Shape::Frames { count, .. } => {
                let n = usize::try_from(count.max()).unwrap_or(usize::MAX);
                if n == 0 {
                    return Err(CoreError::Invalid("書き出すフレームがありません".into()));
                }
                if matches!(scope, SequenceScope::AllFrames) && n > MAX_SEQUENCE_FRAMES {
                    return Err(CoreError::TooLarge(format!(
                        "書き出すフレーム数（{n}）が上限（{MAX_SEQUENCE_FRAMES}）を超えています"
                    )));
                }
                Ok(())
            }
            Shape::Image { .. } => Err(CoreError::Invalid(
                "アニメーションではない静止画です（格子を設定するとスプライトシートとして書き出せます）"
                    .into(),
            )),
            Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => {
                Err(CoreError::Invalid("画像ではありません".into()))
            }
        },
    }
}

fn estimate_memory(shape: &Shape, decode_work: u64) -> u64 {
    let value = shape.value_bytes();
    let frame_work = match shape {
        Shape::Image { w, h, fmt } | Shape::Frames { w, h, fmt, .. } => {
            let work_bpp: u64 = if is_16(*fmt) {
                8
            } else {
                (fmt.bytes_per_pixel() as u64).max(4)
            };
            w.max()
                .saturating_mul(h.max())
                .saturating_mul(work_bpp)
                .saturating_mul(4)
        }
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => 0,
    };
    value
        .saturating_add(decode_work)
        .max(value.saturating_add(frame_work))
}

fn acquire_budget(budget: &Arc<MemoryBudget>, bytes: u64) -> Result<Lease> {
    if bytes > budget.total() {
        return Err(CoreError::TooLarge(format!(
            "メモリの予算を超えます（{bytes} バイト。予算は {} バイト）",
            budget.total()
        )));
    }
    match budget.try_acquire(bytes, Class::Interactive) {
        Ok(Some(lease)) => Ok(lease),
        Ok(None) => Err(CoreError::Busy(format!("{bytes} バイトを確保できません"))),
        Err(err) => Err(CoreError::Busy(err.to_string())),
    }
}

/// 書き出し先ディレクトリを検証して正規化パスを返す。
fn resolve_dest_dir(
    dest_dir: &Path,
    library_root: Option<&Path>,
    prefix: &str,
    create_subfolder: bool,
) -> Result<(PathBuf, bool)> {
    if !dest_dir.is_absolute() {
        return Err(CoreError::Invalid(
            "書き出し先は絶対パスで指定してください".into(),
        ));
    }
    let meta = std::fs::symlink_metadata(dest_dir)
        .map_err(|_| CoreError::Invalid("書き出し先のフォルダが見つかりません".into()))?;
    if meta.file_type().is_symlink() {
        return Err(CoreError::Invalid(
            "シンボリックリンクのフォルダには書き出せません".into(),
        ));
    }
    if !meta.file_type().is_dir() {
        return Err(CoreError::Invalid(
            "書き出し先がフォルダではありません".into(),
        ));
    }
    let dest_canon = std::fs::canonicalize(dest_dir)
        .map_err(|_| CoreError::Invalid("書き出し先のフォルダが見つかりません".into()))?;
    let root_canon = match library_root {
        Some(root) => Some(std::fs::canonicalize(root).map_err(|err| {
            CoreError::Invalid(format!(
                "ライブラリの場所を確認できないため書き出せません: {err}"
            ))
        })?),
        None => None,
    };
    if let Some(ref rc) = root_canon
        && crate::project::within(rc, &dest_canon)
    {
        return Err(CoreError::Invalid(
            "ライブラリの中には書き出せません。ほかのフォルダを選んでください".into(),
        ));
    }

    if !create_subfolder {
        return Ok((dest_canon, false));
    }

    if !is_strict_child_filename(prefix) {
        return Err(CoreError::Invalid("サブフォルダ名が不正です".into()));
    }
    let sub = dest_canon.join(prefix);
    match std::fs::symlink_metadata(&sub) {
        Ok(sub_meta) => {
            if sub_meta.file_type().is_symlink() {
                return Err(CoreError::Invalid(format!(
                    "シンボリックリンクには書き出せません: {prefix}"
                )));
            }
            if !sub_meta.file_type().is_dir() {
                return Err(CoreError::Conflict(format!(
                    "書き出し先に同名のファイルがすでにあります: {prefix}"
                )));
            }
            let sub_canon = std::fs::canonicalize(&sub).map_err(|_| {
                CoreError::Invalid("書き出し先のサブフォルダを確認できません".into())
            })?;
            if let Some(ref rc) = root_canon
                && crate::project::within(rc, &sub_canon)
            {
                return Err(CoreError::Invalid(
                    "ライブラリの中には書き出せません。ほかのフォルダを選んでください".into(),
                ));
            }
            Ok((sub_canon, false))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if let Some(ref rc) = root_canon {
                let same_parent_and_case_match = rc.parent().is_some_and(|rp| {
                    crate::project::within(rp, &dest_canon)
                        && crate::project::within(&dest_canon, rp)
                }) && rc
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.eq_ignore_ascii_case(prefix));
                if crate::project::within(rc, &sub) || same_parent_and_case_match {
                    return Err(CoreError::Invalid(
                        "ライブラリの中には書き出せません。ほかのフォルダを選んでください".into(),
                    ));
                }
            }
            Ok((sub, true))
        }
        Err(err) => Err(CoreError::Io(err)),
    }
}

/// 書き出し対象 1 ファイルの検証済み情報。
struct PlannedTarget {
    file_name: String,
    path: PathBuf,
}

/// 出力ファイル一覧を事前検証する（直接子チェック・内部重複禁止・シンボリックリンク拒否・衝突検査）。
fn preflight_targets(
    out_dir: &Path,
    out_dir_exists: bool,
    file_names: &[String],
    overwrite: bool,
) -> Result<Vec<PlannedTarget>> {
    let mut seen_lower: HashSet<String> = HashSet::with_capacity(file_names.len());
    let mut targets = Vec::with_capacity(file_names.len());
    for file_name in file_names {
        if !is_strict_child_filename(file_name) {
            return Err(CoreError::Invalid(format!(
                "書き出しファイル名が不正です: {file_name}"
            )));
        }
        if !seen_lower.insert(file_name.to_lowercase()) {
            return Err(CoreError::Conflict(format!(
                "書き出しファイル名が重複しています: {file_name}"
            )));
        }
        let path = out_dir.join(file_name);
        if path.parent() != Some(out_dir) {
            return Err(CoreError::Invalid(format!(
                "書き出し先がフォルダの外に出ます: {file_name}"
            )));
        }
        if out_dir_exists {
            match std::fs::symlink_metadata(&path) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(CoreError::Invalid(format!(
                            "シンボリックリンクには書き出せません: {file_name}"
                        )));
                    }
                    if !meta.file_type().is_file() {
                        return Err(CoreError::Invalid(format!(
                            "同名のフォルダがすでにあります: {file_name}"
                        )));
                    }
                    if !overwrite {
                        return Err(CoreError::Conflict(format!(
                            "書き出し先に同名のファイルがすでにあります: {file_name}"
                        )));
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(CoreError::Io(err)),
            }
        }
        targets.push(PlannedTarget {
            file_name: file_name.clone(),
            path,
        });
    }
    Ok(targets)
}

/// テスト用フック：ステージングまたはコミットの途中で失敗を注入する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum CommitPhase {
    Stage(usize),
    Commit(usize),
}

fn compute_fps(frames: &[PlannedFrame]) -> f64 {
    if frames.is_empty() {
        return 0.0;
    }
    let total_ms: u64 = frames.iter().map(|f| u64::from(f.duration_ms)).sum();
    if total_ms == 0 {
        return 0.0;
    }
    let raw = (frames.len() as f64) * 1000.0 / (total_ms as f64);
    (raw * 100.0).round() / 100.0
}

fn build_sidecar(source_name: &str, plan: &SequencePlan) -> SequenceSidecar {
    let frames = plan
        .frames
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let rect = f.source.rect();
            SidecarFrame {
                index: u32::try_from(i).unwrap_or(u32::MAX),
                file: f.file_name.clone(),
                duration_ms: f.duration_ms,
                source_frame: f.source.source_frame(),
                x: rect.and_then(|r| u32::try_from(r.x).ok()),
                y: rect.and_then(|r| u32::try_from(r.y).ok()),
                w: rect.map(|r| r.w),
                h: rect.map(|r| r.h),
            }
        })
        .collect();
    SequenceSidecar {
        schema: SIDECAR_SCHEMA_VERSION,
        source_name: source_name.to_string(),
        width: plan.width,
        height: plan.height,
        frame_count: u32::try_from(plan.frames.len()).unwrap_or(u32::MAX),
        fps: compute_fps(&plan.frames),
        frames,
        tags: plan.tags.clone(),
    }
}

fn unique_dot_path(out_dir: &Path, idx: usize, ext: &str) -> PathBuf {
    let pid = std::process::id();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    out_dir.join(format!(".kura-seq-{pid}-{seq}-{idx}.{ext}"))
}

fn write_temp_file(out_dir: &Path, idx: usize, bytes: &[u8]) -> Result<PathBuf> {
    let temp_path = unique_dot_path(out_dir, idx, "part");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)?;
    if let Err(err) = file.write_all(bytes).and_then(|()| file.flush()) {
        drop(file);
        let _ = std::fs::remove_file(&temp_path);
        return Err(CoreError::Io(err));
    }
    Ok(temp_path)
}

fn is_hard_link_unsupported(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(target_os = "macos")]
    if matches!(err.raw_os_error(), Some(45 | 78 | 102)) {
        // ENOTSUP (45) | ENOSYS (78) | EOPNOTSUPP (102)
        return true;
    }
    #[cfg(target_os = "linux")]
    if matches!(err.raw_os_error(), Some(1 | 38 | 95)) {
        // EPERM (1) | ENOSYS (38) | EOPNOTSUPP (95)
        return true;
    }
    false
}

fn classify_existing_conflict(target: &PlannedTarget) -> CoreError {
    match std::fs::symlink_metadata(&target.path) {
        Ok(meta) if meta.file_type().is_symlink() => CoreError::Invalid(format!(
            "シンボリックリンクには書き出せません: {}",
            target.file_name
        )),
        Ok(meta) if !meta.file_type().is_file() => CoreError::Invalid(format!(
            "同名のフォルダがすでにあります: {}",
            target.file_name
        )),
        _ => CoreError::Conflict(format!(
            "書き出し先に同名のファイルがすでにあります: {}",
            target.file_name
        )),
    }
}

/// 既存ファイルやシンボリックリンクを決して置換せずに一時ファイルを本番パスへ確定する（TOCTOU 排除）。
/// 成功時は `temp_path` を削除済み、失敗時は `temp_path` を残したまま返す。
fn commit_non_replacing(temp_path: &Path, target: &PlannedTarget) -> Result<()> {
    match std::fs::hard_link(temp_path, &target.path) {
        Ok(()) => {
            let _ = std::fs::remove_file(temp_path);
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(classify_existing_conflict(target))
        }
        Err(err) if is_hard_link_unsupported(&err) => {
            // exFAT / FAT32 等 hard_link 非対応ボリューム向けフォールバック（O_CREAT|O_EXCL で非置換保証）
            let mut src = std::fs::File::open(temp_path)?;
            let mut dst = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target.path)
            {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(classify_existing_conflict(target));
                }
                Err(e) => return Err(CoreError::Io(e)),
            };
            if let Err(copy_err) = std::io::copy(&mut src, &mut dst).and_then(|_| dst.flush()) {
                drop(dst);
                let _ = std::fs::remove_file(&target.path);
                return Err(CoreError::Io(copy_err));
            }
            drop(src);
            drop(dst);
            let _ = std::fs::remove_file(temp_path);
            Ok(())
        }
        Err(err) => Err(CoreError::Io(err)),
    }
}

struct WriteOptions<'a> {
    out_dir: &'a Path,
    need_create_subfolder: bool,
    source_name: &'a str,
    prefix: &'a str,
    overwrite: bool,
    write_json_sidecar: bool,
}

/// ストリーミングステージングと 2 相原子的コミットを実行する。
/// 途中失敗時は残余 `.part` と新規作成ファイルを削除し、退避済み `.bak` を元のパスへ完全復元する。
fn write_plan_atomically(
    opts: &WriteOptions<'_>,
    plan: SequencePlan,
    raster_source: &RasterSource<'_>,
    codecs: &CodecSet,
    mut hook: Option<&mut dyn FnMut(CommitPhase) -> Result<()>>,
) -> Result<PngSequenceResult> {
    let out_dir = opts.out_dir;
    let need_create_subfolder = opts.need_create_subfolder;
    let source_name = opts.source_name;
    let prefix = opts.prefix;
    let overwrite = opts.overwrite;
    let write_json_sidecar = opts.write_json_sidecar;
    let sidecar_name = write_json_sidecar.then(|| format!("{prefix}.json"));
    let mut planned_names: Vec<String> = plan.frames.iter().map(|f| f.file_name.clone()).collect();
    if let Some(ref json_name) = sidecar_name {
        planned_names.push(json_name.clone());
    }

    let targets = preflight_targets(out_dir, !need_create_subfolder, &planned_names, overwrite)?;

    let sidecar_bytes = if write_json_sidecar {
        let sidecar = build_sidecar(source_name, &plan);
        Some(serde_json::to_vec_pretty(&sidecar)?)
    } else {
        None
    };

    let created_subfolder = if need_create_subfolder {
        std::fs::create_dir(out_dir)?;
        true
    } else {
        false
    };

    // Phase 1: 1 フレーム／1 セルずつ PNG エンコードして一時ファイルへ書き出し、直後に Raster を解放する
    let mut staged: Vec<(PathBuf, PlannedTarget)> = Vec::with_capacity(targets.len());
    let mut target_iter = targets.into_iter();
    let frame_count = u32::try_from(plan.frames.len()).unwrap_or(u32::MAX);
    let skipped_empty_count = plan.skipped_empty_count;
    let frame_meta = plan.meta;

    let stage_result: Result<()> = (|| {
        for (idx, frame) in plan.frames.into_iter().enumerate() {
            if let Some(h) = hook.as_deref_mut() {
                h(CommitPhase::Stage(idx))?;
            }
            let raster = raster_source.extract(&frame.source)?;
            let image = Value::Image(Arc::new(Image {
                px: raster,
                meta: frame_meta.clone(),
            }));
            let (png_bytes, _) = codecs
                .encode_bytes(&image, "png", &serde_json::json!({}), &NoMonitor)
                .map_err(map_engine_err)?;
            drop(image);
            let temp_path = write_temp_file(out_dir, idx, &png_bytes)?;
            drop(png_bytes);
            let target = target_iter
                .next()
                .ok_or_else(|| CoreError::Invalid("書き出し計画が一致しません".into()))?;
            staged.push((temp_path, target));
        }

        if let Some(json_bytes) = sidecar_bytes {
            let idx = staged.len();
            if let Some(h) = hook.as_deref_mut() {
                h(CommitPhase::Stage(idx))?;
            }
            let temp_path = write_temp_file(out_dir, idx, &json_bytes)?;
            let target = target_iter.next().ok_or_else(|| {
                CoreError::Invalid("サイドカーの書き出し計画が一致しません".into())
            })?;
            staged.push((temp_path, target));
        }
        Ok(())
    })();

    if let Err(err) = stage_result {
        for (temp, _) in &staged {
            let _ = std::fs::remove_file(temp);
        }
        if created_subfolder {
            let _ = std::fs::remove_dir(out_dir);
        }
        return Err(err);
    }

    // Phase 2: 非置換コミット（overwrite=false）または .bak 退避付き置換（overwrite=true）
    let mut newly_created: Vec<PathBuf> = Vec::new();
    let mut backups: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut temp_consumed: Vec<bool> = vec![false; staged.len()];
    let mut written_files: Vec<String> = Vec::with_capacity(staged.len());
    let mut sidecar_path: Option<PathBuf> = None;

    let commit_result: Result<()> = (|| {
        for (idx, (temp_path, target)) in staged.iter().enumerate() {
            if let Some(h) = hook.as_deref_mut() {
                h(CommitPhase::Commit(idx))?;
            }

            if !overwrite {
                commit_non_replacing(temp_path, target)?;
                temp_consumed[idx] = true;
                newly_created.push(target.path.clone());
            } else {
                match std::fs::symlink_metadata(&target.path) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(CoreError::Invalid(format!(
                                "シンボリックリンクには書き出せません: {}",
                                target.file_name
                            )));
                        }
                        if !meta.file_type().is_file() {
                            return Err(CoreError::Invalid(format!(
                                "同名のフォルダがすでにあります: {}",
                                target.file_name
                            )));
                        }
                        let bak_path = unique_dot_path(out_dir, idx, "bak");
                        std::fs::rename(&target.path, &bak_path)?;
                        backups.push((bak_path, target.path.clone()));
                        std::fs::rename(temp_path, &target.path)?;
                        temp_consumed[idx] = true;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        commit_non_replacing(temp_path, target)?;
                        temp_consumed[idx] = true;
                        newly_created.push(target.path.clone());
                    }
                    Err(err) => return Err(CoreError::Io(err)),
                }
            }

            if sidecar_name.as_deref() == Some(target.file_name.as_str()) {
                sidecar_path = Some(target.path.clone());
            } else {
                written_files.push(target.file_name.clone());
            }
        }
        Ok(())
    })();

    if let Err(err) = commit_result {
        for (idx, (temp, _)) in staged.iter().enumerate() {
            if !temp_consumed[idx] {
                let _ = std::fs::remove_file(temp);
            }
        }
        for path in newly_created.iter().rev() {
            let _ = std::fs::remove_file(path);
        }
        let mut restore_failures: Vec<String> = Vec::new();
        for (bak, orig) in backups.iter().rev() {
            if let Err(restore_err) = std::fs::rename(bak, orig) {
                restore_failures.push(format!(
                    "{} -> {}: {restore_err}",
                    bak.display(),
                    orig.display()
                ));
            }
        }
        if created_subfolder {
            let _ = std::fs::remove_dir(out_dir);
        }
        if !restore_failures.is_empty() {
            return Err(CoreError::Io(std::io::Error::other(format!(
                "{err}（さらにロールバック復元にも失敗: {}）",
                restore_failures.join("; ")
            ))));
        }
        return Err(err);
    }

    // 全件コミット完了後にのみ退避ファイルを削除する
    for (bak, _) in &backups {
        let _ = std::fs::remove_file(bak);
    }

    Ok(PngSequenceResult {
        output_dir: out_dir.to_path_buf(),
        written_files,
        frame_count,
        skipped_empty_count,
        sidecar_path,
    })
}

/// ライブラリからアイテムを読み出し、連番 PNG と任意の JSON サイドカーを書き出す。
pub fn export_png_sequence(
    conn: &Connection,
    layout: &Layout,
    engine: &EngineServices,
    request: &PngSequenceRequest,
) -> Result<PngSequenceResult> {
    let item = load_item(conn, request.item_id)?;
    export_item_with_hook(layout, engine, &item, request, None)
}

/// 読み出し済みアイテム情報とレイアウトを使って連番 PNG を書き出す（DB 接続を保持せずに実行できる）。
pub fn export_loaded_item(
    layout: &Layout,
    engine: &EngineServices,
    item: &SequenceItem,
    request: &PngSequenceRequest,
) -> Result<PngSequenceResult> {
    export_item_with_hook(layout, engine, item, request, None)
}

pub(crate) fn export_item_with_hook(
    layout: &Layout,
    engine: &EngineServices,
    item: &SequenceItem,
    request: &PngSequenceRequest,
    hook: Option<&mut dyn FnMut(CommitPhase) -> Result<()>>,
) -> Result<PngSequenceResult> {
    if item.trashed {
        return Err(CoreError::Invalid(
            "ゴミ箱の中のアイテムは書き出せません".into(),
        ));
    }
    if item.kind != MediaKind::Image {
        return Err(CoreError::Invalid(
            "画像以外のアイテムは連番 PNG で書き出せません".into(),
        ));
    }
    if !(MIN_DIGITS..=MAX_DIGITS).contains(&request.digits) {
        return Err(CoreError::Invalid(format!(
            "ゼロ埋め桁数は {MIN_DIGITS}〜{MAX_DIGITS} の範囲で指定してください"
        )));
    }

    let prefix = sanitize_segment(&request.prefix, "frame", MAX_SEGMENT_BYTES);
    let (out_dir, need_create_subfolder) = resolve_dest_dir(
        &request.dest_dir,
        Some(layout.root()),
        &prefix,
        request.create_subfolder,
    )?;

    let hash = parse_hex32(&item.hash)
        .ok_or_else(|| CoreError::NotFound(format!("アイテム {} の内容", item.item_id)))?;
    let source = layout.content_path(&hash, &item.ext);
    let file_len = std::fs::metadata(&source)
        .map_err(|_| CoreError::NotFound(source.display().to_string()))?
        .len();
    let format = format_id(&item.ext)
        .ok_or_else(|| CoreError::Unsupported(format!("形式 {} は読み込めません", item.ext)))?;

    let runtime = engine.runtime()?;
    let codecs = engine.codecs();
    let (opts, limits) = (DecodeOptions::default(), Limits::default());
    // シェイプ検査の段ごとに作業メモリを予算予約してからヘッダ／メタ情報を読む
    let mut shape_lease: Option<Lease> = None;
    let mut shape_budget_err: Option<CoreError> = None;
    let shape_read = runtime.preview(|_| {
        codecs.shape_path_staged(
            &source,
            format,
            &opts,
            &limits,
            &NoMonitor,
            None,
            &mut |stage| {
                shape_lease = None;
                match acquire_budget(runtime.budget(), stage.shape_bytes) {
                    Ok(lease) => {
                        shape_lease = Some(lease);
                        Ok(())
                    }
                    Err(err) => {
                        shape_budget_err = Some(err);
                        Err(EngineError::Canceled)
                    }
                }
            },
        )
    });
    drop(shape_lease);
    if let Some(err) = shape_budget_err {
        return Err(err);
    }
    let (shape, _) = shape_read.map_err(map_engine_err)?;
    precheck_shape(&shape, &request.mode, item.grid.as_ref())?;

    let need = estimate_memory(
        &shape,
        codecs.decode_file_work_bytes(format, &shape, file_len),
    );
    let _lease = acquire_budget(runtime.budget(), need)?;

    let value = runtime.preview(|_| {
        let (value, _) = codecs
            .decode_path(&source, format, &opts, &limits, &NoMonitor)
            .map_err(map_engine_err)?;
        Ok::<Value, CoreError>(value)
    })?;

    export_value_with_hook(
        &value,
        &item.source_name,
        item.grid.as_ref(),
        item.frame_ms,
        &out_dir,
        need_create_subfolder,
        &prefix,
        request,
        &codecs,
        hook,
    )
}

/// デコード済みの `Value` から連番 PNG を書き出す内部入口（単体テスト・直接呼び出し兼用）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn export_value_with_hook(
    value: &Value,
    source_name: &str,
    grid: Option<&GridSetting>,
    frame_ms: Option<u32>,
    out_dir: &Path,
    need_create_subfolder: bool,
    prefix: &str,
    request: &PngSequenceRequest,
    codecs: &CodecSet,
    hook: Option<&mut dyn FnMut(CommitPhase) -> Result<()>>,
) -> Result<PngSequenceResult> {
    let (plan, raster_source) = match &request.mode {
        PngSequenceMode::Animated { scope, tag_order } => match value {
            Value::Frames(fr) => (
                build_animated_plan(fr, prefix, request.digits, scope, *tag_order)?,
                RasterSource::Animated(fr),
            ),
            Value::Image(_) => {
                return Err(CoreError::Invalid(
                    "アニメーションではない静止画です".into(),
                ));
            }
            Value::Audio(_) | Value::Font(_) | Value::Lut(_) => {
                return Err(CoreError::Invalid("画像ではありません".into()));
            }
        },
        PngSequenceMode::Grid { skip_empty_cells } => {
            let grid = grid.ok_or_else(|| CoreError::Invalid("格子が設定されていません".into()))?;
            let (plan, src_px) = build_grid_plan(
                value,
                grid,
                frame_ms,
                prefix,
                request.digits,
                *skip_empty_cells,
            )?;
            (plan, RasterSource::Grid(src_px))
        }
    };

    write_plan_atomically(
        &WriteOptions {
            out_dir,
            need_create_subfolder,
            source_name,
            prefix,
            overwrite: request.overwrite,
            write_json_sidecar: request.write_json_sidecar,
        },
        plan,
        &raster_source,
        codecs,
        hook,
    )
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use kura_engine::value::{Frame, Frames, Image, ImageMeta, Palette, PixelFormat, Raster};

    use super::*;
    use crate::edit::{EngineFactory, RuntimeConfig};
    use crate::library::Library;

    struct PinnedFactory {
        budget: u64,
    }

    impl EngineFactory for PinnedFactory {
        fn runtime_config(&self) -> RuntimeConfig {
            RuntimeConfig {
                cores: Some(2),
                budget: Some(self.budget),
                ..RuntimeConfig::default()
            }
        }

        fn codecs(&self, _work_dir: &Path) -> CodecSet {
            CodecSet::pinned()
        }
    }

    fn make_engine(budget: u64) -> EngineServices {
        EngineServices::new(
            Arc::new(PinnedFactory { budget }),
            PathBuf::from("/nowhere"),
        )
    }

    fn solid_rgba(w: u32, h: u32, rgba: [u8; 4]) -> Raster {
        let data: Vec<u8> = (0..w * h).flat_map(|_| rgba).collect();
        Raster::from_rows(w, h, PixelFormat::Rgba8, None, &data).unwrap()
    }

    fn decode_png_value(path: &Path) -> Image {
        let bytes = std::fs::read(path).unwrap();
        let (val, _) = CodecSet::pinned()
            .decode(
                &mut Cursor::new(bytes),
                "png",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        let Value::Image(img) = val else {
            panic!("PNG が 1 枚の画像としてデコードされませんでした");
        };
        (*img).clone()
    }

    fn pixel_rgba8(img: &Image, x: u32, y: u32) -> [u8; 4] {
        assert_eq!(img.px.format(), PixelFormat::Rgba8);
        let rows = img.px.to_rows().unwrap();
        let idx = ((y * img.px.width() + x) * 4) as usize;
        rows[idx..idx + 4].try_into().unwrap()
    }

    fn sample_animated_value() -> Value {
        let frames = vec![
            Frame::full(solid_rgba(8, 6, [10, 0, 0, 255]), 100),
            Frame::full(solid_rgba(8, 6, [20, 0, 0, 255]), 200),
            Frame {
                px: solid_rgba(4, 4, [30, 0, 0, 255]),
                offset: IPoint { x: 2, y: 1 },
                duration_ms: 0, // 0ms -> 100ms
            },
            Frame::full(solid_rgba(8, 6, [40, 0, 0, 255]), 150),
        ];
        let meta = ImageMeta {
            tags: vec![
                AnimTag {
                    name: "walk".into(),
                    from: 0,
                    to: 2,
                    direction: TagDirection::Forward,
                    repeat: 0,
                },
                AnimTag {
                    name: "back".into(),
                    from: 1,
                    to: 3,
                    direction: TagDirection::Reverse,
                    repeat: 0,
                },
                AnimTag {
                    name: "bounce".into(),
                    from: 0,
                    to: 2,
                    direction: TagDirection::PingPong,
                    repeat: 0,
                },
                AnimTag {
                    name: "bounceRev".into(),
                    from: 0,
                    to: 2,
                    direction: TagDirection::PingPongReverse,
                    repeat: 0,
                },
                AnimTag {
                    name: "a/b".into(),
                    from: 0,
                    to: 1,
                    direction: TagDirection::Forward,
                    repeat: 0,
                },
                AnimTag {
                    name: "a_b".into(),
                    from: 2,
                    to: 3,
                    direction: TagDirection::Forward,
                    repeat: 0,
                },
            ],
            ..ImageMeta::default()
        };
        Value::Frames(Arc::new(
            Frames::new(frames, Size { w: 8, h: 6 }, meta, 0).unwrap(),
        ))
    }

    fn base_req(dest_dir: PathBuf, mode: PngSequenceMode) -> PngSequenceRequest {
        PngSequenceRequest {
            item_id: 1,
            dest_dir,
            prefix: "hero".into(),
            digits: 4,
            create_subfolder: false,
            overwrite: false,
            write_json_sidecar: true,
            mode,
        }
    }

    #[test]
    fn sanitize_segment_handles_adversarial_matrix_and_deduplicates_tags() {
        // パストラバーサル・区切り文字・隠しファイル・空・制御文字
        let traversal = sanitize_segment("../evil", "frame", MAX_SEGMENT_BYTES);
        assert!(is_strict_child_filename(&traversal), "{traversal}");
        assert!(!traversal.contains(".."));
        assert!(!traversal.contains('/'));
        assert!(!traversal.starts_with('.'));

        assert_eq!(
            sanitize_segment("../..", "frame", MAX_SEGMENT_BYTES),
            "frame"
        );
        assert_eq!(
            sanitize_segment("a/b\\c", "tag", MAX_SEGMENT_BYTES),
            "a_b_c"
        );
        assert_eq!(
            sanitize_segment(".hidden", "frame", MAX_SEGMENT_BYTES),
            "hidden"
        );
        assert_eq!(
            sanitize_segment("...hidden...", "frame", MAX_SEGMENT_BYTES),
            "hidden"
        );
        assert_eq!(
            sanitize_segment("foo..bar", "frame", MAX_SEGMENT_BYTES),
            "foo_bar"
        );
        assert_eq!(sanitize_segment(".", "tag", MAX_SEGMENT_BYTES), "tag");
        assert_eq!(sanitize_segment("..", "tag", MAX_SEGMENT_BYTES), "tag");
        assert_eq!(sanitize_segment("", "frame", MAX_SEGMENT_BYTES), "frame");
        assert_eq!(sanitize_segment("   ", "tag", MAX_SEGMENT_BYTES), "tag");
        assert_eq!(
            sanitize_segment("a\0b\x07c\nd:e*f?g\"h<i|j>", "tag", MAX_SEGMENT_BYTES),
            "a_b_c_d_e_f_g_h_i_j_"
        );

        // 長い CJK 文字列は UTF-8 文字境界を壊さず max_bytes 以下に収まる
        let long_cjk = "勇者歩行アニメーション".repeat(20);
        let capped = sanitize_segment(&long_cjk, "frame", MAX_SEGMENT_BYTES);
        assert!(capped.len() <= MAX_SEGMENT_BYTES, "len={}", capped.len());
        assert!(std::str::from_utf8(capped.as_bytes()).is_ok());
        assert!(is_strict_child_filename(&capped));

        // サニタイズ後の衝突タグ名（a/b vs a_b、大小文字差 Walk vs walk）が上書きし合わない
        let dedup =
            deduplicate_tag_segments(["a/b", "a_b", "a_b_2", "Walk", "walk"], MAX_SEGMENT_BYTES);
        assert_eq!(dedup, vec!["a_b", "a_b_2", "a_b_2_2", "Walk", "walk_2"]);
        for name in &dedup {
            assert!(is_strict_child_filename(name), "{name}");
        }
    }

    #[test]
    fn exports_animated_all_frames_single_tag_directions_and_all_tags_with_valid_png_and_sidecar() {
        let codecs = CodecSet::pinned();
        let val = sample_animated_value();

        // 1. AllFrames（トリム済みフレーム 2 もキャンバス全体 8×6 に正しく配置される）
        let dir_all = tempfile::tempdir().unwrap();
        let req = base_req(
            dir_all.path().to_path_buf(),
            PngSequenceMode::Animated {
                scope: SequenceScope::AllFrames,
                tag_order: TagFrameOrder::ExpandDirection,
            },
        );
        let res = export_value_with_hook(
            &val,
            "hero.aseprite",
            None,
            None,
            dir_all.path(),
            false,
            "hero",
            &req,
            &codecs,
            None,
        )
        .unwrap();
        assert_eq!(res.frame_count, 4);
        assert_eq!(
            res.written_files,
            vec![
                "hero_0001.png",
                "hero_0002.png",
                "hero_0003.png",
                "hero_0004.png",
            ]
        );
        let trimmed = decode_png_value(&dir_all.path().join("hero_0003.png"));
        assert_eq!((trimmed.px.width(), trimmed.px.height()), (8, 6));
        assert_eq!(pixel_rgba8(&trimmed, 0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel_rgba8(&trimmed, 2, 1), [30, 0, 0, 255]);

        let sidecar: SequenceSidecar =
            serde_json::from_slice(&std::fs::read(res.sidecar_path.unwrap()).unwrap()).unwrap();
        assert_eq!(sidecar.schema, 1);
        assert_eq!(sidecar.source_name, "hero.aseprite");
        assert_eq!(
            (sidecar.width, sidecar.height, sidecar.frame_count),
            (8, 6, 4)
        );
        assert_eq!(sidecar.frames[2].duration_ms, 100);
        assert_eq!(sidecar.tags.len(), 6);

        // 2. Single Tag（Reverse & PingPong 展開 vs 元フレーム順）
        let dir_rev = tempfile::tempdir().unwrap();
        let req_rev = base_req(
            dir_rev.path().to_path_buf(),
            PngSequenceMode::Animated {
                scope: SequenceScope::Tag {
                    name: "back".into(),
                },
                tag_order: TagFrameOrder::ExpandDirection,
            },
        );
        let res_rev = export_value_with_hook(
            &val,
            "hero.aseprite",
            None,
            None,
            dir_rev.path(),
            false,
            "hero",
            &req_rev,
            &codecs,
            None,
        )
        .unwrap();
        assert_eq!(res_rev.frame_count, 3);
        // 逆方向：frame 3 (R=40), frame 2 (R=30), frame 1 (R=20)
        assert_eq!(
            pixel_rgba8(
                &decode_png_value(&dir_rev.path().join("hero_back_0001.png")),
                0,
                0
            )[0],
            40
        );
        assert_eq!(
            pixel_rgba8(
                &decode_png_value(&dir_rev.path().join("hero_back_0003.png")),
                0,
                0
            )[0],
            20
        );

        let dir_pp = tempfile::tempdir().unwrap();
        let req_pp = base_req(
            dir_pp.path().to_path_buf(),
            PngSequenceMode::Animated {
                scope: SequenceScope::Tag {
                    name: "bounce".into(),
                },
                tag_order: TagFrameOrder::ExpandDirection,
            },
        );
        let res_pp = export_value_with_hook(
            &val,
            "hero.aseprite",
            None,
            None,
            dir_pp.path(),
            false,
            "hero",
            &req_pp,
            &codecs,
            None,
        )
        .unwrap();
        // PingPong 0..=2 -> [0, 1, 2, 1]（4 フレーム）
        assert_eq!(res_pp.frame_count, 4);
        let pp_sidecar: SequenceSidecar =
            serde_json::from_slice(&std::fs::read(res_pp.sidecar_path.unwrap()).unwrap()).unwrap();
        assert_eq!(
            pp_sidecar
                .frames
                .iter()
                .map(|f| f.source_frame)
                .collect::<Vec<_>>(),
            vec![0, 1, 2, 1]
        );

        // SourceOrder なら PingPong でも 0, 1, 2 のみ
        let dir_src = tempfile::tempdir().unwrap();
        let req_src = base_req(
            dir_src.path().to_path_buf(),
            PngSequenceMode::Animated {
                scope: SequenceScope::Tag {
                    name: "bounce".into(),
                },
                tag_order: TagFrameOrder::SourceOrder,
            },
        );
        let res_src = export_value_with_hook(
            &val,
            "hero.aseprite",
            None,
            None,
            dir_src.path(),
            false,
            "hero",
            &req_src,
            &codecs,
            None,
        )
        .unwrap();
        assert_eq!(res_src.frame_count, 3);

        // 3. AllTags（a/b と a_b が重複せずに両方書き出される）
        let dir_tags = tempfile::tempdir().unwrap();
        let req_tags = base_req(
            dir_tags.path().to_path_buf(),
            PngSequenceMode::Animated {
                scope: SequenceScope::AllTags,
                tag_order: TagFrameOrder::SourceOrder,
            },
        );
        let res_tags = export_value_with_hook(
            &val,
            "hero.aseprite",
            None,
            None,
            dir_tags.path(),
            false,
            "hero",
            &req_tags,
            &codecs,
            None,
        )
        .unwrap();
        assert!(
            res_tags
                .written_files
                .contains(&"hero_a_b_0001.png".to_string())
        );
        assert!(
            res_tags
                .written_files
                .contains(&"hero_a_b_2_0001.png".to_string())
        );
        assert_eq!(res_tags.frame_count, 3 + 3 + 3 + 3 + 2 + 2);

        // PingPongReverse 展開：0..=2 -> [2, 1, 0, 1]
        let dir_ppr = tempfile::tempdir().unwrap();
        let req_ppr = base_req(
            dir_ppr.path().to_path_buf(),
            PngSequenceMode::Animated {
                scope: SequenceScope::Tag {
                    name: "bounceRev".into(),
                },
                tag_order: TagFrameOrder::ExpandDirection,
            },
        );
        let res_ppr = export_value_with_hook(
            &val,
            "hero.aseprite",
            None,
            None,
            dir_ppr.path(),
            false,
            "hero",
            &req_ppr,
            &codecs,
            None,
        )
        .unwrap();
        let ppr_sidecar: SequenceSidecar =
            serde_json::from_slice(&std::fs::read(res_ppr.sidecar_path.unwrap()).unwrap()).unwrap();
        assert_eq!(
            ppr_sidecar
                .frames
                .iter()
                .map(|f| f.source_frame)
                .collect::<Vec<_>>(),
            vec![2, 1, 0, 1]
        );
    }

    #[test]
    fn preserves_gray8_and_indexed8_pixel_formats_losslessly() {
        let codecs = CodecSet::pinned();
        let dir = tempfile::tempdir().unwrap();

        // Gray8
        let gray_frames = Value::Frames(Arc::new(
            Frames::full(
                vec![
                    (
                        Raster::from_rows(2, 2, PixelFormat::Gray8, None, &[10, 20, 30, 40])
                            .unwrap(),
                        100,
                    ),
                    (
                        Raster::from_rows(2, 2, PixelFormat::Gray8, None, &[50, 60, 70, 80])
                            .unwrap(),
                        100,
                    ),
                ],
                ImageMeta::default(),
                0,
            )
            .unwrap(),
        ));
        let req_g = base_req(
            dir.path().to_path_buf(),
            PngSequenceMode::Animated {
                scope: SequenceScope::AllFrames,
                tag_order: TagFrameOrder::ExpandDirection,
            },
        );
        export_value_with_hook(
            &gray_frames,
            "gray.gif",
            None,
            None,
            dir.path(),
            false,
            "gray",
            &req_g,
            &codecs,
            None,
        )
        .unwrap();
        let g1 = decode_png_value(&dir.path().join("gray_0001.png"));
        assert_eq!(g1.px.format(), PixelFormat::Gray8);
        assert_eq!(g1.px.to_rows().unwrap(), vec![10, 20, 30, 40]);

        // Indexed8
        let pal = Palette {
            colors: vec![[0, 0, 0, 0], [255, 0, 0, 255], [0, 255, 0, 255]],
        };
        let idx_frames = Value::Frames(Arc::new(
            Frames::full(
                vec![
                    (
                        Raster::from_rows(
                            2,
                            2,
                            PixelFormat::Indexed8,
                            Some(pal.clone()),
                            &[0, 1, 2, 1],
                        )
                        .unwrap(),
                        80,
                    ),
                    (
                        Raster::from_rows(
                            2,
                            2,
                            PixelFormat::Indexed8,
                            Some(pal.clone()),
                            &[2, 0, 1, 2],
                        )
                        .unwrap(),
                        80,
                    ),
                ],
                ImageMeta::default(),
                0,
            )
            .unwrap(),
        ));
        export_value_with_hook(
            &idx_frames,
            "idx.aseprite",
            None,
            None,
            dir.path(),
            false,
            "idx",
            &req_g,
            &codecs,
            None,
        )
        .unwrap();
        let i1 = decode_png_value(&dir.path().join("idx_0001.png"));
        assert_eq!(i1.px.format(), PixelFormat::Indexed8);
        assert_eq!(i1.px.to_rows().unwrap(), vec![0, 1, 2, 1]);
    }

    #[test]
    fn exports_gridded_sprite_sheet_with_offset_gap_skip_empty_and_rejects_huge_grid_cap() {
        let codecs = CodecSet::pinned();
        // 13×9 のシート：offset=(1,1), cell=(4,3), gap=(2,1) -> 2 列 × 2 行 = 4 セル
        // cell 0 (1,1): 赤, cell 1 (7,1): 完全透明, cell 2 (1,5): 緑, cell 3 (7,5): 青
        let (w, h) = (13u32, 9u32);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        let mut fill_rect = |rx: u32, ry: u32, rw: u32, rh: u32, c: [u8; 4]| {
            for y in ry..ry + rh {
                for x in rx..rx + rw {
                    let i = ((y * w + x) * 4) as usize;
                    pixels[i..i + 4].copy_from_slice(&c);
                }
            }
        };
        fill_rect(1, 1, 4, 3, [255, 0, 0, 255]);
        fill_rect(1, 5, 4, 3, [0, 255, 0, 255]);
        fill_rect(7, 5, 4, 3, [0, 0, 255, 255]);

        let sheet = Value::Image(Arc::new(Image {
            px: Raster::from_rows(w, h, PixelFormat::Rgba8, None, &pixels).unwrap(),
            meta: ImageMeta::default(),
        }));
        let grid = GridSetting {
            cell_w: 4,
            cell_h: 3,
            offset_x: 1,
            offset_y: 1,
            gap_x: 2,
            gap_y: 1,
            count: None,
        };

        let dir = tempfile::tempdir().unwrap();
        let req = base_req(
            dir.path().to_path_buf(),
            PngSequenceMode::Grid {
                skip_empty_cells: true,
            },
        );
        let res = export_value_with_hook(
            &sheet,
            "sheet.png",
            Some(&grid),
            Some(125),
            dir.path(),
            false,
            "sheet",
            &req,
            &codecs,
            None,
        )
        .unwrap();
        assert_eq!(res.frame_count, 3);
        assert_eq!(res.skipped_empty_count, 1);
        assert_eq!(
            res.written_files,
            vec!["sheet_0001.png", "sheet_0002.png", "sheet_0003.png"]
        );
        assert_eq!(
            pixel_rgba8(&decode_png_value(&dir.path().join("sheet_0001.png")), 0, 0),
            [255, 0, 0, 255]
        );
        assert_eq!(
            pixel_rgba8(&decode_png_value(&dir.path().join("sheet_0002.png")), 0, 0),
            [0, 255, 0, 255]
        );
        assert_eq!(
            pixel_rgba8(&decode_png_value(&dir.path().join("sheet_0003.png")), 0, 0),
            [0, 0, 255, 255]
        );

        let sidecar: SequenceSidecar =
            serde_json::from_slice(&std::fs::read(res.sidecar_path.unwrap()).unwrap()).unwrap();
        assert_eq!(sidecar.frames[0].x, Some(1));
        assert_eq!(sidecar.frames[0].y, Some(1));
        assert_eq!(sidecar.frames[0].w, Some(4));
        assert_eq!(sidecar.frames[0].h, Some(3));
        assert_eq!(sidecar.frames[1].source_frame, 2);
        assert_eq!(sidecar.frames[1].x, Some(1));
        assert_eq!(sidecar.frames[1].y, Some(5));
        assert_eq!(sidecar.frames[0].duration_ms, 125);

        // 極端な 1×1 格子（4000×4000 = 16M セル）はデコード前の事前検査で TooLarge 拒否される
        let huge_shape = Shape::Image {
            w: Dim::Exact(4_000),
            h: Dim::Exact(4_000),
            fmt: PixelFormat::Rgba8,
        };
        let tiny_grid = GridSetting {
            cell_w: 1,
            cell_h: 1,
            offset_x: 0,
            offset_y: 0,
            gap_x: 0,
            gap_y: 0,
            count: None,
        };
        let err = precheck_shape(
            &huge_shape,
            &PngSequenceMode::Grid {
                skip_empty_cells: false,
            },
            Some(&tiny_grid),
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::TooLarge(_)), "{err:?}");

        // 全セル透明 + skip_empty_cells は 0 ファイルを書き出さず Invalid を返す
        let empty_sheet = Value::Image(Arc::new(Image {
            px: solid_rgba(8, 8, [0, 0, 0, 0]),
            meta: ImageMeta::default(),
        }));
        let empty_dir = tempfile::tempdir().unwrap();
        let empty_grid = GridSetting {
            cell_w: 4,
            cell_h: 4,
            offset_x: 0,
            offset_y: 0,
            gap_x: 0,
            gap_y: 0,
            count: None,
        };
        let err = export_value_with_hook(
            &empty_sheet,
            "empty.png",
            Some(&empty_grid),
            None,
            empty_dir.path(),
            false,
            "empty",
            &req,
            &codecs,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");
        assert_eq!(std::fs::read_dir(empty_dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn refuses_collision_without_overwrite_and_rolls_back_newly_created_files_preserving_preexisting()
     {
        let codecs = CodecSet::pinned();
        let val = sample_animated_value();

        // 1. overwrite == false で衝突ファイルがあると 1 バイトも書かずに中止
        let dir_collision = tempfile::tempdir().unwrap();
        let existing_path = dir_collision.path().join("hero_0002.png");
        std::fs::write(&existing_path, b"USER_DATA").unwrap();
        let req = base_req(
            dir_collision.path().to_path_buf(),
            PngSequenceMode::Animated {
                scope: SequenceScope::AllFrames,
                tag_order: TagFrameOrder::ExpandDirection,
            },
        );
        let err = export_value_with_hook(
            &val,
            "hero.aseprite",
            None,
            None,
            dir_collision.path(),
            false,
            "hero",
            &req,
            &codecs,
            None,
        )
        .unwrap_err();
        assert!(
            matches!(&err, CoreError::Conflict(m) if m.contains("hero_0002.png")),
            "{err:?}"
        );
        assert_eq!(std::fs::read(&existing_path).unwrap(), b"USER_DATA");
        assert!(!dir_collision.path().join("hero_0001.png").exists());
        assert!(!dir_collision.path().join("hero.json").exists());

        // 2. ステージング途中の失敗：一時ファイルゼロ・出力ファイルゼロ
        let dir_stage_fail = tempfile::tempdir().unwrap();
        let mut stage_hook = |phase: CommitPhase| {
            if phase == CommitPhase::Stage(2) {
                return Err(CoreError::Io(std::io::Error::other("simulated disk full")));
            }
            Ok(())
        };
        let err = export_value_with_hook(
            &val,
            "hero.aseprite",
            None,
            None,
            dir_stage_fail.path(),
            false,
            "hero",
            &req,
            &codecs,
            Some(&mut stage_hook),
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Io(_)));
        assert_eq!(std::fs::read_dir(dir_stage_fail.path()).unwrap().count(), 0);

        // 3. コミット途中の失敗（overwrite == true）：
        //    hero_0001.png は既存ファイル、hero_0002.png は新規ファイル、idx=2 で失敗。
        //    ロールバックで新規 hero_0002.png と残余 .part は消え、既存 hero_0001.png は消されない！
        let dir_commit_fail = tempfile::tempdir().unwrap();
        let pre_existing = dir_commit_fail.path().join("hero_0001.png");
        std::fs::write(&pre_existing, b"EXISTING_V1").unwrap();
        let mut req_ow = req.clone();
        req_ow.overwrite = true;
        let mut commit_hook = |phase: CommitPhase| {
            if phase == CommitPhase::Commit(2) {
                return Err(CoreError::Io(std::io::Error::other(
                    "simulated rename failure",
                )));
            }
            Ok(())
        };
        let err = export_value_with_hook(
            &val,
            "hero.aseprite",
            None,
            None,
            dir_commit_fail.path(),
            false,
            "hero",
            &req_ow,
            &codecs,
            Some(&mut commit_hook),
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Io(_)));
        assert_eq!(
            std::fs::read(&pre_existing).unwrap(),
            b"EXISTING_V1",
            "既存のユーザーファイルは .bak から元のバイト内容そのまま完全復元される"
        );
        assert!(
            !dir_commit_fail.path().join("hero_0002.png").exists(),
            "新規作成されたファイルはロールバックで削除される"
        );
        let remaining: Vec<String> = std::fs::read_dir(dir_commit_fail.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            remaining,
            vec!["hero_0001.png"],
            "一時ファイル・退避ファイルも残らない"
        );

        // 4. overwrite == false でコミット直前に別プロセスが同名ファイルを作成した TOCTOU 競合：
        //    hard_link により既存ファイルは一切置換されず、新規作成済み hero_0001.png と .part もロールバックされる
        let dir_toctou = tempfile::tempdir().unwrap();
        let raced_path = dir_toctou.path().join("hero_0002.png");
        let raced_clone = raced_path.clone();
        let mut toctou_hook = |phase: CommitPhase| {
            if phase == CommitPhase::Commit(1) {
                std::fs::write(&raced_clone, b"RACED_USER_FILE").unwrap();
            }
            Ok(())
        };
        let err = export_value_with_hook(
            &val,
            "hero.aseprite",
            None,
            None,
            dir_toctou.path(),
            false,
            "hero",
            &req,
            &codecs,
            Some(&mut toctou_hook),
        )
        .unwrap_err();
        assert!(
            matches!(&err, CoreError::Conflict(m) if m.contains("hero_0002.png")),
            "{err:?}"
        );
        assert_eq!(std::fs::read(&raced_path).unwrap(), b"RACED_USER_FILE");
        let remaining_toctou: Vec<String> = std::fs::read_dir(dir_toctou.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            remaining_toctou,
            vec!["hero_0002.png"],
            "競合ファイル以外の作成済みファイル・一時ファイルはすべてロールバックされる"
        );

        // 5. 新規サブフォルダ作成＋コミット途中失敗：作成した空サブフォルダもロールバックで削除される
        let dir_sub_parent = tempfile::tempdir().unwrap();
        let sub_path = dir_sub_parent.path().join("fresh_sub");
        let mut req_sub = req.clone();
        req_sub.create_subfolder = true;
        let mut sub_fail_hook = |phase: CommitPhase| {
            if phase == CommitPhase::Commit(1) {
                return Err(CoreError::Io(std::io::Error::other("simulated failure")));
            }
            Ok(())
        };
        let err = export_value_with_hook(
            &val,
            "hero.aseprite",
            None,
            None,
            &sub_path,
            true,
            "fresh_sub",
            &req_sub,
            &codecs,
            Some(&mut sub_fail_hook),
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Io(_)));
        assert!(
            !sub_path.exists(),
            "途中失敗時は新規作成したサブフォルダもロールバックで削除される"
        );
    }

    #[test]
    fn sub_canvas_pixel_formats_never_panic_and_preserve_values() {
        let codecs = CodecSet::pinned();
        let canvas = Size { w: 4, h: 4 };
        let offset = IPoint { x: 1, y: 1 };

        // 1. Gray16 sub-canvas（以前は u32 の 4 バイトを 2 バイトスライスへコピーして確定パニックしていた）
        let gray16_px = Raster::from_rows(
            2,
            2,
            PixelFormat::Gray16,
            None,
            &[
                0x34, 0x12, 0x78, 0x56, // (0,0)=0x1234, (1,0)=0x5678
                0xbc, 0x9a, 0xff, 0xff, // (0,1)=0x9abc, (1,1)=0xffff
            ],
        )
        .unwrap();
        let gray16_out = frame_to_canvas_raster(
            &Frame {
                px: gray16_px,
                duration_ms: 100,
                offset,
            },
            canvas,
        )
        .unwrap();
        assert_eq!(gray16_out.format(), PixelFormat::Rgba16);
        let rows = gray16_out.to_rows().unwrap();
        let px_at = |x: usize, y: usize| -> [u16; 4] {
            let i = (y * 4 + x) * 8;
            [
                u16::from_le_bytes([rows[i], rows[i + 1]]),
                u16::from_le_bytes([rows[i + 2], rows[i + 3]]),
                u16::from_le_bytes([rows[i + 4], rows[i + 5]]),
                u16::from_le_bytes([rows[i + 6], rows[i + 7]]),
            ]
        };
        assert_eq!(px_at(0, 0), [0, 0, 0, 0], "キャンバス余白は完全透明");
        assert_eq!(px_at(1, 1), [0x1234, 0x1234, 0x1234, 0xffff]);
        assert_eq!(px_at(2, 2), [0xffff, 0xffff, 0xffff, 0xffff]);

        // 2. Rgb16 sub-canvas
        let rgb16_px = Raster::from_rows(
            1,
            1,
            PixelFormat::Rgb16,
            None,
            &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66],
        )
        .unwrap();
        let rgb16_out = frame_to_canvas_raster(
            &Frame {
                px: rgb16_px,
                duration_ms: 100,
                offset,
            },
            canvas,
        )
        .unwrap();
        assert_eq!(rgb16_out.format(), PixelFormat::Rgba16);
        let rows = rgb16_out.to_rows().unwrap();
        let i = (4 + 1) * 8;
        assert_eq!(
            [
                u16::from_le_bytes([rows[i], rows[i + 1]]),
                u16::from_le_bytes([rows[i + 2], rows[i + 3]]),
                u16::from_le_bytes([rows[i + 4], rows[i + 5]]),
                u16::from_le_bytes([rows[i + 6], rows[i + 7]]),
            ],
            [0x2211, 0x4433, 0x6655, 0xffff]
        );
        // PNG エンコードも通ること
        let img = Value::Image(Arc::new(Image {
            px: rgb16_out,
            meta: ImageMeta::default(),
        }));
        codecs
            .encode_bytes(&img, "png", &serde_json::json!({}), &NoMonitor)
            .unwrap();

        // 3. Gray8 sub-canvas → Rgba8
        let gray8_out = frame_to_canvas_raster(
            &Frame {
                px: Raster::from_rows(1, 1, PixelFormat::Gray8, None, &[0x80]).unwrap(),
                duration_ms: 100,
                offset,
            },
            canvas,
        )
        .unwrap();
        assert_eq!(gray8_out.format(), PixelFormat::Rgba8);
        let r = gray8_out.to_rows().unwrap();
        assert_eq!(&r[0..4], &[0, 0, 0, 0]);
        assert_eq!(&r[(4 + 1) * 4..(4 + 1) * 4 + 4], &[0x80, 0x80, 0x80, 0xff]);

        // 4. Rgb8 sub-canvas → Rgba8
        let rgb8_out = frame_to_canvas_raster(
            &Frame {
                px: Raster::from_rows(1, 1, PixelFormat::Rgb8, None, &[10, 20, 30]).unwrap(),
                duration_ms: 100,
                offset,
            },
            canvas,
        )
        .unwrap();
        assert_eq!(rgb8_out.format(), PixelFormat::Rgba8);
        let r = rgb8_out.to_rows().unwrap();
        assert_eq!(&r[(4 + 1) * 4..(4 + 1) * 4 + 4], &[10, 20, 30, 255]);

        // 5. GrayA8 sub-canvas → GrayA8 維持
        let graya8_out = frame_to_canvas_raster(
            &Frame {
                px: Raster::from_rows(1, 1, PixelFormat::GrayA8, None, &[200, 128]).unwrap(),
                duration_ms: 100,
                offset,
            },
            canvas,
        )
        .unwrap();
        assert_eq!(graya8_out.format(), PixelFormat::GrayA8);
        let r = graya8_out.to_rows().unwrap();
        assert_eq!(&r[0..2], &[0, 0]);
        assert_eq!(&r[(4 + 1) * 2..(4 + 1) * 2 + 2], &[200, 128]);

        // 6. Indexed8（透明パレットあり）→ Indexed8 維持、余白は透明パレット番号で埋まる
        let pal_trans = Palette {
            colors: vec![[255, 0, 0, 255], [0, 0, 0, 0]],
        };
        let idx_trans_out = frame_to_canvas_raster(
            &Frame {
                px: Raster::from_rows(1, 1, PixelFormat::Indexed8, Some(pal_trans), &[0]).unwrap(),
                duration_ms: 100,
                offset,
            },
            canvas,
        )
        .unwrap();
        assert_eq!(idx_trans_out.format(), PixelFormat::Indexed8);
        let r = idx_trans_out.to_rows().unwrap();
        assert_eq!(r[0], 1, "余白は透明エントリ 1");
        assert_eq!(r[4 + 1], 0, "オフセット位置は赤エントリ 0");

        // 7. Indexed8（透明パレットなし）→ Rgba8 昇格、余白は完全透明
        let pal_opaque = Palette {
            colors: vec![[255, 10, 20, 255]],
        };
        let idx_opaque_out = frame_to_canvas_raster(
            &Frame {
                px: Raster::from_rows(1, 1, PixelFormat::Indexed8, Some(pal_opaque), &[0]).unwrap(),
                duration_ms: 100,
                offset,
            },
            canvas,
        )
        .unwrap();
        assert_eq!(idx_opaque_out.format(), PixelFormat::Rgba8);
        let r = idx_opaque_out.to_rows().unwrap();
        assert_eq!(&r[0..4], &[0, 0, 0, 0]);
        assert_eq!(&r[(4 + 1) * 4..(4 + 1) * 4 + 4], &[255, 10, 20, 255]);
    }

    #[test]
    fn huge_grid_with_count_one_avoids_massive_rect_allocation_and_budget_is_enforced() {
        // 4096×4096 の 1×1 格子＋count: Some(1) でも 1 件だけ即座に生成される（全 16M セル配列を確保しない）
        let grid = GridSetting {
            cell_w: 1,
            cell_h: 1,
            offset_x: 0,
            offset_y: 0,
            gap_x: 0,
            gap_y: 0,
            count: Some(1),
        };
        let rects = take_grid_rects(&grid, 4_096, 4_096, 1);
        assert_eq!(rects, vec![IRect::new(0, 0, 1, 1)]);

        // ゴミ箱アイテム拒否と、タグ 0 件時の AllTags 拒否、PingPong 1/2 コマ・範囲外クランプ共有ベクタ
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::create(&dir.path().join("TrashLib.kuralib")).unwrap();
        let engine = make_engine(128 << 20);
        let trashed_item = SequenceItem {
            item_id: 1,
            hash: "00".repeat(32),
            ext: "png".into(),
            kind: MediaKind::Image,
            source_name: "t.png".into(),
            trashed: true,
            grid: None,
            frame_ms: None,
        };
        let req = base_req(
            dir.path().to_path_buf(),
            PngSequenceMode::Animated {
                scope: SequenceScope::AllFrames,
                tag_order: TagFrameOrder::ExpandDirection,
            },
        );
        let err =
            export_item_with_hook(lib.layout(), &engine, &trashed_item, &req, None).unwrap_err();
        assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");

        // タグ 0 件のアニメに AllTags → Invalid
        let no_tags = Value::Frames(Arc::new(
            Frames::new(
                vec![Frame {
                    px: solid_rgba(4, 4, [1, 2, 3, 255]),
                    duration_ms: 100,
                    offset: IPoint { x: 0, y: 0 },
                }],
                Size { w: 4, h: 4 },
                ImageMeta::default(),
                0,
            )
            .unwrap(),
        ));
        let req_all_tags = base_req(
            dir.path().to_path_buf(),
            PngSequenceMode::Animated {
                scope: SequenceScope::AllTags,
                tag_order: TagFrameOrder::ExpandDirection,
            },
        );
        let err = export_value_with_hook(
            &no_tags,
            "notags.aseprite",
            None,
            None,
            dir.path(),
            false,
            "notags",
            &req_all_tags,
            &CodecSet::pinned(),
            None,
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");

        // 共有タグ展開・範囲外クランプベクタ（timeline.ts / pngSequencePreview.ts と一致）
        let t = |dir: TagDirection, from: u32, to: u32| AnimTag {
            name: "t".into(),
            from,
            to,
            direction: dir,
            repeat: 0,
        };
        assert_eq!(
            expand_tag_frames(
                6,
                &t(TagDirection::PingPong, 2, 2),
                TagFrameOrder::ExpandDirection
            ),
            vec![2]
        );
        assert_eq!(
            expand_tag_frames(
                6,
                &t(TagDirection::PingPong, 2, 3),
                TagFrameOrder::ExpandDirection
            ),
            vec![2, 3]
        );
        assert_eq!(
            expand_tag_frames(
                6,
                &t(TagDirection::PingPongReverse, 2, 2),
                TagFrameOrder::ExpandDirection
            ),
            vec![2]
        );
        assert_eq!(
            expand_tag_frames(
                6,
                &t(TagDirection::PingPongReverse, 2, 3),
                TagFrameOrder::ExpandDirection
            ),
            vec![3, 2]
        );
        assert_eq!(
            expand_tag_frames(
                3,
                &t(TagDirection::Forward, 7, 9),
                TagFrameOrder::ExpandDirection
            ),
            vec![2]
        );
        assert_eq!(
            expand_tag_frames(
                3,
                &t(TagDirection::Forward, 9, 1),
                TagFrameOrder::ExpandDirection
            ),
            vec![1, 2]
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_destination_and_symlink_target_and_subfolder_library_bypass() {
        let dir = tempfile::tempdir().unwrap();
        let real_dest = dir.path().join("real");
        std::fs::create_dir(&real_dest).unwrap();
        let link_dest = dir.path().join("link");
        std::os::unix::fs::symlink(&real_dest, &link_dest).unwrap();

        let err = resolve_dest_dir(&link_dest, None, "hero", false).unwrap_err();
        assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");

        // ターゲットがシンボリックリンクなら overwrite=true でも拒否
        let outside = dir.path().join("outside.txt");
        std::fs::write(&outside, b"secret").unwrap();
        let sym_target = real_dest.join("hero_0001.png");
        std::os::unix::fs::symlink(&outside, &sym_target).unwrap();
        let err = preflight_targets(&real_dest, true, &["hero_0001.png".into()], true)
            .err()
            .unwrap();
        assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");

        // ライブラリの中への書き出しを拒否
        let lib_dir = dir.path().join("My.kuralib");
        let lib = Library::create(&lib_dir).unwrap();
        let inside = lib.layout().root().join("files");
        std::fs::create_dir_all(&inside).unwrap();
        let err = resolve_dest_dir(&inside, Some(lib.layout().root()), "hero", false).unwrap_err();
        assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");

        // サブフォルダ経由のライブラリ内書込バイパスを拒否（書き出し先＝ライブラリ親、接頭辞＝ライブラリ名、サブフォルダ ON）
        let err = resolve_dest_dir(dir.path(), Some(lib.layout().root()), "My.kuralib", true)
            .unwrap_err();
        assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");

        // APFS 大文字小文字非区別でのライブラリ内包バイパスを (dev, ino) 比較と大小無視判定で確実に拒否する
        let lower_lib_dest = dir.path().join("my.kuralib");
        if lower_lib_dest.exists() {
            // macOS APFS 等の大小非区別 FS では小文字パスが同じ inode のライブラリを指すため直接指定も拒否
            let err = resolve_dest_dir(&lower_lib_dest, Some(lib.layout().root()), "hero", false)
                .unwrap_err();
            assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");
        }
        // 書き出し先＝親ディレクトリ＋接頭辞＝"my.kuralib"＋サブフォルダ ON は FS によらず常に拒否
        let err = resolve_dest_dir(dir.path(), Some(lib.layout().root()), "my.kuralib", true)
            .unwrap_err();
        assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");

        // 16-bit 形式のメモリ見積もりが 8 bytes/px で計上されること
        let gray16_shape = Shape::Image {
            w: Dim::Exact(64),
            h: Dim::Exact(64),
            fmt: PixelFormat::Gray16,
        };
        let gray8_shape = Shape::Image {
            w: Dim::Exact(64),
            h: Dim::Exact(64),
            fmt: PixelFormat::Gray8,
        };
        assert!(
            estimate_memory(&gray16_shape, 0) > estimate_memory(&gray8_shape, 0),
            "16-bit 形式は Rgba16 展開分（8 B/px）を見積もる"
        );
        assert!(estimate_memory(&gray16_shape, 0) >= 64 * 64 * 8 * 4);

        // サブフォルダがライブラリへのシンボリックリンクでも拒否
        let sym_sub = real_dest.join("lib_alias");
        std::os::unix::fs::symlink(&lib_dir, &sym_sub).unwrap();
        let err =
            resolve_dest_dir(&real_dest, Some(lib.layout().root()), "lib_alias", true).unwrap_err();
        assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");

        // library_root の canonicalize が失敗するときは fail-closed で拒否
        let missing_root = dir.path().join("nonexistent.kuralib");
        let err = resolve_dest_dir(&real_dest, Some(&missing_root), "hero", false).unwrap_err();
        assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");
    }

    #[test]
    fn library_end_to_end_grid_sequence_export_and_budget_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let lib_dir = dir.path().join("My.kuralib");
        let lib = Library::create(&lib_dir).unwrap();

        // フル統合：ライブラリに PNG を置き、格子設定して export_png_sequence でサブフォルダへ書き出す
        let engine = make_engine(128 << 20);
        let codecs = CodecSet::pinned();
        let img = Value::Image(Arc::new(Image {
            px: solid_rgba(16, 8, [12, 34, 56, 255]),
            meta: ImageMeta::default(),
        }));
        let (png_bytes, _) = codecs
            .encode_bytes(&img, "png", &serde_json::json!({}), &NoMonitor)
            .unwrap();
        let hash = *blake3::hash(&png_bytes).as_bytes();
        let content_path = lib.layout().content_path(&hash, "png");
        std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
        std::fs::write(&content_path, &png_bytes).unwrap();
        lib.db()
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO items (id, hash, ext, kind, size_bytes, width, height, title, original_name, imported_at, updated_at)
                     VALUES (1, ?1, 'png', 'image', ?2, 16, 8, 'Hero', 'hero.png', 1, 1)",
                    rusqlite::params![hash.as_slice(), png_bytes.len() as i64],
                )?;
                crate::asset::set_settings(
                    tx,
                    &[1],
                    &crate::asset::SettingsPatch {
                        grid: Some(crate::asset::Change::Set(GridSetting {
                            cell_w: 8,
                            cell_h: 8,
                            offset_x: 0,
                            offset_y: 0,
                            gap_x: 0,
                            gap_y: 0,
                            count: None,
                        })),
                        ..crate::asset::SettingsPatch::default()
                    },
                    1,
                )?;
                Ok(())
            })
            .unwrap();

        // 極端に小さい予算（1 バイト）はシェイプ／デコード予算検査で TooLarge 拒否される
        let tiny_engine = make_engine(1);
        let out_root = dir.path().join("export-out");
        std::fs::create_dir(&out_root).unwrap();
        let req = PngSequenceRequest {
            item_id: 1,
            dest_dir: out_root.clone(),
            prefix: "hero_run".into(),
            digits: 3,
            create_subfolder: true,
            overwrite: false,
            write_json_sidecar: true,
            mode: PngSequenceMode::Grid {
                skip_empty_cells: false,
            },
        };
        let budget_err = lib
            .db()
            .read(|conn| export_png_sequence(conn, lib.layout(), &tiny_engine, &req))
            .unwrap_err();
        assert!(
            matches!(budget_err, CoreError::TooLarge(_)),
            "{budget_err:?}"
        );
        assert!(
            !out_root.join("hero_run").exists(),
            "予算超過時はサブフォルダも作成しない"
        );

        let res = lib
            .db()
            .read(|conn| export_png_sequence(conn, lib.layout(), &engine, &req))
            .unwrap();
        assert_eq!(
            res.output_dir,
            std::fs::canonicalize(&out_root).unwrap().join("hero_run")
        );
        assert_eq!(res.frame_count, 2);
        assert_eq!(
            res.written_files,
            vec!["hero_run_001.png", "hero_run_002.png"]
        );
        assert!(res.sidecar_path.unwrap().is_file());
    }
}
