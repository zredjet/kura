//! Platform の AAC の書き出しのハンドラー：backend（AudioToolbox の ExtAudioFile。m4a をメモリへ）に PCM をチャンクごとに
//! 渡し、書いた m4a を受け取る。
//!
//! 規約（adapter の側。識別子のバージョンに入る）：
//! - 書くのは AAC-LC の m4a だけ（HE-AAC は書かない）。レート・チャンネルは backend の能力（`supports`）の範囲で、
//!   チャンネルは 1〜8（並びは [`super::default_channel_mask`] を `ClientChannelLayout` に必ず渡す）。空の音声は書かない。
//! - 設定：`mode`（`vbrConstrained` 既定・`vbr`・`abr`・`cbr`）、`bitrate`（kbps。既定 256。その形で選べなければ、選べる
//!   値のうち 256 以下で最大のもの、なければ最小のもの。明示した値が選べなければ `Invalid`）、`quality`（0〜127。
//!   `vbr` のときだけ使う。既定 127）。
//! - 入力の NaN は 0、±∞ は ±1 にしてから渡す（Vorbis の書き出しと同じ。有限の値はそのまま）。4,096 フレームずつ渡し、
//!   合間で中止を見る。
//! - 出力は backend の申告の長さを [`aac_max_output`]（AAC の 1 フレーム 1 チャンネルの上限 6,144 ビットから決めた
//!   上限）で確認してから確保してコピーし、moov の mvhd・tkhd・mdhd の作成・変更の時刻を 0 にする（[`zero_mp4_times`]。
//!   ボックスの大きさは変えない。docs §9.2 の「時刻は書かない」）。タグ・ループ点・マーカーは書かない。
//! - バイト列は同じ OS なら同じになる見込みだが、保証しない（`reproducible()` は偽）。

use std::io::Write;

use serde_json::json;

use crate::audio::stream::{AudioProducer, ValueProducer};
use crate::codec::formats::NONE;
use crate::codec::platform::{BackendError, default_channel_mask};
use crate::codec::{CodecEnv, Encoder, MetaCaps, NoSeek, Stage, Tier, WriteSeek};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::monitor::Monitor;
use crate::op::{ParamKind, ParamSchema, Unit, spec};
use crate::shape::Shape;
use crate::value::Value;

/// 1 回に渡すフレームの数。
pub const WRITE_FRAMES: usize = 4_096;
/// 既定のビットレート（kbps）。
pub const DEFAULT_KBPS: u32 = 256;
/// `vbr` の既定の品質（AudioToolbox の `kAudioCodecPropertySoundQualityForVBR`。0〜127）。
pub const DEFAULT_QUALITY: u32 = 127;
/// チャンネルの数の上限（並びを決めているのは 8 まで）。
pub const MAX_CHANNELS: u16 = 8;
/// 設定 `mode` の値。
pub const MODES: &[&str] = &["vbrConstrained", "vbr", "abr", "cbr"];

/// ビットレートの決め方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AacMode {
    /// 固定（`kAudioCodecBitRateControlMode_Constant`）。
    Cbr,
    /// 平均（`_LongTermAverage`）。
    Abr,
    /// 上限つきの可変（`_VariableConstrained`）。既定。
    VbrConstrained,
    /// 品質で決める可変（`_Variable`。`quality` を使う）。
    Vbr,
}

/// backend に渡す書き出しの設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AacSettings {
    pub rate: u32,
    pub channels: u16,
    /// チャンネルの並び（`WAVE_FORMAT_EXTENSIBLE` のマスク。[`super::default_channel_mask`]）。
    pub channel_mask: u32,
    pub mode: AacMode,
    /// ビットレート（kbps。`Vbr` では使わない）。
    pub bitrate_kbps: u32,
    /// `Vbr` の品質（0〜127）。
    pub quality: u32,
}

/// AAC の書き出しの backend（kura-mac の AudioToolbox・テストのダミー）。
pub trait AacBackend: Send + Sync {
    /// 書きかけのもの。`Drop` で 1 度だけ閉じる（書きかけの出力も消える）。
    type Handle: AacHandle;
    /// コーデックの識別子（例 `aac-audiotoolbox-enc/1`）。
    fn id(&self) -> &'static str;
    /// 環境の記録（OS・AudioToolbox のバージョン）。
    fn env(&self) -> Option<CodecEnv> {
        None
    }
    /// AAC-LC でこのレート・チャンネルの数を書けるか（組み立てたときに調べた能力から。呼ぶたびに OS に問い合わせない）。
    fn supports(&self, rate: u32, channels: u16) -> bool;
    /// このレート・チャンネルの数で選べるビットレート（kbps）。
    fn bitrates(&self, rate: u32, channels: u16) -> Vec<u32>;
    /// 書き始める。出力が `max_out` バイトを超えそうなら backend も止めてよい（`Limit`）。
    fn open(&self, settings: &AacSettings, max_out: u64) -> Result<Self::Handle, BackendError>;
}

/// 書きかけの AAC。
pub trait AacHandle {
    /// 続きの PCM（planar の f32。チャンネルの数ぶん、どれも同じ長さ）を渡す。backend は呼び出しのあいだだけ読む。
    fn write(&mut self, planes: &[&[f32]]) -> Result<(), BackendError>;
    /// 書き終える（エンコーダの残りを出し、m4a を閉じる）。出力の長さを返す。
    fn finish(&mut self, mon: &dyn Monitor) -> Result<u64, BackendError>;
    /// 出力を `out`（`finish` が返した長さちょうど）にコピーする。
    fn copy(&mut self, out: &mut [u8]) -> Result<(), BackendError>;
}

/// AAC の backend を `Encoder` にする adapter（`Tier::Platform`・バイト列の再現を保証しない）。形式は `m4a` だけ。
pub struct PlatformAacEncoder<B> {
    backend: B,
}

impl<B: AacBackend> PlatformAacEncoder<B> {
    /// backend を包む。
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    /// 包んだ backend。
    pub fn backend(&self) -> &B {
        &self.backend
    }

    fn invalid(key: &'static str, message: String) -> EngineError {
        EngineError::Invalid(Issues::one(
            Issue::error(IssueCode::OutOfRange, message).param(key),
        ))
    }

    /// 設定を読む（範囲・型は `CodecSet::encode_bytes` が `options` で確認したもの。直接呼ばれたときも拒否する）。
    fn settings(
        &self,
        rate: u32,
        channels: u16,
        opts: &serde_json::Value,
    ) -> Result<AacSettings, EngineError> {
        let mode = match opts.get("mode").and_then(serde_json::Value::as_str) {
            None => AacMode::VbrConstrained,
            Some("vbrConstrained") => AacMode::VbrConstrained,
            Some("vbr") => AacMode::Vbr,
            Some("abr") => AacMode::Abr,
            Some("cbr") => AacMode::Cbr,
            Some(other) => {
                return Err(Self::invalid(
                    "mode",
                    format!("未知の mode です（{other}）"),
                ));
            }
        };
        let quality = match opts.get("quality") {
            None => DEFAULT_QUALITY,
            Some(q) => q
                .as_u64()
                .and_then(|q| u32::try_from(q).ok())
                .filter(|q| *q <= 127)
                .ok_or_else(|| Self::invalid("quality", "quality は 0〜127 です".into()))?,
        };
        let choices = self.backend.bitrates(rate, channels);
        let bitrate_kbps = match opts.get("bitrate") {
            Some(b) => {
                let b = b.as_u64().and_then(|b| u32::try_from(b).ok());
                match b {
                    Some(b) if mode == AacMode::Vbr || choices.contains(&b) => b,
                    _ => {
                        return Err(Self::invalid(
                            "bitrate",
                            format!(
                                "{rate} Hz・{channels} チャンネルで選べるビットレートは {choices:?} kbps です"
                            ),
                        ));
                    }
                }
            }
            None => default_bitrate(&choices).unwrap_or(DEFAULT_KBPS),
        };
        let channel_mask = default_channel_mask(channels).ok_or_else(|| {
            EngineError::Unsupported(format!("AAC に {channels} チャンネルは書けません"))
        })?;
        Ok(AacSettings {
            rate,
            channels,
            channel_mask,
            mode,
            bitrate_kbps,
            quality,
        })
    }
}

/// 既定のビットレート：256 kbps が選べればそれ、なければ 256 以下で最大のもの、それもなければ最小のもの。
fn default_bitrate(choices: &[u32]) -> Option<u32> {
    if choices.contains(&DEFAULT_KBPS) {
        return Some(DEFAULT_KBPS);
    }
    choices
        .iter()
        .copied()
        .filter(|b| *b <= DEFAULT_KBPS)
        .max()
        .or_else(|| choices.iter().copied().min())
}

/// 書いた m4a の長さの上限（バイト）：AAC の 1 フレーム（1,024 サンプル）・1 チャンネルは 6,144 ビット（768 バイト）まで
/// （ISO/IEC 14496-3 のバッファの上限）。priming（2,112）と remainder のぶん 4 フレーム、表の 1 フレームあたり 16 バイト、
/// コンテナに 1 MiB を足す。
pub fn aac_max_output(frames: u64, channels: u16) -> u64 {
    let packets = frames.div_ceil(1_024).saturating_add(4);
    packets
        .saturating_mul(
            768u64
                .saturating_mul(u64::from(channels))
                .saturating_add(16),
        )
        .saturating_add(1 << 20)
}

impl<B: AacBackend> Encoder for PlatformAacEncoder<B> {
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

    fn can_encode(&self, format: &str, shape: &Shape) -> bool {
        format == "m4a"
            && matches!(shape, Shape::Audio { rate, channels, frames }
                if (1..=MAX_CHANNELS).contains(channels)
                    && frames.max() >= 1
                    && self.backend.supports(*rate, *channels))
    }

    // `writes_format` は既定の実装（代表の形 × `can_encode`）に任せる：backend の能力（`supports`）が空なら、能力の表に
    // 「m4a を書ける」と出さない（AudioToolbox の問い合わせに失敗してレートの表が空のときなど）。

    fn options(&self, _format: &str) -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "mode",
                    ParamKind::Enum { values: MODES },
                    Unit::None,
                    json!("vbrConstrained"),
                ),
                spec(
                    "bitrate",
                    ParamKind::Int {
                        min: 8,
                        max: 960,
                        step: 1,
                    },
                    Unit::None,
                    json!(DEFAULT_KBPS),
                ),
                spec(
                    "quality",
                    ParamKind::Int {
                        min: 0,
                        max: 127,
                        step: 1,
                    },
                    Unit::None,
                    json!(DEFAULT_QUALITY),
                ),
            ],
        }
    }

    /// タグ・ループ点・マーカーは書かない（m4a のタグを書くのは lofty を選び直す段）。
    fn caps(&self, _format: &str, _opts: &serde_json::Value) -> MetaCaps {
        NONE
    }

    fn encode(
        &self,
        value: &Value,
        format: &str,
        opts: &serde_json::Value,
        out: &mut dyn Write,
        mon: &dyn Monitor,
    ) -> Result<u64, EngineError> {
        let Value::Audio(audio) = value else {
            return Err(EngineError::Unsupported(
                "m4a には音声だけを書けます".into(),
            ));
        };
        // 値もストリーミングで書く API を通る（実装は 1 つ。シークしない）
        let mut src = ValueProducer::new(audio);
        self.encode_stream(&mut src, format, opts, &mut NoSeek::new(out), mon)
    }

    fn streams(&self, format: &str) -> bool {
        format == "m4a"
    }

    /// 出力はメモリ（backend）にある：2 × `aac_max_output` ＋ 渡す作業列（[`WRITE_FRAMES`] × チャンネル × 4）＋ 1 MiB。
    /// `finish` のあと、backend の出力（kura-mac の Swift は open で上限まで確保する）と Rust のコピー（`copy` の書き先）が同時に
    /// あるので 2 つ分（M13 段 3 の検証後の修正。出力をメモリに持たない形は段 7）。
    fn stream_work_bytes(&self, _format: &str, shape: &Shape, _opts: &serde_json::Value) -> u64 {
        let (channels, frames) = match shape {
            Shape::Audio {
                channels, frames, ..
            } => (*channels, frames.max()),
            _ => (0, 0),
        };
        aac_max_output(frames, channels)
            .saturating_mul(2)
            .saturating_add((WRITE_FRAMES as u64) * u64::from(channels) * 4)
            .saturating_add(1 << 20)
    }

    /// handle を開き、窓を [`WRITE_FRAMES`] ずつ（値を書くときと同じ区切り：先頭から 4,096 フレームずつ）直して渡す。終わりに
    /// `finish` → `copy` → 時刻を 0 にして `out` に書く（出力は backend のメモリにある。kura-mac の API は変えない）。
    fn encode_stream(
        &self,
        src: &mut dyn AudioProducer,
        format: &str,
        opts: &serde_json::Value,
        out: &mut dyn WriteSeek,
        mon: &dyn Monitor,
    ) -> Result<u64, EngineError> {
        let id = self.backend.id();
        let info = src.info().clone();
        let channels = u16::try_from(info.channels)
            .map_err(|_| EngineError::Unsupported("チャンネルが多すぎます".into()))?;
        let shape = Shape::Audio {
            rate: info.rate,
            channels,
            frames: crate::shape::Dim::Exact(info.frames),
        };
        if !self.can_encode(format, &shape) {
            return Err(EngineError::Unsupported(format!(
                "{id}: {} Hz・{} チャンネルの AAC は書けません",
                info.rate, info.channels
            )));
        }
        let settings = self.settings(info.rate, channels, opts)?;
        let frames = info.frames;
        let max_out = aac_max_output(frames, channels);
        let h = self
            .backend
            .open(&settings, max_out)
            .map_err(|e| e.into_engine(id, Stage::Encode))?;
        let mut sink = AacSink {
            id,
            h,
            scratch: vec![Vec::with_capacity(WRITE_FRAMES.min(frames as usize)); info.channels],
            next: 0,
            frames,
        };
        src.produce(None, &mut sink, mon)?;
        if sink.next != frames {
            return Err(EngineError::Internal(format!(
                "ストリームの長さが形と違います（{} / {frames}）",
                sink.next
            )));
        }
        sink.push(mon)?;
        let mut h = sink.h;
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let len = h
            .finish(mon)
            .map_err(|e| e.into_engine(id, Stage::Encode))?;
        if len > max_out {
            return Err(EngineError::Encode {
                codec: id.to_string(),
                message: format!("書いた m4a が大きすぎます（{len} > {max_out} バイト）"),
            });
        }
        let n =
            usize::try_from(len).map_err(|_| EngineError::Limit("出力が大きすぎます".into()))?;
        let mut buf = crate::codec::try_vec(n, 0u8)?;
        h.copy(&mut buf)
            .map_err(|e| e.into_engine(id, Stage::Encode))?;
        drop(h);
        zero_mp4_times(&mut buf).map_err(|m| EngineError::Encode {
            codec: id.to_string(),
            message: format!("書いた m4a の形が読めません: {m}"),
        })?;
        out.write_all(&buf)?;
        Ok(len)
    }
}

/// ストリームの窓を [`WRITE_FRAMES`] ずつにためて backend に渡す受け手（先頭から 4,096 フレームずつの区切りは窓の切り方によらない）。
struct AacSink<'b, H: AacHandle> {
    id: &'b str,
    h: H,
    /// 渡す前の作業列（チャンネルごとに [`WRITE_FRAMES`] まで。修正した値）。
    scratch: Vec<Vec<f32>>,
    next: u64,
    frames: u64,
}

impl<H: AacHandle> AacSink<'_, H> {
    /// たまった部分を渡す（空なら何もしない）。
    fn push(&mut self, mon: &dyn Monitor) -> Result<(), EngineError> {
        if self.scratch.first().is_none_or(Vec::is_empty) {
            return Ok(());
        }
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let views: Vec<&[f32]> = self.scratch.iter().map(Vec::as_slice).collect();
        self.h
            .write(&views)
            .map_err(|e| e.into_engine(self.id, Stage::Encode))?;
        for s in &mut self.scratch {
            s.clear();
        }
        mon.progress(self.next, self.frames);
        Ok(())
    }
}

impl<H: AacHandle> crate::audio::stream::AudioSink for AacSink<'_, H> {
    fn begin(&mut self, info: &crate::audio::stream::StreamInfo) -> Result<(), EngineError> {
        if info.channels != self.scratch.len() {
            return Err(EngineError::Internal(
                "書くストリームのチャンネルの数が違います".into(),
            ));
        }
        Ok(())
    }

    fn feed(
        &mut self,
        start: u64,
        planes: &[&[f32]],
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        if start != self.next || planes.len() != self.scratch.len() {
            return Err(EngineError::Internal(format!(
                "書くストリームの窓が続いていません（{start} から。次は {}）",
                self.next
            )));
        }
        let total = planes.first().map_or(0, |p| p.len());
        let mut at = 0usize;
        while at < total {
            let have = self.scratch.first().map_or(0, Vec::len);
            let n = (WRITE_FRAMES - have).min(total - at);
            for (dst, src) in self.scratch.iter_mut().zip(planes) {
                dst.extend(src[at..at + n].iter().map(|s| sanitize(*s)));
            }
            at += n;
            self.next += n as u64;
            if have + n == WRITE_FRAMES {
                self.push(mon)?;
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), EngineError> {
        Ok(())
    }
}

/// 渡すサンプルを修正する：NaN は 0、±∞ は ±1、有限の値はそのまま。
fn sanitize(s: f32) -> f32 {
    if s.is_nan() {
        0.0
    } else if s.is_infinite() {
        s.signum()
    } else {
        s
    }
}

/// ISO BMFF のボックス 1 つ（内容の始まり・終わり・種類）。
#[doc(hidden)]
pub struct Mp4Box {
    pub body: usize,
    pub end: usize,
    pub kind: [u8; 4],
}

/// `buf[start..end]` に並ぶボックスを読む（大きさ 0 は終わりまで、1 は 64 ビットの大きさ）。外にはみ出す・8 バイトより小さい
/// ボックスは壊れた形。各ボックスは 8 バイト以上なので、ループは必ず進む。
#[doc(hidden)]
pub fn boxes(buf: &[u8], start: usize, end: usize) -> Result<Vec<Mp4Box>, String> {
    let mut out = Vec::new();
    let mut pos = start;
    while pos < end {
        let head = buf
            .get(pos..pos.checked_add(8).ok_or("位置があふれます")?)
            .filter(|_| end - pos >= 8)
            .ok_or_else(|| format!("{pos} のボックスのヘッダが切れています"))?;
        let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let kind = [head[4], head[5], head[6], head[7]];
        let (size, header) = match size32 {
            0 => (end - pos, 8usize),
            1 => {
                let large = buf
                    .get(pos + 8..pos + 16)
                    .filter(|_| end - pos >= 16)
                    .ok_or_else(|| format!("{pos} のボックスの 64 ビットの大きさが切れています"))?;
                let mut b = [0u8; 8];
                b.copy_from_slice(large);
                let size = usize::try_from(u64::from_be_bytes(b))
                    .map_err(|_| format!("{pos} のボックスが大きすぎます"))?;
                (size, 16usize)
            }
            n => (n as usize, 8usize),
        };
        if size < header || size > end - pos {
            return Err(format!(
                "{pos} のボックスの大きさ {size} が範囲に合いません"
            ));
        }
        out.push(Mp4Box {
            body: pos + header,
            end: pos + size,
            kind,
        });
        pos += size;
    }
    Ok(out)
}

/// フルボックス（バージョン・フラグのあとに作成・変更の時刻）の時刻を 0 にする。バージョン 0 は 32 ビット × 2、バージョン 1 は 64 ビット × 2。
fn zero_full_box_times(buf: &mut [u8], b: &Mp4Box) -> Result<(), String> {
    let version = *buf
        .get(b.body)
        .ok_or("フルボックスのバージョンがありません")?;
    let width = match version {
        0 => 8,
        1 => 16,
        v => return Err(format!("未対応のバージョンです（{v}）")),
    };
    let start = b.body + 4;
    let end = start + width;
    if end > b.end {
        return Err("フルボックスの時刻が切れています".into());
    }
    buf[start..end].fill(0);
    Ok(())
}

/// m4a（ISO BMFF）の moov の mvhd、moov/trak の tkhd、moov/trak/mdia の mdhd の作成・変更の時刻を 0 にする（ボックスの大きさは
/// 変えない。docs §9.2 の「時刻は書かない」）。書き換えたボックスの数を返す。moov か mvhd がない・ボックスの形が壊れていれば `Err`。
/// 入れ子は 3 段だけ見る（再帰しない）。
pub fn zero_mp4_times(buf: &mut [u8]) -> Result<usize, String> {
    let mut n = 0usize;
    let mut mvhd = false;
    for moov in boxes(buf, 0, buf.len())?
        .into_iter()
        .filter(|b| &b.kind == b"moov")
    {
        for b in boxes(buf, moov.body, moov.end)? {
            match &b.kind {
                b"mvhd" => {
                    zero_full_box_times(buf, &b)?;
                    mvhd = true;
                    n += 1;
                }
                b"trak" => {
                    for t in boxes(buf, b.body, b.end)? {
                        match &t.kind {
                            b"tkhd" => {
                                zero_full_box_times(buf, &t)?;
                                n += 1;
                            }
                            b"mdia" => {
                                for m in boxes(buf, t.body, t.end)?
                                    .into_iter()
                                    .filter(|m| &m.kind == b"mdhd")
                                {
                                    zero_full_box_times(buf, &m)?;
                                    n += 1;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if !mvhd {
        return Err("moov・mvhd がありません".into());
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_bitrate_selection() {
        assert_eq!(default_bitrate(&[320, 384]), Some(320));
        assert_eq!(default_bitrate(&[]), None);
    }
}
