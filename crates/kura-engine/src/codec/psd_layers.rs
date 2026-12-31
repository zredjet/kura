//! PSD・PSB のレイヤー構造解析と個別レイヤー／マスク読み出し（M22 段 3。docs/editing.md §22.4）。
//!
//! - 圧縮方式 0（Raw）・1（PackBits RLE）・2（ZIP）・3（ZIP＋水平差分予測。8bit はバイト差分、
//!   16bit は Adobe PSD 仕様どおりビッグエンディアン `u16` サンプル差分）に対応する。
//! - 8 ビット（Layer Info）と 16 ビット（`Lr16` / `Layr` 追加レイヤー情報ブロック）、PSD v1（4 バイト長）と
//!   PSB v2（8 バイト長）の両方に対応する。
//! - ユーザーレイヤーマスク（チャンネル `-2`）は Adobe PSD バイナリ仕様（Photoshop・Pixelmator Pro・
//!   GIMP・Krita・psd-tools と整合）どおり `(m_top, m_left, m_bottom, m_right)` をキャンバス絶対座標として
//!   `(hd.w, hd.h)` の `Gray8` / `Gray16` へ配置し、`default_color == 0` の外周や全ゼロタイルは `Tile::Zero`
//!   （ヒープ 0 B）で保持する。`bit 0`（position relative to layer）は UI 連動状態として
//!   [`PsdMaskInfo::position_relative`] に保持し、座標への二重加算は行わない。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use crate::codec::{ReadSeek, exif, try_vec, zlib};
use crate::doc::{
    DecodeOptions, LayerChannel, LayerDecode, MAX_NODE_META_NAME_BYTES, MAX_NODE_META_NAME_CHARS,
};
use crate::error::EngineError;
use crate::limits::Limits;
use crate::monitor::Monitor;
use crate::ops::layer::blend::LayerBlendMode;
use crate::shape::{Dim, Shape};
use crate::value::raster::alloc_zeroed;
use crate::value::{Image, ImageMeta, PixelFormat, Raster, RasterBuilder, TileChoice, Value};

use super::{Mode, be16, be32, err, read_exact, unpack_bits};

/// 1 ファイル内で受け付ける最大レイヤーレコード数（巨大ヘッダによる過剰確保を防止）。
const MAX_PSD_LAYERS: usize = 4096;

/// PSD グループ入れ子の上限段数（docs/editing.md §22.4・§22.3）。
pub const MAX_PSD_GROUP_DEPTH: usize = 64;

/// PSD レイヤー展開時に検出した未対応要素の種類（M22 段 3。docs/editing.md §22.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PsdUnsupportedKind {
    /// テキストレイヤー（`TySh`）。画素キャッシュがあれば画像として展開。
    TextLayer,
    /// スマートオブジェクト（`SoLd` / `PlLd` / `lnkD` 等）。画素キャッシュがあれば画像として展開。
    SmartObject,
    /// ベクタマスク・シェイプ（`vmsk` / `vsms` / `vogk` 等）。
    VectorMask,
    /// レイヤースタイル／効果（`lfx2` / `lrFX` / `lmfx`）。
    LayerEffects,
    /// 調整レイヤー・塗りつぶしレイヤー（`levl` / `curv` / `SoCo` / `GdFl` 等）。
    AdjustmentOrFillLayer,
    /// Kura 非対応の合成モード（`diss` ディザ等。通常へフォールバック）。
    BlendMode,
    /// 塗り不透明度（`iOpa < 255`）やマスクぼかし等の未対応詳細属性。
    OtherAttribute,
}

impl PsdUnsupportedKind {
    /// フロントエンド・IPC 通知用の安定した識別文字列。
    pub const fn code(self) -> &'static str {
        match self {
            Self::TextLayer => "textLayer",
            Self::SmartObject => "smartObject",
            Self::VectorMask => "vectorMask",
            Self::LayerEffects => "layerEffects",
            Self::AdjustmentOrFillLayer => "adjustmentOrFillLayer",
            Self::BlendMode => "blendMode",
            Self::OtherAttribute => "otherAttribute",
        }
    }
}

/// PSD レイヤー展開時の未対応要素警告 1 件（M22 段 3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsdLayerWarning {
    /// 未対応要素の種別。
    pub kind: PsdUnsupportedKind,
    /// 対象レイヤー名（文書全体に関わる場合は `None`）。
    pub layer_name: Option<String>,
    /// 利用者向けの日本語説明。
    pub message: String,
}

/// PSD ユーザーレイヤーマスク（チャンネル `-2`）の属性（M22 段 3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PsdMaskInfo {
    /// キャンバス絶対座標系でのマスク左端。
    pub left: i32,
    /// キャンバス絶対座標系でのマスク上端。
    pub top: i32,
    /// キャンバス絶対座標系でのマスク右端（含まない）。
    pub right: i32,
    /// キャンバス絶対座標系でのマスク下端（含まない）。
    pub bottom: i32,
    /// マスク矩形外の既定値（通常 `0` または `255`）。
    pub default_color: u8,
    /// マスクフラグ bit 0（レイヤー連動 UI フラグ。座標自体は常にキャンバス絶対座標）。
    pub position_relative: bool,
    /// マスクフラグ bit 1（マスク無効。展開時は `layer.blend` のマスクへ接続しない）。
    pub disabled: bool,
    /// マスクフラグ bit 2（マスク反転）。
    pub invert: bool,
}

/// PSD 内の個別レイヤー（リーフ）1 件のメタ情報（M22 段 3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsdLayerInfo {
    /// Layer Info / `Lr16` 内の 0 始まり記録番号（[`LayerDecode::index`] に対応）。
    pub index: u32,
    /// 無害化・長さ制限済みのレイヤー名（`luni` 優先、なければ Pascal 名）。
    pub name: String,
    /// キャンバス座標系での左上オフセット `(left, top)`。
    pub offset: (i32, i32),
    /// レイヤー画素の幅（空矩形なら 0）。
    pub width: u32,
    /// レイヤー画素の高さ（空矩形なら 0）。
    pub height: u32,
    /// 合成モード（未対応モードは `Normal` へフォールバック＋警告）。
    pub blend_mode: LayerBlendMode,
    /// 不透明度（`0..=255`）。
    pub opacity: u8,
    /// 可視フラグ（`flags & 2 == 0`）。
    pub visible: bool,
    /// 保護ロックフラグ（`lspf`）。
    pub locked: bool,
    /// 直下レイヤーへのクリッピング（`clipping == 1`）。
    pub clipping: bool,
    /// アルファチャンネル `-1` を持つか。
    pub has_alpha: bool,
    /// ユーザーレイヤーマスク（チャンネル `-2`）の属性。
    pub mask: Option<PsdMaskInfo>,
}

/// PSD 内のグループノード 1 件のメタ情報（M22 段 3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsdGroupInfo {
    /// グループ開始レコードの 0 始まり記録番号（グループマスクがあれば `LayerDecode { index, Mask }` で読む）。
    pub index: u32,
    /// 無害化・長さ制限済みのグループ名。
    pub name: String,
    /// `true` = 通過グループ（`'pass'`）、`false` = 分離グループ。
    pub pass_through: bool,
    /// 分離グループの合成モード（通過グループでは `Normal`）。
    pub blend_mode: LayerBlendMode,
    /// 不透明度（`0..=255`）。
    pub opacity: u8,
    /// 可視フラグ（`flags & 2 == 0`）。
    pub visible: bool,
    /// 保護ロックフラグ（`lspf`）。
    pub locked: bool,
    /// 直下レイヤーへのクリッピング（`clipping == 1`）。
    pub clipping: bool,
    /// グループ自体に付いたユーザーマスク（チャンネル `-2`）。
    pub mask: Option<PsdMaskInfo>,
    /// 子ノード（背面→前面の順）。
    pub children: Vec<PsdTreeNode>,
}

/// PSD のレイヤーツリーノード（背面→前面の順。M22 段 3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PsdTreeNode {
    /// 通常の画素／画像レイヤー。
    Layer(PsdLayerInfo),
    /// 分離または通過グループ。
    Group(PsdGroupInfo),
}

/// PSD のレイヤー構造検査結果（エディタ初回展開用。M22 段 3）。
#[derive(Debug, Clone, PartialEq)]
pub struct PsdLayerDocument {
    /// キャンバス幅。
    pub width: u32,
    /// キャンバス高さ。
    pub height: u32,
    /// チャンネルビット深度（8 または 16）。
    pub depth: u16,
    /// `true` = グレースケール、`false` = RGB。
    pub grayscale: bool,
    /// 文書のメタデータ（ICC `1039`・DPI `1005`・EXIF `1058`）。
    pub meta: ImageMeta,
    /// レイヤーツリー（背面→前面の順）。
    pub nodes: Vec<PsdTreeNode>,
    /// 検出した未対応要素の警告一覧。
    pub warnings: Vec<PsdLayerWarning>,
}

/// チャンネルデータのファイル内位置と長さ。
#[derive(Debug, Clone, Copy)]
struct ChannelLoc {
    id: i16,
    offset: u64,
    len: u64,
}

/// パース済みレイヤーレコード 1 件の内部表現。
#[derive(Debug, Clone)]
struct ParsedLayer {
    index: u32,
    top: i32,
    left: i32,
    width: u32,
    height: u32,
    blend_key: [u8; 4],
    opacity: u8,
    clipping: bool,
    visible: bool,
    locked: bool,
    name: String,
    divider: SectionDivider,
    mask: Option<PsdMaskInfo>,
    channels: Vec<ChannelLoc>,
    warnings: Vec<PsdLayerWarning>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SectionDivider {
    None,
    /// グループ開始（`type == 1 | 2`）。任意で `lsct`/`lsdk` の合成モード上書きキーを持つ。
    GroupStart(Option<[u8; 4]>),
    /// グループ境界閉じマーカー（`type == 3`、`</Layer group>`）。
    GroupEnd,
}

/// ヘッダ＋レイヤー表の 1 パス解析結果。
pub(super) struct ParsedPsdLayers {
    psb: bool,
    width: u32,
    height: u32,
    depth: u16,
    mode: Mode,
    meta: ImageMeta,
    layers: Vec<ParsedLayer>,
}

fn be32_i(b: &[u8]) -> i32 {
    i32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

fn read_u64_len(src: &mut dyn ReadSeek, psb: bool) -> Result<u64, EngineError> {
    if psb {
        Ok(be64(&read_exact(src, 8)?))
    } else {
        Ok(u64::from(be32(&read_exact(src, 4)?)))
    }
}

/// PSB において追加レイヤー情報の長さ欄が 8 バイトになるキーか。
fn is_wide_psb_key(key: &[u8; 4]) -> bool {
    matches!(
        key,
        b"LMsk"
            | b"Lr16"
            | b"Lr32"
            | b"Layr"
            | b"Mt16"
            | b"Mt32"
            | b"Mtrn"
            | b"Alph"
            | b"FMsk"
            | b"lnk2"
            | b"lnk3"
            | b"FEid"
            | b"FXid"
            | b"PxSD"
            | b"cinf"
    )
}

/// PSD 4 バイト合成モードキーを Kura の [`LayerBlendMode`] へ写像する（全 20 モード）。
pub fn psd_blend_key_to_mode(key: &[u8; 4]) -> Option<LayerBlendMode> {
    match key {
        b"norm" => Some(LayerBlendMode::Normal),
        b"dark" => Some(LayerBlendMode::Darken),
        b"mul " => Some(LayerBlendMode::Multiply),
        b"idiv" => Some(LayerBlendMode::ColorBurn),
        b"lbrn" => Some(LayerBlendMode::LinearBurn),
        b"lite" => Some(LayerBlendMode::Lighten),
        b"scrn" => Some(LayerBlendMode::Screen),
        b"div " => Some(LayerBlendMode::ColorDodge),
        b"lddg" => Some(LayerBlendMode::LinearDodge),
        b"over" => Some(LayerBlendMode::Overlay),
        b"sLit" => Some(LayerBlendMode::SoftLight),
        b"hLit" => Some(LayerBlendMode::HardLight),
        b"diff" => Some(LayerBlendMode::Difference),
        b"smud" => Some(LayerBlendMode::Exclusion),
        b"fsub" => Some(LayerBlendMode::Subtract),
        b"fdiv" => Some(LayerBlendMode::Divide),
        b"hue " => Some(LayerBlendMode::Hue),
        b"sat " => Some(LayerBlendMode::Saturation),
        b"colr" => Some(LayerBlendMode::Color),
        b"lum " => Some(LayerBlendMode::Luminosity),
        _ => None,
    }
}

/// レイヤー名を制御文字除去＋`NodeMeta` 上限（128 文字・512 バイト）以内へ安全に無害化する。
pub fn sanitize_layer_name(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = 0usize;
    for ch in raw.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if chars >= MAX_NODE_META_NAME_CHARS {
            break;
        }
        if out.len() + ch.len_utf8() > MAX_NODE_META_NAME_BYTES {
            break;
        }
        out.push(ch);
        chars += 1;
    }
    out.trim().to_string()
}

/// UTF-16BE の `luni` ブロック本文からレイヤー名を読む（不正サロゲートは置換文字へ）。
fn decode_luni(data: &[u8]) -> Option<String> {
    if data.len() < 4 {
        return None;
    }
    let count = be32(&data[0..4]) as usize;
    let avail = (data.len() - 4) / 2;
    let n = count.min(avail);
    let units = (0..n).map(|i| be16(&data[4 + i * 2..]));
    let mut s = String::new();
    for r in char::decode_utf16(units) {
        let ch = r.unwrap_or(char::REPLACEMENT_CHARACTER);
        if ch == '\0' {
            break;
        }
        s.push(ch);
    }
    Some(sanitize_layer_name(&s))
}

/// Pascal 名（非 UTF-8 は ASCII/Latin-1 フォールバック）を無害化して返す。
fn decode_pascal_name(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => sanitize_layer_name(s),
        Err(_) => {
            let s: String = raw.iter().map(|&b| char::from(b)).collect();
            sanitize_layer_name(&s)
        }
    }
}

/// 4 バイトキーが未対応要素ブロックなら `(種別, 日本語説明)` を返す。
fn classify_unsupported_key(key: &[u8; 4]) -> Option<(PsdUnsupportedKind, &'static str)> {
    match key {
        b"TySh" | b"tySh" => Some((
            PsdUnsupportedKind::TextLayer,
            "テキストレイヤーは画素キャッシュとして展開しました（文字の再編集は未対応です）",
        )),
        b"SoLd" | b"SoLE" | b"PlLd" | b"lnkD" | b"lnk2" | b"lnk3" => Some((
            PsdUnsupportedKind::SmartObject,
            "スマートオブジェクトは画素キャッシュとして展開しました",
        )),
        b"vmsk" | b"vsms" | b"vogk" | b"vscg" | b"vstk" => Some((
            PsdUnsupportedKind::VectorMask,
            "ベクタマスク／シェイプは未対応のためラスタ情報のみ展開しました",
        )),
        b"lfx2" | b"lrFX" | b"lmfx" => Some((
            PsdUnsupportedKind::LayerEffects,
            "レイヤースタイル（効果）は未対応のため見た目が異なる場合があります",
        )),
        b"levl" | b"curv" | b"expA" | b"vibA" | b"hue " | b"hue2" | b"blnc" | b"blwh" | b"phfl"
        | b"mixr" | b"clrL" | b"nvrt" | b"post" | b"thrs" | b"grdm" | b"selc" | b"brit"
        | b"SoCo" | b"GdFl" | b"PtFl" => Some((
            PsdUnsupportedKind::AdjustmentOrFillLayer,
            "PSD 固有の調整／塗りつぶしレイヤーは未対応のため見た目が異なる場合があります",
        )),
        _ => None,
    }
}

/// 4 バイトキーをデバッグ／警告用の読みやすい ASCII 文字列へ変換する。
fn key_ascii(key: &[u8; 4]) -> String {
    key.iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                char::from(b)
            } else {
                '?'
            }
        })
        .collect()
}

/// PSD のレイヤー表を 1 パスで解析する（個別読み出し・一括読み出し・展開検査の共通入口）。
pub(super) fn parse_layered_psd(
    src: &mut dyn ReadSeek,
    limits: &Limits,
) -> Result<ParsedPsdLayers, EngineError> {
    let file_len = src.seek(SeekFrom::End(0))?;
    src.seek(SeekFrom::Start(0))?;
    let h = read_exact(src, 26)?;
    if &h[0..4] != b"8BPS" {
        return Err(err("PSD ではありません"));
    }
    let psb = match be16(&h[4..]) {
        1 => false,
        2 => true,
        v => return Err(err(format!("バージョン {v} は読めません"))),
    };
    let channels = be16(&h[12..]);
    let (height, width) = (be32(&h[14..]), be32(&h[18..]));
    let depth = be16(&h[22..]);
    let mode = match be16(&h[24..]) {
        0 => Mode::Bitmap,
        1 => Mode::Gray,
        2 => Mode::Indexed,
        3 => Mode::Rgb,
        m => {
            return Err(EngineError::Unsupported(format!(
                "PSD の色のモード {m} は読めません"
            )));
        }
    };
    if width == 0 || height == 0 || channels == 0 || channels > 56 {
        return Err(err("大きさかチャンネルの数が正しくありません"));
    }
    if u64::from(width) > limits.max_dim || u64::from(height) > limits.max_dim {
        return Err(EngineError::Limit("画像が大きすぎます".into()));
    }
    if !matches!(mode, Mode::Gray | Mode::Rgb) || !matches!(depth, 8 | 16) {
        return Err(EngineError::Unsupported(format!(
            "この色のモード・{depth} ビットのレイヤー展開には対応していません"
        )));
    }
    // Color Mode Data をスキップ
    let cm_len = u64::from(be32(&read_exact(src, 4)?));
    let cm_end = src
        .stream_position()?
        .checked_add(cm_len)
        .filter(|e| *e <= file_len)
        .ok_or_else(|| err("色のモードのデータが途中で切れています"))?;
    src.seek(SeekFrom::Start(cm_end))?;

    // Image Resources（1005 DPI・1039 ICC・1058 EXIF）
    let res_len = u64::from(be32(&read_exact(src, 4)?));
    let res_start = src.stream_position()?;
    let res_end = res_start
        .checked_add(res_len)
        .filter(|e| *e <= file_len)
        .ok_or_else(|| err("リソースの長さが正しくありません"))?;
    let mut meta = ImageMeta::default();
    let mut pos = res_start;
    let mut meta_bytes = 0u64;
    while pos + 12 <= res_end {
        src.seek(SeekFrom::Start(pos))?;
        let sig = read_exact(src, 6)?;
        if &sig[0..4] != b"8BIM" {
            break;
        }
        let id = be16(&sig[4..]);
        let name_len = u64::from(read_exact(src, 1)?[0]);
        let name_padded = (name_len + 1).next_multiple_of(2) - 1;
        let size_at = src
            .stream_position()?
            .checked_add(name_padded)
            .filter(|e| *e + 4 <= res_end)
            .ok_or_else(|| err("リソースが途中で切れています"))?;
        src.seek(SeekFrom::Start(size_at))?;
        let size = u64::from(be32(&read_exact(src, 4)?));
        let data_at = src.stream_position()?;
        if data_at.saturating_add(size) > res_end {
            return Err(err("リソースが途中で切れています"));
        }
        if matches!(id, 1005 | 1039 | 1058) {
            meta_bytes = meta_bytes.saturating_add(size + 32);
            if meta_bytes > limits.max_meta_bytes {
                return Err(EngineError::Limit("メタデータが大きすぎます".into()));
            }
            let d = read_exact(src, size as usize)?;
            match id {
                1005 if d.len() >= 16 => {
                    let dpi = |fixed: u32, unit: u16| -> u32 {
                        let v = u64::from(fixed);
                        let per_inch = if unit == 2 { v * 254 / 100 } else { v };
                        u32::try_from((per_inch + 0x8000) >> 16).unwrap_or(u32::MAX)
                    };
                    let (x, y) = (
                        dpi(be32(&d[0..]), be16(&d[4..])),
                        dpi(be32(&d[8..]), be16(&d[12..])),
                    );
                    if x > 0 && y > 0 {
                        meta.dpi = Some((x, y));
                    }
                }
                1039 => meta.icc = Some(Arc::new(d)),
                1058 => {
                    meta.exif = Some(Arc::new(exif::with_orientation_reset(exif::strip_header(
                        &d,
                    ))))
                }
                _ => {}
            }
        }
        let Some(padded) = size.checked_next_multiple_of(2) else {
            break;
        };
        let Some(next_pos) = data_at.checked_add(padded) else {
            break;
        };
        pos = next_pos;
    }

    // Layer and Mask Information Section
    src.seek(SeekFrom::Start(res_end))?;
    let lm_len = read_u64_len(src, psb)?;
    let lm_start = src.stream_position()?;
    let lm_end = lm_start
        .checked_add(lm_len)
        .filter(|e| *e <= file_len)
        .ok_or_else(|| err("層の情報の長さが正しくありません"))?;
    let mut table_range: Option<(u64, u64)> = None;
    let min_li_header = if psb { 8 } else { 4 };
    if lm_len >= min_li_header {
        let li_len = read_u64_len(src, psb)?;
        let li_start = src.stream_position()?;
        if li_len > lm_end.saturating_sub(li_start) {
            return Err(err("層の情報の長さが正しくありません"));
        }
        if li_len >= 2 {
            let cnt = be16(&read_exact(src, 2)?) as i16;
            if cnt != 0 {
                table_range = Some((li_start, li_start + li_len));
            }
        }
        // 16 ビット PSD 等で Layer Info が空なら追加レイヤー情報の `Lr16` / `Layr` を探す
        if table_range.is_none() {
            let gm_at = li_start
                .checked_add(
                    li_len
                        .checked_next_multiple_of(2)
                        .ok_or_else(|| err("長さがあふれます"))?,
                )
                .ok_or_else(|| err("長さがあふれます"))?;
            if gm_at.checked_add(4).is_some_and(|e| e <= lm_end) {
                src.seek(SeekFrom::Start(gm_at))?;
                let gm_len = u64::from(be32(&read_exact(src, 4)?));
                let mut p = gm_at.saturating_add(4).saturating_add(gm_len);
                while p.checked_add(12).is_some_and(|e| e <= lm_end) {
                    src.seek(SeekFrom::Start(p))?;
                    let b = read_exact(src, 8)?;
                    if &b[0..4] != b"8BIM" && &b[0..4] != b"8B64" {
                        break;
                    }
                    let key = [b[4], b[5], b[6], b[7]];
                    let wide = psb && is_wide_psb_key(&key);
                    let header_len: u64 = if wide { 16 } else { 12 };
                    if p.checked_add(header_len).is_none_or(|e| e > lm_end) {
                        break;
                    }
                    let len = read_u64_len(src, wide)?;
                    let data_start = p + header_len;
                    let Some(data_end) = data_start.checked_add(len).filter(|e| *e <= lm_end)
                    else {
                        break;
                    };
                    if matches!(&key, b"Lr16" | b"Layr") && len >= 2 {
                        table_range = Some((data_start, data_end));
                        break;
                    }
                    // 4 バイト境界と 2 バイト境界の両方に安全に対応する
                    let next4 = len
                        .checked_next_multiple_of(4)
                        .and_then(|pad| data_start.checked_add(pad));
                    let next2 = len
                        .checked_next_multiple_of(2)
                        .and_then(|pad| data_start.checked_add(pad));
                    let has_sig = |at: u64, src: &mut dyn ReadSeek| -> Result<bool, EngineError> {
                        if at.checked_add(4).is_none_or(|e| e > lm_end) {
                            return Ok(false);
                        }
                        src.seek(SeekFrom::Start(at))?;
                        let s = read_exact(src, 4)?;
                        Ok(&s[..] == b"8BIM" || &s[..] == b"8B64")
                    };
                    if let Some(n4) = next4
                        && has_sig(n4, src)?
                    {
                        p = n4;
                    } else if let Some(n2) = next2
                        && has_sig(n2, src)?
                    {
                        p = n2;
                    } else if let Some(n4) = next4 {
                        p = n4;
                    } else {
                        break;
                    }
                }
            }
        }
    }

    let layers = match table_range {
        Some((start, end)) => parse_layer_table(src, psb, start, end, limits)?,
        None => Vec::new(),
    };

    Ok(ParsedPsdLayers {
        psb,
        width,
        height,
        depth,
        mode,
        meta,
        layers,
    })
}

/// Layer Info / `Lr16` ブロック本体（`start..end`）から全レイヤーレコードとチャンネルオフセットを読む。
fn parse_layer_table(
    src: &mut dyn ReadSeek,
    psb: bool,
    start: u64,
    end: u64,
    limits: &Limits,
) -> Result<Vec<ParsedLayer>, EngineError> {
    if end.saturating_sub(start) < 2 {
        return Ok(Vec::new());
    }
    src.seek(SeekFrom::Start(start))?;
    let count_raw = be16(&read_exact(src, 2)?) as i16;
    let count = usize::from(count_raw.unsigned_abs());
    if count == 0 {
        return Ok(Vec::new());
    }
    if count > MAX_PSD_LAYERS {
        return Err(EngineError::Limit(format!(
            "PSD のレイヤー数が上限（{MAX_PSD_LAYERS}）を超えています"
        )));
    }
    let mut layers = Vec::with_capacity(count);
    let mut raw_channels: Vec<Vec<(i16, u64)>> = Vec::with_capacity(count);
    for idx in 0..count {
        let pos = src.stream_position()?;
        if pos.checked_add(18).is_none_or(|e| e > end) {
            return Err(err("レイヤーレコードが途中で切れています"));
        }
        let rect_raw = read_exact(src, 18)?;
        let top = be32_i(&rect_raw[0..4]);
        let left = be32_i(&rect_raw[4..8]);
        let bottom = be32_i(&rect_raw[8..12]);
        let right = be32_i(&rect_raw[12..16]);
        let num_channels = be16(&rect_raw[16..18]);
        if bottom < top || right < left {
            return Err(err("レイヤーの矩形が不正です"));
        }
        let w64 = i64::from(right) - i64::from(left);
        let h64 = i64::from(bottom) - i64::from(top);
        let width =
            u32::try_from(w64).map_err(|_| EngineError::Limit("レイヤーが大きすぎます".into()))?;
        let height =
            u32::try_from(h64).map_err(|_| EngineError::Limit("レイヤーが大きすぎます".into()))?;
        if (width > 0 && u64::from(width) > limits.max_dim)
            || (height > 0 && u64::from(height) > limits.max_dim)
        {
            return Err(EngineError::Limit("レイヤーが大きすぎます".into()));
        }
        if num_channels > 56 {
            return Err(err("レイヤーのチャンネル数が多すぎます"));
        }
        let ch_entry_size = if psb { 10u64 } else { 6u64 };
        let ch_table_bytes = u64::from(num_channels) * ch_entry_size;
        if src
            .stream_position()?
            .checked_add(ch_table_bytes + 16)
            .is_none_or(|e| e > end)
        {
            return Err(err("レイヤーのチャンネル表が途中で切れています"));
        }
        let mut chs = Vec::with_capacity(usize::from(num_channels));
        for _ in 0..num_channels {
            let cid = be16(&read_exact(src, 2)?) as i16;
            let clen = read_u64_len(src, psb)?;
            chs.push((cid, clen));
        }
        let tail = read_exact(src, 16)?;
        if &tail[0..4] != b"8BIM" {
            return Err(err("レイヤーの合成モード署名が正しくありません"));
        }
        let blend_key = [tail[4], tail[5], tail[6], tail[7]];
        let opacity = tail[8];
        let clipping = tail[9] != 0;
        let flags = tail[10];
        let visible = (flags & 0x02) == 0;
        let extra_len = u64::from(be32(&tail[12..16]));
        let extra_start = src.stream_position()?;
        let extra_end = extra_start
            .checked_add(extra_len)
            .filter(|e| *e <= end)
            .ok_or_else(|| err("レイヤーの追加データが途中で切れています"))?;
        // 過剰な extra_data でメモリを食いつぶさないよう `limits.max_meta_bytes` 上限を厳密に確認する
        if extra_len > limits.max_meta_bytes {
            return Err(EngineError::Limit(
                "レイヤーの追加データが大きすぎます".into(),
            ));
        }
        let extra = read_exact(src, extra_len as usize)?;
        let has_real_mask = chs.iter().any(|(cid, _)| *cid == -3);
        let parsed_extra = parse_layer_extra(&extra, psb, has_real_mask)?;
        let _ = extra_end;

        let mut warnings = parsed_extra.warnings;
        let name = parsed_extra.name;
        for w in &mut warnings {
            if w.layer_name.is_none() && !name.is_empty() {
                w.layer_name = Some(name.clone());
            }
        }
        let has_mask_ch = chs.iter().any(|(cid, _)| *cid == -2);
        let mask = if has_mask_ch { parsed_extra.mask } else { None };
        if chs.iter().any(|(cid, _)| *cid == -3)
            && !warnings
                .iter()
                .any(|w| w.kind == PsdUnsupportedKind::VectorMask)
        {
            warnings.push(PsdLayerWarning {
                kind: PsdUnsupportedKind::VectorMask,
                layer_name: (!name.is_empty()).then(|| name.clone()),
                message: "ベクタマスク併用レイヤーは合成済みマスク（-2）として展開しました".into(),
            });
        }
        let locked = parsed_extra.locked;
        raw_channels.push(chs);
        layers.push(ParsedLayer {
            index: idx as u32,
            top,
            left,
            width,
            height,
            blend_key,
            opacity,
            clipping,
            visible,
            locked,
            name,
            divider: parsed_extra.divider,
            mask,
            channels: Vec::new(),
            warnings,
        });
    }

    // 続けて各レイヤーのチャンネルデータの先頭オフセットを記録（読み込みは要求時のみ）
    let mut cursor = src.stream_position()?;
    for (layer, chs) in layers.iter_mut().zip(raw_channels) {
        layer.channels.reserve(chs.len());
        for (cid, clen) in chs {
            let next = cursor
                .checked_add(clen)
                .filter(|e| *e <= end)
                .ok_or_else(|| err("レイヤーのチャンネルデータが途中で切れています"))?;
            layer.channels.push(ChannelLoc {
                id: cid,
                offset: cursor,
                len: clen,
            });
            cursor = next;
        }
    }
    Ok(layers)
}

struct ParsedExtra {
    name: String,
    locked: bool,
    divider: SectionDivider,
    mask: Option<PsdMaskInfo>,
    warnings: Vec<PsdLayerWarning>,
}

/// レイヤーレコードの `extra_data`（マスク・ブレンド範囲・Pascal 名・追加レイヤー情報）を解析する。
fn parse_layer_extra(
    extra: &[u8],
    psb: bool,
    has_real_mask: bool,
) -> Result<ParsedExtra, EngineError> {
    let mut pos = 0usize;
    let mut warnings = Vec::new();

    // 1. Layer Mask / Adjustment Layer Data
    if pos + 4 > extra.len() {
        return Err(err("レイヤーマスクの長さが読めません"));
    }
    let mask_len = be32(&extra[pos..pos + 4]) as usize;
    pos += 4;
    if pos.checked_add(mask_len).is_none_or(|e| e > extra.len()) {
        return Err(err("レイヤーマスクデータが途中で切れています"));
    }
    let mask_slice = &extra[pos..pos + mask_len];
    pos += mask_len;

    let mask = if mask_len >= 20 {
        let top = be32_i(&mask_slice[0..4]);
        let left = be32_i(&mask_slice[4..8]);
        let bottom = be32_i(&mask_slice[8..12]);
        let right = be32_i(&mask_slice[12..16]);
        if bottom < top || right < left {
            return Err(err("レイヤーマスクの矩形が不正です"));
        }
        let default_color = mask_slice[16];
        let flags = mask_slice[17];
        // Adobe PSD 仕様：
        // - `-3`（Real User Mask）共存時、またはパラメータなし 36B 拡張版ではバイト 18..36 が
        //   real_flags (1B) + real_default_color (1B) + real_rect (16B)、`flags & 0x10` の
        //   mask_parameters はオフセット 36 から始まる。
        // - `-3` なし＋`flags & 0x10` で全 4 パラメータを持つ場合（37〜40B `>= 36`）は
        //   real ヘッダが存在せずオフセット 18 から mask_parameters が始まる（R2-M4）。
        let has_real_header = mask_len >= 36 && (has_real_mask || (flags & 0x10) == 0);
        let param_off = if has_real_header {
            let real_top = be32_i(&mask_slice[20..24]);
            let real_left = be32_i(&mask_slice[24..28]);
            let real_bottom = be32_i(&mask_slice[28..32]);
            let real_right = be32_i(&mask_slice[32..36]);
            if real_bottom < real_top || real_right < real_left {
                return Err(err("実レイヤーマスクの矩形が不正です"));
            }
            36usize
        } else {
            18usize
        };
        if (flags & 0x10) != 0 && param_off < mask_slice.len() {
            // マスク詳細パラメータ（user / vector density & feather）が存在する
            let params = mask_slice[param_off];
            let mut pp = param_off + 1;
            if (params & 0x01) != 0 && pp < mask_slice.len() {
                if mask_slice[pp] < 255 {
                    warnings.push(PsdLayerWarning {
                        kind: PsdUnsupportedKind::OtherAttribute,
                        layer_name: None,
                        message: "レイヤーマスクの濃度（Density）設定は未対応です".into(),
                    });
                }
                pp += 1;
            }
            if (params & 0x02) != 0 && pp + 8 <= mask_slice.len() {
                let feather = f64::from_be_bytes([
                    mask_slice[pp],
                    mask_slice[pp + 1],
                    mask_slice[pp + 2],
                    mask_slice[pp + 3],
                    mask_slice[pp + 4],
                    mask_slice[pp + 5],
                    mask_slice[pp + 6],
                    mask_slice[pp + 7],
                ]);
                if feather.is_finite() && feather > 0.0 {
                    warnings.push(PsdLayerWarning {
                        kind: PsdUnsupportedKind::OtherAttribute,
                        layer_name: None,
                        message: "レイヤーマスクのぼかし（Feather）パラメータは未対応です".into(),
                    });
                }
                pp += 8;
            }
            if (params & 0x04) != 0 && pp < mask_slice.len() {
                if mask_slice[pp] < 255 {
                    warnings.push(PsdLayerWarning {
                        kind: PsdUnsupportedKind::OtherAttribute,
                        layer_name: None,
                        message: "ベクタマスクの濃度（Density）設定は未対応です".into(),
                    });
                }
                pp += 1;
            }
            if (params & 0x08) != 0 && pp + 8 <= mask_slice.len() {
                let vfeather = f64::from_be_bytes([
                    mask_slice[pp],
                    mask_slice[pp + 1],
                    mask_slice[pp + 2],
                    mask_slice[pp + 3],
                    mask_slice[pp + 4],
                    mask_slice[pp + 5],
                    mask_slice[pp + 6],
                    mask_slice[pp + 7],
                ]);
                if vfeather.is_finite() && vfeather > 0.0 {
                    warnings.push(PsdLayerWarning {
                        kind: PsdUnsupportedKind::OtherAttribute,
                        layer_name: None,
                        message: "ベクタマスクのぼかし（Feather）パラメータは未対応です".into(),
                    });
                }
            }
        }
        Some(PsdMaskInfo {
            left,
            top,
            right,
            bottom,
            default_color,
            position_relative: (flags & 0x01) != 0,
            disabled: (flags & 0x02) != 0,
            invert: (flags & 0x04) != 0,
        })
    } else {
        None
    };

    // 2. Layer Blending Ranges Data（スキップ）
    if pos + 4 > extra.len() {
        return Err(err("レイヤーブレンド範囲の長さが読めません"));
    }
    let br_len = be32(&extra[pos..pos + 4]) as usize;
    pos += 4;
    if pos.checked_add(br_len).is_none_or(|e| e > extra.len()) {
        return Err(err("レイヤーブレンド範囲が途中で切れています"));
    }
    pos += br_len;

    // 3. Layer Name（Pascal 文字列・長さ含め 4 バイト境界にパディング）
    if pos >= extra.len() {
        return Err(err("レイヤー名が途中で切れています"));
    }
    let name_len = usize::from(extra[pos]);
    let name_padded = (1 + name_len).next_multiple_of(4);
    if pos.checked_add(name_padded).is_none_or(|e| e > extra.len()) {
        return Err(err("レイヤー名が途中で切れています"));
    }
    let pascal_name = decode_pascal_name(&extra[pos + 1..pos + 1 + name_len]);
    pos += name_padded;

    // 4. Additional Layer Information（`luni`・`lspf`・`lsct`・`lsdk`・未対応要素）
    let mut luni_name: Option<String> = None;
    let mut locked = false;
    let mut divider = SectionDivider::None;
    while pos + 12 <= extra.len() {
        let sig = &extra[pos..pos + 4];
        if sig != b"8BIM" && sig != b"8B64" {
            break;
        }
        let key = [
            extra[pos + 4],
            extra[pos + 5],
            extra[pos + 6],
            extra[pos + 7],
        ];
        let wide = psb && is_wide_psb_key(&key);
        let header_len = if wide { 16usize } else { 12usize };
        if pos + header_len > extra.len() {
            break;
        }
        let len_u64 = if wide {
            be64(&extra[pos + 8..pos + 16])
        } else {
            u64::from(be32(&extra[pos + 8..pos + 12]))
        };
        let Ok(len) = usize::try_from(len_u64) else {
            break;
        };
        let data_start = pos + header_len;
        let Some(data_end) = data_start.checked_add(len).filter(|&e| e <= extra.len()) else {
            break;
        };
        let data = &extra[data_start..data_end];
        match &key {
            b"luni" => {
                if let Some(n) = decode_luni(data) {
                    luni_name = Some(n);
                }
            }
            b"lspf" if data.len() >= 4 => {
                let bits = be32(&data[0..4]);
                // 透明・複合・位置・全保護のいずれかが立っていればロック扱い
                if (bits & 0x8000_0007) != 0 {
                    locked = true;
                }
            }
            b"lsct" | b"lsdk" if data.len() >= 4 => {
                let dtype = be32(&data[0..4]);
                let mode_override = if data.len() >= 12 && &data[4..8] == b"8BIM" {
                    Some([data[8], data[9], data[10], data[11]])
                } else {
                    None
                };
                divider = match dtype {
                    1 | 2 => SectionDivider::GroupStart(mode_override),
                    3 => SectionDivider::GroupEnd,
                    _ => SectionDivider::None,
                };
            }
            b"iOpa" if !data.is_empty() && data[0] < 255 => {
                warnings.push(PsdLayerWarning {
                    kind: PsdUnsupportedKind::OtherAttribute,
                    layer_name: None,
                    message: "塗り不透明度（Fill Opacity）は未対応のため不透明度のみ反映しました"
                        .into(),
                });
            }
            _ => {
                if let Some((kind, msg)) = classify_unsupported_key(&key)
                    && !warnings.iter().any(|w| w.kind == kind)
                {
                    warnings.push(PsdLayerWarning {
                        kind,
                        layer_name: None,
                        message: msg.to_string(),
                    });
                }
            }
        }
        // 追加ブロック境界は 2 バイト・4 バイト・無パディングの順に次の 8BIM/8B64 を照合して進む
        let p2 = data_start.checked_add(len.next_multiple_of(2));
        let p4 = data_start.checked_add(len.next_multiple_of(4));
        let has_sig = |at: usize| -> bool {
            at + 4 <= extra.len()
                && (&extra[at..at + 4] == b"8BIM" || &extra[at..at + 4] == b"8B64")
        };
        if let Some(n2) = p2
            && has_sig(n2)
        {
            pos = n2;
        } else if let Some(n4) = p4
            && has_sig(n4)
        {
            pos = n4;
        } else if has_sig(data_end) {
            pos = data_end;
        } else if let Some(n2) = p2 {
            pos = n2;
        } else {
            break;
        }
    }

    Ok(ParsedExtra {
        name: luni_name.unwrap_or(pascal_name),
        locked,
        divider,
        mask,
        warnings,
    })
}

impl ParsedPsdLayers {
    /// レイヤーの `Color` 出力形式を求める。
    fn color_format(&self, layer: &ParsedLayer) -> PixelFormat {
        let has_alpha =
            layer.width == 0 || layer.height == 0 || layer.channels.iter().any(|c| c.id == -1);
        match (self.mode, has_alpha, self.depth == 16) {
            (Mode::Gray, false, false) => PixelFormat::Gray8,
            (Mode::Gray, true, false) => PixelFormat::GrayA8,
            (Mode::Gray, false, true) => PixelFormat::Gray16,
            (Mode::Gray, true, true) => PixelFormat::GrayA16,
            (_, false, false) => PixelFormat::Rgb8,
            (_, true, false) => PixelFormat::Rgba8,
            (_, false, true) => PixelFormat::Rgb16,
            (_, true, true) => PixelFormat::Rgba16,
        }
    }

    /// ユーザーマスク `-2` の出力形式を求める。
    fn mask_format(&self) -> PixelFormat {
        if self.depth == 16 {
            PixelFormat::Gray16
        } else {
            PixelFormat::Gray8
        }
    }

    /// 指定 [`LayerDecode`] の形を求める（画素データは読まない）。
    pub(super) fn layer_shape(&self, ld: LayerDecode) -> Result<Shape, EngineError> {
        let layer = self
            .layers
            .get(ld.index as usize)
            .ok_or_else(|| err(format!("レイヤー {} がありません", ld.index)))?;
        match ld.channel {
            LayerChannel::Color => {
                let fmt = self.color_format(layer);
                let (w, h) = if layer.width == 0 || layer.height == 0 {
                    (self.width, self.height)
                } else {
                    (layer.width, layer.height)
                };
                Ok(Shape::Image {
                    w: Dim::Exact(u64::from(w)),
                    h: Dim::Exact(u64::from(h)),
                    fmt,
                })
            }
            LayerChannel::Mask => {
                if layer.mask.is_none() || !layer.channels.iter().any(|c| c.id == -2) {
                    return Err(err(format!(
                        "レイヤー {} にはユーザーマスクがありません",
                        ld.index
                    )));
                }
                Ok(Shape::Image {
                    w: Dim::Exact(u64::from(self.width)),
                    h: Dim::Exact(u64::from(self.height)),
                    fmt: self.mask_format(),
                })
            }
        }
    }

    /// 指定 [`LayerDecode`] の画素値を読む。
    pub(super) fn decode_layer(
        &self,
        src: &mut dyn ReadSeek,
        ld: LayerDecode,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Value, EngineError> {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let layer = self
            .layers
            .get(ld.index as usize)
            .ok_or_else(|| err(format!("レイヤー {} がありません", ld.index)))?;
        match ld.channel {
            LayerChannel::Color => self.decode_color(src, layer, limits, mon),
            LayerChannel::Mask => self.decode_mask(src, layer, limits, mon),
        }
    }

    fn decode_color(
        &self,
        src: &mut dyn ReadSeek,
        layer: &ParsedLayer,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Value, EngineError> {
        let fmt = self.color_format(layer);
        if layer.width == 0 || layer.height == 0 {
            let px = Raster::zeroed(self.width, self.height, fmt, None)?;
            return Ok(Value::Image(Arc::new(Image {
                px,
                meta: self.meta.clone(),
            })));
        }
        let (w, h) = (layer.width, layer.height);
        let shape = Shape::Image {
            w: Dim::Exact(u64::from(w)),
            h: Dim::Exact(u64::from(h)),
            fmt,
        };
        limits.check(&shape).map_err(EngineError::Limit)?;

        let color_ids: &[i16] = if self.mode == Mode::Gray {
            &[0]
        } else {
            &[0, 1, 2]
        };
        let has_alpha = layer.channels.iter().any(|c| c.id == -1);
        let mut wanted_ids: Vec<i16> = color_ids.to_vec();
        if has_alpha {
            wanted_ids.push(-1);
        }
        let sixteen = self.depth == 16;
        let row_bytes = (w as usize)
            .checked_mul(if sixteen { 2 } else { 1 })
            .ok_or_else(|| EngineError::Limit("画像が大きすぎます".into()))?;
        let plane_bytes = row_bytes
            .checked_mul(h as usize)
            .ok_or_else(|| EngineError::Limit("画像が大きすぎます".into()))?;

        let mut planes: Vec<Vec<u8>> = Vec::with_capacity(wanted_ids.len());
        for &cid in &wanted_ids {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            if let Some(loc) = layer.channels.iter().find(|c| c.id == cid) {
                planes.push(decode_channel_plane(
                    src, self.psb, self.depth, w, h, *loc, limits, mon,
                )?);
            } else {
                // 欠落した色チャンネルは 0 埋め（安全フォールバック）
                planes.push(try_vec(plane_bytes, 0u8)?);
            }
        }

        let used = wanted_ids.len();
        let bpp = fmt.bytes_per_pixel();
        let mut b = RasterBuilder::new(w, h, fmt, None)?;
        let mut out = try_vec((w as usize) * bpp, 0u8)?;
        for y in 0..h as usize {
            if y & 63 == 0 && mon.canceled() {
                return Err(EngineError::Canceled);
            }
            if sixteen {
                for x in 0..w as usize {
                    let src_off = y * row_bytes + x * 2;
                    for (c, plane) in planes.iter().enumerate().take(used) {
                        let v = be16(&plane[src_off..src_off + 2]);
                        let dst_off = (x * used + c) * 2;
                        out[dst_off..dst_off + 2].copy_from_slice(&v.to_le_bytes());
                    }
                }
            } else {
                for x in 0..w as usize {
                    let src_off = y * row_bytes + x;
                    for (c, plane) in planes.iter().enumerate().take(used) {
                        out[x * used + c] = plane[src_off];
                    }
                }
            }
            b.push_row(&out)?;
        }
        Ok(Value::Image(Arc::new(Image {
            px: b.finish()?,
            meta: self.meta.clone(),
        })))
    }

    fn decode_mask(
        &self,
        src: &mut dyn ReadSeek,
        layer: &ParsedLayer,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Value, EngineError> {
        let Some(mask) = layer.mask else {
            return Err(err(format!(
                "レイヤー {} にはユーザーマスクがありません",
                layer.index
            )));
        };
        let Some(loc) = layer.channels.iter().find(|c| c.id == -2).copied() else {
            return Err(err(format!(
                "レイヤー {} のマスクチャンネル（-2）がありません",
                layer.index
            )));
        };
        let fmt = self.mask_format();
        let canvas_shape = Shape::Image {
            w: Dim::Exact(u64::from(self.width)),
            h: Dim::Exact(u64::from(self.height)),
            fmt,
        };
        limits.check(&canvas_shape).map_err(EngineError::Limit)?;

        let mw64 = i64::from(mask.right) - i64::from(mask.left);
        let mh64 = i64::from(mask.bottom) - i64::from(mask.top);
        let mw = u32::try_from(mw64)
            .map_err(|_| EngineError::Limit("レイヤーマスクが大きすぎます".into()))?;
        let mh = u32::try_from(mh64)
            .map_err(|_| EngineError::Limit("レイヤーマスクが大きすぎます".into()))?;
        if (mw > 0 && u64::from(mw) > limits.max_dim) || (mh > 0 && u64::from(mh) > limits.max_dim)
        {
            return Err(EngineError::Limit("レイヤーマスクが大きすぎます".into()));
        }

        let sixteen = self.depth == 16;
        let bg8 = if mask.invert {
            255u8.wrapping_sub(mask.default_color)
        } else {
            mask.default_color
        };
        let bg16 = u16::from(bg8) * 257;

        // 空のマスク矩形なら外周既定値だけで全面生成（0 なら疎な Tile::Zero でヒープ 0 B）
        if mw == 0 || mh == 0 {
            let px = if bg8 == 0 {
                Raster::zeroed(self.width, self.height, fmt, None)?
            } else if sixteen {
                Raster::filled(self.width, self.height, fmt, None, &bg16.to_le_bytes())?
            } else {
                Raster::filled(self.width, self.height, fmt, None, &[bg8])?
            };
            return Ok(Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            })));
        }

        let plane = decode_channel_plane(src, self.psb, self.depth, mw, mh, loc, limits, mon)?;
        let m_left = i64::from(mask.left);
        let m_top = i64::from(mask.top);
        let m_right = i64::from(mask.right);
        let m_bottom = i64::from(mask.bottom);
        let m_row_bytes = (mw as usize) * if sixteen { 2 } else { 1 };
        let bpp = fmt.bytes_per_pixel();
        let invert = mask.invert;

        // キャンバス全体へ疎なタイル生成（マスク矩形外で bg == 0 のタイルは 0 B ヒープ）
        let px = Raster::from_tile_choices(
            self.width,
            self.height,
            fmt,
            None,
            mon,
            None,
            None,
            None,
            |_tx, _ty, rect| {
                let rx0 = rect.x;
                let ry0 = rect.y;
                let rx1 = rect.right();
                let ry1 = rect.bottom();
                let ix0 = rx0.max(m_left);
                let iy0 = ry0.max(m_top);
                let ix1 = rx1.min(m_right);
                let iy1 = ry1.min(m_bottom);
                if ix0 >= ix1 || iy0 >= iy1 {
                    if bg8 == 0 {
                        return Ok(TileChoice::Zero);
                    }
                    let mut buf = alloc_zeroed((rect.w as usize) * (rect.h as usize) * bpp)?;
                    if sixteen {
                        let b = bg16.to_le_bytes();
                        for chunk in buf.as_chunks_mut::<2>().0 {
                            *chunk = b;
                        }
                    } else {
                        buf.fill(bg8);
                    }
                    return Ok(TileChoice::Data(buf));
                }
                let mut buf = alloc_zeroed((rect.w as usize) * (rect.h as usize) * bpp)?;
                if bg8 != 0 {
                    if sixteen {
                        let b = bg16.to_le_bytes();
                        for chunk in buf.as_chunks_mut::<2>().0 {
                            *chunk = b;
                        }
                    } else {
                        buf.fill(bg8);
                    }
                }
                let tw = rect.w as usize;
                let copy_w = (ix1 - ix0) as usize;
                let fully_covered = ix0 == rx0 && ix1 == rx1 && iy0 == ry0 && iy1 == ry1;
                let mut any_nonzero = bg8 != 0 && !fully_covered;
                for cy in iy0..iy1 {
                    let dy = (cy - ry0) as usize;
                    let sy = (cy - m_top) as usize;
                    let dx0 = (ix0 - rx0) as usize;
                    let sx0 = (ix0 - m_left) as usize;
                    if sixteen {
                        for k in 0..copy_w {
                            let s_off = sy * m_row_bytes + (sx0 + k) * 2;
                            let mut v = be16(&plane[s_off..s_off + 2]);
                            if invert {
                                v = 65_535u16 - v;
                            }
                            if v != 0 {
                                any_nonzero = true;
                            }
                            let d_off = (dy * tw + dx0 + k) * 2;
                            buf[d_off..d_off + 2].copy_from_slice(&v.to_le_bytes());
                        }
                    } else {
                        for k in 0..copy_w {
                            let mut v = plane[sy * m_row_bytes + sx0 + k];
                            if invert {
                                v = 255u8 - v;
                            }
                            if v != 0 {
                                any_nonzero = true;
                            }
                            buf[dy * tw + dx0 + k] = v;
                        }
                    }
                }
                if !any_nonzero {
                    Ok(TileChoice::Zero)
                } else {
                    Ok(TileChoice::Data(buf))
                }
            },
        )?;
        Ok(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        })))
    }

    /// 逆順 `lsct` / `lsdk` から木構造を復元して [`PsdLayerDocument`] を組む（明示スタック・深さ上限 64）。
    fn into_document(self) -> Result<PsdLayerDocument, EngineError> {
        let mut root: Vec<PsdTreeNode> = Vec::new();
        let mut stack: Vec<Vec<PsdTreeNode>> = Vec::new();
        let mut warnings: Vec<PsdLayerWarning> = Vec::new();

        for layer in self.layers {
            warnings.extend(layer.warnings);
            match layer.divider {
                SectionDivider::GroupEnd => {
                    if stack.len() >= MAX_PSD_GROUP_DEPTH {
                        return Err(EngineError::Limit(format!(
                            "PSD のグループ入れ子が深すぎます（上限 {MAX_PSD_GROUP_DEPTH} 段）"
                        )));
                    }
                    stack.push(Vec::new());
                }
                SectionDivider::GroupStart(mode_override) => {
                    let children = stack.pop().unwrap_or_default();
                    let effective_key = mode_override.unwrap_or(layer.blend_key);
                    let (pass_through, blend_mode) = if &effective_key == b"pass" {
                        (true, LayerBlendMode::Normal)
                    } else if let Some(m) = psd_blend_key_to_mode(&effective_key) {
                        (false, m)
                    } else {
                        warnings.push(PsdLayerWarning {
                            kind: PsdUnsupportedKind::BlendMode,
                            layer_name: (!layer.name.is_empty()).then(|| layer.name.clone()),
                            message: format!(
                                "未対応のグループ合成モード（{}）を通常へフォールバックしました",
                                key_ascii(&effective_key)
                            ),
                        });
                        (false, LayerBlendMode::Normal)
                    };
                    let node = PsdTreeNode::Group(PsdGroupInfo {
                        index: layer.index,
                        name: layer.name,
                        pass_through,
                        blend_mode,
                        opacity: layer.opacity,
                        visible: layer.visible,
                        locked: layer.locked,
                        clipping: layer.clipping,
                        mask: layer.mask,
                        children,
                    });
                    stack.last_mut().unwrap_or(&mut root).push(node);
                }
                SectionDivider::None => {
                    let blend_mode = if let Some(m) = psd_blend_key_to_mode(&layer.blend_key) {
                        m
                    } else {
                        warnings.push(PsdLayerWarning {
                            kind: PsdUnsupportedKind::BlendMode,
                            layer_name: (!layer.name.is_empty()).then(|| layer.name.clone()),
                            message: format!(
                                "未対応の合成モード（{}）を通常へフォールバックしました",
                                key_ascii(&layer.blend_key)
                            ),
                        });
                        LayerBlendMode::Normal
                    };
                    let has_alpha = layer.channels.iter().any(|c| c.id == -1);
                    let node = PsdTreeNode::Layer(PsdLayerInfo {
                        index: layer.index,
                        name: layer.name,
                        offset: (layer.left, layer.top),
                        width: layer.width,
                        height: layer.height,
                        blend_mode,
                        opacity: layer.opacity,
                        visible: layer.visible,
                        locked: layer.locked,
                        clipping: layer.clipping,
                        has_alpha,
                        mask: layer.mask,
                    });
                    stack.last_mut().unwrap_or(&mut root).push(node);
                }
            }
        }
        // 閉じ対応の欠けた不正スタックが残っていれば、レイヤーを落とさずルートへ合流する
        while let Some(orphan_children) = stack.pop() {
            root.extend(orphan_children);
        }

        Ok(PsdLayerDocument {
            width: self.width,
            height: self.height,
            depth: self.depth,
            grayscale: self.mode == Mode::Gray,
            meta: self.meta,
            nodes: root,
            warnings,
        })
    }
}

/// 1 チャンネル分の画素平面（圧縮 0/1/2/3）を復号する。
#[allow(clippy::too_many_arguments)]
fn decode_channel_plane(
    src: &mut dyn ReadSeek,
    psb: bool,
    depth: u16,
    w: u32,
    h: u32,
    loc: ChannelLoc,
    limits: &Limits,
    mon: &dyn Monitor,
) -> Result<Vec<u8>, EngineError> {
    let sixteen = depth == 16;
    let row_bytes = (w as usize)
        .checked_mul(if sixteen { 2 } else { 1 })
        .ok_or_else(|| EngineError::Limit("画像が大きすぎます".into()))?;
    let plane_bytes = row_bytes
        .checked_mul(h as usize)
        .filter(|&n| n as u64 <= limits.max_value_bytes)
        .ok_or_else(|| EngineError::Limit("画像が大きすぎます".into()))?;
    if loc.len < 2 {
        return Err(err("レイヤーのチャンネルデータが途中で切れています"));
    }
    src.seek(SeekFrom::Start(loc.offset))?;
    let compression = be16(&read_exact(src, 2)?);
    let payload_len = loc.len - 2;
    match compression {
        0 => {
            if payload_len < plane_bytes as u64 {
                return Err(err("レイヤーの Raw 画素データが途中で切れています"));
            }
            read_exact(src, plane_bytes)
        }
        1 => {
            let count_w: usize = if psb { 4 } else { 2 };
            let counts_bytes = (h as usize)
                .checked_mul(count_w)
                .ok_or_else(|| err("RLE 行数表の長さがあふれます"))?;
            if counts_bytes as u64 > payload_len {
                return Err(err("レイヤーの RLE 行長さ表が途中で切れています"));
            }
            let counts_raw = read_exact(src, counts_bytes)?;
            let mut counts = Vec::new();
            counts
                .try_reserve_exact(h as usize)
                .map_err(|_| EngineError::Limit("RLE 行長さ表を確保できません".into()))?;
            let mut sum = 0u64;
            for chunk in counts_raw.chunks_exact(count_w) {
                let n = if count_w == 4 {
                    be32(chunk) as usize
                } else {
                    usize::from(be16(chunk))
                };
                if n > row_bytes.saturating_mul(2).saturating_add(16) {
                    return Err(err("レイヤーの RLE 行が長すぎます"));
                }
                sum = sum.saturating_add(n as u64);
                counts.push(n);
            }
            if sum > payload_len.saturating_sub(counts_bytes as u64) {
                return Err(err("レイヤーの RLE データが途中で切れています"));
            }
            let mut out = try_vec(plane_bytes, 0u8)?;
            for (y, &n) in counts.iter().enumerate() {
                if y & 63 == 0 && mon.canceled() {
                    return Err(EngineError::Canceled);
                }
                let data = read_exact(src, n)?;
                unpack_bits(&data, &mut out[y * row_bytes..(y + 1) * row_bytes])?;
            }
            Ok(out)
        }
        2 | 3 => {
            // 展開前に圧縮列の長さ上限を検証して安全確保
            let max_compressed = limits.max_value_bytes.saturating_add(1 << 20);
            if payload_len > max_compressed {
                return Err(EngineError::Limit(
                    "圧縮されたレイヤーデータが大きすぎます".into(),
                ));
            }
            let compressed = read_exact(src, payload_len as usize)?;
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let mut plane = match zlib::inflate_exact(&compressed, plane_bytes) {
                Ok(out) => out,
                Err(zlib::Error::Z(zlib::ZError::Alloc(n))) => {
                    return Err(EngineError::Limit(format!(
                        "{n} バイトの領域を確保できません"
                    )));
                }
                Err(_) => {
                    return Err(err("ZIP レイヤーのデータが壊れているか大きさが合いません"));
                }
            };
            if compression == 3 {
                unpredict_horizontal(&mut plane, w as usize, h as usize, depth);
            }
            Ok(plane)
        }
        _ => Err(err(format!(
            "レイヤーの圧縮方式 {compression} は読めません"
        ))),
    }
}

/// ZIP with prediction（圧縮 3）の水平差分予測を復号する（8bit バイト差分／16bit BE `u16` サンプル差分）。
pub(super) fn unpredict_horizontal(plane: &mut [u8], w: usize, h: usize, depth: u16) {
    if w <= 1 || h == 0 {
        return;
    }
    if depth == 16 {
        let row_bytes = w * 2;
        for y in 0..h {
            let row = &mut plane[y * row_bytes..(y + 1) * row_bytes];
            let mut prev = u16::from_be_bytes([row[0], row[1]]);
            for x in 1..w {
                let i = x * 2;
                let delta = u16::from_be_bytes([row[i], row[i + 1]]);
                prev = prev.wrapping_add(delta);
                let b = prev.to_be_bytes();
                row[i] = b[0];
                row[i + 1] = b[1];
            }
        }
    } else {
        for y in 0..h {
            let row = &mut plane[y * w..(y + 1) * w];
            for x in 1..w {
                row[x] = row[x].wrapping_add(row[x - 1]);
            }
        }
    }
}

/// 複数の [`DecodeOptions`] に対する形を 1 パスで取得する（[`super::PsdCodec::shapes_batch`] 本体）。
pub(super) fn shapes_batch_impl(
    src: &mut dyn ReadSeek,
    opts: &[DecodeOptions],
    limits: &Limits,
    mon: &dyn Monitor,
) -> Result<Vec<Shape>, EngineError> {
    if opts.is_empty() {
        return Ok(Vec::new());
    }
    let has_flat = opts.iter().any(|o| o.layer.is_none());
    let has_layer = opts.iter().any(|o| o.layer.is_some());
    let flat_shape = if has_flat {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        src.rewind()?;
        let hd = super::header(src, limits)?;
        Some(Shape::Image {
            w: Dim::Exact(u64::from(hd.w)),
            h: Dim::Exact(u64::from(hd.h)),
            fmt: hd.fmt,
        })
    } else {
        None
    };
    let parsed = if has_layer {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        src.rewind()?;
        Some(parse_layered_psd(src, limits)?)
    } else {
        None
    };
    let mut out = Vec::with_capacity(opts.len());
    for o in opts {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        match o.layer {
            None => {
                out.push(flat_shape.ok_or_else(|| err("合成済み画像の形が取得できませんでした"))?)
            }
            Some(ld) => {
                let p = parsed
                    .as_ref()
                    .ok_or_else(|| err("レイヤー表が取得できませんでした"))?;
                out.push(p.layer_shape(ld)?);
            }
        }
    }
    Ok(out)
}

/// 複数の [`DecodeOptions`] に対する画素値を 1 パスで読む（[`super::PsdCodec::decode_batch`] 本体）。
/// 重複する `DecodeOptions` は 1 回だけ復号して共有し、インデックス昇順で順方向シークする。
pub(super) fn decode_batch_impl(
    src: &mut dyn ReadSeek,
    opts: &[DecodeOptions],
    limits: &Limits,
    mon: &dyn Monitor,
) -> Result<Vec<Value>, EngineError> {
    if opts.is_empty() {
        return Ok(Vec::new());
    }
    let mut unique_layers: Vec<LayerDecode> = Vec::new();
    let mut needs_flat = false;
    for o in opts {
        match o.layer {
            None => needs_flat = true,
            Some(ld) => unique_layers.push(ld),
        }
    }
    unique_layers.sort();
    unique_layers.dedup();

    let mut decoded: BTreeMap<DecodeOptions, Value> = BTreeMap::new();
    if needs_flat {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        src.rewind()?;
        let v = super::decode_flat(src, limits, mon)?;
        decoded.insert(DecodeOptions::default(), v);
    }
    if !unique_layers.is_empty() {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        src.rewind()?;
        let parsed = parse_layered_psd(src, limits)?;
        for ld in unique_layers {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let v = parsed.decode_layer(src, ld, limits, mon)?;
            decoded.insert(DecodeOptions { layer: Some(ld) }, v);
        }
    }
    let mut out = Vec::with_capacity(opts.len());
    for o in opts {
        let v = decoded
            .get(o)
            .ok_or_else(|| err("要求されたレイヤーの復号結果が見つかりません"))?;
        out.push(v.clone());
    }
    Ok(out)
}

/// PSD のレイヤー木構造とメタデータ・未対応要素警告を検査する（リーダー版。M22 段 3）。
/// レイヤーを含まない PSD（`nodes.is_empty()`）や未対応カラーモード（Bitmap/Indexed 等）は `Ok(None)` を返す。
pub fn inspect_layers(
    src: &mut dyn ReadSeek,
    limits: &Limits,
) -> Result<Option<PsdLayerDocument>, EngineError> {
    src.rewind()?;
    let parsed = match parse_layered_psd(src, limits) {
        Ok(p) => p,
        Err(EngineError::Unsupported(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    if parsed.layers.is_empty() {
        return Ok(None);
    }
    let doc = parsed.into_document()?;
    if doc.nodes.is_empty() {
        return Ok(None);
    }
    Ok(Some(doc))
}

/// PSD ファイルのレイヤー木構造を検査する（ファイルパス版。M22 段 3）。
pub fn inspect_layers_path(
    path: &Path,
    limits: &Limits,
) -> Result<Option<PsdLayerDocument>, EngineError> {
    let mut src = BufReader::new(File::open(path)?);
    inspect_layers(&mut src, limits)
}
