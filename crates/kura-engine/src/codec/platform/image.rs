//! Platform の画像のインターフェース：backend（ImageIO）が 1 度だけ展開した画素をバンドごとに受け取り、値にする。
//!
//! 規約（adapter の側。識別子のバージョンに入る）：
//! - backend は画素を kura の並び（グレー／RGB、＋α、8 ビットか 16 ビットのリトルエンディアン。パレットは RGB(A) に広げる）
//!   で、色空間を変えずに書く。アルファはストレートか、プレマルチプライドのまま（[`PlatformAlpha`]）。プレマルチプライドは
//!   adapter が [`unpremultiply_u8`]・[`unpremultiply_u16`] の整数の式でストレートに戻す。
//! - 向きは backend が適用せずに報告し（EXIF の Orientation・HEIF の irot・imir）、adapter が `imaging::orient`（整数だけ）で
//!   適用する。形も向きを適用した大きさ。運ぶ EXIF の向きは 1 にする。
//! - 上限は backend が展開する前に確認する（形 → `Limits::check` → ICC・EXIF の予算 → 展開 → 確保）。展開した実際の大きさ・
//!   形式が開いたときの形と違えば壊れたファイル（`Decode`）。中止はバンド（256 行）・フレームの合間で見る。
//! - HDR・浮動小数の画像は `Unsupported`（「HDR の画像は編集できません」）。フレームの列はキャンバスいっぱい
//!   （HEICS・AVIS。合成は backend のもの）。形式の表でフレームの列を値にしない形式（TIFF の複数のページ・JPEG・PSD）は
//!   最初のフレームだけを読む。ICC は backend の色空間のもの（推定した sRGB なども）をそのまま運ぶ。

use std::sync::Arc;

use crate::codec::common::read_all;
use crate::codec::platform::BackendError;
use crate::codec::{CodecEnv, Decoder, ReadSeek, Stage, Tier, exif, format_by_id, try_vec};
use crate::doc::DecodeOptions;
use crate::error::EngineError;
use crate::imaging::orient::{orient, oriented_size};
use crate::limits::Limits;
use crate::monitor::Monitor;
use crate::shape::{Dim, Fullness, Shape, ValueKind};
use crate::value::{Frames, Image, ImageMeta, PixelFormat, Raster, RasterBuilder, TILE, Value};

/// backend が書く画素のアルファの扱い。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformAlpha {
    /// アルファがない（形式もアルファを持たない）。
    None,
    /// ストレート（ImageIO の PNG・HEIC・AVIF・WebP など）。
    Straight,
    /// プレマルチプライド（関連付けたアルファの TIFF など）。adapter がストレートに戻す。
    Premultiplied,
}

/// 開いた画像の形（展開する前・向きを適用する前。ImageIO の属性と、展開しない `CGImage` の属性から）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageInfo {
    /// 画素の幅（向きを適用する前）。
    pub width: u32,
    /// 画素の高さ（向きを適用する前）。
    pub height: u32,
    /// backend が書く画素の形式（`Indexed8` 以外）。
    pub format: PixelFormat,
    pub alpha: PlatformAlpha,
    /// EXIF の向き（1〜8。範囲の外は 1 とみなす）。
    pub orientation: u8,
    /// フレームの数（1 以上。2 以上ならキャンバスいっぱいのフレームの列）。
    pub frames: u32,
    /// 繰り返しの回数（0 は無限。フレームの列のときだけ使う）。
    pub loop_count: u32,
    /// ICC プロファイルの長さ（0 はなし）。
    pub icc_len: u64,
    /// EXIF（TIFF の形）の長さ（0 はなし）。
    pub exif_len: u64,
    /// HDR・浮動小数の画像（PQ・HLG・EXR・浮動小数の TIFF など）。adapter は `Unsupported` にする。
    pub hdr: bool,
}

/// 1 フレームを展開した結果（実際の大きさ・形式。開いたときの形と照合する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub alpha: PlatformAlpha,
    /// 表示時間（ミリ秒。フレームの列のときだけ使う）。
    pub duration_ms: u32,
}

/// 画像の backend（kura-mac の ImageIO・テストのダミー）。
pub trait ImageBackend: Send + Sync {
    /// 開いたもの（Swift のハンドルの安全な包み）。`Drop` で 1 度だけ閉じる。
    type Handle: ImageHandle;
    /// コーデックの識別子（例 `imageio-dec/1`）。
    fn id(&self) -> &'static str;
    /// この形式を扱うか（形式の表の ID。固定の段が拒否した変種を受けるなら `jpeg`・`psd` も）。
    fn can_decode(&self, format: &str) -> bool;
    /// 環境の記録（OS・ImageIO のバージョン。組み立てたときに調べた値）。
    fn env(&self) -> Option<CodecEnv> {
        None
    }
    /// 入力のバイト列を開いて、ヘッダだけ読む（展開しない）。`bytes` はハンドルが持ってよい（閉じるまで生かす）。
    /// 扱えない形式・変種は `Unsupported`。
    fn open(&self, bytes: Arc<Vec<u8>>, format: &str) -> Result<Self::Handle, BackendError>;
}

/// 開いた画像。
pub trait ImageHandle {
    /// 開いたときの形。
    fn info(&self) -> ImageInfo;
    /// フレーム `index` を全体で 1 度だけ展開する（前のフレームの展開は捨ててよい）。実際の大きさ・形式を返す。
    /// 1 回の展開の中では止められない（Swift の中でループを回すなら `mon` を中止のコールバックにする）。
    fn begin(&mut self, index: u32, mon: &dyn Monitor) -> Result<DecodedFrame, BackendError>;
    /// 展開したフレームの行 `y0..y0 + rows` を `out`（`rows × row_bytes` バイトちょうど）に、行を詰めて書く。
    /// backend の側でも範囲（`y0 + rows ≤ 高さ`）・長さ（`row_bytes` = 幅 × 画素の大きさ）を確認し、違えば `Invalid`。
    fn read_rows(
        &mut self,
        y0: u32,
        rows: u32,
        row_bytes: usize,
        out: &mut [u8],
    ) -> Result<(), BackendError>;
    /// ICC プロファイルを `out`（`icc_len` バイトちょうど）にコピーする。
    fn copy_icc(&mut self, out: &mut [u8]) -> Result<(), BackendError>;
    /// EXIF（TIFF の形）を `out`（`exif_len` バイトちょうど）にコピーする。
    fn copy_exif(&mut self, out: &mut [u8]) -> Result<(), BackendError>;
}

/// 画像の backend を `Decoder` にする adapter（`Tier::Platform`・再現を保証しない）。
pub struct PlatformImageDecoder<B> {
    backend: B,
}

impl<B: ImageBackend> PlatformImageDecoder<B> {
    /// backend を包む。
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    /// 包んだ backend。
    pub fn backend(&self) -> &B {
        &self.backend
    }

    fn open(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        limits: &Limits,
    ) -> Result<(B::Handle, ImageInfo), EngineError> {
        let id = self.backend.id();
        let bytes = Arc::new(read_all(src, limits)?);
        let h = self
            .backend
            .open(bytes, format)
            .map_err(|e| e.into_engine(id, Stage::Decode))?;
        let mut info = checked_info(id, h.info())?;
        // フレームの列を値にしない形式（形式の表の decodes_to に Frames がない：TIFF の複数のページ・JPEG・PSD など）は
        // 最初のフレームだけを読む
        if !format_by_id(format).is_some_and(|f| f.decodes_to.contains(&ValueKind::Frames)) {
            info.frames = 1;
        }
        Ok((h, info))
    }
}

/// 開いたときの形を確認する（backend の規約が破れていれば内部エラー、壊れていれば `Decode`、HDR は `Unsupported`）。
fn checked_info(id: &str, mut info: ImageInfo) -> Result<ImageInfo, EngineError> {
    if info.hdr {
        return Err(EngineError::Unsupported(format!(
            "{id}: HDR・浮動小数の画像は編集できません"
        )));
    }
    if info.width == 0 || info.height == 0 || info.frames == 0 {
        return Err(EngineError::Decode {
            codec: id.to_string(),
            message: format!(
                "画像の大きさが 0 です（{}×{}・{} フレーム）",
                info.width, info.height, info.frames
            ),
        });
    }
    if info.format == PixelFormat::Indexed8 {
        return Err(EngineError::Internal(format!(
            "{id}: Platform の画像はパレットを RGB(A) に広げて書きます"
        )));
    }
    if info.format.has_alpha() != (info.alpha != PlatformAlpha::None) {
        return Err(EngineError::Internal(format!(
            "{id}: 画素の形式とアルファの扱いが合いません（{:?}・{:?}）",
            info.format, info.alpha
        )));
    }
    if !(1..=8).contains(&info.orientation) {
        info.orientation = 1;
    }
    Ok(info)
}

/// 向きを適用した形。
fn shape_of(info: &ImageInfo) -> Shape {
    let (w, h) = oriented_size(info.width, info.height, info.orientation);
    let (w, h) = (Dim::Exact(u64::from(w)), Dim::Exact(u64::from(h)));
    if info.frames == 1 {
        Shape::Image {
            w,
            h,
            fmt: info.format,
        }
    } else {
        Shape::Frames {
            count: Dim::Exact(u64::from(info.frames)),
            w,
            h,
            fmt: info.format,
            full: Fullness::Full,
        }
    }
}

/// ICC・EXIF の合計を `max_meta_bytes` で確認する。
fn check_meta_budget(info: &ImageInfo, limits: &Limits) -> Result<(), EngineError> {
    match info.icc_len.checked_add(info.exif_len) {
        Some(n) if n <= limits.max_meta_bytes => Ok(()),
        _ => Err(EngineError::Limit(format!(
            "ICC・EXIF が大きすぎます（{} + {} バイト）",
            info.icc_len, info.exif_len
        ))),
    }
}

impl<B: ImageBackend> Decoder for PlatformImageDecoder<B> {
    fn id(&self) -> &'static str {
        self.backend.id()
    }

    fn tier(&self) -> Tier {
        Tier::Platform
    }

    fn reproducible(&self) -> bool {
        false
    }

    fn env(&self) -> Option<CodecEnv> {
        self.backend.env()
    }

    fn can_decode(&self, format: &str) -> bool {
        self.backend.can_decode(format)
    }

    /// 値の 2 倍：ImageIO は全体を 1 回で展開し（HEIC はバンドごとに読むと値が変わる）、展開した行をここで値にコピーする。
    /// メモリは値の約 3 倍（値を含む）を見込む（§9.8）。
    fn work_bytes(&self, _format: &str, shape: &Shape) -> u64 {
        crate::budget::value_bytes(shape).saturating_mul(2)
    }

    fn shape(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        _opts: &DecodeOptions,
        limits: &Limits,
    ) -> Result<Shape, EngineError> {
        let (_h, info) = self.open(src, format, limits)?;
        check_meta_budget(&info, limits)?;
        Ok(shape_of(&info))
    }

    fn decode(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        _opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Value, EngineError> {
        let id = self.backend.id();
        let (mut h, info) = self.open(src, format, limits)?;
        // 展開・確保の前に上限で判断する
        limits.check(&shape_of(&info)).map_err(EngineError::Limit)?;
        check_meta_budget(&info, limits)?;
        let mut frames: Vec<(Raster, u32)> = Vec::new();
        frames
            .try_reserve_exact(info.frames as usize)
            .map_err(|_| EngineError::Limit("フレームの表を確保できません".into()))?;
        let mut progress = Progress {
            done: 0,
            total: u64::from(info.height).saturating_mul(u64::from(info.frames)),
        };
        for index in 0..info.frames {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let got = h
                .begin(index, mon)
                .map_err(|e| e.into_engine(id, Stage::Decode))?;
            if (got.width, got.height, got.format, got.alpha)
                != (info.width, info.height, info.format, info.alpha)
            {
                return Err(EngineError::Decode {
                    codec: id.to_string(),
                    message: format!(
                        "ヘッダと内容の大きさが合いません（{}×{} {:?} を {}×{} {:?} として読みました）",
                        info.width, info.height, info.format, got.width, got.height, got.format
                    ),
                });
            }
            let px = read_frame(id, &mut h, &info, mon, &mut progress)?;
            frames.push((orient(&px, info.orientation, mon)?, got.duration_ms));
        }
        let icc = copy_blob(id, info.icc_len, |out| h.copy_icc(out))?;
        let exif = copy_blob(id, info.exif_len, |out| h.copy_exif(out))?
            .map(|e| exif::with_orientation_reset(exif::strip_header(&e)));
        drop(h);
        let meta = ImageMeta {
            icc: icc.map(Arc::new),
            exif: exif.map(Arc::new),
            ..ImageMeta::default()
        };
        if info.frames == 1 {
            let Some((px, _)) = frames.pop() else {
                return Err(EngineError::Internal("フレームがありません".into()));
            };
            Ok(Value::Image(Arc::new(Image { px, meta })))
        } else {
            Ok(Value::Frames(Arc::new(Frames::full(
                frames,
                meta,
                info.loop_count,
            )?)))
        }
    }
}

/// 進捗（行の数）。
struct Progress {
    done: u64,
    total: u64,
}

/// 展開したフレームをバンドごとに受け取り、プレマルチプライドならストレートに戻して、タイルに組む。
fn read_frame<H: ImageHandle>(
    id: &str,
    h: &mut H,
    info: &ImageInfo,
    mon: &dyn Monitor,
    progress: &mut Progress,
) -> Result<Raster, EngineError> {
    let mut b = RasterBuilder::new(info.width, info.height, info.format, None)?;
    let row_len = b.row_len();
    let band_rows = TILE.min(info.height);
    let band_len = row_len
        .checked_mul(band_rows as usize)
        .ok_or_else(|| EngineError::Limit("画像が大きすぎます".into()))?;
    let mut band = try_vec(band_len, 0u8)?;
    let mut y0 = 0u32;
    while y0 < info.height {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let rows = band_rows.min(info.height - y0);
        let buf = &mut band[..row_len * rows as usize];
        h.read_rows(y0, rows, row_len, buf)
            .map_err(|e| e.into_engine(id, Stage::Decode))?;
        if info.alpha == PlatformAlpha::Premultiplied {
            unpremultiply_rows(info.format, buf);
        }
        for row in buf.chunks_exact(row_len) {
            b.push_row(row)?;
        }
        y0 += rows;
        progress.done = progress.done.saturating_add(u64::from(rows));
        mon.progress(progress.done, progress.total);
    }
    b.finish()
}

/// 長さを確認して確保し、backend にコピーさせる（長さ 0 は `None`）。
fn copy_blob(
    id: &str,
    len: u64,
    copy: impl FnOnce(&mut [u8]) -> Result<(), BackendError>,
) -> Result<Option<Vec<u8>>, EngineError> {
    if len == 0 {
        return Ok(None);
    }
    let n =
        usize::try_from(len).map_err(|_| EngineError::Limit("ICC・EXIF が大きすぎます".into()))?;
    let mut buf = try_vec(n, 0u8)?;
    copy(&mut buf).map_err(|e| e.into_engine(id, Stage::Decode))?;
    Ok(Some(buf))
}

/// 8 ビットのプレマルチプライドの色 `c`・アルファ `a` をストレートに戻す：`a = 0` は 0、ほかは
/// `⌊(2·min(c, a)·255 + a) / (2a)⌋`（vImage の `(min(c, a)·255 + ⌊a/2⌋) / a` とすべての組で同じ値。凍結する）。
pub fn unpremultiply_u8(c: u8, a: u8) -> u8 {
    if a == 0 {
        return 0;
    }
    let (c, a) = (u32::from(c.min(a)), u32::from(a));
    // c ≤ a なので結果は 255 以下
    ((c * 510 + a) / (2 * a)) as u8
}

/// 16 ビットのプレマルチプライドの色をストレートに戻す：`a = 0` は 0、ほかは `⌊(2·min(c, a)·65535 + a) / (2a)⌋`
/// （8 ビットと同じ形の式。凍結する）。
pub fn unpremultiply_u16(c: u16, a: u16) -> u16 {
    if a == 0 {
        return 0;
    }
    let (c, a) = (u64::from(c.min(a)), u64::from(a));
    // c ≤ a なので結果は 65535 以下
    ((c * 131_070 + a) / (2 * a)) as u16
}

/// 行を詰めた画素（`fmt` の並び。16 ビットはリトルエンディアン）を、その場でストレートに戻す。アルファのない形式は
/// そのまま。アルファは変えない。
pub fn unpremultiply_rows(fmt: PixelFormat, buf: &mut [u8]) {
    match fmt {
        PixelFormat::GrayA8 | PixelFormat::Rgba8 => {
            let n = fmt.bytes_per_pixel();
            for px in buf.chunks_exact_mut(n) {
                let a = px[n - 1];
                for c in &mut px[..n - 1] {
                    *c = unpremultiply_u8(*c, a);
                }
            }
        }
        PixelFormat::GrayA16 | PixelFormat::Rgba16 => {
            let n = fmt.bytes_per_pixel();
            for px in buf.chunks_exact_mut(n) {
                let a = u16::from_le_bytes([px[n - 2], px[n - 1]]);
                for c in px[..n - 2].as_chunks_mut::<2>().0 {
                    let v = unpremultiply_u16(u16::from_le_bytes([c[0], c[1]]), a);
                    c.copy_from_slice(&v.to_le_bytes());
                }
            }
        }
        _ => {}
    }
}
