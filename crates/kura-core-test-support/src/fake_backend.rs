//! テスト用のダミー `MediaBackend`（Linux でも回る）。

use std::path::Path;

use kura_core::import::MediaKind;
use kura_core::media::{FontInfo, MediaBackend, MediaError, MediaInfo, ThumbFormat, ThumbTargets};

/// 画像は 1600×900、動画は 1920×1080・10 秒、音楽は 3 分、フォントは「ダミーの書体」。
/// サムネイルは小さなファイルを書く。画像は `.heic`・`.tif` を PNG、ほかは JPEG で書く。
pub struct FakeBackend;

fn touch(path: &Path, bytes: &[u8]) -> Result<(), MediaError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

/// `format` で大・小を書く。
pub fn write(
    out: &ThumbTargets,
    format: ThumbFormat,
    l: &[u8],
    s: &[u8],
) -> Result<(), MediaError> {
    let (large, small) = out.files(format);
    touch(&large, l)?;
    touch(&small, s)
}

impl MediaBackend for FakeBackend {
    fn probe(&self, path: &Path, kind: MediaKind) -> Result<MediaInfo, MediaError> {
        if path.extension().is_some_and(|e| e == "bad") {
            return Err(MediaError::Failed("壊れています".into()));
        }
        Ok(match kind {
            MediaKind::Model => return Err(MediaError::Unsupported),
            MediaKind::Font => MediaInfo {
                codec: Some("ttf".into()),
                font: Some(FontInfo {
                    family: Some("ダミーの書体".into()),
                    style: Some("Regular".into()),
                    glyphs: 42,
                    faces: 1,
                    ..Default::default()
                }),
                ..Default::default()
            },
            MediaKind::Image => MediaInfo {
                width: Some(1600),
                height: Some(900),
                codec: Some("jpeg".into()),
                ..Default::default()
            },
            MediaKind::Video => MediaInfo {
                width: Some(1920),
                height: Some(1080),
                duration_ms: Some(10_000),
                codec: Some("h264".into()),
                ..Default::default()
            },
            MediaKind::Audio => MediaInfo {
                duration_ms: Some(180_000),
                artist: Some("灯野".into()),
                album: Some("夜".into()),
                ..Default::default()
            },
        })
    }

    fn image_thumbnails(&self, path: &Path, out: &ThumbTargets) -> Result<ThumbFormat, MediaError> {
        let format = if path.extension().is_some_and(|e| e == "heic" || e == "tif") {
            ThumbFormat::Png
        } else {
            ThumbFormat::Jpeg
        };
        write(out, format, b"L", b"S")?;
        Ok(format)
    }

    fn video_thumbnails(
        &self,
        _: &Path,
        _: f64,
        out: &ThumbTargets,
    ) -> Result<ThumbFormat, MediaError> {
        write(out, ThumbFormat::Jpeg, b"VL", b"VS")?;
        Ok(ThumbFormat::Jpeg)
    }

    fn audio_artwork(
        &self,
        path: &Path,
        art: &Path,
        out: &ThumbTargets,
    ) -> Result<Option<ThumbFormat>, MediaError> {
        if path.to_string_lossy().contains("noart") {
            return Ok(None);
        }
        touch(art, b"A")?;
        write(out, ThumbFormat::Jpeg, b"AL", b"AS")?;
        Ok(Some(ThumbFormat::Jpeg))
    }

    fn font_thumbnails(&self, _: &Path, out: &ThumbTargets) -> Result<ThumbFormat, MediaError> {
        write(out, ThumbFormat::Png, b"FL", b"FS")?;
        Ok(ThumbFormat::Png)
    }
}
