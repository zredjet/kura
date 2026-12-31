//! ffmpeg の MP3 の書き出し（`mp3-ffmpeg-enc/1`。`libmp3lame`）。
//!
//! 規約（識別子のバージョンに入る）：
//! - 書けるのは 1・2 チャンネル、`libmp3lame` が書けるレート（MPEG-1：32・44.1・48 kHz、MPEG-2：16・22.05・24 kHz、
//!   MPEG-2.5：8・11.025・12 kHz）、1 フレーム以上。ほかは `can_encode` が偽（SRC・モノラル化を先に）。
//! - 設定：`mode`（`cbr` 既定・`vbr`）、`bitrate`（kbps。`cbr` で使う。既定 192。そのレートの MPEG のバージョンで選べなければ、
//!   選べる値のうち 192 以下で最大のもの。明示した値が選べなければ `Invalid`）、`quality`（LAME の `-V`。0〜9。`vbr` で
//!   使う。既定 2）。
//! - 入力のサンプルは NaN → 0、±∞ → ±1、有限の値は ±1 に切り詰めてから渡す（LAME は NaN・f32::MAX で abort する）。
//!   4,096 フレームずつインターリーブした f32le を標準入力に書く。
//! - 出力は作業フォルダの一時ファイル（シークできる出力でないと Xing/LAME のフレームが書かれず、gapless の長さが失われる）。
//!   書いた大きさを 320 kbps の上限から決めた大きさで確認してから `out` にコピーする。ID3・タグ・ループ点・マーカーは書かない。
//!   FFmpeg 9.1 の不具合（MPEG-2/2.5 で `enc_delay` が 529 サンプル欠けて `47` になる。上流 `c31a781412` 導入・`b0b86104e1` で
//!   修正済み）に該当する先頭の Xing/Info タグだけは、コピーする前に `enc_delay` と `tag_crc` を修正する（正常な ffmpeg の出力は触らない）。
//! - バイト列は同じ ffmpeg・同じ LAME・同じ設定なら同じ（`+bitexact`）だが、保証しない（`reproducible()` は偽）。

use std::io::{Read, Write};
use std::sync::Arc;

use serde_json::json;

use kura_engine::audio::stream::{AudioProducer, AudioSink, StreamInfo, ValueProducer};
use kura_engine::codec::formats::NONE;
use kura_engine::codec::{CodecEnv, Encoder, MetaCaps, NoSeek, Stage, Tier, WriteSeek};
use kura_engine::error::{EngineError, Issue, IssueCode, Issues};
use kura_engine::monitor::Monitor;
use kura_engine::op::{ParamKind, ParamSchema, Unit, spec};
use kura_engine::shape::Shape;
use kura_engine::value::Value;

use super::args::{Mp3Rate, layout_name};
use super::env::Detected;
use super::{STALL, Shared, args, deadline_for, failure, io_error, run_error};
use crate::tools::{Budget, run_binary};

/// コーデックの識別子。
pub const ID: &str = "mp3-ffmpeg-enc/1";
/// 既定のビットレート（kbps）。
pub const DEFAULT_KBPS: u32 = 192;
/// `vbr` の既定の品質（LAME の `-V 2`。`--preset standard`）。
pub const DEFAULT_QUALITY: u8 = 2;
/// 設定 `mode` の値。
pub const MODES: &[&str] = &["cbr", "vbr"];
/// 1 回に書くフレームの数。
pub const WRITE_FRAMES: usize = 4_096;
/// コピーするときの区切り（合間で中止を見る）。
const COPY_CHUNK: usize = 1 << 20;
/// 先頭の MPEG-2/2.5 フレームを確実に収める読み出し長（最大フレーム長 160 kbps @ 8 kHz + pad で 1,441 B）。
const FIRST_FRAME_PEEK: usize = 2_048;
/// MP3 Layer III デコーダの固有遅延（528 + 1 サンプル）。
const MP3_DECODER_DELAY: u16 = 529;
/// MPEG-2 / MPEG-2.5 Layer III の 1 フレームあたりのサンプル数。
const MPEG2_FRAME_SAMPLES: u64 = 576;
/// FFmpeg 9.1 の `mp3enc.c` が MPEG-2/2.5 で誤って書く `enc_delay`（`576 - 529`）。
const FFMPEG91_BUGGY_DELAY: u16 = 47;
/// Xing/Info（LAME/Lavf 拡張）の長さ（`Xing`/`Info` の先頭から `tag_crc` の終わりまで）。
const XING_SIZE: usize = 156;
/// FFmpeg `mp3enc.c` が常に立てる Xing フラグ（FRAMES | BYTES | TOC | VBR_SCALE）。
const XING_ALL_FLAGS: u32 = 0x0000_000F;

/// MPEG-1 のビットレート（kbps）。
const MPEG1: [u32; 14] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
/// MPEG-2 のビットレート（kbps）。
const MPEG2: [u32; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
/// MPEG-2.5 のビットレート（kbps）。
const MPEG25: [u32; 8] = [8, 16, 24, 32, 40, 48, 56, 64];

/// このレートで選べるビットレート（MP3 にないレートは空）。
pub fn bitrates(rate: u32) -> &'static [u32] {
    match rate {
        32_000 | 44_100 | 48_000 => &MPEG1,
        16_000 | 22_050 | 24_000 => &MPEG2,
        8_000 | 11_025 | 12_000 => &MPEG25,
        _ => &[],
    }
}

/// 渡す前のサンプルの直し方：NaN → 0、±∞ → ±1、有限の値は ±1 に切り詰める。
pub fn sanitize(x: f32) -> f32 {
    if x.is_nan() { 0.0 } else { x.clamp(-1.0, 1.0) }
}

/// 書いた MP3 の大きさの上限（バイト）：320 kbps（1 秒 40,000 バイト）の 1.1 倍に、ヘッダなどの 64 KiB を足す。
pub fn max_output_bytes(frames: u64, rate: u32) -> u64 {
    if rate == 0 {
        return 0;
    }
    let body = u128::from(frames) * 40_000 * 11 / (10 * u128::from(rate));
    u64::try_from(body)
        .unwrap_or(u64::MAX)
        .saturating_add(64 << 10)
}

/// CRC-16/ANSI-LE（反転多項式 `0xA001`、初期値 `0`）。LAME Info Tag および FFmpeg `mp3dec.c` の `ff_crcA001_update` と同じ。
fn crc16_ansi_le(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in bytes {
        crc ^= u16::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xA001;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

/// FFmpeg 9.1 の `mp3enc.c` 不具合（上流 `c31a781412` 導入・`b0b86104e1` 修正・`release/9.1` 未反映）で MPEG-2/2.5 の
/// Xing/Info タグの `enc_delay` が本来の `576` ではなく `47`（529 サンプル不足）になった出力を検出し、先頭フレーム内で直す。
///
/// 以下のすべてを満たすときだけ書き換え、それ以外（正常な ffmpeg 9.0.2 / 修正済み 9.2・MPEG-1・偽 ffmpeg 等）は 1 バイトも
/// 触らず `false` を返す：
/// - `rate < 32_000` かつ `channels` が 1 または 2
/// - 先頭 4 バイトが有効な MPEG-2 (`0b10`) / MPEG-2.5 (`0b00`) Layer III・CRC なし・`bitrate_idx` 1..=14・`rate` と
///   `channels` が一致するフレームヘッダで、算出した `frame_size` が `xing_off + 156` 以上かつ `buf.len() >= frame_size`
/// - `xing_off`（mono 13 / stereo 21）に `Xing` または `Info` があり、`flags == 0x0000_000F`（`+120` 固定オフセットの前提）、
///   `+120..+124` が `Lavf`
/// - `delay == 47` かつ `padding >= 529` かつ `tag_frames * 576 - 47 - padding == expected_frames + 529`
///
/// `tag_crc` の再計算方針：
/// FFmpeg `mp3enc.c` は MPEG-1 stereo 前提の 190 バイト固定（`frame_size < 190` の小フレームでは 0 埋め 190 バイト）で
/// CRC を書くため、MPEG-2/2.5 では `tag_crc` スロット（mono `167..169`・stereo `175..177`）が 190 バイトの内側にあり、
/// ファイル先頭 190 バイトをそのまま読むと旧 `tag_crc` や小フレーム（`180B`/`182B`）時の第 2 フレームを巻き込む。
/// ここでは LAME Info Tag 標準仕様かつ FFmpeg 自身のデコーダ `libavformat/mp3dec.c`（`ffprobe`）が検証する
/// `&frame[..tag_crc_off]`（mono `167B`・stereo `175B`、常に第 1 フレーム内に閉じる）の `crc16_ansi_le` を書き込む。
fn fix_ffmpeg91_xing_delay(buf: &mut [u8], rate: u32, channels: u16, expected_frames: u64) -> bool {
    if rate >= 32_000 || (channels != 1 && channels != 2) || buf.len() < 4 {
        return false;
    }
    let hdr = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
    // 11bit sync
    if (hdr >> 21) != 0x7FF {
        return false;
    }
    let ver_id = (hdr >> 19) & 0x3;
    // MPEG-2 (0b10) または MPEG-2.5 (0b00) のみ
    let rates: [u32; 3] = match ver_id {
        0b10 => [22_050, 24_000, 16_000],
        0b00 => [11_025, 12_000, 8_000],
        _ => return false,
    };
    // Layer III (0b01) かつ CRC なし (protection_bit == 1)
    if ((hdr >> 17) & 0x3) != 0b01 || ((hdr >> 16) & 0x1) != 1 {
        return false;
    }
    let bitrate_idx = ((hdr >> 12) & 0xF) as usize;
    if !(1..=14).contains(&bitrate_idx) {
        return false;
    }
    let sr_idx = ((hdr >> 10) & 0x3) as usize;
    if sr_idx >= rates.len() {
        return false;
    }
    let hdr_rate = rates[sr_idx];
    if hdr_rate != rate {
        return false;
    }
    let pad_bit = ((hdr >> 9) & 0x1) as usize;
    let mode = (hdr >> 6) & 0x3;
    let mono = mode == 0b11;
    if mono != (channels == 1) {
        return false;
    }
    let kbps = MPEG2[bitrate_idx - 1] as usize;
    let frame_size = (72_000 * kbps) / (hdr_rate as usize) + pad_bit;
    let xing_off = 4 + if mono { 9 } else { 17 };
    if frame_size < xing_off + XING_SIZE || buf.len() < frame_size {
        return false;
    }
    // これ以降は先頭 1 フレームのスライスだけに閉じ込め、第 2 フレーム以降へ絶対に触れない
    let frame = &mut buf[..frame_size];
    let magic = &frame[xing_off..xing_off + 4];
    if magic != b"Xing" && magic != b"Info" {
        return false;
    }
    let flags = u32::from_be_bytes([
        frame[xing_off + 4],
        frame[xing_off + 5],
        frame[xing_off + 6],
        frame[xing_off + 7],
    ]);
    if flags != XING_ALL_FLAGS {
        return false;
    }
    if &frame[xing_off + 120..xing_off + 124] != b"Lavf" {
        return false;
    }
    let tag_frames = u32::from_be_bytes([
        frame[xing_off + 8],
        frame[xing_off + 9],
        frame[xing_off + 10],
        frame[xing_off + 11],
    ]);
    let d_off = xing_off + 141;
    let delay = (u16::from(frame[d_off]) << 4) | u16::from(frame[d_off + 1] >> 4);
    let padding = (u16::from(frame[d_off + 1] & 0x0F) << 8) | u16::from(frame[d_off + 2]);
    if delay != FFMPEG91_BUGGY_DELAY || padding < MP3_DECODER_DELAY {
        return false;
    }
    let Some(total_raw) = u64::from(tag_frames).checked_mul(MPEG2_FRAME_SAMPLES) else {
        return false;
    };
    let Some(decoded_len) = total_raw
        .checked_sub(u64::from(delay))
        .and_then(|v| v.checked_sub(u64::from(padding)))
    else {
        return false;
    };
    let Some(buggy_expected) = expected_frames.checked_add(u64::from(MP3_DECODER_DELAY)) else {
        return false;
    };
    if decoded_len != buggy_expected {
        return false;
    }
    let Some(fixed_delay) = delay
        .checked_add(MP3_DECODER_DELAY)
        .filter(|&d| d < (1 << 12))
    else {
        return false;
    };
    frame[d_off] = (fixed_delay >> 4) as u8;
    frame[d_off + 1] = (((fixed_delay & 0x0F) as u8) << 4) | ((padding >> 8) as u8);
    frame[d_off + 2] = (padding & 0xFF) as u8;
    let tag_crc_off = xing_off + XING_SIZE - 2;
    let crc = crc16_ansi_le(&frame[..tag_crc_off]);
    frame[tag_crc_off..tag_crc_off + 2].copy_from_slice(&crc.to_be_bytes());
    true
}

/// 一時ファイルから `out` へコピーする。先頭ブロックは short-read されても先頭フレーム全体がそろう長さ（最大
/// [`FIRST_FRAME_PEEK`]、または EOF）まで読んでから [`fix_ffmpeg91_xing_delay`] を適用し、長さと中止を監視する。
fn copy_mp3_output(
    src: &mut dyn Read,
    out: &mut dyn Write,
    len: u64,
    rate: u32,
    channels: u16,
    expected_frames: u64,
    mon: &dyn Monitor,
) -> Result<u64, EngineError> {
    let mut buf = vec![0u8; COPY_CHUNK];
    let want_head = usize::try_from(len.min(FIRST_FRAME_PEEK as u64)).unwrap_or(FIRST_FRAME_PEEK);
    let mut filled = 0usize;
    while filled < want_head {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let n = match src.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        filled += n;
        if (filled as u64) > len {
            return Err(io_error(
                ID,
                Stage::Encode,
                "出力の大きさが途中で変わりました",
            ));
        }
    }
    let mut copied = 0u64;
    if filled > 0 {
        fix_ffmpeg91_xing_delay(&mut buf[..filled], rate, channels, expected_frames);
        out.write_all(&buf[..filled])?;
        copied = filled as u64;
    }
    loop {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        copied = copied.saturating_add(n as u64);
        if copied > len {
            return Err(io_error(
                ID,
                Stage::Encode,
                "出力の大きさが途中で変わりました",
            ));
        }
        out.write_all(&buf[..n])?;
    }
    if copied != len {
        return Err(io_error(
            ID,
            Stage::Encode,
            "出力の大きさが途中で変わりました",
        ));
    }
    Ok(copied)
}

/// 既定のビットレート：192 が選べればそれ、なければ 192 以下で最大のもの、それもなければ最小のもの。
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

fn invalid(key: &'static str, message: String) -> EngineError {
    EngineError::Invalid(Issues::one(
        Issue::error(IssueCode::OutOfRange, message).param(key),
    ))
}

/// 設定を読む（範囲・型は `CodecSet::encode_bytes` が `options` で確認したもの。直接呼ばれたときも拒否する）。
pub fn settings(rate: u32, opts: &serde_json::Value) -> Result<Mp3Rate, EngineError> {
    let vbr = match opts.get("mode").and_then(serde_json::Value::as_str) {
        None | Some("cbr") => false,
        Some("vbr") => true,
        Some(other) => return Err(invalid("mode", format!("未知の mode です（{other}）"))),
    };
    if vbr {
        let q = match opts.get("quality") {
            None => DEFAULT_QUALITY,
            Some(q) => q
                .as_u64()
                .and_then(|q| u8::try_from(q).ok())
                .filter(|q| *q <= 9)
                .ok_or_else(|| invalid("quality", "quality は 0〜9 です".into()))?,
        };
        return Ok(Mp3Rate::Vbr(q));
    }
    let choices = bitrates(rate);
    let kbps = match opts.get("bitrate") {
        Some(b) => b
            .as_u64()
            .and_then(|b| u32::try_from(b).ok())
            .filter(|b| choices.contains(b))
            .ok_or_else(|| {
                invalid(
                    "bitrate",
                    format!("{rate} Hz で選べるビットレートは {choices:?} kbps です"),
                )
            })?,
        None => default_bitrate(choices)
            .ok_or_else(|| EngineError::Unsupported(format!("{rate} Hz は mp3 に書けません")))?,
    };
    Ok(Mp3Rate::Cbr(kbps))
}

/// ffmpeg の MP3 の書き出し。
pub struct Mp3FfmpegEncoder {
    shared: Arc<Shared>,
}

impl Mp3FfmpegEncoder {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self { shared }
    }

    /// この ffmpeg で書けるか（`libmp3lame`・mp3 の多重化器・f32le の分離器がある）。
    pub fn available(d: &Detected) -> bool {
        d.encoders.contains("libmp3lame")
            && d.muxers.contains("mp3")
            && d.demuxers.contains("f32le")
            && !d.lame_rates.is_empty()
    }

    fn shape_ok(d: &Detected, rate: u32, channels: u16, frames: u64) -> bool {
        layout_name(channels).is_some()
            && frames >= 1
            && d.lame_rates.contains(&rate)
            && !bitrates(rate).is_empty()
    }
}

impl Encoder for Mp3FfmpegEncoder {
    fn id(&self) -> &'static str {
        ID
    }

    fn tier(&self) -> Tier {
        Tier::External
    }

    fn env(&self) -> Option<CodecEnv> {
        let d = self.shared.detected();
        let mut env = d.env().with("codec", "libmp3lame");
        if let Some(v) = &d.lame_version {
            env = env.with("lame", v.clone());
        }
        Some(env)
    }

    fn can_encode(&self, format: &str, shape: &Shape) -> bool {
        let d = self.shared.detected();
        format == "mp3"
            && matches!(shape, Shape::Audio { rate, channels, frames }
                if Self::shape_ok(&d, *rate, *channels, frames.max()))
    }

    fn options(&self, _format: &str) -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "mode",
                    ParamKind::Enum { values: MODES },
                    Unit::None,
                    json!("cbr"),
                ),
                spec(
                    "bitrate",
                    ParamKind::Int {
                        min: 8,
                        max: 320,
                        step: 1,
                    },
                    Unit::None,
                    json!(DEFAULT_KBPS),
                ),
                spec(
                    "quality",
                    ParamKind::Int {
                        min: 0,
                        max: 9,
                        step: 1,
                    },
                    Unit::None,
                    json!(DEFAULT_QUALITY),
                ),
            ],
        }
    }

    /// タグ・ループ点・マーカーは書かない（ID3 を書かない）。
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
                "mp3 に書けるのは音声だけです".into(),
            ));
        };
        // 値もストリーミングで書く API を通る（実装は 1 つ。シークしない）
        let mut src = ValueProducer::new(audio);
        self.encode_stream(&mut src, format, opts, &mut NoSeek::new(out), mon)
    }

    fn streams(&self, format: &str) -> bool {
        format == "mp3"
    }

    /// 渡す作業列（[`WRITE_FRAMES`] × チャンネル × 4 バイト）とコピーの作業列（1 MiB）、ほかに 1 MiB。出力は一時ファイル。
    fn stream_work_bytes(&self, _format: &str, shape: &Shape, _opts: &serde_json::Value) -> u64 {
        let channels = match shape {
            Shape::Audio { channels, .. } => u64::from(*channels),
            _ => 0,
        };
        (WRITE_FRAMES as u64) * channels * 4 + COPY_CHUNK as u64 + (1 << 20)
    }

    /// ffmpeg の標準入力に、生産者の窓を修正してインターリーブした f32 で流す（`run_binary` の `feed` は呼び出し側のスレッドで
    /// 動く）。出力は今どおり一時ファイル → 大きさを確認して `out` にコピーする。
    fn encode_stream(
        &self,
        src: &mut dyn AudioProducer,
        format: &str,
        opts: &serde_json::Value,
        out: &mut dyn WriteSeek,
        mon: &dyn Monitor,
    ) -> Result<u64, EngineError> {
        let info = src.info().clone();
        let (rate, frames) = (info.rate, info.frames);
        let channels = u16::try_from(info.channels).unwrap_or(u16::MAX);
        let shape = Shape::Audio {
            rate,
            channels,
            frames: kura_engine::shape::Dim::Exact(frames),
        };
        if !self.can_encode(format, &shape) {
            return Err(EngineError::Unsupported(format!(
                "{rate} Hz・{channels} チャンネル・{frames} フレームの音声は mp3 に書けません"
            )));
        }
        let layout = layout_name(channels).ok_or_else(|| {
            EngineError::Unsupported(format!("mp3 に {channels} チャンネルは書けません"))
        })?;
        let mode = settings(rate, opts)?;
        self.shared.refresh()?;
        let _permit = self.shared.acquire(mon)?;
        let dir = self.shared.work_dir()?;
        // 名前を取ってから ffmpeg に書かせる（`-y` で、作った空のファイルを上書きする）
        let (tmp, _) = self.shared.create_temp("ffenc", "mp3")?;
        let a = args::mp3_encode(rate, layout, mode, tmp.path());
        let secs = frames as f64 / f64::from(rate);
        let budget = Budget {
            max_stdout: 1 << 20,
            stall: STALL,
            deadline: deadline_for(secs),
        };
        let total = frames;
        let mut produced: Option<EngineError> = None;
        let mut feed = |w: &mut dyn Write| -> std::io::Result<()> {
            let mut sink = Interleave {
                w,
                buf: Vec::with_capacity(WRITE_FRAMES * info.channels * 4),
                next: 0,
                total,
                pipe_failed: false,
            };
            match src.produce(None, &mut sink, mon) {
                Ok(()) if sink.next == total => Ok(()),
                Ok(()) => {
                    let e = EngineError::Internal(format!(
                        "ストリームの長さが形と違います（{} / {total}）",
                        sink.next
                    ));
                    let io = std::io::Error::other(e.to_string());
                    produced = Some(e);
                    Err(io)
                }
                // 標準入力へ書けなかった（ffmpeg が読まずに終わった）：生産者のエラーではないので、ffmpeg の失敗を先に見る
                // （feed のエラーとして返す。M13 段 3 の検証後の修正）
                Err(e) if sink.pipe_failed => Err(std::io::Error::other(e.to_string())),
                Err(e) => {
                    let io = std::io::Error::other(e.to_string());
                    produced = Some(e);
                    Err(io)
                }
            }
        };
        let outcome = run_binary(
            self.shared.ffmpeg(),
            &a,
            dir,
            &budget,
            &|| mon.canceled(),
            Some(&mut feed),
            &mut |_: &[u8]| Ok(()),
        )
        .map_err(|e| run_error(ID, Stage::Encode, e, &budget))?;
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        // 生産者のエラー（描けない・ソースを読めない）はそのまま返す（ffmpeg の失敗に見せない）。標準入力へ書けなかったのは
        // 生産者のエラーに入れていないので、ffmpeg の失敗（標準エラーの理由つき）が先に返る
        if let Some(e) = produced {
            return Err(e);
        }
        if let Some(e) = failure(ID, Stage::Encode, &outcome) {
            return Err(e);
        }
        if let Some(e) = outcome.feed_error {
            return Err(io_error(
                ID,
                Stage::Encode,
                format!("ffmpeg にサンプルを渡せませんでした: {e}"),
            ));
        }
        let len = std::fs::metadata(tmp.path())
            .map_err(|e| {
                io_error(
                    ID,
                    Stage::Encode,
                    format!("ffmpeg が出力を書きませんでした: {e}"),
                )
            })?
            .len();
        // 名前を取るときに空のファイルを作っているので、書かなかったときは 0 バイトのまま残る
        if len == 0 {
            return Err(io_error(
                ID,
                Stage::Encode,
                "ffmpeg が出力を書きませんでした（0 バイト）",
            ));
        }
        let max = max_output_bytes(total, rate);
        if len > max {
            return Err(io_error(
                ID,
                Stage::Encode,
                format!("ffmpeg の出力の大きさが想定と違います（{len} バイト、上限 {max}）"),
            ));
        }
        let mut f = std::fs::File::open(tmp.path())?;
        copy_mp3_output(&mut f, out, len, rate, channels, total, mon)
    }
}

/// ストリームの窓を、修正してインターリーブした f32 LE にして ffmpeg の標準入力へ書く受け手（[`WRITE_FRAMES`] ずつ）。
struct Interleave<'w> {
    w: &'w mut dyn Write,
    buf: Vec<u8>,
    next: u64,
    total: u64,
    /// 標準入力への書き込みが失敗した（ffmpeg が読まずに終わった。生産者のエラーと分けて、ffmpeg の失敗を先に見る）。
    pipe_failed: bool,
}

impl AudioSink for Interleave<'_> {
    fn begin(&mut self, _info: &StreamInfo) -> Result<(), EngineError> {
        self.next = 0;
        Ok(())
    }

    fn feed(
        &mut self,
        start: u64,
        planes: &[&[f32]],
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        if start != self.next {
            return Err(EngineError::Internal(format!(
                "書くストリームの窓が続いていません（{start} から。次は {}）",
                self.next
            )));
        }
        let n = planes.first().map_or(0, |p| p.len());
        let mut off = 0usize;
        while off < n {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let k = WRITE_FRAMES.min(n - off);
            self.buf.clear();
            for i in off..off + k {
                for p in planes {
                    self.buf.extend_from_slice(&sanitize(p[i]).to_le_bytes());
                }
            }
            if let Err(e) = self.w.write_all(&self.buf) {
                self.pipe_failed = true;
                return Err(e.into());
            }
            off += k;
            self.next += k as u64;
            mon.progress(self.next, self.total);
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), EngineError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use kura_engine::codec::CodecSet;
    use kura_engine::doc::DecodeOptions;
    use kura_engine::limits::Limits;
    use kura_engine::monitor::NoMonitor;
    use kura_engine::shape::Dim;
    use kura_engine::value::{Audio, AudioMeta};

    use super::*;
    use crate::codec_ext::ffmpeg::FfmpegCodecs;
    use crate::codec_ext::ffmpeg::testing::{FakeTools, real_tools};

    fn audio_value(rate: u32, planes: Vec<Vec<f32>>) -> Value {
        Value::Audio(Arc::new(
            Audio::new(
                rate,
                planes.into_iter().map(Arc::new).collect(),
                AudioMeta::default(),
            )
            .unwrap(),
        ))
    }

    /// ダミー：書き出しは標準入力をそのまま出力のパスにコピーし、引数を args.log に書く。
    fn fake(encode_body: &str) -> FakeTools {
        FakeTools::new("exit 1", "exit 1", encode_body)
    }

    fn copying() -> FakeTools {
        fake("printf '%s\\n' \"$@\" > \"$(dirname \"$0\")/args.log\"; cat > \"$out\"")
    }

    fn set_with(codecs: &FfmpegCodecs) -> CodecSet {
        let mut set = CodecSet::pinned();
        codecs.add_to(&mut set).unwrap();
        set
    }

    fn args_of(t: &FakeTools) -> Vec<String> {
        std::fs::read_to_string(t.path("args.log"))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn has(args: &[String], pair: [&str; 2]) -> bool {
        args.windows(2).any(|w| w[0] == pair[0] && w[1] == pair[1])
    }

    /// 渡すサンプルは修正してからインターリーブする。出力は一時ファイルからコピーし、一時ファイルは残らない。記録は External・
    /// 再現なし・LAME のバージョンつき。
    #[test]
    fn samples_are_sanitized_interleaved_and_copied() {
        let t = copying();
        let codecs = t.codecs();
        let set = set_with(&codecs);
        let left = vec![0.5, f32::NAN, f32::INFINITY, 2.0, -0.25];
        let right = vec![-0.5, f32::NEG_INFINITY, -3.0, f32::MAX, 1.0];
        let v = audio_value(44_100, vec![left, right]);
        let (bytes, stamp) = set.encode_bytes(&v, "mp3", &json!({}), &NoMonitor).unwrap();
        let got: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        assert_eq!(got, [0.5, -0.5, 0.0, -1.0, 1.0, -1.0, 1.0, 1.0, -0.25, 1.0]);
        assert_eq!(stamp.bytes, 40);
        assert_eq!(
            (stamp.codec.as_str(), stamp.tier, stamp.reproducible),
            (ID, Tier::External, false)
        );
        let env = stamp.env.unwrap();
        assert_eq!(
            env.components.get("codec").map(String::as_str),
            Some("libmp3lame")
        );
        assert_eq!(env.components.get("lame").map(String::as_str), Some("4.0"));
        let a = args_of(&t);
        for pair in [
            ["-ar", "44100"],
            ["-ch_layout", "stereo"],
            ["-sample_fmt", "fltp"],
            ["-b:a", "192k"],
            ["-id3v2_version", "0"],
            ["-protocol_whitelist", "pipe"],
            ["-protocol_whitelist", "file"],
        ] {
            assert!(has(&a, pair), "{pair:?} {a:?}");
        }
        assert!(
            a.last()
                .is_some_and(|l| l.starts_with("file:") && l.ends_with(".mp3"))
        );
        let left: Vec<_> = std::fs::read_dir(&t.work).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
        // 能力の表：mp3 のライターとして External が出る（タグなどは保存しない）
        let caps = set.format_caps("mp3").unwrap();
        let w = caps.default_writer().unwrap();
        assert_eq!(
            (w.codec, w.tier, w.reproducible),
            (ID, Tier::External, false)
        );
        assert!(!w.meta.tags && !w.meta.loop_points);
    }

    /// M13 段 3（E8）：ストリーミングで書く API（`CodecSet::encode_stream`）でも、ダミーの ffmpeg が受け取るサンプル（＝出力）・記録・値の
    /// ダイジェストが値を書いたものと同じ（窓をまたぐ長さで）。生産者のエラーは ffmpeg の失敗に見せずに返す。
    #[test]
    fn streamed_mp3_equals_encode() {
        use kura_engine::audio::stream::ValueProducer;
        use kura_engine::codec::FileDigest;
        // 標準入力の全体を cksum にして出力に書くダミー（出力が小さく、受け取ったサンプルの列の全体で決まる）
        let t = fake("cksum > \"$out\"");
        let set = set_with(&t.codecs());
        let frames = 16 * 65_536 + 5_000;
        let left: Vec<f32> = (0..frames)
            .map(|i| ((i % 251) as f32 - 125.0) / 130.0)
            .collect();
        let mut right: Vec<f32> = left.iter().map(|x| -x * 0.5).collect();
        right[7] = f32::NAN;
        let v = audio_value(48_000, vec![left, right]);
        let Value::Audio(a) = &v else { panic!() };
        let (want, stamp) = set.encode_bytes(&v, "mp3", &json!({}), &NoMonitor).unwrap();
        let mut out = Cursor::new(Vec::new());
        let se = set
            .encode_stream(
                &mut ValueProducer::new(a),
                "mp3",
                &json!({}),
                &mut out,
                &NoMonitor,
            )
            .unwrap();
        let got = out.into_inner();
        assert!(got == want, "{} と {}", got.len(), want.len());
        let mut fd = FileDigest::new(got.len() as u64);
        fd.update(&got);
        assert_eq!(se.stamp(fd.finish().unwrap()), stamp);
        assert_eq!(se.value_digest, v.digest().unwrap());
    }

    /// 設定：既定は CBR 192（そのレートで選べなければ 192 以下で最大）、VBR は LAME の -V、選べないビットレートは `Invalid`。
    #[test]
    fn settings_follow_the_mpeg_version() {
        let t = copying();
        let set = set_with(&t.codecs());
        let mono = |rate| audio_value(rate, vec![vec![0.1; 10]]);
        for (rate, opts, want) in [
            (44_100, json!({}), ["-b:a", "192k"]),
            (22_050, json!({}), ["-b:a", "160k"]),
            (8_000, json!({}), ["-b:a", "64k"]),
            (48_000, json!({ "bitrate": 320 }), ["-b:a", "320k"]),
            (
                16_000,
                json!({ "mode": "cbr", "bitrate": 8 }),
                ["-b:a", "8k"],
            ),
            (44_100, json!({ "mode": "vbr" }), ["-q:a", "2"]),
            (
                44_100,
                json!({ "mode": "vbr", "quality": 0, "bitrate": 8 }),
                ["-q:a", "0"],
            ),
            (
                32_000,
                json!({ "mode": "vbr", "quality": 9 }),
                ["-q:a", "9"],
            ),
        ] {
            set.encode_bytes(&mono(rate), "mp3", &opts, &NoMonitor)
                .unwrap();
            assert!(has(&args_of(&t), want), "{rate} {opts} {want:?}");
            assert!(has(&args_of(&t), ["-ch_layout", "mono"]));
        }
        for (rate, bad) in [
            (44_100, json!({ "bitrate": 8 })),
            (22_050, json!({ "bitrate": 192 })),
            (8_000, json!({ "bitrate": 80 })),
            (44_100, json!({ "bitrate": 321 })),
            (44_100, json!({ "mode": "abr" })),
            (44_100, json!({ "mode": "vbr", "quality": 10 })),
            (44_100, json!({ "id3": true })),
        ] {
            assert!(
                matches!(
                    set.encode_bytes(&mono(rate), "mp3", &bad, &NoMonitor),
                    Err(EngineError::Invalid(_))
                ),
                "{rate} {bad}"
            );
        }
    }

    /// 書けない形（レート・チャンネル・空）は `can_encode` が偽で、組みは「書けません」。
    #[test]
    fn unsupported_shapes_are_refused() {
        let t = copying();
        let codecs = t.codecs();
        let enc = codecs.encoders().pop().unwrap();
        let shape = |rate, channels, frames| Shape::Audio {
            rate,
            channels,
            frames: Dim::Exact(frames),
        };
        assert!(enc.can_encode("mp3", &shape(44_100, 2, 1)));
        assert!(enc.can_encode("mp3", &shape(8_000, 1, 10)));
        for (rate, ch, frames) in [
            (96_000, 1, 10),
            (44_100, 3, 10),
            (44_100, 2, 0),
            (44_000, 2, 10),
        ] {
            assert!(
                !enc.can_encode("mp3", &shape(rate, ch, frames)),
                "{rate} {ch} {frames}"
            );
        }
        assert!(!enc.can_encode("wav", &shape(44_100, 2, 10)));
        assert!(enc.writes_format("mp3") && !enc.writes_format("ogg"));
        let set = set_with(&codecs);
        let v = audio_value(96_000, vec![vec![0.0; 10]]);
        assert!(matches!(
            set.encode_bytes(&v, "mp3", &json!({}), &NoMonitor),
            Err(EngineError::Unsupported(_))
        ));
        // 直接呼んでも拒否する
        let mut out = Vec::new();
        assert!(matches!(
            enc.encode(&v, "mp3", &json!({}), &mut out, &NoMonitor),
            Err(EngineError::Unsupported(_))
        ));
        assert!(out.is_empty());
    }

    /// ffmpeg の失敗・出力がない・大きすぎる出力は書き出しの失敗。中止が効く。一時ファイルは残らない。
    #[test]
    fn failures_and_cancel() {
        let v = audio_value(44_100, vec![vec![0.1; 100], vec![0.2; 100]]);
        for (body, what) in [
            (
                "cat > /dev/null; echo '[libmp3lame @ 0x1] [error] boom' >&2; exit 1",
                "boom",
            ),
            ("cat > /dev/null; exit 0", "書きませんでした"),
            (
                "cat > /dev/null; head -c 200000 /dev/zero > \"$out\"",
                "大きさ",
            ),
            (
                "cat > \"$out\"; echo '[mp3 @ 0x1] [error] late' >&2",
                "late",
            ),
        ] {
            let t = fake(body);
            let set = set_with(&t.codecs());
            match set.encode_bytes(&v, "mp3", &json!({}), &NoMonitor) {
                Err(EngineError::Encode { codec, message }) => {
                    assert_eq!(codec, ID);
                    assert!(message.contains(what), "{message}");
                }
                other => panic!("{body}: {other:?}"),
            }
            let left: Vec<_> = std::fs::read_dir(&t.work).unwrap().collect();
            assert!(left.is_empty(), "{left:?}");
        }
        // 中止：入力を読まずに眠る相手に、進捗のあとで中止を要求する
        let t = fake("sleep 30");
        let codecs = t.codecs();
        let enc = codecs.encoders().pop().unwrap();
        struct CancelSoon(AtomicBool);
        impl Monitor for CancelSoon {
            fn canceled(&self) -> bool {
                self.0.load(Ordering::SeqCst)
            }
            fn progress(&self, _: u64, _: u64) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let big = audio_value(44_100, vec![vec![0.1; 44_100 * 60]; 2]);
        let started = Instant::now();
        let mut out = Vec::new();
        let r = enc.encode(
            &big,
            "mp3",
            &json!({}),
            &mut out,
            &CancelSoon(AtomicBool::new(false)),
        );
        assert!(matches!(r, Err(EngineError::Canceled)), "{r:?}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert!(out.is_empty());
    }

    /// M13 段 3 の検証後の修正 #3：ffmpeg が標準入力を読み切る前に失敗したら（待ち行列とパイプを超える長さ）、パイプのエラー
    /// （Broken pipe）ではなく ffmpeg の失敗（Encode。標準エラーの理由つき）を返す。作業フォルダは空。
    #[test]
    fn failing_before_reading_the_whole_input_is_an_encode_error() {
        let t = fake("echo '[mp3 @ 0x1] [error] Option not found' >&2; exit 8");
        let set = set_with(&t.codecs());
        for seconds in [1usize, 20] {
            let v = audio_value(48_000, vec![vec![0.1; 48_000 * seconds]; 2]);
            match set.encode_bytes(&v, "mp3", &json!({}), &NoMonitor) {
                Err(EngineError::Encode { codec, message }) => {
                    assert_eq!(codec, ID);
                    assert!(
                        message.contains("Option not found") && message.contains("8"),
                        "{seconds} 秒：{message}"
                    );
                }
                other => panic!("{seconds} 秒：{other:?}"),
            }
            let left: Vec<_> = std::fs::read_dir(&t.work).unwrap().collect();
            assert!(left.is_empty(), "{left:?}");
        }
    }

    #[test]
    fn helpers() {
        assert_eq!(bitrates(44_100).len(), 14);
        assert_eq!(bitrates(24_000).last(), Some(&160));
        assert_eq!(bitrates(11_025).last(), Some(&64));
        assert!(bitrates(96_000).is_empty());
        assert_eq!(sanitize(f32::NAN), 0.0);
        assert_eq!(sanitize(-0.0).to_bits(), (-0.0f32).to_bits());
        assert_eq!(sanitize(f32::MIN), -1.0);
        assert_eq!(sanitize(0.75), 0.75);
        // 1 秒・320 kbps は 40,000 バイト。その 1.1 倍と 64 KiB
        assert_eq!(max_output_bytes(44_100, 44_100), 44_000 + 65_536);
        assert_eq!(max_output_bytes(0, 44_100), 65_536);
        assert_eq!(max_output_bytes(1, 0), 0);
        assert!(max_output_bytes(u64::MAX, 8_000) == u64::MAX);
        // MPEG-2 / MPEG-2.5 Layer III の最大フレーム長（160 kbps @ 8 kHz + pad = 1,441 B）が収まる
        const MAX_MPEG2_FRAME: usize = 72_000 * 160 / 8_000 + 1;
        const { assert!(MAX_MPEG2_FRAME == 1_441 && MAX_MPEG2_FRAME <= FIRST_FRAME_PEEK) };
        const { assert!(FIRST_FRAME_PEEK < COPY_CHUNK) };
    }

    #[allow(clippy::too_many_arguments)]
    fn synth_mpeg2_xing(
        ver_id: u32,
        bitrate_idx: u32,
        sr_idx: u32,
        pad_bit: u32,
        mono: bool,
        magic: &[u8; 4],
        flags: u32,
        tag_frames: u32,
        encoder: &[u8; 9],
        delay: u16,
        padding: u16,
        trailing: &[u8],
    ) -> (Vec<u8>, usize, usize) {
        let rate = match ver_id {
            0b10 => [22_050, 24_000, 16_000][sr_idx as usize],
            0b00 => [11_025, 12_000, 8_000][sr_idx as usize],
            _ => 44_100,
        };
        let kbps = if ver_id == 0b11 {
            MPEG1[(bitrate_idx - 1) as usize] as usize
        } else {
            MPEG2[(bitrate_idx - 1) as usize] as usize
        };
        let factor = if ver_id == 0b11 { 144_000 } else { 72_000 };
        let frame_size = (factor * kbps) / (rate as usize) + pad_bit as usize;
        let xing_off = if ver_id == 0b11 {
            4 + if mono { 17 } else { 32 }
        } else {
            4 + if mono { 9 } else { 17 }
        };
        let mode: u32 = if mono { 0b11 } else { 0b01 };
        let hdr: u32 = (0x7FF << 21)
            | (ver_id << 19)
            | (0b01 << 17)
            | (1 << 16)
            | (bitrate_idx << 12)
            | (sr_idx << 10)
            | (pad_bit << 9)
            | (mode << 6);
        let mut buf = vec![0u8; frame_size + trailing.len()];
        buf[..4].copy_from_slice(&hdr.to_be_bytes());
        buf[xing_off..xing_off + 4].copy_from_slice(magic);
        buf[xing_off + 4..xing_off + 8].copy_from_slice(&flags.to_be_bytes());
        buf[xing_off + 8..xing_off + 12].copy_from_slice(&tag_frames.to_be_bytes());
        buf[xing_off + 120..xing_off + 129].copy_from_slice(encoder);
        let d_off = xing_off + 141;
        buf[d_off] = (delay >> 4) as u8;
        buf[d_off + 1] = (((delay & 0x0F) as u8) << 4) | ((padding >> 8) as u8);
        buf[d_off + 2] = (padding & 0xFF) as u8;
        // 意図的に非ゼロの旧 tag_crc を入れておき、再計算が旧値を巻き込まないことも確認する
        let crc_off = xing_off + XING_SIZE - 2;
        buf[crc_off..crc_off + 2].copy_from_slice(&0xDEADu16.to_be_bytes());
        buf[frame_size..].copy_from_slice(trailing);
        (buf, frame_size, xing_off)
    }

    fn read_delay_padding(buf: &[u8], xing_off: usize) -> (u16, u16) {
        let d_off = xing_off + 141;
        let delay = (u16::from(buf[d_off]) << 4) | u16::from(buf[d_off + 1] >> 4);
        let padding = (u16::from(buf[d_off + 1] & 0x0F) << 8) | u16::from(buf[d_off + 2]);
        (delay, padding)
    }

    /// FFmpeg 9.1 の MPEG-2 / MPEG-2.5 の Xing/Info 修復：CBR の大きいフレームだけでなく、`frame_size < 190` の
    /// VBR 小フレーム（182B・180B）でも第 2 フレームや旧 `tag_crc` を一切巻き込まずに `delay` と `tag_crc` を修正し、
    /// 2 回目はべき等に無変更。
    #[test]
    fn fixes_ffmpeg91_mpeg2_xing_delay_and_preserves_second_frame() {
        let frame2: Vec<u8> = (0..256u16).map(|i| ((i * 37 + 13) & 0xFF) as u8).collect();
        let cases = [
            // (ver_id, bitrate_idx, sr_idx, pad, rate, ch, magic, want_fsize)
            (0b10, 14, 0, 0, 22_050, 1u16, *b"Info", 522usize), // 22050 1ch 160k CBR
            (0b10, 14, 0, 0, 22_050, 2, *b"Info", 522),         // 22050 2ch 160k CBR
            (0b10, 7, 0, 0, 22_050, 1, *b"Xing", 182),          // 22050 1ch 56k VBR (<190B)
            (0b10, 7, 0, 0, 22_050, 2, *b"Xing", 182),          // 22050 2ch 56k VBR (<190B)
            (0b10, 5, 2, 0, 16_000, 1, *b"Xing", 180),          // 16000 1ch 40k VBR (<190B)
            (0b10, 5, 2, 0, 16_000, 2, *b"Xing", 180),          // 16000 2ch 40k VBR (<190B)
            (0b00, 8, 2, 0, 8_000, 1, *b"Info", 576),           // 8000 1ch 64k MPEG-2.5
            (0b00, 8, 0, 1, 11_025, 2, *b"Info", 418),          // 11025 2ch 64k + pad MPEG-2.5
        ];
        for (ver, br, sr, pad, rate, ch, magic, want_fsize) in cases {
            // 20 * 576 - 47 - 944 = 10_529 = 10_000 + 529
            let (mut buf, fsize, xing_off) = synth_mpeg2_xing(
                ver,
                br,
                sr,
                pad,
                ch == 1,
                &magic,
                XING_ALL_FLAGS,
                20,
                b"Lavf lame",
                47,
                944,
                &frame2,
            );
            assert_eq!(fsize, want_fsize, "{rate} {ch}");
            assert!(
                fix_ffmpeg91_xing_delay(&mut buf, rate, ch, 10_000),
                "{rate} {ch}"
            );
            assert_eq!(read_delay_padding(&buf, xing_off), (576, 944));
            let crc_off = xing_off + XING_SIZE - 2;
            let got_crc = u16::from_be_bytes([buf[crc_off], buf[crc_off + 1]]);
            assert_eq!(got_crc, crc16_ansi_le(&buf[..crc_off]), "{rate} {ch}");
            // 第 2 フレーム以降が 1 バイトも変わっていない
            assert_eq!(&buf[fsize..], frame2.as_slice(), "{rate} {ch}");
            // 2 回目は no-op（べき等）
            let snapshot = buf.clone();
            assert!(!fix_ffmpeg91_xing_delay(&mut buf, rate, ch, 10_000));
            assert_eq!(buf, snapshot);
        }
    }

    /// 正常な ffmpeg の出力・MPEG-1・不正なヘッダ・非 Lavf・flags 不一致・padding < 529・切り詰め・あふれでは
    /// 1 バイトも書き換えず安全に `false` を返す。
    #[test]
    fn ffmpeg91_xing_fix_leaves_valid_and_unmatched_inputs_untouched() {
        let base = |delay, padding, flags, enc: &[u8; 9], tag_frames| {
            synth_mpeg2_xing(
                0b10, 7, 0, 0, true, b"Xing", flags, tag_frames, enc, delay, padding, b"FRAME2",
            )
            .0
        };
        let mut cases: Vec<(&str, Vec<u8>, u32, u16, u64)> = vec![
            (
                "normal delay 576",
                base(576, 944, XING_ALL_FLAGS, b"Lavf lame", 20),
                22_050,
                1,
                10_000,
            ),
            (
                "mpeg1 44100",
                synth_mpeg2_xing(
                    0b11,
                    11,
                    0,
                    0,
                    true,
                    b"Info",
                    XING_ALL_FLAGS,
                    10,
                    b"Lavf lame",
                    47,
                    944,
                    b"F2",
                )
                .0,
                44_100,
                1,
                10_000,
            ),
            (
                "flags 0x01",
                base(47, 944, 0x01, b"Lavf lame", 20),
                22_050,
                1,
                10_000,
            ),
            (
                "flags 0x07",
                base(47, 944, 0x07, b"Lavf lame", 20),
                22_050,
                1,
                10_000,
            ),
            (
                "flags 0x1f",
                base(47, 944, 0x1F, b"Lavf lame", 20),
                22_050,
                1,
                10_000,
            ),
            (
                "non-Lavf LAME",
                base(47, 944, XING_ALL_FLAGS, b"LAME3.100", 20),
                22_050,
                1,
                10_000,
            ),
            (
                "non-Lavf Lavc",
                base(47, 944, XING_ALL_FLAGS, b"Lavc63.24", 20),
                22_050,
                1,
                10_000,
            ),
            (
                "padding 528 < 529",
                base(47, 528, XING_ALL_FLAGS, b"Lavf lame", 20),
                22_050,
                1,
                20 * 576 - 47 - 528 - 529,
            ),
            (
                "padding 0",
                base(47, 0, XING_ALL_FLAGS, b"Lavf lame", 20),
                22_050,
                1,
                20 * 576 - 47 - 529,
            ),
            (
                "length mismatch",
                base(47, 944, XING_ALL_FLAGS, b"Lavf lame", 20),
                22_050,
                1,
                10_001,
            ),
            (
                "rate mismatch",
                base(47, 944, XING_ALL_FLAGS, b"Lavf lame", 20),
                24_000,
                1,
                10_000,
            ),
            (
                "channel mismatch",
                base(47, 944, XING_ALL_FLAGS, b"Lavf lame", 20),
                22_050,
                2,
                10_000,
            ),
            ("empty", Vec::new(), 22_050, 1, 10_000),
            ("too short 3B", vec![0xFF, 0xF3, 0x70], 22_050, 1, 10_000),
            (
                "truncated frame_size - 1",
                base(47, 944, XING_ALL_FLAGS, b"Lavf lame", 20)[..181].to_vec(),
                22_050,
                1,
                10_000,
            ),
            (
                "overflow expected_frames",
                base(47, 944, XING_ALL_FLAGS, b"Lavf lame", u32::MAX),
                22_050,
                1,
                u64::MAX,
            ),
            (
                "fake cksum output",
                b"123456789 4096\n".to_vec(),
                22_050,
                1,
                10_000,
            ),
        ];
        // ヘッダの異常（CRC あり・Layer II・free format・bad bitrate）
        for (name, mask_clear, mask_set) in [
            ("with CRC", 1u32 << 16, 0u32),
            ("layer II", 0b11 << 17, 0b10 << 17),
            ("free format bitrate 0", 0xF << 12, 0),
            ("bad bitrate 15", 0xF << 12, 0xF << 12),
            ("reserved sr_idx 3", 0b11 << 10, 0b11 << 10),
        ] {
            let mut b = base(47, 944, XING_ALL_FLAGS, b"Lavf lame", 20);
            let h = (u32::from_be_bytes([b[0], b[1], b[2], b[3]]) & !mask_clear) | mask_set;
            b[..4].copy_from_slice(&h.to_be_bytes());
            cases.push((name, b, 22_050, 1, 10_000));
        }
        for (name, mut buf, rate, ch, expected) in cases {
            let before = buf.clone();
            assert!(
                !fix_ffmpeg91_xing_delay(&mut buf, rate, ch, expected),
                "{name}"
            );
            assert_eq!(buf, before, "{name}");
        }
    }

    /// `copy_mp3_output` は 1 バイトずつ・7 バイトずつ・`Interrupted` を挟む short-read でも先頭フレームを
    /// 確実に集めて Xing 修復し、第 2 フレーム以降を保ったままコピーする。長さの食い違い・中止も検出する。
    #[test]
    fn copy_mp3_output_handles_short_reads_and_fixes_xing() {
        struct ShortReader<'a> {
            data: &'a [u8],
            pos: usize,
            step: usize,
            calls: usize,
        }
        impl Read for ShortReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.calls += 1;
                if self.calls.is_multiple_of(5) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "interrupted",
                    ));
                }
                let rem = self.data.len() - self.pos;
                if rem == 0 {
                    return Ok(0);
                }
                let n = rem.min(self.step).min(buf.len());
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }

        let big_tail: Vec<u8> = (0..3_000u32).map(|i| ((i * 19 + 7) & 0xFF) as u8).collect();
        for (br, step, tail) in [
            (7u32, 1usize, &big_tail[..64]), // fsize=182, 1B ずつ
            (7, 7, &big_tail[..]),           // fsize=182, 7B ずつ + >2048B
            (14, 13, &big_tail[..]),         // fsize=522, 13B ずつ + >2048B
        ] {
            let (raw, fsize, xing_off) = synth_mpeg2_xing(
                0b10,
                br,
                0,
                0,
                true,
                b"Xing",
                XING_ALL_FLAGS,
                20,
                b"Lavf lame",
                47,
                944,
                tail,
            );
            let mut want = raw.clone();
            assert!(fix_ffmpeg91_xing_delay(&mut want, 22_050, 1, 10_000));
            let mut r = ShortReader {
                data: &raw,
                pos: 0,
                step,
                calls: 0,
            };
            let mut out = Vec::new();
            let copied = copy_mp3_output(
                &mut r,
                &mut out,
                raw.len() as u64,
                22_050,
                1,
                10_000,
                &NoMonitor,
            )
            .unwrap();
            assert_eq!(copied, raw.len() as u64);
            assert_eq!(out, want);
            assert_eq!(read_delay_padding(&out, xing_off), (576, 944));
            assert_eq!(&out[fsize..], tail);
        }
        // 長さが想定より短い・長いとエラー
        let data = vec![0u8; 50];
        let mut out = Vec::new();
        assert!(matches!(
            copy_mp3_output(
                &mut Cursor::new(&data),
                &mut out,
                60,
                22_050,
                1,
                10_000,
                &NoMonitor
            ),
            Err(EngineError::Encode { .. })
        ));
        let mut out = Vec::new();
        assert!(matches!(
            copy_mp3_output(
                &mut Cursor::new(&data),
                &mut out,
                40,
                22_050,
                1,
                10_000,
                &NoMonitor
            ),
            Err(EngineError::Encode { .. })
        ));
        // 中止
        struct Canceled;
        impl Monitor for Canceled {
            fn canceled(&self) -> bool {
                true
            }
        }
        let mut out = Vec::new();
        assert!(matches!(
            copy_mp3_output(
                &mut Cursor::new(&data),
                &mut out,
                50,
                22_050,
                1,
                10_000,
                &Canceled
            ),
            Err(EngineError::Canceled)
        ));
    }

    /// ダミーの ffmpeg が FFmpeg 9.1 相当の `delay = 47` の小フレーム（182B）付き MP3 を一時ファイルへ書いたとき、
    /// `Mp3FfmpegEncoder::encode` の通し経路で `delay = 576` と `tag_crc` が修復され、第 2 フレーム以降が保たれる。
    #[test]
    fn fake_ffmpeg91_encode_path_repairs_xing_delay() {
        let frame2: Vec<u8> = (0..128u8)
            .map(|i| i.wrapping_mul(17).wrapping_add(5))
            .collect();
        let (broken, fsize, xing_off) = synth_mpeg2_xing(
            0b10,
            7,
            0,
            0,
            true,
            b"Xing",
            XING_ALL_FLAGS,
            20,
            b"Lavf lame",
            47,
            944,
            &frame2,
        );
        assert_eq!(fsize, 182);
        let t = fake("cat > /dev/null; cp \"$(dirname \"$0\")/buggy.mp3\" \"$out\"");
        std::fs::write(t.path("buggy.mp3"), &broken).unwrap();
        let set = set_with(&t.codecs());
        let v = audio_value(22_050, vec![vec![0.0; 10_000]]);
        let (got, _) = set
            .encode_bytes(&v, "mp3", &json!({ "mode": "vbr" }), &NoMonitor)
            .unwrap();
        assert_eq!(got.len(), broken.len());
        assert_eq!(read_delay_padding(&got, xing_off), (576, 944));
        let crc_off = xing_off + XING_SIZE - 2;
        let got_crc = u16::from_be_bytes([got[crc_off], got[crc_off + 1]]);
        assert_eq!(got_crc, crc16_ansi_le(&got[..crc_off]));
        assert_eq!(&got[fsize..], frame2.as_slice());
    }

    // ---- 実物の ffmpeg（あるときだけ） ----

    fn real() -> Option<(FfmpegCodecs, tempfile::TempDir)> {
        let (ffmpeg, ffprobe) = real_tools()?;
        let dir = tempfile::tempdir().unwrap();
        let codecs = FfmpegCodecs::detect_at(&ffmpeg, &ffprobe, &dir.path().join("work")).unwrap();
        Some((codecs, dir))
    }

    fn noise(ch: usize, frames: usize, seed: u32) -> Vec<Vec<f32>> {
        let mut x = seed.wrapping_mul(2_654_435_761).max(1);
        (0..ch)
            .map(|_| {
                (0..frames)
                    .map(|i| {
                        x ^= x << 13;
                        x ^= x >> 17;
                        x ^= x << 5;
                        let n = (x % 2_000) as f32 / 4_000.0 - 0.25;
                        n + 0.4 * (i as f32 * 0.031).sin()
                    })
                    .collect()
            })
            .collect()
    }

    fn read_back(bytes: &[u8]) -> (u32, usize, usize, Vec<Arc<Vec<f32>>>) {
        let (v, stamp) = CodecSet::pinned()
            .decode(
                &mut Cursor::new(bytes.to_vec()),
                "mp3",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(stamp.codec, "mp3-nanomp3-dec/1");
        match v {
            Value::Audio(a) => (a.rate(), a.channels(), a.frames(), a.to_planes().unwrap()),
            _ => panic!("音声ではありません"),
        }
    }

    /// 実物の ffmpeg：すべてのレート × 1・2 チャンネル × CBR・VBR で、kura の MP3 のデコーダ（nanomp3）で読み直すと長さが
    /// ちょうど元と同じ（LAME のタグの gapless）。同じ入力は同じバイト列。ID3 なし。
    #[test]
    fn real_ffmpeg_mp3_round_trips_with_exact_length() {
        let Some((codecs, _dir)) = real() else {
            return;
        };
        let set = set_with(&codecs);
        let rates = codecs.detected().lame_rates.clone();
        assert_eq!(rates.len(), 9, "{rates:?}");
        for &rate in &rates {
            for ch in [1usize, 2] {
                for opts in [json!({}), json!({ "mode": "vbr" })] {
                    let frames = 10_000;
                    let v = audio_value(rate, noise(ch, frames, rate + ch as u32));
                    let (bytes, stamp) = set.encode_bytes(&v, "mp3", &opts, &NoMonitor).unwrap();
                    assert_eq!(stamp.codec, ID);
                    assert_ne!(&bytes[..3], b"ID3", "ID3 を書かない");
                    let (r, c, f, _) = read_back(&bytes);
                    assert_eq!((r, c, f), (rate, ch, frames), "{rate} {ch} {opts}");
                }
            }
        }
        let v = audio_value(44_100, noise(2, 30_000, 7));
        let (a, _) = set.encode_bytes(&v, "mp3", &json!({}), &NoMonitor).unwrap();
        let (b, _) = set.encode_bytes(&v, "mp3", &json!({}), &NoMonitor).unwrap();
        assert_eq!(a, b);
    }

    /// 実物の ffmpeg（9.0.2 でも 9.1 でも）：MPEG-2 / MPEG-2.5 の CBR・VBR（180B・182B の小フレームを含む）で、
    /// FFmpeg 9.1 の不具合と同じ `delay = 47` へ壊した実 MP3 を `nanomp3` で読むと `10,529` サンプルになること、
    /// `fix_ffmpeg91_xing_delay` で直すと第 2 フレーム以降を変えずに `nanomp3` でちょうど `10,000` サンプルかつ
    /// 元のデコード波形とビット一致に戻り、`ffprobe`（`mp3dec.c`）の `tag_crc` 検証も通ることを確認する。
    #[test]
    fn real_ffmpeg_mp3_simulates_ffmpeg91_bug_and_round_trips_exact_length() {
        let Some((codecs, dir)) = real() else {
            return;
        };
        let (_, ffprobe) = real_tools().unwrap();
        let set = set_with(&codecs);
        let frames = 10_000usize;
        for (i, (rate, ch, opts, expect_small_frame)) in [
            (22_050u32, 1usize, json!({}), false),       // fsize=522
            (22_050, 1, json!({ "mode": "vbr" }), true), // fsize=182 (<190B)
            (22_050, 2, json!({ "mode": "vbr" }), true), // fsize=182 (<190B)
            (16_000, 1, json!({ "mode": "vbr" }), true), // fsize=180 (<190B)
            (8_000, 2, json!({}), false),                // MPEG-2.5 fsize=576
        ]
        .into_iter()
        .enumerate()
        {
            let v = audio_value(rate, noise(ch, frames, rate + ch as u32));
            let (good, _) = set.encode_bytes(&v, "mp3", &opts, &NoMonitor).unwrap();
            let (r0, c0, f0, good_planes) = read_back(&good);
            assert_eq!((r0, c0, f0), (rate, ch, frames), "{rate} {ch} {opts}");

            // 実 MP3 の先頭フレーム長と Xing 位置を確認し、FFmpeg 9.1 と同じく delay = 47 に書き換える
            let hdr = u32::from_be_bytes([good[0], good[1], good[2], good[3]]);
            let kbps = MPEG2[(((hdr >> 12) & 0xF) - 1) as usize] as usize;
            let pad = ((hdr >> 9) & 1) as usize;
            let fsize = (72_000 * kbps) / (rate as usize) + pad;
            if expect_small_frame {
                assert!(fsize < 190, "{rate} {ch} {opts}: fsize={fsize}");
            }
            let xing_off = 4 + if ch == 1 { 9 } else { 17 };
            let (orig_delay, orig_padding) = read_delay_padding(&good, xing_off);
            assert_eq!(orig_delay, 576, "{rate} {ch} {opts}");
            assert!(orig_padding >= MP3_DECODER_DELAY, "{rate} {ch} {opts}");

            let mut broken = good.clone();
            let d_off = xing_off + 141;
            broken[d_off] = (FFMPEG91_BUGGY_DELAY >> 4) as u8;
            broken[d_off + 1] =
                (((FFMPEG91_BUGGY_DELAY & 0x0F) as u8) << 4) | ((orig_padding >> 8) as u8);
            broken[d_off + 2] = (orig_padding & 0xFF) as u8;
            // 壊れた状態では nanomp3 がちょうど +529 サンプル多く読む
            assert_eq!(read_back(&broken).2, frames + 529, "{rate} {ch} {opts}");

            // 修復すると第 2 フレーム以降を一切変えずにちょうど 10,000 サンプル・同一 PCM に戻る
            let mut fixed = broken.clone();
            assert!(
                fix_ffmpeg91_xing_delay(&mut fixed, rate, ch as u16, frames as u64),
                "{rate} {ch} {opts}"
            );
            assert_eq!(&fixed[fsize..], &good[fsize..], "{rate} {ch} {opts}");
            let crc_off = xing_off + XING_SIZE - 2;
            let got_crc = u16::from_be_bytes([fixed[crc_off], fixed[crc_off + 1]]);
            assert_eq!(got_crc, crc16_ansi_le(&fixed[..crc_off]));
            let (r1, c1, f1, fixed_planes) = read_back(&fixed);
            assert_eq!((r1, c1, f1), (rate, ch, frames), "{rate} {ch} {opts}");
            assert_eq!(fixed_planes, good_planes, "{rate} {ch} {opts}");

            // ffprobe（mp3dec.c）が tag_crc を検証して `encoder` タグ（"Lavf lame"）を認識する
            let p = dir.path().join(format!("fixed-{i}-{rate}-{ch}.mp3"));
            std::fs::write(&p, &fixed).unwrap();
            let out = std::process::Command::new(&ffprobe)
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "stream_tags=encoder",
                    "-of",
                    "default=noprint_wrappers=1:nokey=1",
                ])
                .arg(&p)
                .output()
                .unwrap();
            assert!(out.status.success(), "{rate} {ch} {opts}");
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                "Lavf lame",
                "{rate} {ch} {opts}"
            );
        }
    }

    /// 実物の ffmpeg：読み直した値は元に近い（gapless で位置がそろう）。NaN・∞・f32::MAX を含んでも LAME が止まらない。
    /// 中止はすぐ効く。
    #[test]
    fn real_ffmpeg_mp3_quality_bad_samples_and_cancel() {
        let Some((codecs, _dir)) = real() else {
            return;
        };
        let set = set_with(&codecs);
        let frames = 44_100;
        let sine: Vec<f32> = (0..frames)
            .map(|i| 0.5 * (std::f32::consts::TAU * 1_000.0 * i as f32 / 44_100.0).sin())
            .collect();
        let v = audio_value(44_100, vec![sine.clone()]);
        let (bytes, _) = set.encode_bytes(&v, "mp3", &json!({}), &NoMonitor).unwrap();
        let (_, _, f, planes) = read_back(&bytes);
        assert_eq!(f, frames);
        let (mut sig, mut err) = (0f64, 0f64);
        for (a, b) in sine.iter().zip(planes[0].iter()) {
            sig += f64::from(*a) * f64::from(*a);
            err += f64::from(a - b) * f64::from(a - b);
        }
        let snr = 10.0 * (sig / err.max(1e-30)).log10();
        assert!(snr > 20.0, "SNR {snr:.1} dB");
        let mut bad = noise(2, 5_000, 3);
        bad[0][10] = f32::NAN;
        bad[0][20] = f32::INFINITY;
        bad[1][30] = f32::NEG_INFINITY;
        bad[1][40] = f32::MAX;
        bad[0][50] = 1e30;
        let (bytes, _) = set
            .encode_bytes(&audio_value(48_000, bad), "mp3", &json!({}), &NoMonitor)
            .unwrap();
        assert_eq!(read_back(&bytes).2, 5_000);
        // 中止
        struct CancelAt(AtomicBool, std::sync::Mutex<Option<Instant>>);
        impl Monitor for CancelAt {
            fn canceled(&self) -> bool {
                self.0.load(Ordering::SeqCst)
            }
            fn progress(&self, done: u64, _: u64) {
                if done > 441_000
                    && !self.0.swap(true, Ordering::SeqCst)
                    && let Ok(mut t) = self.1.lock()
                {
                    *t = Some(Instant::now());
                }
            }
        }
        let long = audio_value(44_100, noise(2, 44_100 * 120, 5));
        let enc = codecs.encoders().pop().unwrap();
        let mon = CancelAt(AtomicBool::new(false), std::sync::Mutex::new(None));
        let mut out = Vec::new();
        let r = enc.encode(&long, "mp3", &json!({}), &mut out, &mon);
        assert!(matches!(r, Err(EngineError::Canceled)), "{r:?}");
        let at = mon.1.lock().unwrap().unwrap();
        assert!(
            at.elapsed() < Duration::from_millis(500),
            "{:?}",
            at.elapsed()
        );
    }
}
