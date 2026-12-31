//! 純 Rust レイヤー付き PSD 書き出しエンコーダ（`psd-kura-enc/1`。M22 段 4・docs/editing.md §22.5・§17 E75）。
//!
//! - **位置づけ**：通常の平坦保存（`CodecSet::encoders`）には混ぜず、エディタの
//!   「レイヤー付きで書き出す（PSD）…」およびライブラリ「書き出す…」のレイヤー付き PSD 専用口として使う。
//! - **形式**：PSD v1（`8BPS`・version `1`、幅・高さ `1..=30_000` px、ファイル長上限 `2 GiB - 1`、
//!   レイヤーレコード数上限 `32,767`［`i16::MAX`］）。
//!   - 8 ビット RGB/Gray：通常の Layer Info にレイヤーレコード群とチャンネルデータを記述。
//!   - 16 ビット RGB/Gray：Adobe 仕様どおり外側 Layer Info は長さ `0` とし、Global Additional Layer
//!     Information の `8BIMLr16` ブロックに 16 ビットビッグエンディアン層データを格納する。
//!   - 合成済み画像にアルファがあるときは `layer_count` を負数にするのに加え、Global Additional Layer
//!     Information へ `8BIMMtrn`（8bit）／`8BIMMt16`（16bit）を出力して `psd-kura-dec/1` 平坦デコードおよび
//!     Photoshop / Pixelmator Pro の双方で透過合成を確実に認識させる。
//! - **省メモリ設計（NFR-17）**：[`PsdEncoder`] はレイヤーを 1 枚ずつ受け取った瞬間に
//!   非ゼロ外接矩形トリム＋行単位 PackBits RLE 圧縮を行い、非圧縮 `Raster` を即座に解放できるようにする。
//!   末尾の合成済み画像（Image Data）も 1 行バッファ（最大 60 KiB）で `Write + Seek` へ直接ストリーム書き出しする。
//! - **決定性（R2）**：時刻や環境依存バイトを一切書かず、同一入力からは常に 1 バイトまで同一の PSD を出力する。

use std::io::{Cursor, Seek, SeekFrom, Write};

use crate::codec::psd::sanitize_layer_name;
use crate::codec::try_vec;
use crate::error::EngineError;
use crate::imaging::pixels::{down16, is_16, is_gray, luma, read_rgba, up8};
use crate::monitor::Monitor;
use crate::ops::layer::blend::LayerBlendMode;
use crate::value::raster::TILE;
use crate::value::{Image, ImageMeta, PixelFormat, Raster};

/// レイヤー付き PSD エンコーダの固定識別子。
pub const ENC_ID: &str = "psd-kura-enc/1";

/// PSD v1 の幅・高さ上限（ピクセル）。
pub const MAX_PSD_DIM: u32 = 30_000;

/// PSD v1 のレイヤーレコード数上限（符号付き 16 ビット `i16::MAX`）。
pub const MAX_PSD_RECORDS: usize = i16::MAX as usize;

/// PSD v1 のファイル長上限（2 GiB − 1 バイト）。
pub const MAX_PSD_FILE_BYTES: u64 = 0x7fff_ffff;

/// グループ入れ子の安全上限（`psd_layers::MAX_PSD_GROUP_DEPTH` と一致）。
pub const MAX_PSD_WRITE_GROUP_DEPTH: usize = 64;

fn limit_err(msg: impl Into<String>) -> EngineError {
    EngineError::Limit(msg.into())
}

fn unsupported_err(msg: impl Into<String>) -> EngineError {
    EngineError::Unsupported(msg.into())
}

fn encode_err(msg: impl Into<String>) -> EngineError {
    EngineError::Encode {
        codec: ENC_ID.to_string(),
        message: msg.into(),
    }
}

/// Kura の [`LayerBlendMode`]（全 20 種）を Adobe PSD 4 バイト合成モードキーへ写像する。
pub const fn mode_to_psd_blend_key(mode: LayerBlendMode) -> [u8; 4] {
    match mode {
        LayerBlendMode::Normal => *b"norm",
        LayerBlendMode::Darken => *b"dark",
        LayerBlendMode::Multiply => *b"mul ",
        LayerBlendMode::ColorBurn => *b"idiv",
        LayerBlendMode::LinearBurn => *b"lbrn",
        LayerBlendMode::Lighten => *b"lite",
        LayerBlendMode::Screen => *b"scrn",
        LayerBlendMode::ColorDodge => *b"div ",
        LayerBlendMode::LinearDodge => *b"lddg",
        LayerBlendMode::Overlay => *b"over",
        LayerBlendMode::SoftLight => *b"sLit",
        LayerBlendMode::HardLight => *b"hLit",
        LayerBlendMode::Difference => *b"diff",
        LayerBlendMode::Exclusion => *b"smud",
        LayerBlendMode::Subtract => *b"fsub",
        LayerBlendMode::Divide => *b"fdiv",
        LayerBlendMode::Hue => *b"hue ",
        LayerBlendMode::Saturation => *b"sat ",
        LayerBlendMode::Color => *b"colr",
        LayerBlendMode::Luminosity => *b"lum ",
    }
}

/// `f64` の不透明度（`0.0..=1.0`）を PSD の 1 バイト不透明度（`0..=255`）へ決定的に丸める。
#[inline]
pub fn opacity_f64_to_u8(opacity: f64) -> u8 {
    let clamped = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    ((clamped * 255.0 + 0.5) as u32).min(255) as u8
}

/// 出力 PSD のキャンバス仕様（幅・高さ・ビット深度・色モード・合成済みアルファ有無）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PsdCanvasSpec {
    /// キャンバス幅（px、`1..=MAX_PSD_DIM`）。
    pub width: u32,
    /// キャンバス高さ（px、`1..=MAX_PSD_DIM`）。
    pub height: u32,
    /// チャンネルビット深度（`8` または `16`）。
    pub depth: u16,
    /// `true` = Grayscale (mode 1)、`false` = RGB (mode 3)。
    pub grayscale: bool,
    /// 末尾の合成済み画像（Image Data）がアルファチャンネルを持つか。
    pub merged_has_alpha: bool,
}

impl PsdCanvasSpec {
    /// 最終合成画像 [`Image`] から出力 PSD のキャンバス仕様を決定・検証する。
    /// `Indexed8` はパレットに透過色があれば `Rgba8`、全色不透明なら `Rgb8` 相当として扱う。
    pub fn from_merged(merged: &Image) -> Result<Self, EngineError> {
        let w = merged.px.width();
        let h = merged.px.height();
        if w == 0 || h == 0 {
            return Err(encode_err(format!("画像の大きさが 0 です（{w}×{h}）")));
        }
        if w > MAX_PSD_DIM || h > MAX_PSD_DIM {
            return Err(unsupported_err(format!(
                "PSD v1 は {MAX_PSD_DIM} px を超える画像を書き出せません（{w}×{h}）"
            )));
        }
        let fmt = merged.px.format();
        let (depth, grayscale, merged_has_alpha) = match fmt {
            PixelFormat::Gray8 => (8, true, false),
            PixelFormat::GrayA8 => (8, true, true),
            PixelFormat::Gray16 => (16, true, false),
            PixelFormat::GrayA16 => (16, true, true),
            PixelFormat::Rgb8 => (8, false, false),
            PixelFormat::Rgba8 => (8, false, true),
            PixelFormat::Rgb16 => (16, false, false),
            PixelFormat::Rgba16 => (16, false, true),
            PixelFormat::Indexed8 => {
                let has_alpha = merged
                    .px
                    .palette()
                    .is_some_and(|p| p.colors.iter().any(|c| c[3] < 255));
                (8, false, has_alpha)
            }
        };
        Ok(Self {
            width: w,
            height: h,
            depth,
            grayscale,
            merged_has_alpha,
        })
    }

    fn color_channels(self) -> u16 {
        if self.grayscale { 1 } else { 3 }
    }

    fn merged_channels(self) -> u16 {
        self.color_channels() + u16::from(self.merged_has_alpha)
    }

    fn color_mode_id(self) -> u16 {
        if self.grayscale { 1 } else { 3 }
    }
}

/// 書き出すユーザーレイヤーマスク（チャンネル `-2`）の入力。
#[derive(Debug, Clone)]
pub struct PsdWriteMask {
    /// キャンバス座標系のマスク画素（`Gray8` または `Gray16`）。
    pub raster: Raster,
    /// マスク無効フラグ（`flags & 0x02`）。
    pub disabled: bool,
    /// マスク反転フラグ（`flags & 0x04`）。通常 Kura で評価済みのマスクは `false`。
    pub invert: bool,
    /// マスク位置連動フラグ（`flags & 0x01`。座標自体は常にキャンバス絶対座標）。
    pub position_relative: bool,
}

impl PsdWriteMask {
    /// 有効・非反転の標準マスクとして包む。
    pub fn active(raster: Raster) -> Self {
        Self {
            raster,
            disabled: false,
            invert: false,
            position_relative: false,
        }
    }
}

/// レイヤー 1 枚分の属性（画素は別渡しで逐次圧縮可能）。
#[derive(Debug, Clone)]
pub struct PsdLayerMeta {
    /// レイヤー名（`luni` UTF-16BE と Pascal フォールバックの両方へ書き出す）。
    pub name: String,
    /// キャンバス座標系での左上配置位置 `(left, top)`。
    pub offset: (i32, i32),
    /// PSD 合成モード（全 20 種）。
    pub blend_mode: LayerBlendMode,
    /// 不透明度（`0..=255`）。
    pub opacity: u8,
    /// 可視フラグ（`false` で PSD `flags & 0x02` を立てる）。
    pub visible: bool,
    /// 編集保護ロックフラグ（`true` で `lspf` 保護ビットを出力）。
    pub locked: bool,
    /// 下のレイヤーへクリッピングするか（`true` で `clipping = 1`）。
    pub clipping: bool,
}

/// グループ開始レコードの属性。
#[derive(Debug, Clone)]
pub struct PsdGroupMeta {
    /// グループ名（`luni` UTF-16BE と Pascal フォールバックの両方へ書き出す）。
    pub name: String,
    /// `true` = 通過グループ（`'pass'`）、`false` = 分離グループ。
    pub pass_through: bool,
    /// 分離グループの合成モード（通過グループでは無視され `'pass'` を出力）。
    pub blend_mode: LayerBlendMode,
    /// グループ不透明度（`0..=255`）。
    pub opacity: u8,
    /// グループ可視フラグ（`false` で PSD `flags & 0x02` を立てる）。
    pub visible: bool,
    /// グループ保護ロックフラグ（`true` で `lspf` 保護ビットを出力）。
    pub locked: bool,
    /// 下のレイヤーへクリッピングするか（`true` で `clipping = 1`）。
    pub clipping: bool,
}

/// 高レベル API 用の個別レイヤー記述。
#[derive(Debug, Clone)]
pub struct PsdWriteLayer {
    /// レイヤー名。
    pub name: String,
    /// キャンバス座標系での左上配置位置 `(left, top)`。
    pub offset: (i32, i32),
    /// `None` のときは空矩形（`0×0`）レイヤーとして出力する。
    pub raster: Option<Raster>,
    /// PSD 合成モード（全 20 種）。
    pub blend_mode: LayerBlendMode,
    /// 不透明度（`0..=255`）。
    pub opacity: u8,
    /// 可視フラグ。
    pub visible: bool,
    /// 保護ロックフラグ。
    pub locked: bool,
    /// 下のレイヤーへクリッピングするか。
    pub clipping: bool,
    /// ユーザーレイヤーマスク（チャンネル `-2`）。
    pub mask: Option<PsdWriteMask>,
}

/// 高レベル API 用のグループ記述（子ノードは背面→前面の順）。
#[derive(Debug, Clone)]
pub struct PsdWriteGroup {
    /// グループ名。
    pub name: String,
    /// `true` = 通過グループ（`'pass'`）、`false` = 分離グループ。
    pub pass_through: bool,
    /// 分離グループの合成モード（通過グループでは `'pass'` を出力）。
    pub blend_mode: LayerBlendMode,
    /// グループ不透明度（`0..=255`）。
    pub opacity: u8,
    /// グループ可視フラグ。
    pub visible: bool,
    /// グループ保護ロックフラグ。
    pub locked: bool,
    /// 下のレイヤーへクリッピングするか。
    pub clipping: bool,
    /// グループに付与するユーザーレイヤーマスク（チャンネル `-2`）。
    pub mask: Option<PsdWriteMask>,
    /// グループ配下の子ノード（背面→前面の順）。
    pub children: Vec<PsdWriteNode>,
}

/// 高レベル API 用のレイヤーツリーノード（背面→前面の順）。
#[derive(Debug, Clone)]
pub enum PsdWriteNode {
    /// 個別の画素レイヤー。
    Layer(PsdWriteLayer),
    /// レイヤーグループ（分離または通過）。
    Group(PsdWriteGroup),
}

/// 高レベル PSD 書き出し仕様（合成済み画像＋レイヤーツリー）。
pub struct PsdWriteSpec<'a> {
    /// Kura が描いた最終合成済み画像（メタデータ `icc`/`dpi`/`exif` もここから出力）。
    pub merged: &'a Image,
    /// レイヤーツリー（背面→前面の順）。空のときは `merged` を 1 レイヤーとして出力する。
    pub nodes: &'a [PsdWriteNode],
}

/// 圧縮済みマスクヘッダ情報。
struct PreparedMaskHeader {
    top: i32,
    left: i32,
    bottom: i32,
    right: i32,
    default_color: u8,
    flags: u8,
}

/// 圧縮済みチャンネル 1 本（`id` と `[compression(2B) || payload]`）。
struct PreparedChannel {
    id: i16,
    data: Vec<u8>,
}

/// グループ区切り情報（レコード書き出し用）。
enum PreparedDivider {
    None,
    GroupStart([u8; 4]),
    GroupEnd,
}

/// RLE 圧縮済みレイヤーレコード 1 件（非圧縮 `Raster` は保持しない）。
struct PreparedRecord {
    top: i32,
    left: i32,
    bottom: i32,
    right: i32,
    blend_key: [u8; 4],
    opacity: u8,
    clipping: bool,
    flags: u8,
    name: String,
    locked: bool,
    divider: PreparedDivider,
    mask_header: Option<PreparedMaskHeader>,
    channels: Vec<PreparedChannel>,
}

impl PreparedRecord {
    fn channel_bytes(&self) -> u64 {
        self.channels.iter().map(|c| c.data.len() as u64).sum()
    }
}

/// 逐次圧縮型のレイヤー付き PSD ビルダー（NFR-17 省メモリ設計）。
///
/// 呼び出し側は背面→前面の順に [`PsdEncoder::push_layer`]・[`PsdEncoder::begin_group`]・
/// [`PsdEncoder::end_group`] を呼び、各レイヤーの非圧縮 `Raster` を即座に解放しながら
/// 圧縮済みチャンネルのみを蓄積し、最後に [`PsdEncoder::finish_to_writer`] で PSD を出力する。
pub struct PsdEncoder {
    spec: PsdCanvasSpec,
    records: Vec<PreparedRecord>,
    total_compressed: u64,
    open_groups: usize,
}

impl PsdEncoder {
    /// 指定キャンバス仕様でエンコーダを初期化する。
    pub fn new(spec: PsdCanvasSpec) -> Result<Self, EngineError> {
        if spec.width == 0 || spec.height == 0 {
            return Err(encode_err(format!(
                "画像の大きさが 0 です（{}×{}）",
                spec.width, spec.height
            )));
        }
        if spec.width > MAX_PSD_DIM || spec.height > MAX_PSD_DIM {
            return Err(unsupported_err(format!(
                "PSD v1 は {MAX_PSD_DIM} px を超える画像を書き出せません（{}×{}）",
                spec.width, spec.height
            )));
        }
        if !matches!(spec.depth, 8 | 16) {
            return Err(unsupported_err(format!(
                "PSD 書き出しは 8/16 ビットのみ対応しています（{} ビット）",
                spec.depth
            )));
        }
        Ok(Self {
            spec,
            records: Vec::new(),
            total_compressed: 0,
            open_groups: 0,
        })
    }

    /// キャンバス仕様。
    pub fn spec(&self) -> PsdCanvasSpec {
        self.spec
    }

    /// これまでに蓄積した圧縮済みチャンネルの合計バイト数（予算計上用）。
    pub fn compressed_bytes(&self) -> u64 {
        self.total_compressed
    }

    /// これまでに追加した PSD レイヤーレコード数（グループ区切り含む）。
    pub fn record_count(&self) -> usize {
        self.records.len()
    }

    fn check_record_capacity(&self) -> Result<(), EngineError> {
        if self.records.len() >= MAX_PSD_RECORDS {
            return Err(limit_err(format!(
                "PSD v1 のレイヤーレコード数が上限（{MAX_PSD_RECORDS}）を超えています"
            )));
        }
        Ok(())
    }

    /// 通常レイヤー 1 枚をトリム＋PackBits RLE 圧縮して追加する。追加された圧縮バイト数を返す。
    pub fn push_layer(
        &mut self,
        meta: &PsdLayerMeta,
        raster: Option<&Raster>,
        mask: Option<&PsdWriteMask>,
        mon: &dyn Monitor,
    ) -> Result<u64, EngineError> {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        self.check_record_capacity()?;

        let mut channels: Vec<PreparedChannel> = Vec::with_capacity(5);
        let (top, left, bottom, right) = if let Some(r) = raster {
            if let Some((x0, y0, x1, y1)) = trim_raster_bbox(r, mon)? {
                let l = i64::from(meta.offset.0) + i64::from(x0);
                let t = i64::from(meta.offset.1) + i64::from(y0);
                let ri = i64::from(meta.offset.0) + i64::from(x1);
                let bo = i64::from(meta.offset.1) + i64::from(y1);
                let (left, top, right, bottom) = (
                    i32::try_from(l).map_err(|_| limit_err("レイヤー座標が範囲外です"))?,
                    i32::try_from(t).map_err(|_| limit_err("レイヤー座標が範囲外です"))?,
                    i32::try_from(ri).map_err(|_| limit_err("レイヤー座標が範囲外です"))?,
                    i32::try_from(bo).map_err(|_| limit_err("レイヤー座標が範囲外です"))?,
                );
                encode_layer_channels(r, (x0, y0, x1, y1), self.spec, &mut channels, mon)?;
                (top, left, bottom, right)
            } else {
                push_empty_color_channels(self.spec, &mut channels);
                (0, 0, 0, 0)
            }
        } else {
            push_empty_color_channels(self.spec, &mut channels);
            (0, 0, 0, 0)
        };

        let mask_header = if let Some(m) = mask {
            let (mh, ch) = encode_mask_channel(m, self.spec, mon)?;
            channels.push(ch);
            Some(mh)
        } else {
            None
        };

        let added: u64 = channels.iter().map(|c| c.data.len() as u64).sum();
        self.total_compressed = self.total_compressed.saturating_add(added);
        if self.total_compressed > MAX_PSD_FILE_BYTES {
            return Err(limit_err(
                "PSD v1 のファイルサイズ上限（2 GiB）を超えています",
            ));
        }

        let flags = if meta.visible { 0x00 } else { 0x02 };
        self.records.push(PreparedRecord {
            top,
            left,
            bottom,
            right,
            blend_key: mode_to_psd_blend_key(meta.blend_mode),
            opacity: meta.opacity,
            clipping: meta.clipping,
            flags,
            name: sanitize_layer_name(&meta.name),
            locked: meta.locked,
            divider: PreparedDivider::None,
            mask_header,
            channels,
        });
        Ok(added)
    }

    /// グループの背面端（`</Layer group>`・`lsct` type `3`）を追加する。
    /// 子レイヤーを追加したあとに必ず対になる [`PsdEncoder::end_group`] を呼ぶこと。
    pub fn begin_group(&mut self) -> Result<(), EngineError> {
        self.check_record_capacity()?;
        if self.open_groups >= MAX_PSD_WRITE_GROUP_DEPTH {
            return Err(limit_err(format!(
                "PSD のグループ入れ子が上限（{MAX_PSD_WRITE_GROUP_DEPTH} 段）を超えています"
            )));
        }
        let mut channels = Vec::with_capacity(4);
        push_empty_color_channels(self.spec, &mut channels);
        let added: u64 = channels.iter().map(|c| c.data.len() as u64).sum();
        self.total_compressed = self.total_compressed.saturating_add(added);
        self.open_groups += 1;
        self.records.push(PreparedRecord {
            top: 0,
            left: 0,
            bottom: 0,
            right: 0,
            blend_key: *b"norm",
            opacity: 255,
            clipping: false,
            // Photoshop 慣例：不可視＋見た目無関係の区切りマーカー
            flags: 0x1a,
            name: "</Layer group>".to_string(),
            locked: false,
            divider: PreparedDivider::GroupEnd,
            mask_header: None,
            channels,
        });
        Ok(())
    }

    /// グループの前面端（フォルダ開始レコード・`lsct` type `1`）を追加する。追加された圧縮バイト数を返す。
    pub fn end_group(
        &mut self,
        meta: &PsdGroupMeta,
        mask: Option<&PsdWriteMask>,
        mon: &dyn Monitor,
    ) -> Result<u64, EngineError> {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        if self.open_groups == 0 {
            return Err(encode_err("対応する begin_group がありません"));
        }
        self.check_record_capacity()?;

        let mut channels = Vec::with_capacity(5);
        push_empty_color_channels(self.spec, &mut channels);
        let mask_header = if let Some(m) = mask {
            let (mh, ch) = encode_mask_channel(m, self.spec, mon)?;
            channels.push(ch);
            Some(mh)
        } else {
            None
        };
        let added: u64 = channels.iter().map(|c| c.data.len() as u64).sum();
        self.total_compressed = self.total_compressed.saturating_add(added);
        if self.total_compressed > MAX_PSD_FILE_BYTES {
            return Err(limit_err(
                "PSD v1 のファイルサイズ上限（2 GiB）を超えています",
            ));
        }

        let effective_key = if meta.pass_through {
            *b"pass"
        } else {
            mode_to_psd_blend_key(meta.blend_mode)
        };
        let flags = if meta.visible { 0x00 } else { 0x02 };
        self.open_groups -= 1;
        self.records.push(PreparedRecord {
            top: 0,
            left: 0,
            bottom: 0,
            right: 0,
            blend_key: effective_key,
            opacity: meta.opacity,
            clipping: meta.clipping,
            flags,
            name: sanitize_layer_name(&meta.name),
            locked: meta.locked,
            divider: PreparedDivider::GroupStart(effective_key),
            mask_header,
            channels,
        });
        Ok(added)
    }

    /// ヘッダ・リソース・レイヤー情報・末尾合成済み画像（白マット付き RLE）を `out` へストリーム書き出しする。
    /// 書き込んだ総バイト数を返す。
    pub fn finish_to_writer<W: Write + Seek>(
        self,
        out: &mut W,
        merged: &Image,
        meta: &ImageMeta,
        mon: &dyn Monitor,
    ) -> Result<u64, EngineError> {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        if self.open_groups != 0 {
            return Err(encode_err("閉じられていないグループがあります"));
        }
        if merged.px.width() != self.spec.width || merged.px.height() != self.spec.height {
            return Err(encode_err(format!(
                "合成済み画像の大きさ（{}×{}）がキャンバス（{}×{}）と一致しません",
                merged.px.width(),
                merged.px.height(),
                self.spec.width,
                self.spec.height,
            )));
        }

        let mut written: u64 = 0;

        // 1. File Header (26 bytes)
        let mut hdr = [0u8; 26];
        hdr[0..4].copy_from_slice(b"8BPS");
        hdr[4..6].copy_from_slice(&1u16.to_be_bytes());
        hdr[12..14].copy_from_slice(&self.spec.merged_channels().to_be_bytes());
        hdr[14..18].copy_from_slice(&self.spec.height.to_be_bytes());
        hdr[18..22].copy_from_slice(&self.spec.width.to_be_bytes());
        hdr[22..24].copy_from_slice(&self.spec.depth.to_be_bytes());
        hdr[24..26].copy_from_slice(&self.spec.color_mode_id().to_be_bytes());
        out.write_all(&hdr)?;
        written += hdr.len() as u64;

        // 2. Color Mode Data (empty for RGB / Grayscale)
        out.write_all(&0u32.to_be_bytes())?;
        written += 4;

        // 3. Image Resources (1005 DPI, 1039 ICC, 1057 Version Info, 1058 EXIF)
        let resources = build_image_resources(meta)?;
        let res_len =
            u32::try_from(resources.len()).map_err(|_| limit_err("画像リソースが大きすぎます"))?;
        out.write_all(&res_len.to_be_bytes())?;
        out.write_all(&resources)?;
        written = written
            .checked_add(4 + resources.len() as u64)
            .filter(|&n| n <= MAX_PSD_FILE_BYTES)
            .ok_or_else(|| limit_err("PSD v1 のファイルサイズ上限（2 GiB）を超えています"))?;

        // 4. Layer and Mask Information Section
        let lm_bytes = write_layer_and_mask_section(out, self.spec, &self.records, mon)?;
        written = written
            .checked_add(lm_bytes)
            .filter(|&n| n <= MAX_PSD_FILE_BYTES)
            .ok_or_else(|| limit_err("PSD v1 のファイルサイズ上限（2 GiB）を超えています"))?;

        // 圧縮済みレイヤー群は書き出し終えたので、合成済み画像ストリーム前に即解放する
        drop(self.records);

        // 5. Merged Image Data（PackBits RLE・アルファあり時は白マット合成）
        let img_bytes = write_merged_image_data(out, self.spec, &merged.px, written, mon)?;
        written = written
            .checked_add(img_bytes)
            .filter(|&n| n <= MAX_PSD_FILE_BYTES)
            .ok_or_else(|| limit_err("PSD v1 のファイルサイズ上限（2 GiB）を超えています"))?;

        Ok(written)
    }
}

/// 高レベル API：[`PsdWriteSpec`] を `out` へ PSD v1 として書き出す。
pub fn write_psd<W: Write + Seek>(
    out: &mut W,
    spec: &PsdWriteSpec<'_>,
    mon: &dyn Monitor,
) -> Result<u64, EngineError> {
    let canvas = PsdCanvasSpec::from_merged(spec.merged)?;
    let mut enc = PsdEncoder::new(canvas)?;

    if spec.nodes.is_empty() {
        enc.push_layer(
            &PsdLayerMeta {
                name: "背景".to_string(),
                offset: (0, 0),
                blend_mode: LayerBlendMode::Normal,
                opacity: 255,
                visible: true,
                locked: false,
                clipping: false,
            },
            Some(&spec.merged.px),
            None,
            mon,
        )?;
    } else {
        // 明示スタックで再帰なし木走査（背面→前面）
        enum Frame<'a> {
            Nodes(&'a [PsdWriteNode], usize),
            CloseGroup(&'a PsdWriteGroup),
        }
        let mut stack: Vec<Frame<'_>> = vec![Frame::Nodes(spec.nodes, 0)];
        while let Some(frame) = stack.pop() {
            match frame {
                Frame::Nodes(slice, idx) => {
                    if idx >= slice.len() {
                        continue;
                    }
                    if idx + 1 < slice.len() {
                        stack.push(Frame::Nodes(slice, idx + 1));
                    }
                    match &slice[idx] {
                        PsdWriteNode::Layer(l) => {
                            enc.push_layer(
                                &PsdLayerMeta {
                                    name: l.name.clone(),
                                    offset: l.offset,
                                    blend_mode: l.blend_mode,
                                    opacity: l.opacity,
                                    visible: l.visible,
                                    locked: l.locked,
                                    clipping: l.clipping,
                                },
                                l.raster.as_ref(),
                                l.mask.as_ref(),
                                mon,
                            )?;
                        }
                        PsdWriteNode::Group(g) => {
                            enc.begin_group()?;
                            stack.push(Frame::CloseGroup(g));
                            if !g.children.is_empty() {
                                stack.push(Frame::Nodes(&g.children, 0));
                            }
                        }
                    }
                }
                Frame::CloseGroup(g) => {
                    enc.end_group(
                        &PsdGroupMeta {
                            name: g.name.clone(),
                            pass_through: g.pass_through,
                            blend_mode: g.blend_mode,
                            opacity: g.opacity,
                            visible: g.visible,
                            locked: g.locked,
                            clipping: g.clipping,
                        },
                        g.mask.as_ref(),
                        mon,
                    )?;
                }
            }
        }
    }

    enc.finish_to_writer(out, spec.merged, &spec.merged.meta, mon)
}

/// 高レベル API：[`PsdWriteSpec`] をバイト列へ書き出す（テスト・小中規模文書向け）。
pub fn encode_psd_bytes(
    spec: &PsdWriteSpec<'_>,
    mon: &dyn Monitor,
) -> Result<Vec<u8>, EngineError> {
    let mut cur = Cursor::new(Vec::new());
    write_psd(&mut cur, spec, mon)?;
    Ok(cur.into_inner())
}

// ===== Image Resources（1005・1039・1057・1058） =====

fn push_resource(out: &mut Vec<u8>, id: u16, data: &[u8]) -> Result<(), EngineError> {
    let len = u32::try_from(data.len()).map_err(|_| limit_err("リソースが大きすぎます"))?;
    out.extend_from_slice(b"8BIM");
    out.extend_from_slice(&id.to_be_bytes());
    // 空の Pascal 名（偶数パディング込み 2 バイト）
    out.extend_from_slice(&[0u8, 0u8]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    Ok(())
}

fn push_unicode_string(out: &mut Vec<u8>, text: &str) {
    let units: Vec<u16> = text.encode_utf16().collect();
    out.extend_from_slice(&(units.len() as u32).to_be_bytes());
    for u in units {
        out.extend_from_slice(&u.to_be_bytes());
    }
}

fn build_image_resources(meta: &ImageMeta) -> Result<Vec<u8>, EngineError> {
    let mut out = Vec::new();

    // 1005: ResolutionInfo (16 bytes, 16.16 fixed point pixels/inch)
    let (dx, dy) = meta
        .dpi
        .filter(|&(x, y)| x > 0 && y > 0)
        .unwrap_or((72, 72));
    let mut res = [0u8; 16];
    let hx = (dx.min(u32::from(u16::MAX))) << 16;
    let vy = (dy.min(u32::from(u16::MAX))) << 16;
    res[0..4].copy_from_slice(&hx.to_be_bytes());
    res[4..6].copy_from_slice(&1u16.to_be_bytes()); // hResUnit: pixels/inch
    res[6..8].copy_from_slice(&1u16.to_be_bytes()); // widthUnit: inches
    res[8..12].copy_from_slice(&vy.to_be_bytes());
    res[12..14].copy_from_slice(&1u16.to_be_bytes()); // vResUnit: pixels/inch
    res[14..16].copy_from_slice(&1u16.to_be_bytes()); // heightUnit: inches
    push_resource(&mut out, 1005, &res)?;

    // 1039: ICC Profile
    if let Some(icc) = &meta.icc
        && !icc.is_empty()
    {
        push_resource(&mut out, 1039, icc)?;
    }

    // 1057: Version Info (hasRealMergedData = 1)
    let mut ver = Vec::with_capacity(32);
    ver.extend_from_slice(&1u32.to_be_bytes()); // version = 1
    ver.push(1u8); // hasRealMergedData = 1
    push_unicode_string(&mut ver, "Kura"); // writerName
    push_unicode_string(&mut ver, "Kura"); // readerName
    ver.extend_from_slice(&1u32.to_be_bytes()); // fileVersion = 1
    push_resource(&mut out, 1057, &ver)?;

    // 1058: EXIF data 1
    if let Some(exif) = &meta.exif
        && !exif.is_empty()
    {
        push_resource(&mut out, 1058, exif)?;
    }

    Ok(out)
}

// ===== Layer and Mask Information Section =====

fn build_layer_extra(rec: &PreparedRecord) -> Result<Vec<u8>, EngineError> {
    let mut extra = Vec::with_capacity(64);

    // 1. Layer Mask / Adjustment Layer Data
    if let Some(m) = &rec.mask_header {
        extra.extend_from_slice(&20u32.to_be_bytes());
        extra.extend_from_slice(&m.top.to_be_bytes());
        extra.extend_from_slice(&m.left.to_be_bytes());
        extra.extend_from_slice(&m.bottom.to_be_bytes());
        extra.extend_from_slice(&m.right.to_be_bytes());
        extra.push(m.default_color);
        extra.push(m.flags);
        extra.extend_from_slice(&[0u8, 0u8]);
    } else {
        extra.extend_from_slice(&0u32.to_be_bytes());
    }

    // 2. Layer Blending Ranges Data（既定の空 0 バイト）
    extra.extend_from_slice(&0u32.to_be_bytes());

    // 3. Layer Name（Pascal 文字列・長さ含め 4 バイト境界パディング）
    let mut pascal = Vec::with_capacity(rec.name.len().min(255));
    for ch in rec.name.chars() {
        if pascal.len() >= 255 {
            break;
        }
        if ch.is_ascii() && !ch.is_ascii_control() {
            pascal.push(ch as u8);
        } else {
            pascal.push(b'?');
        }
    }
    let name_len = pascal.len();
    extra.push(name_len as u8);
    extra.extend_from_slice(&pascal);
    let padded = (1 + name_len).next_multiple_of(4);
    extra.resize(extra.len() + (padded - (1 + name_len)), 0);

    // 4. Additional Layer Information（全ブロックを 4 バイト境界長に揃え、2B/4B パーサ間の曖昧さを排除）
    // 4a. `luni`（UTF-16BE Unicode 名）
    if !rec.name.is_empty() {
        let units: Vec<u16> = rec.name.encode_utf16().collect();
        let mut body = Vec::with_capacity(4 + units.len() * 2 + 2);
        body.extend_from_slice(&(units.len() as u32).to_be_bytes());
        for u in &units {
            body.extend_from_slice(&u.to_be_bytes());
        }
        // `units.len()` が奇数のとき末尾へ 0x0000 を 1 単位添えて body 長を常に 4 の倍数にする
        if units.len() % 2 == 1 {
            body.extend_from_slice(&0u16.to_be_bytes());
        }
        let blen = u32::try_from(body.len()).map_err(|_| limit_err("レイヤー名が長すぎます"))?;
        extra.extend_from_slice(b"8BIMluni");
        extra.extend_from_slice(&blen.to_be_bytes());
        extra.extend_from_slice(&body);
    }

    // 4b. `lspf`（保護ロックフラグ）
    if rec.locked {
        extra.extend_from_slice(b"8BIMlspf");
        extra.extend_from_slice(&4u32.to_be_bytes());
        extra.extend_from_slice(&0x8000_0007u32.to_be_bytes());
    }

    // 4c. `lsct`（グループ区切り）
    match rec.divider {
        PreparedDivider::None => {}
        PreparedDivider::GroupEnd => {
            extra.extend_from_slice(b"8BIMlsct");
            extra.extend_from_slice(&4u32.to_be_bytes());
            extra.extend_from_slice(&3u32.to_be_bytes());
        }
        PreparedDivider::GroupStart(mode_key) => {
            extra.extend_from_slice(b"8BIMlsct");
            extra.extend_from_slice(&12u32.to_be_bytes());
            extra.extend_from_slice(&1u32.to_be_bytes()); // open folder
            extra.extend_from_slice(b"8BIM");
            extra.extend_from_slice(&mode_key);
        }
    }

    Ok(extra)
}

fn build_layer_record_header(rec: &PreparedRecord) -> Result<Vec<u8>, EngineError> {
    let extra = build_layer_extra(rec)?;
    let extra_len =
        u32::try_from(extra.len()).map_err(|_| limit_err("レイヤー追加データが大きすぎます"))?;
    let num_ch = u16::try_from(rec.channels.len())
        .map_err(|_| limit_err("チャンネル数が上限を超えています"))?;

    let mut out = Vec::with_capacity(18 + rec.channels.len() * 6 + 16 + extra.len());
    out.extend_from_slice(&rec.top.to_be_bytes());
    out.extend_from_slice(&rec.left.to_be_bytes());
    out.extend_from_slice(&rec.bottom.to_be_bytes());
    out.extend_from_slice(&rec.right.to_be_bytes());
    out.extend_from_slice(&num_ch.to_be_bytes());
    for ch in &rec.channels {
        let clen = u32::try_from(ch.data.len())
            .map_err(|_| limit_err("レイヤーチャンネルが 4 GiB を超えています"))?;
        out.extend_from_slice(&ch.id.to_be_bytes());
        out.extend_from_slice(&clen.to_be_bytes());
    }
    out.extend_from_slice(b"8BIM");
    out.extend_from_slice(&rec.blend_key);
    out.push(rec.opacity);
    out.push(u8::from(rec.clipping));
    out.push(rec.flags);
    out.push(0u8); // filler
    out.extend_from_slice(&extra_len.to_be_bytes());
    out.extend_from_slice(&extra);
    Ok(out)
}

/// Section 4（Layer and Mask Information）をストリーム書き出しし、書いた総バイト数（先頭 4B 長含む）を返す。
fn write_layer_and_mask_section<W: Write>(
    out: &mut W,
    spec: PsdCanvasSpec,
    records: &[PreparedRecord],
    mon: &dyn Monitor,
) -> Result<u64, EngineError> {
    let rec_count = i16::try_from(records.len()).map_err(|_| {
        limit_err(format!(
            "レイヤーレコード数が上限（{MAX_PSD_RECORDS}）を超えています"
        ))
    })?;
    let signed_count: i16 = if spec.merged_has_alpha {
        -rec_count
    } else {
        rec_count
    };

    // 各レコードのヘッダ部のみ先に組み立て、正確な長さ（4 バイト境界）を算出
    let mut rec_headers: Vec<Vec<u8>> = Vec::with_capacity(records.len());
    let mut table_unpadded: u64 = 2; // layer_count (i16)
    for rec in records {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let h = build_layer_record_header(rec)?;
        table_unpadded = table_unpadded
            .checked_add(h.len() as u64)
            .and_then(|n| n.checked_add(rec.channel_bytes()))
            .filter(|&n| n <= MAX_PSD_FILE_BYTES)
            .ok_or_else(|| limit_err("PSD v1 のレイヤーセクションが 2 GiB を超えています"))?;
        rec_headers.push(h);
    }
    let table_padded = table_unpadded
        .checked_next_multiple_of(4)
        .filter(|&n| n <= MAX_PSD_FILE_BYTES)
        .ok_or_else(|| limit_err("PSD v1 のレイヤーセクションが 2 GiB を超えています"))?;
    let table_pad_bytes = (table_padded - table_unpadded) as usize;
    let table_len_u32 = u32::try_from(table_padded)
        .map_err(|_| limit_err("PSD v1 のレイヤーセクションが上限を超えています"))?;

    let write_layer_table = |out: &mut W| -> Result<(), EngineError> {
        out.write_all(&signed_count.to_be_bytes())?;
        for h in &rec_headers {
            out.write_all(h)?;
        }
        for rec in records {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            for ch in &rec.channels {
                out.write_all(&ch.data)?;
            }
        }
        if table_pad_bytes > 0 {
            out.write_all(&[0u8; 4][..table_pad_bytes])?;
        }
        Ok(())
    };

    if spec.depth == 8 {
        // 8bit: Layer Info (4 + table_padded) + Global Layer Mask Info (4) + [optional 8BIMMtrn (12)]
        let mtrn_len: u64 = if spec.merged_has_alpha { 12 } else { 0 };
        let lm_len = 4u64
            .checked_add(table_padded)
            .and_then(|n| n.checked_add(4))
            .and_then(|n| n.checked_add(mtrn_len))
            .filter(|&n| n <= MAX_PSD_FILE_BYTES)
            .ok_or_else(|| limit_err("PSD v1 のレイヤーセクションが 2 GiB を超えています"))?;
        let lm_len_u32 = u32::try_from(lm_len)
            .map_err(|_| limit_err("PSD v1 のレイヤーセクションが上限を超えています"))?;
        out.write_all(&lm_len_u32.to_be_bytes())?;
        out.write_all(&table_len_u32.to_be_bytes())?;
        write_layer_table(out)?;
        out.write_all(&0u32.to_be_bytes())?; // Global Layer Mask Info = 0
        if spec.merged_has_alpha {
            out.write_all(b"8BIMMtrn")?;
            out.write_all(&0u32.to_be_bytes())?;
        }
        Ok(4 + lm_len)
    } else {
        // 16bit: Layer Info = 0 (4) + Global Layer Mask Info = 0 (4) + 8BIMLr16 (12 + table_padded) + [optional 8BIMMt16 (12)]
        let mt16_len: u64 = if spec.merged_has_alpha { 12 } else { 0 };
        let lm_len = 4u64
            .checked_add(4)
            .and_then(|n| n.checked_add(12))
            .and_then(|n| n.checked_add(table_padded))
            .and_then(|n| n.checked_add(mt16_len))
            .filter(|&n| n <= MAX_PSD_FILE_BYTES)
            .ok_or_else(|| limit_err("PSD v1 のレイヤーセクションが 2 GiB を超えています"))?;
        let lm_len_u32 = u32::try_from(lm_len)
            .map_err(|_| limit_err("PSD v1 のレイヤーセクションが上限を超えています"))?;
        out.write_all(&lm_len_u32.to_be_bytes())?;
        out.write_all(&0u32.to_be_bytes())?; // Layer Info = 0
        out.write_all(&0u32.to_be_bytes())?; // Global Layer Mask Info = 0
        out.write_all(b"8BIMLr16")?;
        out.write_all(&table_len_u32.to_be_bytes())?;
        write_layer_table(out)?;
        if spec.merged_has_alpha {
            out.write_all(b"8BIMMt16")?;
            out.write_all(&0u32.to_be_bytes())?;
        }
        Ok(4 + lm_len)
    }
}

// ===== トリム・チャンネル抽出・PackBits RLE・白マット =====

/// 最適貪欲 PackBits RLE（同一バイト連続長 `>= 3` でリピート、それ以外は最大 128B リテラル）。
/// 100% 決定的であり、出力長は常に `<= row.len() + row.len().div_ceil(128)` に収まる。
pub(crate) fn pack_bits_row(row: &[u8], out: &mut Vec<u8>) {
    let n = row.len();
    let mut i = 0usize;
    while i < n {
        // 3 バイト以上の同一バイト連続（最大 128B）を探す
        let b = row[i];
        let mut run = 1usize;
        while i + run < n && run < 128 && row[i + run] == b {
            run += 1;
        }
        if run >= 3 {
            out.push((1i32 - run as i32) as i8 as u8);
            out.push(b);
            i += run;
            continue;
        }
        // リテラル列（最大 128B。途中で 3 連続以上が現れたら切る）
        let start = i;
        i += 1;
        while i < n && (i - start) < 128 {
            if i + 2 < n && row[i] == row[i + 1] && row[i] == row[i + 2] {
                break;
            }
            i += 1;
        }
        let lit = i - start;
        out.push((lit - 1) as u8);
        out.extend_from_slice(&row[start..i]);
    }
}

/// 空矩形（`0×0`）用のチャンネル群（圧縮 0 Raw の 2 バイトのみ）を追加する。
fn push_empty_color_channels(spec: PsdCanvasSpec, out: &mut Vec<PreparedChannel>) {
    out.push(PreparedChannel {
        id: -1,
        data: vec![0, 0],
    });
    if spec.grayscale {
        out.push(PreparedChannel {
            id: 0,
            data: vec![0, 0],
        });
    } else {
        for id in [0i16, 1, 2] {
            out.push(PreparedChannel {
                id,
                data: vec![0, 0],
            });
        }
    }
}

/// レイヤー画素の非ゼロ外接矩形 `(x0, y0, x1, y1)` を求める（全透明なら `None`）。
/// 不透明形式（`Rgb*`/`Gray*`）は黒 `Tile::Zero` も不透明なので全矩形を返す。
/// アルファ付き形式は `Tile::Zero` を O(1) でスキップしながら `alpha > 0` の外接矩形を求める。
fn trim_raster_bbox(
    raster: &Raster,
    mon: &dyn Monitor,
) -> Result<Option<(u32, u32, u32, u32)>, EngineError> {
    let w = raster.width();
    let h = raster.height();
    let fmt = raster.format();
    match fmt {
        PixelFormat::Rgb8 | PixelFormat::Rgb16 | PixelFormat::Gray8 | PixelFormat::Gray16 => {
            return Ok(Some((0, 0, w, h)));
        }
        PixelFormat::Indexed8 => {
            let pal = raster
                .palette()
                .ok_or_else(|| encode_err("Indexed8 にパレットがありません"))?;
            if pal.colors.iter().all(|c| c[3] > 0) {
                return Ok(Some((0, 0, w, h)));
            }
        }
        PixelFormat::Rgba8 | PixelFormat::Rgba16 | PixelFormat::GrayA8 | PixelFormat::GrayA16 => {}
    }

    let tx_n = raster.tiles_x();
    let ty_n = raster.tiles_y();
    let bpp = fmt.bytes_per_pixel();
    let pal = raster.palette().map(|p| p.colors.as_slice());

    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;

    for ty in 0..ty_n {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        for tx in 0..tx_n {
            // アルファ付き（およびパレット 0 番が透明な Indexed8）の `Tile::Zero` は O(1) スキップ
            if raster.is_zero_tile(tx, ty) {
                if fmt != PixelFormat::Indexed8 {
                    continue;
                }
                if pal.and_then(|p| p.first()).is_none_or(|c| c[3] == 0) {
                    continue;
                }
            }
            let rect = raster.tile_rect(tx, ty);
            let data = raster.tile(tx, ty);
            let tw = rect.w as usize;
            let th = rect.h as usize;
            let rx = rect.x as u32;
            let ry = rect.y as u32;
            for ly in 0..th {
                let row = &data[ly * tw * bpp..(ly + 1) * tw * bpp];
                for lx in 0..tw {
                    let px = &row[lx * bpp..(lx + 1) * bpp];
                    let opaque = match fmt {
                        PixelFormat::Rgba8 => px[3] != 0,
                        PixelFormat::GrayA8 => px[1] != 0,
                        PixelFormat::Rgba16 => (px[6] | px[7]) != 0,
                        PixelFormat::GrayA16 => (px[2] | px[3]) != 0,
                        PixelFormat::Indexed8 => pal
                            .and_then(|p| p.get(usize::from(px[0])))
                            .is_some_and(|c| c[3] != 0),
                        _ => true,
                    };
                    if opaque {
                        let gx = rx + lx as u32;
                        let gy = ry + ly as u32;
                        if !found {
                            min_x = gx;
                            max_x = gx;
                            min_y = gy;
                            max_y = gy;
                            found = true;
                        } else {
                            min_x = min_x.min(gx);
                            max_x = max_x.max(gx);
                            min_y = min_y.min(gy);
                            max_y = max_y.max(gy);
                        }
                    }
                }
            }
        }
    }

    if found {
        Ok(Some((min_x, min_y, max_x + 1, max_y + 1)))
    } else {
        Ok(None)
    }
}

/// 任意の `Raster` の 1 画素を出力キャンバス仕様 `(depth, grayscale)` へ変換した `[c0, c1, c2, a]` を返す。
/// `grayscale == true` のとき `c0` が輝度、`a` がアルファ。
#[inline]
fn sample_for_canvas(
    fmt: PixelFormat,
    palette: Option<&[[u8; 4]]>,
    px: &[u8],
    spec: PsdCanvasSpec,
) -> Result<[u32; 4], EngineError> {
    let mut c = read_rgba(fmt, palette, px)?;
    let src16 = is_16(fmt);
    let dst16 = spec.depth == 16;
    if dst16 && !src16 {
        c = [up8(c[0]), up8(c[1]), up8(c[2]), up8(c[3])];
    } else if !dst16 && src16 {
        c = [down16(c[0]), down16(c[1]), down16(c[2]), down16(c[3])];
    }
    if spec.grayscale && !is_gray(fmt) {
        let y = luma(c[0], c[1], c[2]);
        c[0] = y;
        c[1] = y;
        c[2] = y;
    }
    Ok(c)
}

/// 1 チャンネル分の行抽出＋PackBits RLE 圧縮（行ごとの 1 行バッファのみで全平面非確保）。
/// `channel_idx`: `0 = R/Gray, 1 = G, 2 = B, 3 = Alpha`。
fn encode_raster_single_channel(
    raster: &Raster,
    bbox: (u32, u32, u32, u32),
    spec: PsdCanvasSpec,
    channel_idx: usize,
    mon: &dyn Monitor,
) -> Result<Vec<u8>, EngineError> {
    let (x0, y0, x1, y1) = bbox;
    let tw = (x1 - x0) as usize;
    let th = (y1 - y0) as usize;
    let dst16 = spec.depth == 16;
    let bps = if dst16 { 2usize } else { 1usize };
    let row_bytes = tw
        .checked_mul(bps)
        .ok_or_else(|| limit_err("行が大きすぎます"))?;

    let header_bytes = 2usize
        .checked_add(
            th.checked_mul(2)
                .ok_or_else(|| limit_err("高さが大きすぎます"))?,
        )
        .ok_or_else(|| limit_err("チャンネルが大きすぎます"))?;
    let mut out = try_vec(header_bytes, 0u8)?;
    out[0..2].copy_from_slice(&1u16.to_be_bytes()); // PackBits RLE (1)

    let fmt = raster.format();
    let bpp = fmt.bytes_per_pixel();
    let pal = raster.palette().map(|p| p.colors.as_slice());
    let mut row_buf = try_vec(row_bytes, 0u8)?;
    let tx_start = x0 / TILE;
    let tx_end = (x1 - 1) / TILE;

    for row_i in 0..th {
        if row_i & 63 == 0 && mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let gy = y0 + row_i as u32;
        let ty = gy / TILE;
        let ly = (gy % TILE) as usize;

        // 該当タイル群から 1 行だけ目的チャンネルを抽出（16bit は BE）
        for tx in tx_start..=tx_end {
            let rect = raster.tile_rect(tx, ty);
            let rx0 = rect.x as u32;
            let ix0 = x0.max(rx0);
            let ix1 = x1.min(rx0 + rect.w);
            let dx0 = (ix0 - x0) as usize;
            let sx0 = (ix0 - rx0) as usize;
            let span = (ix1 - ix0) as usize;

            if raster.is_zero_tile(tx, ty) && fmt != PixelFormat::Indexed8 {
                // 不透明形式の Alpha チャンネルのみ M 埋め、それ以外は 0 埋め
                let fill_val: u8 = if channel_idx == 3 && !fmt.has_alpha() {
                    0xff
                } else {
                    0x00
                };
                row_buf[dx0 * bps..(dx0 + span) * bps].fill(fill_val);
                continue;
            }

            let tile_data = raster.tile(tx, ty);
            let tile_w = rect.w as usize;
            let row_off = ly * tile_w * bpp;
            for k in 0..span {
                let px_off = row_off + (sx0 + k) * bpp;
                let sample = sample_for_canvas(fmt, pal, &tile_data[px_off..px_off + bpp], spec)?
                    [channel_idx];
                if dst16 {
                    let dst_off = (dx0 + k) * 2;
                    row_buf[dst_off..dst_off + 2].copy_from_slice(&(sample as u16).to_be_bytes());
                } else {
                    row_buf[dx0 + k] = sample as u8;
                }
            }
        }

        let before = out.len();
        pack_bits_row(&row_buf, &mut out);
        let rle_len = u16::try_from(out.len() - before)
            .map_err(|_| limit_err("PackBits RLE の 1 行長が 65,535 バイトを超えました"))?;
        let count_off = 2 + row_i * 2;
        out[count_off..count_off + 2].copy_from_slice(&rle_len.to_be_bytes());
    }

    Ok(out)
}

fn encode_layer_channels(
    raster: &Raster,
    bbox: (u32, u32, u32, u32),
    spec: PsdCanvasSpec,
    out: &mut Vec<PreparedChannel>,
    mon: &dyn Monitor,
) -> Result<(), EngineError> {
    // 透過チャンネル -1（Photoshop 慣例の先頭配置）
    out.push(PreparedChannel {
        id: -1,
        data: encode_raster_single_channel(raster, bbox, spec, 3, mon)?,
    });
    if spec.grayscale {
        out.push(PreparedChannel {
            id: 0,
            data: encode_raster_single_channel(raster, bbox, spec, 0, mon)?,
        });
    } else {
        for (cid, idx) in [(0i16, 0usize), (1, 1), (2, 2)] {
            out.push(PreparedChannel {
                id: cid,
                data: encode_raster_single_channel(raster, bbox, spec, idx, mon)?,
            });
        }
    }
    Ok(())
}

/// マスクの 1 画素を出力 PSD 深度（8 または 16）で読む（キャンバス外は 0）。
#[inline]
fn read_mask_sample(raster: &Raster, x: u32, y: u32, dst16: bool) -> u32 {
    if x >= raster.width() || y >= raster.height() {
        return 0;
    }
    let fmt = raster.format();
    let tx = x / TILE;
    let ty = y / TILE;
    if fmt != PixelFormat::Indexed8 && raster.is_zero_tile(tx, ty) {
        return 0;
    }
    let rect = raster.tile_rect(tx, ty);
    let data = raster.tile(tx, ty);
    let bpp = fmt.bytes_per_pixel();
    let off = ((y - rect.y as u32) as usize * rect.w as usize + (x - rect.x as u32) as usize) * bpp;
    let raw = match fmt {
        PixelFormat::Gray8 | PixelFormat::GrayA8 => u32::from(data[off]),
        PixelFormat::Gray16 | PixelFormat::GrayA16 => {
            u32::from(u16::from_le_bytes([data[off], data[off + 1]]))
        }
        PixelFormat::Rgb8 | PixelFormat::Rgba8 => luma(
            u32::from(data[off]),
            u32::from(data[off + 1]),
            u32::from(data[off + 2]),
        ),
        PixelFormat::Rgb16 | PixelFormat::Rgba16 => luma(
            u32::from(u16::from_le_bytes([data[off], data[off + 1]])),
            u32::from(u16::from_le_bytes([data[off + 2], data[off + 3]])),
            u32::from(u16::from_le_bytes([data[off + 4], data[off + 5]])),
        ),
        PixelFormat::Indexed8 => raster
            .palette()
            .and_then(|p| p.colors.get(usize::from(data[off])))
            .map_or(0, |c| {
                luma(u32::from(c[0]), u32::from(c[1]), u32::from(c[2]))
            }),
    };
    let src16 = is_16(fmt);
    if dst16 && !src16 {
        up8(raw)
    } else if !dst16 && src16 {
        down16(raw)
    } else {
        raw
    }
}

/// ユーザーマスク `-2` を `default_color` 最適化＋非既定値外接矩形トリム＋PackBits RLE 圧縮する。
fn encode_mask_channel(
    mask: &PsdWriteMask,
    spec: PsdCanvasSpec,
    mon: &dyn Monitor,
) -> Result<(PreparedMaskHeader, PreparedChannel), EngineError> {
    let cw = spec.width;
    let ch = spec.height;
    let dst16 = spec.depth == 16;
    let max_val: u32 = if dst16 { 65_535 } else { 255 };
    let flags = (if mask.position_relative { 0x01 } else { 0 })
        | (if mask.disabled { 0x02 } else { 0 })
        | (if mask.invert { 0x04 } else { 0 });

    let r = &mask.raster;
    let eff_w = cw.min(r.width());
    let eff_h = ch.min(r.height());

    // 4 隅のうち 3 点以上が最大値（かつマスク寸法がキャンバス全体を覆う）なら `default_color = 255` を選ぶ
    let default_color: u8 = if r.width() >= cw && r.height() >= ch {
        let corners = [
            read_mask_sample(r, 0, 0, dst16),
            read_mask_sample(r, cw - 1, 0, dst16),
            read_mask_sample(r, 0, ch - 1, dst16),
            read_mask_sample(r, cw - 1, ch - 1, dst16),
        ];
        if corners.iter().filter(|&&v| v == max_val).count() >= 3 {
            255
        } else {
            0
        }
    } else {
        0
    };
    let default_px: u32 = if default_color == 255 { max_val } else { 0 };

    // 既定値と異なる画素のタイトな外接矩形を探索（`default_px == 0` 時は `Tile::Zero` を O(1) スキップ）
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;

    let eff_tx = eff_w.div_ceil(TILE);
    let eff_ty = eff_h.div_ceil(TILE);
    for ty in 0..eff_ty {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        for tx in 0..eff_tx {
            if default_px == 0 && r.is_zero_tile(tx, ty) {
                continue;
            }
            let rect = r.tile_rect(tx, ty);
            let rx0 = rect.x as u32;
            let ry0 = rect.y as u32;
            let x_lim = (rx0 + rect.w).min(eff_w);
            let y_lim = (ry0 + rect.h).min(eff_h);
            if default_px != 0 && r.is_zero_tile(tx, ty) {
                // 全 0 タイルはすべて `!= default_px`
                if rx0 < x_lim && ry0 < y_lim {
                    if !found {
                        min_x = rx0;
                        max_x = x_lim - 1;
                        min_y = ry0;
                        max_y = y_lim - 1;
                        found = true;
                    } else {
                        min_x = min_x.min(rx0);
                        max_x = max_x.max(x_lim - 1);
                        min_y = min_y.min(ry0);
                        max_y = max_y.max(y_lim - 1);
                    }
                }
                continue;
            }
            for gy in ry0..y_lim {
                for gx in rx0..x_lim {
                    if read_mask_sample(r, gx, gy, dst16) != default_px {
                        if !found {
                            min_x = gx;
                            max_x = gx;
                            min_y = gy;
                            max_y = gy;
                            found = true;
                        } else {
                            min_x = min_x.min(gx);
                            max_x = max_x.max(gx);
                            min_y = min_y.min(gy);
                            max_y = max_y.max(gy);
                        }
                    }
                }
            }
        }
    }

    if !found {
        // 全面が `default_color` と一致（RevealAll / HideAll）：空矩形＋2B データ
        return Ok((
            PreparedMaskHeader {
                top: 0,
                left: 0,
                bottom: 0,
                right: 0,
                default_color,
                flags,
            },
            PreparedChannel {
                id: -2,
                data: vec![0, 0],
            },
        ));
    }

    let mw = (max_x - min_x + 1) as usize;
    let mh = (max_y - min_y + 1) as usize;
    let bps = if dst16 { 2usize } else { 1usize };
    let row_bytes = mw
        .checked_mul(bps)
        .ok_or_else(|| limit_err("マスクの行が大きすぎます"))?;
    let header_bytes = 2usize
        .checked_add(
            mh.checked_mul(2)
                .ok_or_else(|| limit_err("マスクの高さが大きすぎます"))?,
        )
        .ok_or_else(|| limit_err("マスクが大きすぎます"))?;
    let mut data = try_vec(header_bytes, 0u8)?;
    data[0..2].copy_from_slice(&1u16.to_be_bytes());
    let mut row_buf = try_vec(row_bytes, 0u8)?;

    for row_i in 0..mh {
        if row_i & 63 == 0 && mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let gy = min_y + row_i as u32;
        for col_i in 0..mw {
            let v = read_mask_sample(r, min_x + col_i as u32, gy, dst16);
            if dst16 {
                row_buf[col_i * 2..col_i * 2 + 2].copy_from_slice(&(v as u16).to_be_bytes());
            } else {
                row_buf[col_i] = v as u8;
            }
        }
        let before = data.len();
        pack_bits_row(&row_buf, &mut data);
        let rle_len = u16::try_from(data.len() - before)
            .map_err(|_| limit_err("マスクの PackBits RLE 行長が上限を超えました"))?;
        let count_off = 2 + row_i * 2;
        data[count_off..count_off + 2].copy_from_slice(&rle_len.to_be_bytes());
    }

    Ok((
        PreparedMaskHeader {
            top: min_y as i32,
            left: min_x as i32,
            bottom: (max_y + 1) as i32,
            right: (max_x + 1) as i32,
            default_color,
            flags,
        },
        PreparedChannel { id: -2, data },
    ))
}

/// 白背景マット合成式（docs/editing.md §22.5）：
/// `c_matte = round_div(s * a, M) + (M - a)`。
/// 常に `M - a <= c_matte <= M` を満たし、`a == M` で `s`、`a == 0` で `M` を返す。
#[inline]
pub(crate) fn white_matte_sample(s: u32, a: u32, max: u32) -> u32 {
    let n = u64::from(s) * u64::from(a);
    let d = u64::from(max);
    let premul = (2 * n + d) / (2 * d);
    (premul as u32) + (max - a)
}

/// Section 5（末尾の合成済み平坦化画像）を 1 行バッファのみで `Write + Seek` へストリーム書き出しする。
fn write_merged_image_data<W: Write + Seek>(
    out: &mut W,
    spec: PsdCanvasSpec,
    merged: &Raster,
    written_before: u64,
    mon: &dyn Monitor,
) -> Result<u64, EngineError> {
    let w = spec.width as usize;
    let h = spec.height as usize;
    let channels = usize::from(spec.merged_channels());
    let dst16 = spec.depth == 16;
    let bps = if dst16 { 2usize } else { 1usize };
    let max_val: u32 = if dst16 { 65_535 } else { 255 };
    let row_bytes = w
        .checked_mul(bps)
        .ok_or_else(|| limit_err("画像が大きすぎます"))?;

    // 圧縮形式 (2B) + 行長表プレースホルダ (h * channels * 2B)
    out.write_all(&1u16.to_be_bytes())?; // PackBits RLE (1)
    let counts_pos = out.stream_position()?;
    let total_rows = h
        .checked_mul(channels)
        .ok_or_else(|| limit_err("画像が大きすぎます"))?;
    let counts_bytes = total_rows
        .checked_mul(2)
        .ok_or_else(|| limit_err("画像が大きすぎます"))?;
    let mut counts_buf = try_vec(counts_bytes, 0u8)?;
    out.write_all(&counts_buf)?;

    let mut sec_bytes: u64 = 2 + counts_bytes as u64;
    if written_before.saturating_add(sec_bytes) > MAX_PSD_FILE_BYTES {
        return Err(limit_err(
            "PSD v1 のファイルサイズ上限（2 GiB）を超えています",
        ));
    }

    let fmt = merged.format();
    let bpp = fmt.bytes_per_pixel();
    let pal = merged.palette().map(|p| p.colors.as_slice());
    let tx_n = merged.tiles_x();

    let mut row_buf = try_vec(row_bytes, 0u8)?;
    let mut rle_buf: Vec<u8> = Vec::with_capacity(row_bytes + row_bytes / 64 + 16);

    // 出力チャンネル列：RGB[A] = [0, 1, 2 (, 3)], Gray[A] = [0 (, 3)]
    let mut ch_indices: Vec<usize> = if spec.grayscale {
        vec![0]
    } else {
        vec![0, 1, 2]
    };
    if spec.merged_has_alpha {
        ch_indices.push(3);
    }

    for (c_slot, &ch_idx) in ch_indices.iter().enumerate() {
        let apply_matte = spec.merged_has_alpha && ch_idx != 3;
        for gy in 0..spec.height {
            if gy & 63 == 0 && mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let ty = gy / TILE;
            let ly = (gy % TILE) as usize;

            for tx in 0..tx_n {
                let rect = merged.tile_rect(tx, ty);
                let rx0 = rect.x as usize;
                let span = rect.w as usize;

                if merged.is_zero_tile(tx, ty) && fmt != PixelFormat::Indexed8 {
                    // 全ゼロタイル：
                    // - 不透明形式（Rgb*/Gray*）のゼロは黒 (0)
                    // - アルファ付き形式のゼロは (0,0,0,0) → 白マット時は色チャンネル=M (0xFF)、アルファ=0
                    let fill_byte =
                        if (apply_matte && fmt.has_alpha()) || (ch_idx == 3 && !fmt.has_alpha()) {
                            0xff
                        } else {
                            0x00
                        };
                    row_buf[rx0 * bps..(rx0 + span) * bps].fill(fill_byte);
                    continue;
                }

                let tile_data = merged.tile(tx, ty);
                let tile_w = rect.w as usize;
                let row_off = ly * tile_w * bpp;
                for k in 0..span {
                    let px_off = row_off + k * bpp;
                    let c = sample_for_canvas(fmt, pal, &tile_data[px_off..px_off + bpp], spec)?;
                    let sample = if apply_matte {
                        white_matte_sample(c[ch_idx], c[3], max_val)
                    } else {
                        c[ch_idx]
                    };
                    if dst16 {
                        let dst_off = (rx0 + k) * 2;
                        row_buf[dst_off..dst_off + 2]
                            .copy_from_slice(&(sample as u16).to_be_bytes());
                    } else {
                        row_buf[rx0 + k] = sample as u8;
                    }
                }
            }

            rle_buf.clear();
            pack_bits_row(&row_buf, &mut rle_buf);
            let rle_len = u16::try_from(rle_buf.len())
                .map_err(|_| limit_err("合成済み画像の PackBits RLE 行長が上限を超えました"))?;
            let count_off = (c_slot * h + gy as usize) * 2;
            counts_buf[count_off..count_off + 2].copy_from_slice(&rle_len.to_be_bytes());

            sec_bytes = sec_bytes
                .checked_add(rle_buf.len() as u64)
                .filter(|&n| written_before.saturating_add(n) <= MAX_PSD_FILE_BYTES)
                .ok_or_else(|| limit_err("PSD v1 のファイルサイズ上限（2 GiB）を超えています"))?;
            out.write_all(&rle_buf)?;
        }
    }

    // 末尾位置を保持してから行長表を書き戻し、末尾へ戻す
    let end_pos = out.stream_position()?;
    out.seek(SeekFrom::Start(counts_pos))?;
    out.write_all(&counts_buf)?;
    out.seek(SeekFrom::Start(end_pos))?;

    Ok(sec_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::psd::{psd_blend_key_to_mode, unpack_bits};
    use rand_chacha::rand_core::Rng;

    #[test]
    fn blend_mode_key_round_trip_all_20() {
        let all = [
            LayerBlendMode::Normal,
            LayerBlendMode::Darken,
            LayerBlendMode::Multiply,
            LayerBlendMode::ColorBurn,
            LayerBlendMode::LinearBurn,
            LayerBlendMode::Lighten,
            LayerBlendMode::Screen,
            LayerBlendMode::ColorDodge,
            LayerBlendMode::LinearDodge,
            LayerBlendMode::Overlay,
            LayerBlendMode::SoftLight,
            LayerBlendMode::HardLight,
            LayerBlendMode::Difference,
            LayerBlendMode::Exclusion,
            LayerBlendMode::Subtract,
            LayerBlendMode::Divide,
            LayerBlendMode::Hue,
            LayerBlendMode::Saturation,
            LayerBlendMode::Color,
            LayerBlendMode::Luminosity,
        ];
        for m in all {
            let k = mode_to_psd_blend_key(m);
            assert_eq!(psd_blend_key_to_mode(&k), Some(m), "{m:?} -> {k:?}");
        }
    }

    #[test]
    fn pack_bits_round_trips_edges_and_max_30000px_16bit_row() {
        let mut rng = crate::determinism::rng(0x5053_4431);
        let mut cases: Vec<Vec<u8>> = vec![
            vec![],
            vec![42],
            vec![7, 7],
            vec![7, 7, 7],
            vec![7; 128],
            vec![7; 129],
            vec![7; 300],
            (0..=255u8).collect(),
            (0..260).map(|i| (i % 2) as u8).collect(),
            // 30,000 px × 16-bit 最悪非圧縮ノイズ行でも u16::MAX 以下で確実に符号化・復号一致
            (0..60_000).map(|_| (rng.next_u64() & 0xff) as u8).collect(),
        ];
        for len in [1, 2, 3, 4, 15, 64, 127, 128, 129, 255, 256, 513] {
            let mut v = Vec::with_capacity(len);
            for _ in 0..len {
                let r = rng.next_u64();
                if r & 3 == 0 {
                    v.push(0xAA);
                } else {
                    v.push((r >> 8) as u8);
                }
            }
            cases.push(v);
        }
        for row in cases {
            let mut enc = Vec::new();
            pack_bits_row(&row, &mut enc);
            assert!(
                enc.len() <= row.len() + row.len().div_ceil(128),
                "最悪膨張上限を満たす: in={} out={}",
                row.len(),
                enc.len()
            );
            assert!(
                u16::try_from(enc.len()).is_ok(),
                "u16 行長に収まる: {}",
                enc.len()
            );
            let mut dec = vec![0u8; row.len()];
            unpack_bits(&enc, &mut dec).unwrap();
            assert_eq!(dec, row);
        }
    }

    #[test]
    fn white_matte_exact_at_ends_and_within_1_lsb_everywhere_8bit_and_16bit() {
        // 8bit 全 256×256 組を網羅検証
        for a in 0u32..=255 {
            for s in 0u32..=255 {
                let m = white_matte_sample(s, a, 255);
                assert!(m >= 255 - a && m <= 255, "s={s} a={a} m={m}");
                let unmatted = if a == 0 {
                    0
                } else {
                    let base = m.saturating_sub(255 - a);
                    ((u64::from(base) * 255 + u64::from(a) / 2) / u64::from(a)).min(255) as u32
                };
                if a == 255 {
                    assert_eq!(unmatted, s);
                } else if a == 0 {
                    assert_eq!(unmatted, 0);
                } else {
                    let comp_orig = white_matte_sample(s, a, 255);
                    let comp_back = white_matte_sample(unmatted, a, 255);
                    assert!(
                        comp_orig.abs_diff(comp_back) <= 1,
                        "8bit s={s} a={a}: orig={comp_orig} back={comp_back}"
                    );
                }
            }
        }
        // 16bit 代表境界・ステップ検証
        let samples = [0u32, 1, 2, 128, 257, 1000, 32767, 32768, 65534, 65535];
        for &a in &samples {
            for &s in &samples {
                let m = white_matte_sample(s, a, 65_535);
                assert!(m >= 65_535 - a && m <= 65_535);
                let unmatted = if a == 0 {
                    0
                } else {
                    let base = m.saturating_sub(65_535 - a);
                    ((u64::from(base) * 65_535 + u64::from(a) / 2) / u64::from(a)).min(65_535)
                        as u32
                };
                if a == 65_535 {
                    assert_eq!(unmatted, s);
                } else if a == 0 {
                    assert_eq!(unmatted, 0);
                } else {
                    let comp_orig = white_matte_sample(s, a, 65_535);
                    let comp_back = white_matte_sample(unmatted, a, 65_535);
                    assert!(
                        comp_orig.abs_diff(comp_back) <= 1,
                        "16bit s={s} a={a}: orig={comp_orig} back={comp_back}"
                    );
                }
            }
        }
    }
}
