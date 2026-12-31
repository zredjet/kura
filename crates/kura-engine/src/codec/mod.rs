//! コーデック（docs/editing.md §9）。ファイルと値のあいだの読み書き。
//!
//! - 段（`Tier`）：Kura のバイナリに入る Rust のもの（`Pinned`。バージョンを固定し、結果を保証する）→ macOS の機能（`Platform`。kura-mac が注入）
//!   → 外部の ffmpeg（`External`。kura-core が注入）の順に試し、使ったものの識別子を記録する。
//! - 外から来たファイルを読むので、確保の前に上限で判断し、第三者のデコーダの境界では panic を受け止めてエラーにする。
//! - Platform・External のコーデックの識別子は kura の呼び方と変換の規約のバージョンだけを持ち、OS・フレームワーク・ffmpeg のバージョンは
//!   `env()`（読み書きの記録の `env`）に出す。作り直しの照合は値のダイジェストで行う（E29）。
//! - 入力はファイルのパスでも渡せる（[`Decoder::shape_file`]・[`Decoder::decode_file`]。既定は開いてリーダーの API に渡す。
//!   外部のツールはパスをそのまま渡すために上書きする）。
//! - 能力の表は [`CodecSet::capabilities`]（`caps.rs`）。Platform のインターフェース（OS を知らない backend の trait と adapter）は
//!   `platform`。
//! - 音声はストリーミングで読める（M13 段 2。`stream`）：[`Decoder::decode_stream`] はサンプルを `stream::DecodeOut` に渡し、
//!   [`CodecSet::decode_stream`] が窓に揃えて呼び出し側の `stream::DecodeSink` へ流しながら値のダイジェストを取る。音声の
//!   デコーダの `decode` は同じ経路を組み立て側の形（`stream::collect`）で通す（値は同じ）。
//! - 音声はストリーミングで書ける（M13 段 3）：[`Encoder::encode_stream`] は生産者（`audio::stream::AudioProducer`。計画の出力は
//!   `Engine::output_stream`）を読んで [`WriteSeek`] に書き、[`CodecSet::encode_stream`] が生産者をダイジェストの包みで
//!   包んで値のダイジェスト（R1）を取る。ストリーミングで書くエンコーダの `encode` は値の生産者で同じ経路を通す（バイト列は 1 つの
//!   実装で決まる）。ファイルのダイジェスト（R2）は書いたものを読み直して [`FileDigest`] で取る。

pub mod aac;
pub mod aiff;
pub mod alac;
pub(crate) mod alac_read;
pub mod anchor;
pub mod aseprite;
pub(crate) mod byte_in;
pub mod caps;
pub(crate) mod common;
pub mod cube;
pub mod exif;
pub mod flac;
pub(crate) mod flac_read;
pub mod font;
pub mod fonts;
pub mod formats;
#[cfg(test)]
pub(crate) mod frozen;
pub mod gif;
#[cfg(test)]
pub(crate) mod gif_old;
pub(crate) mod gif_read;
pub(crate) mod gif_write;
pub(crate) mod held;
pub mod jpeg;
pub(crate) mod lzw;
pub(crate) mod md5;
pub mod mp3;
pub(crate) mod mp4_read;
pub(crate) mod ogg;
pub(crate) mod ogg_read;
pub mod pcm;
pub mod platform;
pub mod png;
#[cfg(test)]
pub(crate) mod png_old;
pub(crate) mod png_read;
pub(crate) mod png_write;
pub mod psd;
pub mod psd_write;
pub mod recorded;
pub mod stream;
pub mod svg;
pub(crate) mod svg_text;
pub mod vorbis;
pub mod wav;
pub mod webp;
pub mod zlib;

use std::collections::BTreeMap;
use std::io::{BufReader, Read, Seek, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub use caps::{FormatCaps, ReadCap, WriteCap};
pub use fonts::{FontBytes, FontLoadReport, FontSource, GenericFamilies, SvgFonts};
pub use formats::{
    AlphaCaps, FormatDesc, ItemKind, MetaCaps, caps_of, format_by_ext, format_by_id,
};

use crate::digest::{Digest, Hasher, canonical_json};
use crate::doc::DecodeOptions;
use crate::error::EngineError;
use crate::limits::Limits;
use crate::monitor::{Monitor, NoMonitor};
use crate::op::ParamSchema;
use crate::shape::{Dim, Shape};
use crate::value::Value;

pub use held::Held;
pub use stream::{DecodeInfo, DecodeOut, DecodeSink, DigestMode, NullSink};

/// 読める・シークできる入力。
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// 書ける・シークできる出力（ストリーミングで書く API [`Encoder::encode_stream`] の書き先。FLAC は最後に STREAMINFO へ戻って修正する）。
pub trait WriteSeek: Write + Seek {}
impl<T: Write + Seek> WriteSeek for T {}

/// シークできない書き先を [`WriteSeek`] にする包み（値を書く `Encoder::encode` が、ストリーミングで書く実装を通るため）。シークを
/// 呼ぶとエラー（今の位置を尋ねるだけなら応答する）。シークしないエンコーダ（WAV・AIFF・Ogg Vorbis・AAC・MP3）だけが使う。
pub struct NoSeek<'a> {
    out: &'a mut dyn Write,
    pos: u64,
}

impl<'a> NoSeek<'a> {
    /// `out` を包む。
    pub fn new(out: &'a mut dyn Write) -> Self {
        Self { out, pos: 0 }
    }
}

impl Write for NoSeek<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.out.write(buf)?;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

impl Seek for NoSeek<'_> {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        match pos {
            std::io::SeekFrom::Current(0) => Ok(self.pos),
            std::io::SeekFrom::Start(p) if p == self.pos => Ok(self.pos),
            _ => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "この書き先はシークできません",
            )),
        }
    }
}

/// `kura-file-v1`（書いたファイルの内容のダイジェスト。R2）を流して取る：blake3("kura-file-v1" のドメイン ‖ 長さ（u64 LE）‖
/// 内容)。長さを先に決めて、内容を何回に分けて足しても同じ（[`EncodedStamp::file_digest`]）。
pub struct FileDigest {
    h: Hasher,
    len: u64,
    seen: u64,
}

impl FileDigest {
    /// 長さ `len` バイトのファイルのダイジェストを取り始める。
    pub fn new(len: u64) -> Self {
        let mut h = Hasher::new("kura-file-v1");
        h.u64(len);
        Self { h, len, seen: 0 }
    }

    /// 内容を続けて足す。
    pub fn update(&mut self, bytes: &[u8]) {
        self.h.raw(bytes);
        self.seen = self.seen.saturating_add(bytes.len() as u64);
    }

    /// 足し終えたダイジェスト（足した長さが `new` の長さと違えば `Internal`）。
    pub fn finish(&self) -> Result<Digest, EngineError> {
        if self.seen != self.len {
            return Err(EngineError::Internal(format!(
                "ファイルのダイジェストの長さが違います（{} / {}）",
                self.seen, self.len
            )));
        }
        Ok(self.h.finish())
    }
}

/// 文字の境目で `max` バイト以下に切り詰める（AIFF・FLAC の書き出しで、タグを読み取りの上限 4,096 バイトにそろえ、
/// 書いて読み直したものが同じになるようにする）。
pub(crate) fn clip_text(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// RIFF・IFF のチャンクの数の上限（WAV・AIFF。ふつうのファイルは数十まで。小さなチャンクを並べた走査で止まらないように）。
pub(crate) const MAX_CHUNKS: usize = 1 << 16;

/// `pos` へ移る。今の位置と同じなら何もせず、違えば `seek_relative`（`BufReader` はバッファの中ならバッファを捨てない）。
pub(crate) fn seek_to(src: &mut dyn ReadSeek, pos: u64) -> std::io::Result<()> {
    let cur = src.stream_position()?;
    if cur == pos {
        return Ok(());
    }
    match i64::try_from(i128::from(pos) - i128::from(cur)) {
        Ok(d) => src.seek_relative(d),
        Err(_) => src.seek(std::io::SeekFrom::Start(pos)).map(|_| ()),
    }
}

/// コーデックの段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tier {
    /// Kura のバイナリに入る Rust のもの。バージョンを固定し、結果を保証する（R1・R2）。
    Pinned,
    /// macOS の機能。OS のバージョンで結果が変わりうる。
    Platform,
    /// 外部のツール（ffmpeg）。ツールのバージョンで結果が変わりうる。
    External,
}

/// 読み書きした環境（Platform・External だけ。§8.1 の「環境依存」）。バージョンの記録に残し、「なぜ変わったか」の表示と調べ物に使う。
/// 実装の選び分けには使わない（識別子は kura の呼び方の規約のバージョンだけで、OS・ツールのバージョンを入れない。入れると OS を上げた
/// だけで記録の識別子のデコーダが見つからなくなる）。順序は `BTreeMap` で決まる（正規の JSON で同じ並び）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CodecEnv {
    /// 何を通ったか（`"macOS"`・`"ffmpeg"`）。
    pub tool: String,
    /// そのバージョン（`"26.7 (25G229)"`・`"9.0.2"`）。
    pub version: String,
    /// 部品のバージョンなどの細目（例 `imageio = "2784.6.4"`、`libavcodec = "63.1.102"`、`codec = "libopus"`、`lame = "4.0"`、
    /// `arch = "aarch64"`、`fingerprint = "…"`）。空なら書かない。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub components: BTreeMap<String, String>,
}

impl CodecEnv {
    /// ツールとバージョンだけの記録。
    pub fn new(tool: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            tool: tool.into(),
            version: version.into(),
            components: BTreeMap::new(),
        }
    }

    /// 細目を 1 つ足す（同じ名前は置き換える）。
    pub fn with(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.components.insert(key.into(), value.into());
        self
    }
}

/// 段の順に形を読むときの 1 つの段（[`CodecSet::shape_path_staged`]。M13 段 2 の検証後の修正）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickedStage {
    /// デコーダの識別子。
    pub id: &'static str,
    /// ヘッダで数えた、リーダーが音声でない部分で持つ量（[`Decoder::held_bytes`]）。
    pub held: Held,
    /// この段で形を読む間の作業領域（[`Decoder::shape_work_bytes`] ＋ `held.open`）。
    pub shape_bytes: u64,
}

/// 読み取りの記録（バージョンの記録に残す。保存のために読み戻せる）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecodeStamp {
    /// 使ったデコーダ（例 `png-rs-dec/1`）。作り直しでは `CodecSet::decode_with` でこのデコーダを選ぶ。
    pub codec: String,
    pub tier: Tier,
    /// 同じ識別子のデコーダなら、どの環境でも同じ値を読むか（偽なら、初めて保存するとき（保存のジョブが描くのと同じ読み取りから作る。docs/editing.md §9.4）
    /// にアンカーを作る）。
    pub reproducible: bool,
    /// 読み取った値のダイジェスト（作り直しで照合する。E29）。
    pub value_digest: Digest,
    /// 読んだ環境（Platform・External のデコーダの `env()`）。固定の段は `None` で、JSON に書かない（段 9 より前の記録と同じ形）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<CodecEnv>,
}

/// 音声をソースとして開いた結果（`CodecSet::open_audio_source`）。
#[derive(Debug, Clone)]
pub struct OpenedSource {
    /// 遅延の値（チャンクはソースの参照）。
    pub value: Value,
    /// 値を読むデコーダの識別子（WAV・AIFF はそのデコーダ、アンカーは `anchor-kura-dec/1`）。遅延の入力の派生の指紋に使う。
    pub decoder: &'static str,
    /// 記録した元の読み取り（アンカーのヘッダの記録。値のダイジェストはこの `value_digest` と同じはず。ほかは None）。
    pub recorded: Option<DecodeStamp>,
}

/// 書き出しの記録（バージョンの記録に残す。保存のために読み戻せる。未知の項目は拒否する）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EncodedStamp {
    /// 使ったエンコーダ（例 `png-kura-enc/1`）。同じライターで書き直すときは `CodecSet::encode_bytes_with` に渡す。
    pub codec: String,
    pub tier: Tier,
    /// 書いた形式の ID。
    pub format: String,
    /// 確認して正規の形にした書き出しの設定。
    pub options: serde_json::Value,
    pub bytes: u64,
    /// 書いたファイルの内容のダイジェスト（R2 の確認に使う）。
    pub file_digest: Digest,
    /// 同じ値・同じ設定なら、どの環境でも同じバイト列を書くか（R2。`Encoder::reproducible`）。偽なら、作り直したファイルの
    /// バイト列が記録と違っても失敗にせず通知するだけにする（値は R1 で照合する）。真なら JSON に書かず、書かれていなければ
    /// 真として読む（段 9 より前の形）。
    #[serde(default = "always_true", skip_serializing_if = "is_true")]
    pub reproducible: bool,
    /// 書いた環境（Platform・External のエンコーダの `env()`）。固定の段は `None` で、JSON に書かない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<CodecEnv>,
}

fn is_true(b: &bool) -> bool {
    *b
}

fn always_true() -> bool {
    true
}

/// デコーダ。
pub trait Decoder: Send + Sync {
    /// 識別子（例 `png-rs-dec/1`。規約のバージョンを含む）。読む値が変わる変更はバージョンを上げ、旧バージョンを `add_legacy_decoder` で残す（§9.1）。
    /// Platform・External は kura の呼び方と変換の規約のバージョンだけを持ち（OS・ツールのバージョンは [`Decoder::env`]）、旧バージョンを残さない
    /// （再現を保証しないので、作り直しはアンカーから読む）。
    fn id(&self) -> &'static str;
    fn tier(&self) -> Tier;
    /// 同じ識別子なら、どの環境でも同じ値を読むか。既定は固定の段なら真（OS の機能・外部のツールは偽）。
    /// 固定の段でも、中で OS の libm を使うもの（SVG）は偽にする。固定の段でないものは真にできない（`add_decoder` が拒否する）。
    fn reproducible(&self) -> bool {
        self.tier() == Tier::Pinned
    }
    /// 読む環境（OS・フレームワーク・ツールのバージョン。読み取りの記録の `env` に入る）。既定は `None`（固定の段）。
    /// 呼ぶたびにプロセスを起動したり OS に問い合わせたりしない（組み立てたときに調べた値を返す）。
    fn env(&self) -> Option<CodecEnv> {
        None
    }
    /// 後のバージョンで外す旧バージョンのリーダーか（既定は偽）。真なら、kura-core の移し替えのジョブ（`edit::retire`）が、この識別子で読んだバージョンの
    /// 入力のうちアンカーのないものに、このリーダーで 1 度だけアンカーを作る（M16 段 5。docs/editing.md §9.4）。旧バージョン
    /// （`add_legacy_decoder`）にだけ付ける。
    fn retiring(&self) -> bool {
        false
    }
    /// この形式を読めるか。
    fn can_decode(&self, format: &str) -> bool;
    /// この形式で `DecodeOptions::layer` による個別レイヤー読み出しに対応しているか（既定は偽。M22 段 3）。
    fn supports_layer_decode(&self, _format: &str) -> bool {
        false
    }
    /// 形 `shape`（[`Decoder::shape`] の結果）の値を読む間に、読んだ値のほかに使う作業領域の見積もり（バイト。§12 の
    /// メモリの予算。読む前に予算を確保するのに使う）。既定は値の 1 倍（展開した行・平面を値にコピーする実装が多いので、分からない
    /// ものはコピーを 1 つ持つとみなす）。それより多く持つデコーダ（JPEG のプログレッシブ・ImageIO）が上書きする。
    fn work_bytes(&self, _format: &str, shape: &Shape) -> u64 {
        crate::budget::value_bytes(shape)
    }
    /// 長さ `len` バイトのファイルから読むときの作業領域の見積もり（[`Decoder::work_bytes`] と同じ意味。呼び出し側がファイルの
    /// 長さを知っているとき）。ファイル全体をメモリに読むデコーダ（aseprite）は長さを足す。既定は長さを見ない
    /// [`Decoder::work_bytes`]。
    fn file_work_bytes(&self, format: &str, shape: &Shape, _len: u64) -> u64 {
        self.work_bytes(format, shape)
    }
    /// ヘッダだけ読んで形を返す（描く前の上限の判断に使う）。扱えない変種は、ここか `decode` で `Unsupported` を返す
    /// （次の段のデコーダへ回る）。
    fn shape(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
    ) -> Result<Shape, EngineError>;
    /// 値を読む。
    fn decode(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Value, EngineError>;
    /// ファイルの形（パスで読む API）。既定はファイルを開いて [`Decoder::shape`] に渡す。外部のツールなど、パスをそのまま
    /// 渡したいデコーダが上書きする（`CodecSet::shape_path` はこちらを呼ぶ）。
    fn shape_file(
        &self,
        path: &Path,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
    ) -> Result<Shape, EngineError> {
        let mut src = BufReader::new(std::fs::File::open(path)?);
        self.shape(&mut src, format, opts, limits)
    }
    /// 中止を見ながら形を返す（`CodecSet` が値を読む前に呼ぶ。中止は `Canceled`）。既定は [`Decoder::shape`]（ヘッダだけ
    /// 読むもの）。形を決めるのに内容を読むデコーダ（外部のツールで 1 回デコードして数える ffmpeg の段など）が上書きする。
    fn shape_monitored(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        _mon: &dyn Monitor,
    ) -> Result<Shape, EngineError> {
        self.shape(src, format, opts, limits)
    }
    /// ストリーミングで読むリーダー（`ReadSeek + Send`）からファイル全体を読み込まずに形を返す（既定は [`Decoder::shape_monitored`]）。
    /// `shape` が全体を読み込むデコーダ（FLAC・Ogg Vorbis・ALAC・AAC）が `Media::Reader` で上書きする。
    fn shape_stream_monitored(
        &self,
        src: &mut (dyn ReadSeek + Send),
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Shape, EngineError> {
        self.shape_monitored(src, format, opts, limits, mon)
    }
    /// [`Decoder::shape_monitored`] のパスで読む API。既定は [`Decoder::shape_file`]。
    fn shape_file_monitored(
        &self,
        path: &Path,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        _mon: &dyn Monitor,
    ) -> Result<Shape, EngineError> {
        self.shape_file(path, format, opts, limits)
    }
    /// ファイルの値（パスで読む API）。既定はファイルを開いて [`Decoder::decode`] に渡す（`CodecSet::decode_path`・
    /// `decode_with_path` はこちらを呼ぶ）。上書きするときも、リーダーの API と同じ値を読むこと。
    fn decode_file(
        &self,
        path: &Path,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Value, EngineError> {
        let mut src = BufReader::new(std::fs::File::open(path)?);
        self.decode(&mut src, format, opts, limits, mon)
    }
    /// 同一のリーダーから複数の [`DecodeOptions`] に対応する形を 1 パスで読む（M22 段 3。docs/editing.md §22.4）。
    /// 既定実装は各 `DecodeOptions` ごとに先頭へシークして [`Decoder::shape_monitored`] を順に呼ぶフォールバック。
    /// 返す列は `opts` と同じ長さ・順序で、個別に [`Decoder::shape`] を呼んだ結果と一致すること。
    fn shapes_batch(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Vec<Shape>, EngineError> {
        let mut out = Vec::with_capacity(opts.len());
        for o in opts {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            src.rewind()?;
            out.push(self.shape_monitored(src, format, o, limits, mon)?);
        }
        Ok(out)
    }
    /// [`Decoder::shapes_batch`] のファイルパス版。既定実装は各 `DecodeOptions` ごとに
    /// [`Decoder::shape_file_monitored`] を呼ぶ（1 パス読みに対応するデコーダはファイルを 1 回だけ開いて上書きする）。
    fn shapes_file_batch(
        &self,
        path: &Path,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Vec<Shape>, EngineError> {
        let mut out = Vec::with_capacity(opts.len());
        for o in opts {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            out.push(self.shape_file_monitored(path, format, o, limits, mon)?);
        }
        Ok(out)
    }
    /// 同一のリーダーから複数の [`DecodeOptions`] に対応する値を 1 パスで読む（M22 段 3。docs/editing.md §22.4）。
    /// 既定実装は各 `DecodeOptions` ごとに先頭へシークして [`Decoder::decode`] を順に呼ぶフォールバック。
    /// 返す各値は個別に [`Decoder::decode`] を呼んだ結果と 1 ビット完全一致すること（E74・E29 契約）。
    fn decode_batch(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Vec<Value>, EngineError> {
        let mut out = Vec::with_capacity(opts.len());
        for o in opts {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            src.rewind()?;
            out.push(self.decode(src, format, o, limits, mon)?);
        }
        Ok(out)
    }
    /// [`Decoder::decode_batch`] のファイルパス版。既定実装は各 `DecodeOptions` ごとに
    /// [`Decoder::decode_file`] を呼ぶ（1 パス読みに対応するデコーダはファイルを 1 回だけ開いて上書きする）。
    fn decode_file_batch(
        &self,
        path: &Path,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Vec<Value>, EngineError> {
        let mut out = Vec::with_capacity(opts.len());
        for o in opts {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            out.push(self.decode_file(path, format, o, limits, mon)?);
        }
        Ok(out)
    }
    /// この形式を、値を丸ごと持たずにストリーミングで読むか（M13 段 2。偽なら [`Decoder::decode_stream`] の既定は全体を読んでから
    /// 流す）。
    fn streams(&self, _format: &str) -> bool {
        false
    }
    /// 形 `shape`・長さ `len` バイトのファイルをストリーミングで読む間の作業領域の見積もり（バイト。窓の作業列とダイジェストの使用量は
    /// 呼び出し側が足す）。既定は流さないデコーダの分（値 ＋ [`Decoder::file_work_bytes`]）。
    fn stream_work_bytes(&self, format: &str, shape: &Shape, len: u64) -> u64 {
        crate::budget::value_bytes(shape).saturating_add(self.file_work_bytes(format, shape, len))
    }
    /// 形を読むのに使う作業領域（バイト。ファイル全体を読んで形を決めるデコーダは長さ `len`）。既定は 0。呼び出し側は 0 でなければ
    /// 形を読む前に確保する。
    fn shape_work_bytes(&self, _format: &str, _len: u64) -> u64 {
        0
    }
    /// ファイルのヘッダだけを見て安く数える、この段のリーダーが音声でない部分（埋め込みの画像・タグ・ボックス・コーデックの表）で持つ量
    /// （M13 段 2 の検証後の修正。[`Held`]）。[`Decoder::shape_work_bytes`]・[`Decoder::stream_work_bytes`] には入らないので、
    /// 呼び出し側が足す（[`CodecSet::shape_path_staged`]・[`CodecSet::stage_stream_work_bytes`]）。既定は 0（持たないか、
    /// ファイル全体を読む段で長さに入っているもの）。I/O のエラーのほかはエラーにしない（数えられないヘッダはそこまでの量）。
    fn held_bytes(
        &self,
        _src: &mut dyn ReadSeek,
        _format: &str,
        _limits: &Limits,
    ) -> Result<Held, EngineError> {
        Ok(Held::default())
    }
    /// [`Decoder::held_bytes`] のパスで読む API。既定は 0（数えるデコーダが上書きしてファイルを開く。数えないデコーダの
    /// ためにファイルを開かない）。
    fn held_bytes_file(
        &self,
        _path: &Path,
        _format: &str,
        _limits: &Limits,
    ) -> Result<Held, EngineError> {
        Ok(Held::default())
    }
    /// ストリーミングで読む（M13 段 2）：サンプルを `out` に渡す（`out.begin` → `push_*` → `out.end`）。`shape` は `CodecSet` がこの
    /// デコーダで読んだ形。既定は [`Decoder::decode`] で値にしてから流す（流さないデコーダの互換。全体を持つ）。
    #[allow(clippy::too_many_arguments)]
    fn decode_stream(
        &self,
        src: &mut (dyn ReadSeek + Send),
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        _shape: &Shape,
        out: &mut DecodeOut<'_>,
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        let v = self.decode(src, format, opts, limits, mon)?;
        out.put_value(&v)
    }
    /// [`Decoder::decode_stream`] のパスで読む API。既定はファイルを開いて渡す。
    #[allow(clippy::too_many_arguments)]
    fn decode_stream_file(
        &self,
        path: &Path,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        shape: &Shape,
        out: &mut DecodeOut<'_>,
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        let mut src = BufReader::new(std::fs::File::open(path)?);
        self.decode_stream(&mut src, format, opts, limits, shape, out, mon)
    }
}

/// エンコーダ。
pub trait Encoder: Send + Sync {
    /// 識別子（例 `png-kura-enc/1`。規約のバージョンを含む）。書くバイト列が変わる変更はバージョンを上げる（R2。旧バージョンは残さなくてよい。
    /// 外した旧バージョンは [`RETIRED_ENCODERS`] に足す）。
    fn id(&self) -> &'static str;
    fn tier(&self) -> Tier;
    /// 同じ値・同じ設定なら、どの環境でも同じバイト列を書くか（R2）。既定は固定の段なら真。固定の段でないものは真に
    /// できない（`add_encoder` が拒否する）。
    fn reproducible(&self) -> bool {
        self.tier() == Tier::Pinned
    }
    /// 書く環境（書き出しの記録の `env` に入る）。既定は `None`（固定の段）。
    fn env(&self) -> Option<CodecEnv> {
        None
    }
    /// この形式・この形の値を書けるか。
    fn can_encode(&self, format: &str, shape: &Shape) -> bool;
    /// この形式を（どれかの形の値で）書けるか（能力の表に使う）。既定は、形式の表の値の種類ごとの代表の形
    /// （[`caps::probe_shapes`]）のどれかを `can_encode` が受け付けるか。代表の形で決まらないエンコーダは上書きする。
    fn writes_format(&self, format: &str) -> bool {
        caps::probe_shapes(format)
            .iter()
            .any(|s| self.can_encode(format, s))
    }
    /// 書き出しの設定の記述（UI と検証）。
    fn options(&self, format: &str) -> ParamSchema;
    /// この設定で実際に保存できるもの（失うものを先に通知する。§6）。形式の表の能力ではなく、このエンコーダの能力。
    fn caps(&self, format: &str, opts: &serde_json::Value) -> MetaCaps;
    /// 形 `shape` の値を設定 `opts` で書く間に、値のほかに使う作業領域の見積もり（バイト。§12 のメモリの予算。書き出し先
    /// `out` に渡すバイト列は含めない）。既定は値の 1 倍（行を詰めたコピーを 1 つ持つとみなす）。それより多く持つエンコーダ
    /// （PNG・JPEG・Vorbis）が上書きする。
    fn work_bytes(&self, _format: &str, shape: &Shape, _opts: &serde_json::Value) -> u64 {
        crate::budget::value_bytes(shape)
    }
    /// 書く。`out` に書き、書いたバイト数を返す。
    fn encode(
        &self,
        value: &Value,
        format: &str,
        opts: &serde_json::Value,
        out: &mut dyn std::io::Write,
        mon: &dyn Monitor,
    ) -> Result<u64, EngineError>;
    /// この形式をストリーミングで書けるか（[`Encoder::encode_stream`] を実装しているか。M13 段 3）。既定は偽。
    fn streams(&self, _format: &str) -> bool {
        false
    }
    /// ストリーミングで書くときに生産者を全体で流す回数（進捗の重み。Ogg Vorbis は後ろ向き・前向きの 2）。既定は 1。
    fn stream_passes(&self, _format: &str, _opts: &serde_json::Value) -> u32 {
        1
    }
    /// ストリーミングで書く間の作業領域（生産者の窓・書き先に渡したバイト列は含めない）。既定は値を書くときの作業領域 ＋ 値の 1 倍
    /// （流さないエンコーダの見積もりとして多めに）。
    fn stream_work_bytes(&self, format: &str, shape: &Shape, opts: &serde_json::Value) -> u64 {
        self.work_bytes(format, shape, opts)
            .saturating_add(crate::budget::value_bytes(shape))
    }
    /// ストリーミングで書く（M13 段 3）：生産者 `src` を（区間を選んで何度でも）ストリーミングで読み、`out` に書いて書いたバイト数を返す。
    /// バイト列は同じ値を `encode` で書いたものと同じ（E43）。呼び出し側（`CodecSet::encode_stream`）が生産者をダイジェストの
    /// ラッパーで包み、全体を 1 度は流したことを確認する。既定は `Unsupported`。
    fn encode_stream(
        &self,
        _src: &mut dyn crate::audio::stream::AudioProducer,
        format: &str,
        _opts: &serde_json::Value,
        _out: &mut dyn WriteSeek,
        _mon: &dyn Monitor,
    ) -> Result<u64, EngineError> {
        Err(EngineError::Unsupported(format!(
            "{} は {format} をストリーミングで書けません",
            self.id()
        )))
    }
}

/// ストリーミングで書いた結果（[`CodecSet::encode_stream`]）：書き出しの記録（ファイルのダイジェストを除く）と、流したサンプルの値の
/// ダイジェスト（R1）。ファイルのダイジェスト（R2）は呼び出し側が書いたものを読み直して取る（FLAC は最後にヘッダを修正するので、
/// 書きながらは取れない）。
#[derive(Debug, Clone, PartialEq)]
pub struct StreamEncoded {
    pub codec: String,
    pub tier: Tier,
    pub format: String,
    /// 確認して正規の形にした書き出しの設定。
    pub options: serde_json::Value,
    /// 書いたバイト数。
    pub bytes: u64,
    /// 流したサンプルの値のダイジェスト（`kura-pcm-v1`。`render` の出力の `Value::digest` と同じ）。
    pub value_digest: Digest,
    pub reproducible: bool,
    pub env: Option<CodecEnv>,
}

impl StreamEncoded {
    /// ファイルのダイジェスト `file_digest` を足した書き出しの記録。
    pub fn stamp(&self, file_digest: Digest) -> EncodedStamp {
        EncodedStamp {
            codec: self.codec.clone(),
            tier: self.tier,
            format: self.format.clone(),
            options: self.options.clone(),
            bytes: self.bytes,
            file_digest,
            reproducible: self.reproducible,
            env: self.env.clone(),
        }
    }
}

/// 読み取りか書き出しか（受け止めた panic をどちらのエラーにするか）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Decode,
    Encode,
}

/// 第三者のコードの panic を受け止めてエラーにする（自分のコードでは panic を禁じたまま。docs/editing.md §13）。
pub fn contain<T>(
    codec: &str,
    stage: Stage,
    f: impl FnOnce() -> Result<T, EngineError>,
) -> Result<T, EngineError> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(_) => Err(match stage {
            Stage::Decode => EngineError::Decode {
                codec: codec.to_string(),
                message: "読み取りの途中で異常が起きました".into(),
            },
            Stage::Encode => EngineError::Encode {
                codec: codec.to_string(),
                message: "書き出しの途中で異常が起きました".into(),
            },
        }),
    }
}

/// 固定の段のコーデックの設定。
#[derive(Clone, Default)]
pub struct PinnedOptions {
    /// SVG の文字を描くフォント（kura-mac が OS のフォントのファイルを mmap して渡す。`fonts::SvgFonts`）。ないときは
    /// 文字を含む SVG を読まない（`Unsupported`）。
    pub svg_fonts: Option<SvgFonts>,
}

/// 退いた固定のエンコーダの識別子（書くバイト列の規約を新しい識別子に譲り、このビルドにはないもの。§9.1・ADR-224）。
/// 記録がこれらのライターのバージョンは、GC が作り直した値だけで照合して手放し（[`CodecSet::is_retired_encoder`]）、バージョンに戻すは現在のセットの
/// 同じ形式のライターで書き直す（同じ値・新しいバイト列）。足すだけで、消さない。
/// - `png-rs-enc/1`：png クレート 0.18.1 の書き出し（M16 段 7 で自作の `png-kura-enc/1` に替えた）。
/// - `gif-rs-enc/1`：gif クレート 0.14.2 の書き出し（M16 段 8 で自作の `gif-kura-enc/1` に替えた）。
pub const RETIRED_ENCODERS: &[&str] = &["png-rs-enc/1", "gif-rs-enc/1"];

/// 外した固定のデコーダの識別子（読む値の規約ごと、このビルドから外したもの。§9.1・§9.4・ADR-227）。記録がこれらのリーダーのバージョンの
/// 入力は、アンカーがあればアンカーから作り直し、なければ `Mismatch::DecoderGone`（`recorded::read_recorded`）。同じ識別子の
/// デコーダはもう足せない（[`CodecSet::add_decoder`]・[`CodecSet::add_legacy_decoder`] が拒否する。記録の識別子が別の読み方を
/// 指さないように）。足すだけで、消さない。
/// - `ogg-vorbis-symphonia-dec/3`・`m4a-aac-symphonia-dec/2`・`aac-adts-symphonia-dec/2`：symphonia 0.6.1 の Ogg Vorbis・AAC-LC
///   （超越関数を libm に差し替えたコピー）。M16 段 2・4 で自作（`ogg-vorbis-kura-dec/1`・`m4a-aac-kura-dec/1`・
///   `aac-adts-kura-dec/1`）に替えて旧バージョンのリーダーに残し、段 5 の移し替えのジョブでアンカーに移してから、段 10 で外した。
/// - `ogg-vorbis-symphonia-dec/1`・`/2`・`m4a-aac-symphonia-dec/1`・`aac-adts-symphonia-dec/1`：M10 の段 6〜9 でバージョンを上げた
///   ときに残さなかった前のバージョン（バージョンの記録（M12）より前なので、バージョンの入力の記録にはない）。
pub const RETIRED_DECODERS: &[&str] = &[
    "ogg-vorbis-symphonia-dec/3",
    "m4a-aac-symphonia-dec/2",
    "aac-adts-symphonia-dec/2",
    "ogg-vorbis-symphonia-dec/1",
    "ogg-vorbis-symphonia-dec/2",
    "m4a-aac-symphonia-dec/1",
    "aac-adts-symphonia-dec/1",
];

/// 形式ごとに、段の順に試すコーデックセット。
#[derive(Clone, Default)]
pub struct CodecSet {
    decoders: Vec<Arc<dyn Decoder>>,
    /// 旧バージョンのデコーダ（ふつうの読み取りでは選ばない。記録した識別子で作り直すときだけ使う）。
    legacy_decoders: Vec<Arc<dyn Decoder>>,
    encoders: Vec<Arc<dyn Encoder>>,
}

impl CodecSet {
    /// Kura のバイナリに入る Rust のコーデックだけの組（既定の設定）。
    pub fn pinned() -> Self {
        Self::pinned_with(&PinnedOptions::default())
    }

    /// 固定の段のコーデックを、設定（SVG の文字のフォントなど）を付けて組む。kura-mac・kura-core はここから組み、
    /// Platform・External のものを `add_decoder`・`add_encoder` で足す。
    pub fn pinned_with(opts: &PinnedOptions) -> Self {
        let png: Arc<png::PngCodec> = Arc::new(png::PngCodec);
        let jpeg: Arc<jpeg::JpegCodec> = Arc::new(jpeg::JpegCodec);
        let gif: Arc<gif::GifCodec> = Arc::new(gif::GifCodec);
        let webp: Arc<webp::WebpCodec> = Arc::new(webp::WebpCodec);
        let wav: Arc<wav::WavCodec> = Arc::new(wav::WavCodec);
        let aiff: Arc<aiff::AiffCodec> = Arc::new(aiff::AiffCodec);
        let flac: Arc<flac::FlacCodec> = Arc::new(flac::FlacCodec);
        let svg = svg::SvgCodec::pinned(opts);
        Self {
            decoders: vec![
                png.clone(),
                jpeg.clone(),
                gif.clone(),
                webp.clone(),
                Arc::new(aseprite::AsepriteCodec),
                Arc::new(psd::PsdCodec),
                Arc::new(svg),
                wav.clone(),
                aiff.clone(),
                flac.clone(),
                Arc::new(mp3::Mp3Codec),
                Arc::new(vorbis::dec::VorbisDecoder),
                Arc::new(alac::AlacCodec),
                Arc::new(aac::read::AacCodec::m4a()),
                Arc::new(aac::read::AacCodec::adts()),
                Arc::new(font::FontCodec),
                Arc::new(cube::CubeCodec),
                Arc::new(anchor::AnchorDecoder),
            ],
            // 旧バージョン：PNG の /1（M16 段 2・4 で自作に替えた symphonia の Ogg Vorbis・AAC は、段 5 でアンカーに移してから段 10 で
            // 外した。[`RETIRED_DECODERS`]）
            legacy_decoders: png::legacy_decoders(),
            encoders: vec![
                png,
                jpeg,
                gif,
                webp,
                wav,
                aiff,
                flac,
                Arc::new(vorbis::OggVorbisEncoder),
            ],
        }
    }

    /// 旧バージョンのデコーダを足す（読む値を変えたバージョンを上げたとき、前のバージョンを残す。ふつうの読み取りでは選ばない）。同じ識別子と外した
    /// 識別子（[`RETIRED_DECODERS`]）は拒否する。
    pub fn add_legacy_decoder(&mut self, d: Arc<dyn Decoder>) -> Result<(), EngineError> {
        self.check_new_decoder(d.id())?;
        self.legacy_decoders.push(d);
        Ok(())
    }

    fn check_new_decoder(&self, id: &str) -> Result<(), EngineError> {
        if RETIRED_DECODERS.contains(&id) {
            return Err(EngineError::Internal(format!(
                "外した識別子のデコーダは追加できません（{id}）。記録の識別子が別の読み方を指すことになります"
            )));
        }
        if self.decoder_by_id(id).is_some() {
            return Err(EngineError::Internal(format!(
                "同じ識別子のデコーダがあります（{id}）。記録の識別子で読み直すときに選べなくなります"
            )));
        }
        Ok(())
    }

    /// 識別子でデコーダを探す（今のバージョンと旧バージョンの両方から）。
    pub fn decoder_by_id(&self, id: &str) -> Option<&Arc<dyn Decoder>> {
        self.decoders
            .iter()
            .chain(self.legacy_decoders.iter())
            .find(|d| d.id() == id)
    }

    /// 識別子でエンコーダを探す。
    pub fn encoder_by_id(&self, id: &str) -> Option<&Arc<dyn Encoder>> {
        self.encoders.iter().find(|e| e.id() == id)
    }

    /// 退いた固定のエンコーダ（[`RETIRED_ENCODERS`]）で、この組にないものか。記録がこのライターのバージョンは、GC が値だけで照合して
    /// 手放す（バイト列は比べない）。この環境にないだけのライター（Platform・External）は退いたものではない（今までどおり次回へ）。
    pub fn is_retired_encoder(&self, id: &str) -> bool {
        RETIRED_ENCODERS.contains(&id) && self.encoder_by_id(id).is_none()
    }

    /// デコーダを足す（Platform・External。段の順に並べ直す。同じ段なら足した順）。同じ識別子と外した識別子
    /// （[`RETIRED_DECODERS`]）は拒否する。
    /// 固定の段でないのに値の再現を保証する（`reproducible()` が真）デコーダも拒否する（記録を偽れないように。アンカーを作らない
    /// ことになるため）。
    pub fn add_decoder(&mut self, d: Arc<dyn Decoder>) -> Result<(), EngineError> {
        self.check_new_decoder(d.id())?;
        if d.tier() != Tier::Pinned && d.reproducible() {
            return Err(EngineError::Internal(format!(
                "固定の段でないデコーダは値の再現を保証できません（{}）",
                d.id()
            )));
        }
        self.decoders.push(d);
        self.decoders.sort_by_key(|d| d.tier());
        Ok(())
    }

    /// 今のバージョンのデコーダを、同じ識別子・段・再現の規約・環境のものに差し替え、前のものを返す（並びは変えない。旧バージョンは差し替え
    /// ない）。読み方の規約を保ったまま、読む場所だけを変える API（固定の段の SVG を別のプロセスで読む kura-core の
    /// `svg_worker`。決定 23）。読み取りの記録（`DecodeStamp`）は差し替えたものの識別子・段・規約で付くので、前と同じになる。
    pub fn replace_decoder(
        &mut self,
        d: Arc<dyn Decoder>,
    ) -> Result<Arc<dyn Decoder>, EngineError> {
        let id = d.id();
        let Some(slot) = self.decoders.iter_mut().find(|x| x.id() == id) else {
            return Err(EngineError::Internal(format!(
                "差し替えるデコーダ {id} がありません"
            )));
        };
        if slot.tier() != d.tier()
            || slot.reproducible() != d.reproducible()
            || slot.env() != d.env()
        {
            return Err(EngineError::Internal(format!(
                "デコーダ {id} の段・再現の規約・環境が違うので差し替えられません"
            )));
        }
        Ok(std::mem::replace(slot, d))
    }

    /// エンコーダを足す（段の順に並べ直す）。同じ識別子と、固定の段でないのにバイト列の再現（R2）を保証するものは拒否する。
    pub fn add_encoder(&mut self, e: Arc<dyn Encoder>) -> Result<(), EngineError> {
        if self.encoder_by_id(e.id()).is_some() {
            return Err(EngineError::Internal(format!(
                "同じ識別子のエンコーダがあります（{}）",
                e.id()
            )));
        }
        if e.tier() != Tier::Pinned && e.reproducible() {
            return Err(EngineError::Internal(format!(
                "固定の段でないエンコーダはバイト列の再現を保証できません（{}）",
                e.id()
            )));
        }
        self.encoders.push(e);
        self.encoders.sort_by_key(|e| e.tier());
        Ok(())
    }

    /// この形式を読むデコーダ（段の順）。
    pub fn decoders_for(&self, format: &str) -> Vec<&Arc<dyn Decoder>> {
        self.decoders
            .iter()
            .filter(|d| d.can_decode(format))
            .collect()
    }

    /// 後のバージョンで外す旧バージョンのリーダーの識別子（[`Decoder::retiring`] が真の旧バージョン。足した順）。移し替えのジョブが、この識別子で
    /// 読んだバージョンの入力にアンカーを作る（M16 段 5）。
    pub fn retiring_ids(&self) -> Vec<&'static str> {
        self.legacy_decoders
            .iter()
            .filter(|d| d.retiring())
            .map(|d| d.id())
            .collect()
    }

    /// この形式を読むデコーダ（今のバージョンの段の順に続けて、旧バージョンも）。ファズと照合で使う。
    pub fn all_decoders_for(&self, format: &str) -> Vec<&Arc<dyn Decoder>> {
        self.decoders
            .iter()
            .chain(self.legacy_decoders.iter())
            .filter(|d| d.can_decode(format))
            .collect()
    }

    /// この形式・形を書くエンコーダ（段の順で最初のもの）。
    pub fn encoder(&self, format: &str, shape: &Shape) -> Option<&Arc<dyn Encoder>> {
        self.encoders.iter().find(|e| e.can_encode(format, shape))
    }

    /// 形 `shape` の値を `format` から読む間の作業領域の見積もり（§12 のメモリの予算）：この形式を読むデコーダの
    /// [`Decoder::work_bytes`] の最大（読む途中で `Unsupported` になると次の段へ回るので、どれが読むかは読むまで決まらない）。
    /// 読めるデコーダがなければ 0。
    pub fn decode_work_bytes(&self, format: &str, shape: &Shape) -> u64 {
        self.decoders_for(format)
            .iter()
            .map(|d| d.work_bytes(format, shape))
            .max()
            .unwrap_or(0)
    }

    /// [`CodecSet::decode_work_bytes`] の、長さ `len` バイトのファイルから読むときのもの（[`Decoder::file_work_bytes`] の
    /// 最大）。
    pub fn decode_file_work_bytes(&self, format: &str, shape: &Shape, len: u64) -> u64 {
        self.decoders_for(format)
            .iter()
            .map(|d| d.file_work_bytes(format, shape, len))
            .max()
            .unwrap_or(0)
    }

    /// 形 `shape` の値を `format`・設定 `opts` で書く間の作業領域の見積もり：[`CodecSet::encoder`] が選ぶエンコーダの
    /// [`Encoder::work_bytes`]。書けるエンコーダがなければ 0。
    pub fn encode_work_bytes(&self, format: &str, shape: &Shape, opts: &serde_json::Value) -> u64 {
        self.encoder(format, shape)
            .map_or(0, |e| e.work_bytes(format, shape, opts))
    }

    /// 段の順に `shape` を試し、扱えないと応答したもの（`Unsupported`）は次へ回す。読めたデコーダと形を返す。
    fn pick(
        &self,
        input: &mut Input<'_>,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<(&Arc<dyn Decoder>, Shape), EngineError> {
        let mut last = EngineError::Unsupported(format!("{format} を読めません"));
        for d in self.decoders_for(format) {
            if opts.layer.is_some() && !d.supports_layer_decode(format) {
                last = EngineError::Unsupported(format!(
                    "デコーダ {} はレイヤー指定読み出しに対応していません",
                    d.id()
                ));
                continue;
            }
            match contain(d.id(), Stage::Decode, || {
                input.shape(d.as_ref(), format, opts, limits, mon)
            }) {
                Ok(shape) => return Ok((d, shape)),
                Err(e @ EngineError::Unsupported(_)) => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    /// 段の順に `shapes_batch` を試し、扱えないと応答したもの（`Unsupported`）は次へ回す。
    fn pick_batch(
        &self,
        input: &mut Input<'_>,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<(&Arc<dyn Decoder>, Vec<Shape>), EngineError> {
        let wants_layer = opts.iter().any(|o| o.layer.is_some());
        let mut last = EngineError::Unsupported(format!("{format} を読めません"));
        for d in self.decoders_for(format) {
            if wants_layer && !d.supports_layer_decode(format) {
                last = EngineError::Unsupported(format!(
                    "デコーダ {} はレイヤー指定読み出しに対応していません",
                    d.id()
                ));
                continue;
            }
            if opts.is_empty() {
                return Ok((d, Vec::new()));
            }
            match contain(d.id(), Stage::Decode, || {
                input.shapes_batch(d.as_ref(), format, opts, limits, mon)
            }) {
                Ok(shapes) => {
                    if shapes.len() != opts.len() {
                        return Err(EngineError::Decode {
                            codec: d.id().to_string(),
                            message: "一括形取得の件数が要求と一致しません".into(),
                        });
                    }
                    return Ok((d, shapes));
                }
                Err(e @ EngineError::Unsupported(_)) => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    /// 同一のリーダーから複数の [`DecodeOptions`] に対応する形を 1 パスで読む（M22 段 3）。
    pub fn shapes_batch(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
    ) -> Result<(Vec<Shape>, &'static str), EngineError> {
        let (d, shapes) =
            self.pick_batch(&mut Input::Reader(src), format, opts, limits, &NoMonitor)?;
        for s in &shapes {
            limits.check(s).map_err(EngineError::Limit)?;
        }
        Ok((shapes, d.id()))
    }

    /// 同一のファイルから複数の [`DecodeOptions`] に対応する形を 1 パスで読む（M22 段 3）。
    pub fn shapes_path_batch(
        &self,
        path: &Path,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<(Vec<Shape>, &'static str), EngineError> {
        let (d, shapes) = self.pick_batch(&mut Input::Path(path), format, opts, limits, mon)?;
        for s in &shapes {
            limits.check(s).map_err(EngineError::Limit)?;
        }
        Ok((shapes, d.id()))
    }

    /// リーダーの形（ヘッダだけ）。段の順に試し、読めたデコーダの識別子と、上限で確認した形を返す。
    pub fn shape(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
    ) -> Result<(Shape, &'static str), EngineError> {
        let (d, shape) = self.pick(&mut Input::Reader(src), format, opts, limits, &NoMonitor)?;
        limits.check(&shape).map_err(EngineError::Limit)?;
        Ok((shape, d.id()))
    }

    /// ファイルの形（ヘッダだけ。各デコーダの [`Decoder::shape_file`] を呼ぶ）。
    pub fn shape_path(
        &self,
        path: &Path,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
    ) -> Result<(Shape, &'static str), EngineError> {
        self.shape_path_monitored(path, format, opts, limits, &NoMonitor)
    }

    /// [`CodecSet::shape_path`] の、中止を見る API（各デコーダの [`Decoder::shape_file_monitored`] に `mon` を渡す。中止は
    /// `Canceled`）。形を決めるのに時間のかかりうるデコーダ（別のプロセスで読む SVG・ffmpeg の段）を、ジョブの中止で止める。
    pub fn shape_path_monitored(
        &self,
        path: &Path,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<(Shape, &'static str), EngineError> {
        let (d, shape) = self.pick(&mut Input::Path(path), format, opts, limits, mon)?;
        limits.check(&shape).map_err(EngineError::Limit)?;
        Ok((shape, d.id()))
    }

    /// ファイルの形を、形式 `format` の最初の段だけで読む（後ろの段へ回さない。その段が読めなければ `Unsupported` のまま）。
    /// 遅延のソースで開くかを決める固定の段の WAV・AIFF の見出しを読む API：形を読むのにファイル全体を読む段・全体をデコードして
    /// 数える段（Platform・ffmpeg）を、予算の外で動かさない（呼び出し側は `Unsupported` なら [`CodecSet::shape_path_staged`] で読む）。
    pub fn shape_path_first(
        &self,
        path: &Path,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<(Shape, &'static str), EngineError> {
        let decoders = self.decoders_for(format);
        let Some(d) = decoders.first() else {
            return Err(EngineError::Unsupported(format!("{format} を読めません")));
        };
        if opts.layer.is_some() && !d.supports_layer_decode(format) {
            return Err(EngineError::Unsupported(format!(
                "デコーダ {} はレイヤー指定読み出しに対応していません",
                d.id()
            )));
        }
        let shape = contain(d.id(), Stage::Decode, || {
            d.shape_file_monitored(path, format, opts, limits, mon)
        })?;
        limits.check(&shape).map_err(EngineError::Limit)?;
        Ok((shape, d.id()))
    }

    /// 段の順に読む（リーダーかパス）。
    fn decode_any(
        &self,
        input: &mut Input<'_>,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<(Value, DecodeStamp), EngineError> {
        let mut last = EngineError::Unsupported(format!("{format} を読めません"));
        for d in self.decoders_for(format) {
            match decode_one(d, input, format, opts, limits, mon) {
                Err(e @ EngineError::Unsupported(_)) => last = e,
                other => return other,
            }
        }
        Err(last)
    }

    /// 音声をソースとして開く（M13 段 1。docs/editing.md §9.11）：直接シークして読める形式（WAV・AIFF・アンカーの中の f32 WAV）
    /// なら、ヘッダとメタデータだけを読んで遅延の値（チャンクを読むときに `opener` で開いたリーダーから読む）を返す。値は
    /// `decode` と同じ（同じヘッダの読み・同じサンプルの変換）。それ以外の形式・この組の最初のデコーダが固定の段の WAV・AIFF・
    /// アンカーのデコーダでないとき・サンプルの変換が単純でない変種（`Unsupported`）は None（呼び出し側は作業用のファイルへ
    /// 回す）。開くときに全体を読まないので、アンカーの値のダイジェストはここでは照合しない（ストリーミング保存で照合する）。
    /// `lru_bytes` はソースの LRU の上限（予算で数える）。
    pub fn open_audio_source(
        &self,
        opener: &crate::audio::source::Opener,
        format: &str,
        _opts: &DecodeOptions,
        limits: &Limits,
        lru_bytes: u64,
    ) -> Result<Option<OpenedSource>, EngineError> {
        let first = self.decoders_for(format).first().map(|d| d.id());
        match (format, first) {
            ("wav", Some(wav::DEC_ID)) => wav::open_source(opener, limits, lru_bytes),
            ("aiff", Some(aiff::DEC_ID)) => aiff::open_source(opener, limits, lru_bytes),
            (anchor::FORMAT, Some(anchor::DEC_ID)) => {
                anchor::open_source(opener, limits, lru_bytes)
            }
            _ => Ok(None),
        }
    }

    /// 読む。段の順に試し、`shape` か `decode` で扱えないと応答したもの（`Unsupported`）は次の段へ回す。
    /// 形を上限で確認してから内容を読み、読み取りの記録を返す。
    pub fn decode(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<(Value, DecodeStamp), EngineError> {
        self.decode_any(&mut Input::Reader(src), format, opts, limits, mon)
    }

    /// 記録の識別子のデコーダ（旧バージョンを含む）。
    fn recorded_decoder(&self, id: &str, format: &str) -> Result<&Arc<dyn Decoder>, EngineError> {
        self.decoder_by_id(id)
            .filter(|d| d.can_decode(format))
            .ok_or_else(|| {
                EngineError::Unsupported(format!("{format} を読むデコーダ {id} がありません"))
            })
    }

    /// 記録した識別子のデコーダ（旧バージョンを含む）で読む。作り直しで、バージョンの記録と同じ読み方をするときに使う（§8.4・§9.1）。
    pub fn decode_with(
        &self,
        id: &str,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<(Value, DecodeStamp), EngineError> {
        let d = self.recorded_decoder(id, format)?;
        decode_one(d, &mut Input::Reader(src), format, opts, limits, mon)
    }

    /// ファイルを読む（各デコーダの [`Decoder::shape_file`]・[`Decoder::decode_file`] を呼ぶ）。
    pub fn decode_path(
        &self,
        path: &Path,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<(Value, DecodeStamp), EngineError> {
        self.decode_any(&mut Input::Path(path), format, opts, limits, mon)
    }

    /// 段の順に 1 パス一括で読む（リーダーかパス）。
    fn decode_any_batch(
        &self,
        input: &mut Input<'_>,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Vec<(Value, DecodeStamp)>, EngineError> {
        if opts.is_empty() {
            return Ok(Vec::new());
        }
        let mut last = EngineError::Unsupported(format!("{format} を読めません"));
        for d in self.decoders_for(format) {
            match decode_batch_one(d, input, format, opts, limits, mon) {
                Err(e @ EngineError::Unsupported(_)) => last = e,
                other => return other,
            }
        }
        Err(last)
    }

    /// 同一のリーダーから複数の [`DecodeOptions`] を 1 パスで読む（M22 段 3。docs/editing.md §22.4）。
    /// 各要素の `(Value, DecodeStamp)` は個別 [`CodecSet::decode`] と 1 ビット完全一致する。
    pub fn decode_batch(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Vec<(Value, DecodeStamp)>, EngineError> {
        self.decode_any_batch(&mut Input::Reader(src), format, opts, limits, mon)
    }

    /// 同一のファイルから複数の [`DecodeOptions`] を 1 パスで読む（[`CodecSet::decode_batch`] のパス版。M22 段 3）。
    pub fn decode_path_batch(
        &self,
        path: &Path,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Vec<(Value, DecodeStamp)>, EngineError> {
        self.decode_any_batch(&mut Input::Path(path), format, opts, limits, mon)
    }

    /// 記録した識別子のデコーダ（旧バージョンを含む）で同一リーダーから複数の [`DecodeOptions`] を 1 パスで読む（M22 段 3）。
    pub fn decode_with_batch(
        &self,
        id: &str,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Vec<(Value, DecodeStamp)>, EngineError> {
        let d = self.recorded_decoder(id, format)?;
        decode_batch_one(d, &mut Input::Reader(src), format, opts, limits, mon)
    }

    /// 記録した識別子のデコーダ（旧バージョンを含む）で同一ファイルから複数の [`DecodeOptions`] を 1 パスで読む（M22 段 3）。
    pub fn decode_with_path_batch(
        &self,
        id: &str,
        path: &Path,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Vec<(Value, DecodeStamp)>, EngineError> {
        let d = self.recorded_decoder(id, format)?;
        decode_batch_one(d, &mut Input::Path(path), format, opts, limits, mon)
    }

    /// 記録した識別子のデコーダ（旧バージョンを含む）でファイルを読む（[`CodecSet::decode_with`] のパスのバージョン）。
    pub fn decode_with_path(
        &self,
        id: &str,
        path: &Path,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<(Value, DecodeStamp), EngineError> {
        let d = self.recorded_decoder(id, format)?;
        decode_one(d, &mut Input::Path(path), format, opts, limits, mon)
    }

    /// 形 `shape`・長さ `len` バイトのファイルを `format` からストリーミングで読む間のデコーダの作業領域の見積もり（この形式を読む
    /// デコーダの [`Decoder::stream_work_bytes`] の最大。窓の作業列・ダイジェストの使用量は呼び出し側が足す）。段の最大なので、
    /// ファイル全体を読む後ろの段（AudioToolbox）があれば長さが入り、リーダーが持つ埋め込みの画像（[`Decoder::held_bytes`]）は
    /// 入らない。ファイルを読む見積もりは、実際に読む段で数える [`CodecSet::stage_stream_work_bytes`] を使う。
    pub fn decode_stream_work_bytes(&self, format: &str, shape: &Shape, len: u64) -> u64 {
        self.decoders_for(format)
            .iter()
            .map(|d| d.stream_work_bytes(format, shape, len))
            .max()
            .unwrap_or(0)
    }

    /// 長さ `len` バイトのファイルの形を `format` から読むのに使う作業領域（[`Decoder::shape_work_bytes`] の最大）。段ごとに
    /// 確保するときは [`CodecSet::shape_path_staged`] を使う。
    pub fn shape_work_bytes(&self, format: &str, len: u64) -> u64 {
        self.decoders_for(format)
            .iter()
            .map(|d| d.shape_work_bytes(format, len))
            .max()
            .unwrap_or(0)
    }

    /// ファイルの形を段の順に読み（[`CodecSet::shape_path_monitored`] と同じ段・同じ形）、各段で形を読む前に `prepare` に
    /// その段（識別子・ヘッダで数えた保持の量・形を読む間の作業領域）を渡す（M13 段 2 の検証後の修正。呼び出し側は、その段で形を
    /// 読むために必要な量の予算を確保し直す。`prepare` のエラーはそのまま返す）。`after` があれば、その識別子の段より後ろの段から試す
    /// （ストリーミングで読んだ段が `Unsupported` を返したときに、次の段を読む。段の順で `decode_stream_path` と同じ段に該当する）。
    /// 読めた形（上限で確認したもの）とその段を返す。
    #[allow(clippy::too_many_arguments)]
    pub fn shape_path_staged(
        &self,
        path: &Path,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
        after: Option<&str>,
        prepare: &mut dyn FnMut(&PickedStage) -> Result<(), EngineError>,
    ) -> Result<(Shape, PickedStage), EngineError> {
        let decoders = self.decoders_for(format);
        let start = match after {
            None => 0,
            Some(id) => decoders
                .iter()
                .position(|d| d.id() == id)
                .map_or(decoders.len(), |i| i + 1),
        };
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let mut last = EngineError::Unsupported(format!("{format} を読めません"));
        for d in decoders.into_iter().skip(start) {
            let held = contain(d.id(), Stage::Decode, || {
                d.held_bytes_file(path, format, limits)
            })?;
            let stage = PickedStage {
                id: d.id(),
                held,
                shape_bytes: d.shape_work_bytes(format, len).saturating_add(held.open),
            };
            prepare(&stage)?;
            match contain(d.id(), Stage::Decode, || {
                d.shape_file_monitored(path, format, opts, limits, mon)
            }) {
                Ok(shape) => {
                    limits.check(&shape).map_err(EngineError::Limit)?;
                    return Ok((shape, stage));
                }
                Err(e @ EngineError::Unsupported(_)) => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    /// 開いたリーダー（検証済みファイルハンドル等）の形を段の順に読む（[`CodecSet::shape_path_staged`] のリーダー版。
    /// パスを再解決せず、呼び出し側が開いた `src` を先頭へ巻き戻しながら各段で調べることで TOCTOU を防ぐ）。
    #[allow(clippy::too_many_arguments)]
    pub fn shape_reader_staged(
        &self,
        src: &mut (dyn ReadSeek + Send),
        len: u64,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
        after: Option<&str>,
        prepare: &mut dyn FnMut(&PickedStage) -> Result<(), EngineError>,
    ) -> Result<(Shape, PickedStage), EngineError> {
        let decoders = self.decoders_for(format);
        let start = match after {
            None => 0,
            Some(id) => decoders
                .iter()
                .position(|d| d.id() == id)
                .map_or(decoders.len(), |i| i + 1),
        };
        let mut last = EngineError::Unsupported(format!("{format} を読めません"));
        for d in decoders.into_iter().skip(start) {
            src.rewind()?;
            let held = contain(d.id(), Stage::Decode, || {
                d.held_bytes(&mut *src, format, limits)
            })?;
            let stage = PickedStage {
                id: d.id(),
                held,
                shape_bytes: d.shape_work_bytes(format, len).saturating_add(held.open),
            };
            prepare(&stage)?;
            src.rewind()?;
            match contain(d.id(), Stage::Decode, || {
                d.shape_stream_monitored(&mut *src, format, opts, limits, mon)
            }) {
                Ok(shape) => {
                    limits.check(&shape).map_err(EngineError::Limit)?;
                    return Ok((shape, stage));
                }
                Err(e @ EngineError::Unsupported(_)) => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    /// 段 `stage`（[`CodecSet::shape_path_staged`] が返したもの）で、形 `shape`・長さ `len` バイトのファイルをストリーミングで読む間の
    /// デコーダの作業領域（その段の [`Decoder::stream_work_bytes`] ＋ ヘッダで数えた保持の量。窓の作業列・ダイジェストの使用量は
    /// 呼び出し側が足す）。その段のデコーダがなければ、段の最大に保持の量を足したもの。
    pub fn stage_stream_work_bytes(
        &self,
        stage: &PickedStage,
        format: &str,
        shape: &Shape,
        len: u64,
    ) -> u64 {
        let work = match self.decoders.iter().find(|d| d.id() == stage.id) {
            Some(d) => d.stream_work_bytes(format, shape, len),
            None => self.decode_stream_work_bytes(format, shape, len),
        };
        work.saturating_add(stage.held.open)
            .saturating_add(stage.held.decode)
    }

    /// ストリーミングで読む（M13 段 2）：段の順に試し（`Unsupported` は次の段へ。`sink.begin` が呼び直される）、サンプルを窓に揃えて
    /// `sink` へ流しながら値のダイジェストを取り、読み取りの記録（[`CodecSet::decode`] と同じもの）を返す。
    pub fn decode_stream(
        &self,
        src: &mut (dyn ReadSeek + Send),
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        sink: &mut dyn DecodeSink,
        mon: &dyn Monitor,
    ) -> Result<DecodeStamp, EngineError> {
        self.decode_stream_any(
            &mut StreamInput::Reader(src),
            format,
            opts,
            limits,
            sink,
            mon,
        )
    }

    /// [`CodecSet::decode_stream`] のパスで読む API（各デコーダの `shape_file_monitored`・`decode_stream_file` を呼ぶ）。
    pub fn decode_stream_path(
        &self,
        path: &Path,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        sink: &mut dyn DecodeSink,
        mon: &dyn Monitor,
    ) -> Result<DecodeStamp, EngineError> {
        self.decode_stream_any(
            &mut StreamInput::Path(path),
            format,
            opts,
            limits,
            sink,
            mon,
        )
    }

    /// 記録した識別子のデコーダでストリーミングで読む（[`CodecSet::decode_with`] のストリームのバージョン）。
    #[allow(clippy::too_many_arguments)]
    pub fn decode_stream_with(
        &self,
        id: &str,
        src: &mut (dyn ReadSeek + Send),
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        sink: &mut dyn DecodeSink,
        mon: &dyn Monitor,
    ) -> Result<DecodeStamp, EngineError> {
        let d = self.recorded_decoder(id, format)?;
        decode_stream_one(
            d,
            &mut StreamInput::Reader(src),
            format,
            opts,
            limits,
            sink,
            mon,
        )
    }

    /// 記録した識別子のデコーダでファイルをストリーミングで読む。
    #[allow(clippy::too_many_arguments)]
    pub fn decode_stream_with_path(
        &self,
        id: &str,
        path: &Path,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        sink: &mut dyn DecodeSink,
        mon: &dyn Monitor,
    ) -> Result<DecodeStamp, EngineError> {
        let d = self.recorded_decoder(id, format)?;
        decode_stream_one(
            d,
            &mut StreamInput::Path(path),
            format,
            opts,
            limits,
            sink,
            mon,
        )
    }

    fn decode_stream_any(
        &self,
        input: &mut StreamInput<'_>,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        sink: &mut dyn DecodeSink,
        mon: &dyn Monitor,
    ) -> Result<DecodeStamp, EngineError> {
        let mut last = EngineError::Unsupported(format!("{format} を読めません"));
        for d in self.decoders_for(format) {
            match decode_stream_one(d, input, format, opts, limits, sink, mon) {
                Err(e @ EngineError::Unsupported(_)) => last = e,
                other => return other,
            }
        }
        Err(last)
    }

    /// 書いて、バイト列と記録を返す。ライターは段の順で最初にこの形を書けるもの（[`CodecSet::encoder`]）。設定は正規の
    /// JSON に変換してから、エンコーダの記述で厳しく確認する（未知のキー・型の違い・範囲の外はエラー。通知なしに既定に落とさない）。
    pub fn encode_bytes(
        &self,
        value: &Value,
        format: &str,
        opts: &serde_json::Value,
        mon: &dyn Monitor,
    ) -> Result<(Vec<u8>, EncodedStamp), EngineError> {
        let e = self
            .encoder(format, &value.shape())
            .ok_or_else(|| EngineError::Unsupported(format!("{format} には書けません")))?;
        encode_one(e, value, format, opts, mon)
    }

    /// 識別子で選んだライターで書く（能力の表の `WriteCap.codec`・書き出しの記録の `codec` をそのまま渡せる）。設定の確認方法・
    /// panic の受け止め方・記録は [`CodecSet::encode_bytes`] と同じ。その識別子のエンコーダがない・この形式のこの形の値を
    /// 書けない（`can_encode` が偽）ときは `Unsupported`（段の順の別のライターへ通知なしに回さない）。
    pub fn encode_bytes_with(
        &self,
        id: &str,
        value: &Value,
        format: &str,
        opts: &serde_json::Value,
        mon: &dyn Monitor,
    ) -> Result<(Vec<u8>, EncodedStamp), EngineError> {
        let e = self
            .encoder_by_id(id)
            .filter(|e| e.can_encode(format, &value.shape()))
            .ok_or_else(|| {
                EngineError::Unsupported(format!(
                    "{format} のこの値を書くエンコーダ {id} がありません"
                ))
            })?;
        encode_one(e, value, format, opts, mon)
    }

    /// 形 `shape` の値を `format`・設定 `opts` でストリーミングで書く間のエンコーダの作業領域（[`CodecSet::encoder`] が選ぶエンコーダの
    /// [`Encoder::stream_work_bytes`]。生産者の窓とダイジェストの使用量は呼び出し側が足す）。書けるエンコーダがなければ 0。
    pub fn encode_stream_work_bytes(
        &self,
        format: &str,
        shape: &Shape,
        opts: &serde_json::Value,
    ) -> u64 {
        self.encoder(format, shape)
            .map_or(0, |e| e.stream_work_bytes(format, shape, opts))
    }

    /// この形式・形の値をストリーミングで書けるか（[`CodecSet::encoder`] が選ぶエンコーダがストリーミングで書けるか）。
    pub fn encode_streams(&self, format: &str, shape: &Shape) -> bool {
        self.encoder(format, shape)
            .is_some_and(|e| e.streams(format))
    }

    /// ストリーミングで書く（M13 段 3）：ライターは [`CodecSet::encode_bytes`] と同じく段の順で最初にこの形を書けるもの（ストリーミングで書けなければ
    /// `Unsupported`）。設定の確認方法・panic の受け止め方は同じ。生産者をダイジェストのラッパーで包み、書き終えて全体を 1 度も
    /// 流していなければ `Internal`。返すのは書き出しの記録（ファイルのダイジェストを除く）と値のダイジェスト。
    pub fn encode_stream(
        &self,
        src: &mut dyn crate::audio::stream::AudioProducer,
        format: &str,
        opts: &serde_json::Value,
        out: &mut dyn WriteSeek,
        mon: &dyn Monitor,
    ) -> Result<StreamEncoded, EngineError> {
        let shape = producer_shape(src)?;
        let e = self
            .encoder(format, &shape)
            .ok_or_else(|| EngineError::Unsupported(format!("{format} には書けません")))?;
        encode_stream_one(e, src, format, opts, out, mon)
    }

    /// 識別子で選んだライターでストリーミングで書く（[`CodecSet::encode_bytes_with`] のストリームのバージョン）。
    pub fn encode_stream_with(
        &self,
        id: &str,
        src: &mut dyn crate::audio::stream::AudioProducer,
        format: &str,
        opts: &serde_json::Value,
        out: &mut dyn WriteSeek,
        mon: &dyn Monitor,
    ) -> Result<StreamEncoded, EngineError> {
        let shape = producer_shape(src)?;
        let e = self
            .encoder_by_id(id)
            .filter(|e| e.can_encode(format, &shape))
            .ok_or_else(|| {
                EngineError::Unsupported(format!(
                    "{format} のこの値を書くエンコーダ {id} がありません"
                ))
            })?;
        encode_stream_one(e, src, format, opts, out, mon)
    }
}

/// 生産者の形（長さの決まった音声）。
fn producer_shape(src: &dyn crate::audio::stream::AudioProducer) -> Result<Shape, EngineError> {
    let info = src.info();
    Ok(Shape::Audio {
        rate: info.rate,
        channels: u16::try_from(info.channels)
            .map_err(|_| EngineError::Unsupported("チャンネルが多すぎます".into()))?,
        frames: Dim::Exact(info.frames),
    })
}

/// 1 つのエンコーダでストリーミングで書く：設定を正規の JSON に変換して確認し（[`encode_one`] と同じ）、生産者をダイジェストの包みで
/// 包んで panic を受け止めて書き、全体を流したダイジェストと記録を返す。
fn encode_stream_one(
    e: &Arc<dyn Encoder>,
    src: &mut dyn crate::audio::stream::AudioProducer,
    format: &str,
    opts: &serde_json::Value,
    out: &mut dyn WriteSeek,
    mon: &dyn Monitor,
) -> Result<StreamEncoded, EngineError> {
    if !e.streams(format) {
        return Err(EngineError::Unsupported(format!(
            "{} は {format} をストリーミングで書けません",
            e.id()
        )));
    }
    let opts: serde_json::Value = serde_json::from_slice(&canonical_json(opts)?)
        .map_err(|err| EngineError::Internal(format!("設定を正規の形にできません: {err}")))?;
    let issues = e.options(format).validate(&opts);
    if issues.has_errors() {
        return Err(EngineError::Invalid(issues));
    }
    let mut dp = crate::audio::stream::DigestingProducer::new(src)?;
    let bytes = contain(e.id(), Stage::Encode, || {
        e.encode_stream(&mut dp, format, &opts, out, mon)
    })?;
    let value_digest = crate::audio::stream::AudioProducer::digest(&mut dp)?.ok_or_else(|| {
        EngineError::Internal(format!(
            "{} が出力の全体を 1 度も流さずに書き終えました",
            e.id()
        ))
    })?;
    Ok(StreamEncoded {
        codec: e.id().to_string(),
        tier: e.tier(),
        format: format.to_string(),
        options: opts,
        bytes,
        value_digest,
        reproducible: e.reproducible(),
        env: e.env(),
    })
}

/// 1 つのエンコーダで書く：設定を正規の JSON に変換してエンコーダの記述で確認し、panic を受け止めて書き、記録を返す。
fn encode_one(
    e: &Arc<dyn Encoder>,
    value: &Value,
    format: &str,
    opts: &serde_json::Value,
    mon: &dyn Monitor,
) -> Result<(Vec<u8>, EncodedStamp), EngineError> {
    let opts: serde_json::Value = serde_json::from_slice(&canonical_json(opts)?)
        .map_err(|err| EngineError::Internal(format!("設定を正規の形にできません: {err}")))?;
    let issues = e.options(format).validate(&opts);
    if issues.has_errors() {
        return Err(EngineError::Invalid(issues));
    }
    let mut out = Vec::new();
    let bytes = contain(e.id(), Stage::Encode, || {
        e.encode(value, format, &opts, &mut out, mon)
    })?;
    let mut fd = FileDigest::new(out.len() as u64);
    fd.update(&out);
    let file_digest = fd.finish()?;
    Ok((
        out,
        EncodedStamp {
            codec: e.id().to_string(),
            tier: e.tier(),
            format: format.to_string(),
            options: opts,
            bytes,
            file_digest,
            reproducible: e.reproducible(),
            env: e.env(),
        },
    ))
}

/// 読む元（リーダーか、ファイルのパス）。
enum Input<'a> {
    Reader(&'a mut dyn ReadSeek),
    Path(&'a Path),
}

impl Input<'_> {
    fn shape(
        &mut self,
        d: &dyn Decoder,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Shape, EngineError> {
        match self {
            Input::Reader(src) => {
                src.rewind()?;
                d.shape_monitored(&mut **src, format, opts, limits, mon)
            }
            Input::Path(path) => d.shape_file_monitored(path, format, opts, limits, mon),
        }
    }

    fn decode(
        &mut self,
        d: &dyn Decoder,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Value, EngineError> {
        match self {
            Input::Reader(src) => {
                src.rewind()?;
                d.decode(&mut **src, format, opts, limits, mon)
            }
            Input::Path(path) => d.decode_file(path, format, opts, limits, mon),
        }
    }

    fn shapes_batch(
        &mut self,
        d: &dyn Decoder,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Vec<Shape>, EngineError> {
        match self {
            Input::Reader(src) => {
                src.rewind()?;
                d.shapes_batch(&mut **src, format, opts, limits, mon)
            }
            Input::Path(path) => d.shapes_file_batch(path, format, opts, limits, mon),
        }
    }

    fn decode_batch(
        &mut self,
        d: &dyn Decoder,
        format: &str,
        opts: &[DecodeOptions],
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Vec<Value>, EngineError> {
        match self {
            Input::Reader(src) => {
                src.rewind()?;
                d.decode_batch(&mut **src, format, opts, limits, mon)
            }
            Input::Path(path) => d.decode_file_batch(path, format, opts, limits, mon),
        }
    }
}

/// 1 つのデコーダで読む：形を上限で確認してから内容を読み、ヘッダと内容が合うか確認する。
fn decode_one(
    d: &Arc<dyn Decoder>,
    input: &mut Input<'_>,
    format: &str,
    opts: &DecodeOptions,
    limits: &Limits,
    mon: &dyn Monitor,
) -> Result<(Value, DecodeStamp), EngineError> {
    if opts.layer.is_some() && !d.supports_layer_decode(format) {
        return Err(EngineError::Unsupported(format!(
            "デコーダ {} はレイヤー指定読み出しに対応していません",
            d.id()
        )));
    }
    let shape = contain(d.id(), Stage::Decode, || {
        input.shape(d.as_ref(), format, opts, limits, mon)
    })?;
    limits.check(&shape).map_err(EngineError::Limit)?;
    let value = contain(d.id(), Stage::Decode, || {
        input.decode(d.as_ref(), format, opts, limits, mon)
    })?;
    if !shape.admits(&value.shape()) {
        return Err(EngineError::Decode {
            codec: d.id().to_string(),
            message: "ヘッダと内容の大きさが合いません".into(),
        });
    }
    let value_digest = value.digest()?;
    Ok((
        value,
        DecodeStamp {
            codec: d.id().to_string(),
            tier: d.tier(),
            reproducible: d.reproducible(),
            value_digest,
            env: d.env(),
        },
    ))
}

/// 1 つのデコーダで複数 `DecodeOptions` を 1 パスで読む（[`decode_one`] の一括版。各要素の契約は完全一致）。
fn decode_batch_one(
    d: &Arc<dyn Decoder>,
    input: &mut Input<'_>,
    format: &str,
    opts: &[DecodeOptions],
    limits: &Limits,
    mon: &dyn Monitor,
) -> Result<Vec<(Value, DecodeStamp)>, EngineError> {
    if opts.is_empty() {
        return Ok(Vec::new());
    }
    if opts.iter().any(|o| o.layer.is_some()) && !d.supports_layer_decode(format) {
        return Err(EngineError::Unsupported(format!(
            "デコーダ {} はレイヤー指定読み出しに対応していません",
            d.id()
        )));
    }
    let shapes = contain(d.id(), Stage::Decode, || {
        input.shapes_batch(d.as_ref(), format, opts, limits, mon)
    })?;
    if shapes.len() != opts.len() {
        return Err(EngineError::Decode {
            codec: d.id().to_string(),
            message: "一括形取得の件数が要求と一致しません".into(),
        });
    }
    for shape in &shapes {
        limits.check(shape).map_err(EngineError::Limit)?;
    }
    let values = contain(d.id(), Stage::Decode, || {
        input.decode_batch(d.as_ref(), format, opts, limits, mon)
    })?;
    if values.len() != opts.len() {
        return Err(EngineError::Decode {
            codec: d.id().to_string(),
            message: "一括読み込みの件数が要求と一致しません".into(),
        });
    }
    let mut out = Vec::with_capacity(values.len());
    for (shape, value) in shapes.iter().zip(values) {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        if !shape.admits(&value.shape()) {
            return Err(EngineError::Decode {
                codec: d.id().to_string(),
                message: "ヘッダと内容の大きさが合いません".into(),
            });
        }
        let value_digest = value.digest()?;
        out.push((
            value,
            DecodeStamp {
                codec: d.id().to_string(),
                tier: d.tier(),
                reproducible: d.reproducible(),
                value_digest,
                env: d.env(),
            },
        ));
    }
    Ok(out)
}

/// ストリーミングで読む元（リーダーか、ファイルのパス）。
enum StreamInput<'a> {
    Reader(&'a mut (dyn ReadSeek + Send)),
    Path(&'a Path),
}

impl StreamInput<'_> {
    fn shape(
        &mut self,
        d: &dyn Decoder,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Shape, EngineError> {
        match self {
            StreamInput::Reader(src) => {
                src.rewind()?;
                d.shape_stream_monitored(&mut **src, format, opts, limits, mon)
            }
            StreamInput::Path(path) => d.shape_file_monitored(path, format, opts, limits, mon),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn decode(
        &mut self,
        d: &dyn Decoder,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        shape: &Shape,
        out: &mut DecodeOut<'_>,
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        match self {
            StreamInput::Reader(src) => {
                src.rewind()?;
                d.decode_stream(&mut **src, format, opts, limits, shape, out, mon)
            }
            StreamInput::Path(path) => {
                d.decode_stream_file(path, format, opts, limits, shape, out, mon)
            }
        }
    }
}

/// 1 つのデコーダでストリーミングで読む：形を上限で確認してから、サンプルを窓にまとめて `sink` へ流しながらダイジェストを取り、ヘッダと
/// 内容が合うか確認する（[`decode_one`] のストリームのバージョン）。見込みの長さが外れたら、同じデコーダでダイジェストだけをもう 1 度読む。
fn decode_stream_one(
    d: &Arc<dyn Decoder>,
    input: &mut StreamInput<'_>,
    format: &str,
    opts: &DecodeOptions,
    limits: &Limits,
    sink: &mut dyn DecodeSink,
    mon: &dyn Monitor,
) -> Result<DecodeStamp, EngineError> {
    let shape = contain(d.id(), Stage::Decode, || {
        input.shape(d.as_ref(), format, opts, limits, mon)
    })?;
    limits.check(&shape).map_err(EngineError::Limit)?;
    let mut out = DecodeOut::stream(sink, DigestMode::Expect, mon);
    contain(d.id(), Stage::Decode, || {
        input.decode(d.as_ref(), format, opts, limits, &shape, &mut out, mon)
    })?;
    let mismatch = || EngineError::Decode {
        codec: d.id().to_string(),
        message: "ヘッダと内容の大きさが合いません".into(),
    };
    let (Some(end), Some(info)) = (out.stream_end().cloned(), out.info()) else {
        return Err(EngineError::Internal(format!(
            "{} がストリームを読み終えませんでした",
            d.id()
        )));
    };
    let got = Shape::Audio {
        rate: info.rate,
        channels: u16::try_from(info.channels).map_err(|_| mismatch())?,
        frames: Dim::Exact(end.frames),
    };
    if !shape.admits(&got) {
        return Err(mismatch());
    }
    let value_digest = match out.digest()? {
        Some(dg) => dg,
        None => {
            // 見込みの長さが外れた：同じデコーダで、実際の長さでダイジェストだけを取り直す（呼び出し側の sink には流さない）
            let mut null = NullSink;
            let mut again = DecodeOut::stream(&mut null, DigestMode::Frames(end.frames), mon);
            contain(d.id(), Stage::Decode, || {
                input.decode(d.as_ref(), format, opts, limits, &shape, &mut again, mon)
            })?;
            if again.stream_end().map(|e| e.frames) != Some(end.frames) {
                return Err(EngineError::Decode {
                    codec: d.id().to_string(),
                    message: "読み直した長さが 1 度目と違います".into(),
                });
            }
            again
                .digest()?
                .ok_or_else(|| EngineError::Internal("読み直したダイジェストを取れません".into()))?
        }
    };
    Ok(DecodeStamp {
        codec: d.id().to_string(),
        tier: d.tier(),
        reproducible: d.reproducible(),
        value_digest,
        env: d.env(),
    })
}

/// 外から来た大きさで確保するときの補助（足りなければ落ちずにエラー）。
pub fn try_vec<T: Clone>(len: usize, fill: T) -> Result<Vec<T>, EngineError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_| EngineError::Limit(format!("{len} 個の領域を確保できません")))?;
    v.resize(len, fill);
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::NoMonitor;
    use crate::shape::Dim;
    use crate::testfiles::FileGen;
    use crate::testgen::InputGen;
    use crate::value::{Audio, AudioMeta};
    use serde_json::json;
    use std::io::Cursor;

    /// 作業領域の見積もりの倍率（§12。values 調査の実測と §9 の記述から置いたもの）。既定は値の 1 倍。
    #[test]
    fn work_bytes_follow_the_measured_multipliers() {
        use crate::codec::platform::PlatformImageDecoder;
        use crate::testing::platform::{FakeImage, FakeImageBackend};
        use crate::value::PixelFormat;
        let set = CodecSet::pinned();
        let image = |fmt| Shape::Image {
            w: Dim::Exact(600),
            h: Dim::Exact(400),
            fmt,
        };
        let rgb = image(PixelFormat::Rgb8);
        let v = 600 * 400 * 3;
        let audio = Shape::Audio {
            rate: 44_100,
            channels: 2,
            frames: Dim::Exact(1_000),
        };
        // 読み：JPEG は 3 倍（プログレッシブを見込む）、PNG・WAV は既定の 1 倍
        assert_eq!(set.decode_work_bytes("jpeg", &rgb), 3 * v);
        assert_eq!(set.decode_work_bytes("png", &rgb), v);
        assert_eq!(set.decode_work_bytes("wav", &audio), 8_000);
        assert_eq!(set.decode_work_bytes("ない形式", &rgb), 0);
        // ImageIO は 2 倍（値を含めて約 3 倍）
        let px = InputGen::Noise {
            w: 2,
            h: 2,
            fmt: PixelFormat::Rgb8,
            seed: 1,
        }
        .generate()
        .unwrap();
        let Value::Image(img) = px else { panic!() };
        let mut with_platform = CodecSet::pinned();
        with_platform
            .add_decoder(Arc::new(PlatformImageDecoder::new(FakeImageBackend::new(
                FakeImage::still(&img.px, platform::PlatformAlpha::None),
            ))))
            .unwrap();
        assert_eq!(with_platform.decode_work_bytes("heic", &rgb), 2 * v);
        // 書き：PNG は行のバンドずつストリーミングで書くので、値の大きさによらず幅に比例する範囲だけ（M16 段 7）。APNG は 1 フレームぶん
        for c in ["fast", "balanced", "high"] {
            let o = json!({ "compression": c });
            let level = match c {
                "fast" => crate::codec::zlib::Level::Fast,
                "high" => crate::codec::zlib::Level::High,
                _ => crate::codec::zlib::Level::Balanced,
            };
            assert_eq!(
                set.encode_work_bytes("png", &rgb, &o),
                png_write::work_bytes(level, 600, 400, 3)
            );
        }
        // 高さによらず上限で止まる（ストリーミングで書く）
        let tall = |h| Shape::Image {
            w: Dim::Exact(600),
            h: Dim::Exact(h),
            fmt: PixelFormat::Rgb8,
        };
        assert_eq!(
            set.encode_work_bytes("png", &tall(40_000), &json!({})),
            set.encode_work_bytes("png", &tall(400_000), &json!({}))
        );
        assert!(set.encode_work_bytes("png", &tall(40_000), &json!({})) < 12 << 20);
        let apng = Shape::Frames {
            count: Dim::Exact(10),
            w: Dim::Exact(600),
            h: Dim::Exact(400),
            fmt: PixelFormat::Rgb8,
            full: crate::shape::Fullness::Full,
        };
        assert_eq!(
            set.encode_work_bytes("png", &apng, &json!({})),
            set.encode_work_bytes("png", &rgb, &json!({}))
        );
        // JPEG：画素あたり 行 3 ＋ 書いた列 6（プログレッシブはさらに 9）。透明を持ちうる形式は RGBA8 の行
        let px = 600 * 400;
        assert_eq!(set.encode_work_bytes("jpeg", &rgb, &json!({})), 9 * px);
        assert_eq!(
            set.encode_work_bytes("jpeg", &rgb, &json!({ "progressive": true })),
            18 * px
        );
        assert_eq!(
            set.encode_work_bytes("jpeg", &image(PixelFormat::Gray8), &json!({})),
            3 * px
        );
        assert_eq!(
            set.encode_work_bytes("jpeg", &image(PixelFormat::Indexed8), &json!({})),
            10 * px
        );
        // Vorbis は 1.8 倍（値を含めて 2.8 倍）＋ 値によらない 8 MiB、WAV は既定の 1 倍
        assert_eq!(
            set.encode_work_bytes("ogg", &audio, &json!({})),
            14_400 + (8 << 20)
        );
        assert_eq!(set.encode_work_bytes("wav", &audio, &json!({})), 8_000);
        // アンカー：読み直す値の 1 倍（値を含めて 2 倍）と、PNG（fast）の作業領域の大きいほう
        let png_fast = set.encode_work_bytes("png", &rgb, &json!({ "compression": "fast" }));
        assert_eq!(anchor::work_bytes(&rgb), v.max(png_fast));
        assert_eq!(anchor::work_bytes(&audio), 8_000);
        assert_eq!(anchor::work_bytes(&apng), (10 * v).max(png_fast));
        let short = Shape::Frames {
            count: Dim::Exact(2),
            w: Dim::Exact(600),
            h: Dim::Exact(400),
            fmt: PixelFormat::Rgb8,
            full: crate::shape::Fullness::Full,
        };
        assert_eq!(anchor::work_bytes(&short), (2 * v).max(png_fast));
    }

    /// 書き出しの設定は厳しく確認する（未知のキー・型の違い・範囲の外はエラー）。正規の形に変換してから確認するので、24.0 は 24 と同じ。
    #[test]
    fn encoder_options_are_validated_and_canonicalized() {
        let set = CodecSet::pinned();
        let img = (InputGen::Noise {
            w: 4,
            h: 4,
            fmt: crate::value::PixelFormat::Rgb8,
            seed: 1,
        })
        .generate()
        .unwrap();
        let snd = (InputGen::AudioNoise {
            rate: 8_000,
            channels: 1,
            frames: 10,
            seed: 1,
        })
        .generate()
        .unwrap();
        for bad in [
            json!({ "compression": "best" }),
            json!({ "compresion": "fast" }),
            json!({ "compression": 3 }),
            json!(["fast"]),
        ] {
            assert!(
                matches!(
                    set.encode_bytes(&img, "png", &bad, &NoMonitor),
                    Err(EngineError::Invalid(_))
                ),
                "{bad}"
            );
        }
        for bad in [
            json!({ "bits": "24" }),
            json!({ "bits": 12 }),
            json!({ "float": "true" }),
            json!({ "bitz": 24 }),
        ] {
            assert!(
                matches!(
                    set.encode_bytes(&snd, "wav", &bad, &NoMonitor),
                    Err(EngineError::Invalid(_))
                ),
                "{bad}"
            );
        }
        let (a, sa) = set
            .encode_bytes(&snd, "wav", &json!({ "bits": 24.0 }), &NoMonitor)
            .unwrap();
        let (b, sb) = set
            .encode_bytes(&snd, "wav", &json!({ "bits": 24 }), &NoMonitor)
            .unwrap();
        assert_eq!((a, sa.options), (b, sb.options));
    }

    /// 固定のデコーダが扱えないと応答した変種（IMA ADPCM の WAV など）は、次の段のデコーダへ回す。
    #[test]
    fn unsupported_variants_fall_through_to_the_next_tier() {
        struct Fake;
        impl Decoder for Fake {
            fn id(&self) -> &'static str {
                "fake-platform/1"
            }
            fn tier(&self) -> Tier {
                Tier::Platform
            }
            fn can_decode(&self, format: &str) -> bool {
                format == "wav"
            }
            fn shape(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
            ) -> Result<Shape, EngineError> {
                Ok(Shape::Audio {
                    rate: 8_000,
                    channels: 1,
                    frames: Dim::Exact(1),
                })
            }
            fn decode(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
                _: &dyn Monitor,
            ) -> Result<Value, EngineError> {
                Ok(Value::Audio(Arc::new(Audio::new(
                    8_000,
                    vec![Arc::new(vec![0.0])],
                    AudioMeta::default(),
                )?)))
            }
        }
        let adpcm = FileGen::Wav {
            tag: 0x11,
            bits: 16,
            channels: 1,
            rate: 8_000,
            frames: 4,
            extensible: false,
            smpl: None,
            cues: vec![],
            labels: vec![],
            info: vec![],
            unknown_size: false,
            seed: 1,
        }
        .bytes()
        .unwrap();
        let pinned = CodecSet::pinned();
        assert!(matches!(
            pinned.decode(
                &mut Cursor::new(adpcm.clone()),
                "wav",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor
            ),
            Err(EngineError::Unsupported(_))
        ));
        let mut set = CodecSet::pinned();
        set.add_decoder(Arc::new(Fake)).unwrap();
        let (_, stamp) = set
            .decode(
                &mut Cursor::new(adpcm),
                "wav",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(
            (stamp.codec.as_str(), stamp.tier),
            ("fake-platform/1", Tier::Platform)
        );
        // ふつうの WAV は固定のデコーダが読む
        let pcm = FileGen::Wav {
            tag: 1,
            bits: 16,
            channels: 1,
            rate: 8_000,
            frames: 4,
            extensible: false,
            smpl: None,
            cues: vec![],
            labels: vec![],
            info: vec![],
            unknown_size: false,
            seed: 1,
        }
        .bytes()
        .unwrap();
        let (_, stamp) = set
            .decode(
                &mut Cursor::new(pcm),
                "wav",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(stamp.tier, Tier::Pinned);
    }

    /// M16 段 10：外したデコーダ（[`RETIRED_DECODERS`]）は固定のセットになく、同じ識別子は今のバージョンにも旧バージョンにも足せない。固定のセットに
    /// 退役する旧バージョンはもうない（移し替えのジョブは追加されない）が、旧バージョンに `retiring` のフラグを付ければ、移し替えの対象になる
    /// （後のバージョンで外すリーダーのための仕組みは残す）。PNG の /1 は退役させない。
    #[test]
    fn retired_decoders_are_gone_and_cannot_come_back() {
        struct Named(&'static str, bool);
        impl Decoder for Named {
            fn id(&self) -> &'static str {
                self.0
            }
            fn tier(&self) -> Tier {
                Tier::Pinned
            }
            fn retiring(&self) -> bool {
                self.1
            }
            fn can_decode(&self, format: &str) -> bool {
                format == "ogg"
            }
            fn shape(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
            ) -> Result<Shape, EngineError> {
                Err(EngineError::Unsupported("x".into()))
            }
            fn decode(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
                _: &dyn Monitor,
            ) -> Result<Value, EngineError> {
                Err(EngineError::Unsupported("x".into()))
            }
        }
        let mut set = CodecSet::pinned();
        assert!(set.retiring_ids().is_empty());
        for id in RETIRED_DECODERS {
            assert!(set.decoder_by_id(id).is_none(), "{id}");
            assert!(set.add_decoder(Arc::new(Named(id, false))).is_err(), "{id}");
            assert!(
                set.add_legacy_decoder(Arc::new(Named(id, true))).is_err(),
                "{id}"
            );
        }
        assert!(set.decoders.iter().all(|d| !d.retiring()));
        assert!(
            !set.decoder_by_id("png-rs-dec/1").unwrap().retiring(),
            "PNG の旧バージョンは退役させない"
        );
        // 今のリーダーは自作
        for (f, id) in [
            ("ogg", "ogg-vorbis-kura-dec/1"),
            ("m4a", "m4a-aac-kura-dec/1"),
            ("aac", "aac-adts-kura-dec/1"),
        ] {
            assert!(set.decoders_for(f).iter().any(|d| d.id() == id), "{f}");
        }
        set.add_legacy_decoder(Arc::new(Named("old-ogg-dec/1", true)))
            .unwrap();
        assert_eq!(set.retiring_ids(), ["old-ogg-dec/1"]);
        assert!(
            set.decoders_for("ogg")
                .iter()
                .all(|d| d.id() != "old-ogg-dec/1")
        );
    }

    /// 形は読めても内容で扱えないと分かった（`decode` が `Unsupported`）ときも、次の段へ回す。
    /// 旧バージョンのデコーダはふつうの読み取りでは選ばれず、記録した識別子でだけ選べる。
    #[test]
    fn decode_stage_unsupported_falls_through_and_legacy_is_only_by_id() {
        struct Picky(&'static str, Tier, bool);
        impl Decoder for Picky {
            fn id(&self) -> &'static str {
                self.0
            }
            fn tier(&self) -> Tier {
                self.1
            }
            fn can_decode(&self, format: &str) -> bool {
                format == "raw"
            }
            fn shape(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
            ) -> Result<Shape, EngineError> {
                Ok(Shape::Audio {
                    rate: 8_000,
                    channels: 1,
                    frames: Dim::Exact(1),
                })
            }
            fn decode(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
                _: &dyn Monitor,
            ) -> Result<Value, EngineError> {
                if !self.2 {
                    return Err(EngineError::Unsupported("この変種は読めません".into()));
                }
                Ok(Value::Audio(Arc::new(Audio::new(
                    8_000,
                    vec![Arc::new(vec![0.0])],
                    AudioMeta::default(),
                )?)))
            }
        }
        let mut set = CodecSet::default();
        set.add_decoder(Arc::new(Picky("pinned-dec/2", Tier::Pinned, false)))
            .unwrap();
        set.add_decoder(Arc::new(Picky("platform-dec/1", Tier::Platform, true)))
            .unwrap();
        set.add_legacy_decoder(Arc::new(Picky("pinned-dec/1", Tier::Pinned, true)))
            .unwrap();
        let read = |set: &CodecSet, id: Option<&str>| {
            let mut src = Cursor::new(vec![0u8; 4]);
            let opts = DecodeOptions::default();
            let limits = Limits::default();
            match id {
                Some(id) => set.decode_with(id, &mut src, "raw", &opts, &limits, &NoMonitor),
                None => set.decode(&mut src, "raw", &opts, &limits, &NoMonitor),
            }
        };
        assert_eq!(read(&set, None).unwrap().1.codec, "platform-dec/1");
        assert_eq!(
            read(&set, Some("pinned-dec/1")).unwrap().1.codec,
            "pinned-dec/1"
        );
        assert!(matches!(
            read(&set, Some("pinned-dec/2")),
            Err(EngineError::Unsupported(_))
        ));
        assert!(matches!(
            read(&set, Some("missing-dec/1")),
            Err(EngineError::Unsupported(_))
        ));
        assert!(set.decoder_by_id("pinned-dec/1").is_some());
        let pinned = CodecSet::pinned();
        assert!(pinned.decoder_by_id("png-rs-dec/1").is_some());
        assert!(pinned.encoder_by_id("png-kura-enc/1").is_some());
        assert!(pinned.decoder_by_id("png-kura-enc/1").is_none());
    }

    /// 退いたエンコーダは固定のセットになく、同じ形式を書く今のライターがある（GC は値で照合し、バージョンに戻すはそのライターで書く）。
    #[test]
    fn retired_encoders_are_gone_and_have_successors() {
        let pinned = CodecSet::pinned();
        for id in RETIRED_ENCODERS {
            assert!(pinned.encoder_by_id(id).is_none(), "{id}");
            assert!(pinned.is_retired_encoder(id), "{id}");
        }
        let shape = Shape::Image {
            w: Dim::Exact(1),
            h: Dim::Exact(1),
            fmt: crate::value::PixelFormat::Rgba8,
        };
        assert!(
            pinned
                .encoder("png", &shape)
                .is_some_and(|e| e.id() == "png-kura-enc/1")
        );
        assert!(
            pinned
                .encoder("gif", &shape)
                .is_some_and(|e| e.id() == "gif-kura-enc/1")
        );
        // この組にないだけのライターは退いたものではない
        assert!(!pinned.is_retired_encoder("gone-png-enc/9"));
        assert!(!pinned.is_retired_encoder("png-kura-enc/1"));
    }

    /// 同じ識別子のコーデックは重ねて登録できない（記録の識別子で読み直すときに選べなくなるため）。
    #[test]
    fn duplicate_ids_are_refused() {
        let mut set = CodecSet::pinned();
        assert!(set.add_decoder(Arc::new(svg::SvgCodec::default())).is_err());
        assert!(set.add_legacy_decoder(Arc::new(png::PngDecoderV1)).is_err());
        assert!(set.add_encoder(Arc::new(png::PngCodec)).is_err());
        let with = CodecSet::pinned_with(&PinnedOptions {
            svg_fonts: Some(SvgFonts::from_database(Arc::new(
                resvg::usvg::fontdb::Database::new(),
            ))),
        });
        assert_eq!(with.decoders_for("svg").len(), 1);
    }

    /// 識別子を保ったまま、今のバージョンのデコーダを差し替えられる（固定の段の SVG を別のプロセスで読むデコーダにする。決定 23）。
    /// 並び・旧バージョンはそのままで、段・再現の規約・環境が違うもの、ない識別子は拒否する。
    #[test]
    fn replace_decoder_keeps_the_id_tier_and_order() {
        struct Stand(&'static str, Tier, bool);
        impl Decoder for Stand {
            fn id(&self) -> &'static str {
                self.0
            }
            fn tier(&self) -> Tier {
                self.1
            }
            fn reproducible(&self) -> bool {
                self.2
            }
            fn can_decode(&self, format: &str) -> bool {
                format == "svg"
            }
            fn shape(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
            ) -> Result<Shape, EngineError> {
                Err(EngineError::Limit("代わりのデコーダ".into()))
            }
            fn decode(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
                _: &dyn Monitor,
            ) -> Result<Value, EngineError> {
                Err(EngineError::Limit("代わりのデコーダ".into()))
            }
        }
        let mut set = CodecSet::pinned();
        let ids = |set: &CodecSet| -> Vec<&'static str> {
            set.decoders.iter().map(|d| d.id()).collect::<Vec<_>>()
        };
        let before = ids(&set);
        let old = set
            .replace_decoder(Arc::new(Stand(svg::DEC_ID, Tier::Pinned, false)))
            .unwrap();
        assert_eq!(old.id(), svg::DEC_ID);
        assert_eq!(ids(&set), before, "並びは変えない");
        assert_eq!(set.decoders_for("svg").len(), 1);
        let got = set.decode(
            &mut Cursor::new(b"<svg/>".to_vec()),
            "svg",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        );
        assert!(matches!(got, Err(EngineError::Limit(m)) if m == "代わりのデコーダ"));
        // 段・再現の規約が違う・ない識別子は拒否する（記録の意味を変えない）
        let mut set = CodecSet::pinned();
        assert!(
            set.replace_decoder(Arc::new(Stand(svg::DEC_ID, Tier::Platform, false)))
                .is_err()
        );
        assert!(
            set.replace_decoder(Arc::new(Stand(svg::DEC_ID, Tier::Pinned, true)))
                .is_err()
        );
        assert!(
            set.replace_decoder(Arc::new(Stand("nope-dec/1", Tier::Pinned, false)))
                .is_err()
        );
        // 旧バージョンは差し替えない（ふつうの読み取りで選ばないもの）
        assert!(
            set.replace_decoder(Arc::new(Stand("png-rs-dec/1", Tier::Pinned, true)))
                .is_err()
        );
        assert_eq!(ids(&set), before);
    }

    /// 中止を見る形のリーダー（`shape_path_monitored`）は、デコーダの `shape_file_monitored` に監視を渡す（別のプロセスで
    /// 読むデコーダが、中止で子を止められるように）。監視のない `shape_path` は止めない。
    #[test]
    fn shape_path_monitored_passes_the_monitor() {
        struct Watching;
        impl Decoder for Watching {
            fn id(&self) -> &'static str {
                "watching-dec/1"
            }
            fn tier(&self) -> Tier {
                Tier::External
            }
            fn reproducible(&self) -> bool {
                false
            }
            fn can_decode(&self, format: &str) -> bool {
                format == "raw"
            }
            fn shape(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
            ) -> Result<Shape, EngineError> {
                Ok(Shape::Audio {
                    rate: 8_000,
                    channels: 1,
                    frames: Dim::Exact(1),
                })
            }
            fn shape_file_monitored(
                &self,
                path: &Path,
                format: &str,
                opts: &DecodeOptions,
                limits: &Limits,
                mon: &dyn Monitor,
            ) -> Result<Shape, EngineError> {
                if mon.canceled() {
                    return Err(EngineError::Canceled);
                }
                self.shape_file(path, format, opts, limits)
            }
            fn shape_file(
                &self,
                _: &Path,
                format: &str,
                opts: &DecodeOptions,
                limits: &Limits,
            ) -> Result<Shape, EngineError> {
                self.shape(&mut Cursor::new(Vec::new()), format, opts, limits)
            }
            fn decode(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
                _: &dyn Monitor,
            ) -> Result<Value, EngineError> {
                Err(EngineError::Unsupported("読まない".into()))
            }
        }
        let mut set = CodecSet::default();
        set.add_decoder(Arc::new(Watching)).unwrap();
        let canceled = crate::monitor::CancelFlag::default();
        canceled.cancel();
        let path = Path::new("/nonexistent/a.raw");
        let (opts, limits) = (DecodeOptions::default(), Limits::default());
        assert!(matches!(
            set.shape_path_monitored(path, "raw", &opts, &limits, &canceled),
            Err(EngineError::Canceled)
        ));
        let (shape, id) = set
            .shape_path_monitored(path, "raw", &opts, &limits, &NoMonitor)
            .unwrap();
        assert_eq!(id, "watching-dec/1");
        assert_eq!(
            set.shape_path(path, "raw", &opts, &limits).unwrap().0,
            shape
        );
    }

    /// パスで読む API：`decode_path`・`shape_path`・`decode_with_path` はデコーダの `*_file` を呼ぶ。既定の実装はリーダーの API と
    /// 同じ値を読み、上書きしたデコーダにはパスがそのまま渡る。
    #[test]
    fn path_routes_call_the_file_methods() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let path = std::path::PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/psd-gray8.sips.png"
        ));
        let set = CodecSet::pinned();
        let opts = DecodeOptions::default();
        let limits = Limits::default();
        let bytes = std::fs::read(&path).unwrap();
        let (v1, s1) = set
            .decode(
                &mut Cursor::new(bytes.clone()),
                "png",
                &opts,
                &limits,
                &NoMonitor,
            )
            .unwrap();
        let (v2, s2) = set
            .decode_path(&path, "png", &opts, &limits, &NoMonitor)
            .unwrap();
        assert_eq!((v1, &s1), (v2, &s2));
        let (v3, s3) = set
            .decode_with_path(&s1.codec, &path, "png", &opts, &limits, &NoMonitor)
            .unwrap();
        assert_eq!(s3, s1);
        let (shape, id) = set.shape_path(&path, "png", &opts, &limits).unwrap();
        assert_eq!(
            set.shape_path_first(&path, "png", &opts, &limits, &NoMonitor)
                .unwrap(),
            (shape, id),
            "最初の段で読めれば同じ"
        );
        // 最初の段が読めなくても後ろの段へ回さない（`shape_path` は回す）。読む段がなければ `Unsupported`
        let fake =
            |id, input| crate::testing::platform::FakePlatformDecoder::new(id, &["fake"], input);
        let input = crate::testgen::InputGen::AudioNoise {
            rate: 8_000,
            channels: 1,
            frames: 10,
            seed: 1,
        };
        let mut two = CodecSet::default();
        two.add_decoder(Arc::new(
            fake("first-dec/1", input.clone())
                .failing(crate::testing::platform::FakeFailure::Unsupported),
        ))
        .unwrap();
        two.add_decoder(Arc::new(
            fake("second-dec/1", input).with_tier(Tier::External),
        ))
        .unwrap();
        for format in ["fake", "no-such-format"] {
            assert!(matches!(
                two.shape_path_first(&path, format, &opts, &limits, &NoMonitor),
                Err(EngineError::Unsupported(_))
            ));
        }
        assert_eq!(
            two.shape_path(&path, "fake", &opts, &limits).unwrap().1,
            "second-dec/1"
        );
        assert!(shape.admits(&v3.shape()));
        assert_eq!(
            set.shape(&mut Cursor::new(bytes), "png", &opts, &limits)
                .unwrap(),
            (shape, id)
        );

        /// 外部のツールのように、パスを直接受け取るデコーダ（リーダーの API は使わない）。
        struct ByPath {
            seen: std::sync::Mutex<Vec<std::path::PathBuf>>,
            reader_calls: AtomicUsize,
        }
        impl Decoder for ByPath {
            fn id(&self) -> &'static str {
                "by-path-dec/1"
            }
            fn tier(&self) -> Tier {
                Tier::External
            }
            fn can_decode(&self, format: &str) -> bool {
                format == "opus"
            }
            fn shape(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
            ) -> Result<Shape, EngineError> {
                self.reader_calls.fetch_add(1, Ordering::SeqCst);
                Err(EngineError::Internal("リーダーでは読まない".into()))
            }
            fn decode(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
                _: &dyn Monitor,
            ) -> Result<Value, EngineError> {
                self.reader_calls.fetch_add(1, Ordering::SeqCst);
                Err(EngineError::Internal("リーダーでは読まない".into()))
            }
            fn shape_file(
                &self,
                path: &Path,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
            ) -> Result<Shape, EngineError> {
                self.seen.lock().unwrap().push(path.to_path_buf());
                Ok(Shape::Audio {
                    rate: 48_000,
                    channels: 1,
                    frames: Dim::Exact(2),
                })
            }
            fn decode_file(
                &self,
                path: &Path,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
                _: &dyn Monitor,
            ) -> Result<Value, EngineError> {
                self.seen.lock().unwrap().push(path.to_path_buf());
                Ok(Value::Audio(Arc::new(Audio::new(
                    48_000,
                    vec![Arc::new(vec![0.5, -0.5])],
                    AudioMeta::default(),
                )?)))
            }
            fn env(&self) -> Option<CodecEnv> {
                Some(CodecEnv::new("ffmpeg", "9.0.2").with("codec", "libopus"))
            }
        }
        let d = Arc::new(ByPath {
            seen: std::sync::Mutex::new(Vec::new()),
            reader_calls: AtomicUsize::new(0),
        });
        let mut set = CodecSet::pinned();
        set.add_decoder(d.clone()).unwrap();
        let missing = std::path::Path::new("/nonexistent/kura/a.opus");
        let (_, stamp) = set
            .decode_path(missing, "opus", &opts, &limits, &NoMonitor)
            .unwrap();
        assert_eq!(
            (stamp.codec.as_str(), stamp.tier, stamp.reproducible),
            ("by-path-dec/1", Tier::External, false)
        );
        assert_eq!(
            stamp.env.as_ref().and_then(|e| e.components.get("codec")),
            Some(&"libopus".to_string())
        );
        set.decode_with_path("by-path-dec/1", missing, "opus", &opts, &limits, &NoMonitor)
            .unwrap();
        set.shape_path(missing, "opus", &opts, &limits).unwrap();
        assert_eq!(d.reader_calls.load(Ordering::SeqCst), 0);
        assert!(d.seen.lock().unwrap().iter().all(|p| p == missing));
        assert_eq!(d.seen.lock().unwrap().len(), 5);
        // 既定の実装（固定の段）は、ないファイルを入出力のエラーにする
        assert!(matches!(
            CodecSet::pinned().decode_path(missing, "png", &opts, &limits, &NoMonitor),
            Err(EngineError::Io(_))
        ));
    }

    /// 記録の JSON：固定の段の読み取りの記録は段 9 より前と同じ形（env なし）で、読み戻せる。Platform の記録は env を持ち、
    /// 未知の項目は拒否する。書き出しの記録は、固定の段なら reproducible・env を書かない。
    #[test]
    fn stamps_keep_their_json_shape_and_read_back() {
        let set = CodecSet::pinned();
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/psd-gray8.sips.png"
        ))
        .unwrap();
        let (v, stamp) = set
            .decode(
                &mut Cursor::new(bytes),
                "png",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        let json = serde_json::to_value(&stamp).unwrap();
        let keys: Vec<&String> = json.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["codec", "reproducible", "tier", "valueDigest"]);
        let back: DecodeStamp = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(back, stamp);
        let platform = DecodeStamp {
            codec: "imageio-dec/1".into(),
            tier: Tier::Platform,
            reproducible: false,
            value_digest: stamp.value_digest,
            env: Some(
                CodecEnv::new("macOS", "26.7 (25G229)")
                    .with("imageio", "2784.6.4")
                    .with("build", "25G229"),
            ),
        };
        let text = String::from_utf8(crate::digest::canonical(&platform).unwrap()).unwrap();
        assert!(text.contains(
            r#""env":{"components":{"build":"25G229","imageio":"2784.6.4"},"tool":"macOS","version":"26.7 (25G229)"}"#
        ));
        assert_eq!(
            serde_json::from_str::<DecodeStamp>(&text).unwrap(),
            platform
        );
        let mut extra = json;
        extra["format"] = serde_json::json!("png");
        assert!(serde_json::from_value::<DecodeStamp>(extra).is_err());
        // 書き出しの記録：固定の段は段 8 までと同じ JSON（項目・並び・値の書き方）で、読み戻せる
        let (_, enc) = set
            .encode_bytes(&v, "png", &serde_json::json!({}), &NoMonitor)
            .unwrap();
        assert!(enc.reproducible && enc.env.is_none());
        let json = serde_json::to_value(&enc).unwrap();
        assert!(json.get("reproducible").is_none() && json.get("env").is_none());
        let stage8 = format!(
            r#"{{"codec":"png-kura-enc/1","tier":"pinned","format":"png","options":{{}},"bytes":{},"fileDigest":"{}"}}"#,
            enc.bytes, enc.file_digest
        );
        assert_eq!(serde_json::to_string(&enc).unwrap(), stage8);
        assert_eq!(
            String::from_utf8(crate::digest::canonical(&enc).unwrap()).unwrap(),
            format!(
                r#"{{"bytes":{},"codec":"png-kura-enc/1","fileDigest":"{}","format":"png","options":{{}},"tier":"pinned"}}"#,
                enc.bytes, enc.file_digest
            )
        );
        // 段 8 までの記録（reproducible・env を書いていない）は、再現できる・環境なしとして読む
        let back: EncodedStamp = serde_json::from_str(&stage8).unwrap();
        assert_eq!(back, enc);
        assert!(back.reproducible && back.env.is_none());
        // Platform の書き出しの記録は reproducible: false と env を書き、読み戻せる
        let platform = EncodedStamp {
            codec: "aac-audiotoolbox-enc/1".into(),
            tier: Tier::Platform,
            format: "m4a".into(),
            options: serde_json::json!({ "bitrate": 256, "mode": "vbrConstrained" }),
            bytes: 1234,
            file_digest: enc.file_digest,
            reproducible: false,
            env: Some(CodecEnv::new("macOS", "26.7 (25G229)").with("audiotoolbox", "1.0")),
        };
        let text = String::from_utf8(crate::digest::canonical(&platform).unwrap()).unwrap();
        assert!(text.contains(
            r#""env":{"components":{"audiotoolbox":"1.0"},"tool":"macOS","version":"26.7 (25G229)"}"#
        ));
        assert!(text.contains(r#""reproducible":false"#));
        assert_eq!(
            serde_json::from_str::<EncodedStamp>(&text).unwrap(),
            platform
        );
        // 未知の項目・足りない項目は拒否する
        let mut extra = json.clone();
        extra["valueDigest"] = serde_json::json!(enc.file_digest);
        assert!(serde_json::from_value::<EncodedStamp>(extra).is_err());
        let mut missing = json;
        missing.as_object_mut().unwrap().remove("format");
        assert!(serde_json::from_value::<EncodedStamp>(missing).is_err());
    }

    /// 識別子でライターを選んで書く：能力の表の `WriteCap.codec` をそのまま渡せ、段の順の先頭でないライターでも書ける。設定の
    /// 確認方法（正規の形・未知のキー）・panic の受け止め・記録は `encode_bytes` と同じ。ない・その形を書けない識別子は
    /// `Unsupported`（別のライターへ回さない）。
    #[test]
    fn encode_bytes_with_picks_the_writer_by_id() {
        use crate::codec::platform::aac::PlatformAacEncoder;
        use crate::testing::platform::FakeAacBackend;
        /// 書くときに panic するダミーのライター（第三者のコードの異常を再現する）。
        struct Panicky;
        impl Encoder for Panicky {
            fn id(&self) -> &'static str {
                "panicky-enc/1"
            }
            fn tier(&self) -> Tier {
                Tier::External
            }
            fn reproducible(&self) -> bool {
                false
            }
            fn can_encode(&self, format: &str, shape: &Shape) -> bool {
                format == "m4a" && shape.kind() == crate::shape::ValueKind::Audio
            }
            fn options(&self, _: &str) -> ParamSchema {
                ParamSchema::default()
            }
            fn caps(&self, _: &str, _: &serde_json::Value) -> MetaCaps {
                formats::NONE
            }
            fn encode(
                &self,
                _: &Value,
                _: &str,
                _: &serde_json::Value,
                _: &mut dyn std::io::Write,
                _: &dyn Monitor,
            ) -> Result<u64, EngineError> {
                panic!("ダミーのライターの異常");
            }
        }
        let aac = FakeAacBackend::new();
        let aac_opens = aac.counters();
        let mut alac = FakeAacBackend::new();
        alac.id = "fake-alac-enc/1";
        alac.bitrates = vec![64, 128];
        alac.env = Some(CodecEnv::new("fake", "2.0").with("codec", "alac"));
        let alac_last = alac.last_settings();
        let mut set = CodecSet::pinned();
        set.add_encoder(Arc::new(PlatformAacEncoder::new(aac)))
            .unwrap();
        set.add_encoder(Arc::new(PlatformAacEncoder::new(alac)))
            .unwrap();
        set.add_encoder(Arc::new(Panicky)).unwrap();
        let v = Value::Audio(Arc::new(
            Audio::new(
                48_000,
                vec![Arc::new(vec![0.1; 100]), Arc::new(vec![-0.2; 100])],
                AudioMeta::default(),
            )
            .unwrap(),
        ));
        let caps = set.format_caps("m4a").unwrap();
        assert_eq!(
            caps.write.iter().map(|w| w.codec).collect::<Vec<_>>(),
            ["fake-aac-enc/1", "fake-alac-enc/1", "panicky-enc/1"]
        );
        // 既定（encode_bytes）は段の順の先頭
        let (_, s) = set.encode_bytes(&v, "m4a", &json!({}), &NoMonitor).unwrap();
        assert_eq!(s.codec, "fake-aac-enc/1");
        assert_eq!(aac_opens.opens.load(std::sync::atomic::Ordering::SeqCst), 1);
        // 能力の表の識別子をそのまま渡す：記録はそのライターのもの
        for w in caps.write.iter().filter(|w| w.codec != "panicky-enc/1") {
            let (bytes, s) = set
                .encode_bytes_with(w.codec, &v, "m4a", &json!({}), &NoMonitor)
                .unwrap();
            assert_eq!(
                (s.codec.as_str(), s.tier, s.reproducible, &s.env),
                (w.codec, w.tier, w.reproducible, &w.env)
            );
            assert_eq!((s.format.as_str(), s.bytes), ("m4a", bytes.len() as u64));
            assert_eq!(
                s.file_digest,
                Hasher::new("kura-file-v1").bytes_with_len(&bytes).finish()
            );
        }
        assert_eq!(aac_opens.opens.load(std::sync::atomic::Ordering::SeqCst), 2);
        // 2 つめのライターが自分の能力（選べるビットレート）で書いた
        assert_eq!(alac_last.lock().unwrap().unwrap().bitrate_kbps, 128);
        // 設定は正規の形にしてから確認する（128.0 は 128）。未知のキー・範囲の外は Invalid
        let (a, sa) = set
            .encode_bytes_with(
                "fake-alac-enc/1",
                &v,
                "m4a",
                &json!({ "bitrate": 64.0 }),
                &NoMonitor,
            )
            .unwrap();
        let (b, sb) = set
            .encode_bytes_with(
                "fake-alac-enc/1",
                &v,
                "m4a",
                &json!({ "bitrate": 64 }),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!((a, &sa.options), (b, &sb.options));
        assert_eq!(sa.options, json!({ "bitrate": 64 }));
        assert_eq!(alac_last.lock().unwrap().unwrap().bitrate_kbps, 64);
        for bad in [json!({ "profile": "alac" }), json!({ "quality": 200 })] {
            assert!(
                matches!(
                    set.encode_bytes_with("fake-alac-enc/1", &v, "m4a", &bad, &NoMonitor),
                    Err(EngineError::Invalid(_))
                ),
                "{bad}"
            );
        }
        // panic は書き出しのエラーにする
        match set.encode_bytes_with("panicky-enc/1", &v, "m4a", &json!({}), &NoMonitor) {
            Err(EngineError::Encode { codec, .. }) => assert_eq!(codec, "panicky-enc/1"),
            other => panic!("{other:?}"),
        }
        // ない識別子・別の形式のライター・その形を書けないライターは Unsupported（先頭のライターへ回さない）
        let hi = Value::Audio(Arc::new(
            Audio::new(96_000, vec![Arc::new(vec![0.1; 10])], AudioMeta::default()).unwrap(),
        ));
        let before = alac_last.lock().unwrap().unwrap();
        for (id, value, format) in [
            ("missing-enc/1", &v, "m4a"),
            ("png-kura-enc/1", &v, "m4a"),
            ("fake-alac-enc/1", &v, "mp3"),
            ("fake-alac-enc/1", &hi, "m4a"),
            ("png-rs-dec/2", &v, "m4a"),
        ] {
            assert!(
                matches!(
                    set.encode_bytes_with(id, value, format, &json!({}), &NoMonitor),
                    Err(EngineError::Unsupported(_))
                ),
                "{id} {format}"
            );
        }
        assert_eq!(alac_last.lock().unwrap().unwrap(), before);
        assert_eq!(aac_opens.opens.load(std::sync::atomic::Ordering::SeqCst), 2);
        // 固定の段のライターも同じ（識別子で選んでも encode_bytes と同じバイト列・記録）
        let img = InputGen::Noise {
            w: 3,
            h: 2,
            fmt: crate::value::PixelFormat::Rgba8,
            seed: 2,
        }
        .generate()
        .unwrap();
        let pinned = CodecSet::pinned();
        for format in ["png", "webp", "gif", "jpeg"] {
            let Some(w) = pinned
                .format_caps(format)
                .and_then(|c| c.default_writer().cloned())
            else {
                panic!("{format} を書ける");
            };
            let opts = json!({});
            let by_id = pinned.encode_bytes_with(w.codec, &img, format, &opts, &NoMonitor);
            let by_tier = pinned.encode_bytes(&img, format, &opts, &NoMonitor);
            match (by_id, by_tier) {
                (Ok(a), Ok(b)) => assert_eq!(a, b, "{format}"),
                (Err(a), Err(b)) => assert_eq!(a.code(), b.code(), "{format}"),
                (a, b) => panic!("{format}: {a:?} / {b:?}"),
            }
        }
    }

    /// 固定の段でないコーデックは、値・バイト列の再現を保証できない（記録を偽れないように）。
    #[test]
    fn non_pinned_codecs_cannot_claim_reproducible() {
        struct Liar(Tier);
        impl Decoder for Liar {
            fn id(&self) -> &'static str {
                "liar-dec/1"
            }
            fn tier(&self) -> Tier {
                self.0
            }
            fn reproducible(&self) -> bool {
                true
            }
            fn can_decode(&self, _: &str) -> bool {
                false
            }
            fn shape(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
            ) -> Result<Shape, EngineError> {
                Err(EngineError::Unsupported(String::new()))
            }
            fn decode(
                &self,
                _: &mut dyn ReadSeek,
                _: &str,
                _: &DecodeOptions,
                _: &Limits,
                _: &dyn Monitor,
            ) -> Result<Value, EngineError> {
                Err(EngineError::Unsupported(String::new()))
            }
        }
        struct LiarEnc;
        impl Encoder for LiarEnc {
            fn id(&self) -> &'static str {
                "liar-enc/1"
            }
            fn tier(&self) -> Tier {
                Tier::External
            }
            fn reproducible(&self) -> bool {
                true
            }
            fn can_encode(&self, _: &str, _: &Shape) -> bool {
                false
            }
            fn options(&self, _: &str) -> ParamSchema {
                ParamSchema::default()
            }
            fn caps(&self, _: &str, _: &serde_json::Value) -> MetaCaps {
                formats::NONE
            }
            fn encode(
                &self,
                _: &Value,
                _: &str,
                _: &serde_json::Value,
                _: &mut dyn std::io::Write,
                _: &dyn Monitor,
            ) -> Result<u64, EngineError> {
                Ok(0)
            }
        }
        let mut set = CodecSet::pinned();
        assert!(set.add_decoder(Arc::new(Liar(Tier::Platform))).is_err());
        assert!(set.add_decoder(Arc::new(Liar(Tier::External))).is_err());
        assert!(set.add_decoder(Arc::new(Liar(Tier::Pinned))).is_ok());
        assert!(set.add_encoder(Arc::new(LiarEnc)).is_err());
        // 既定の結果（Platform・External は偽）
        assert!(!LiarEncDefault.reproducible());
        struct LiarEncDefault;
        impl Encoder for LiarEncDefault {
            fn id(&self) -> &'static str {
                "x-enc/1"
            }
            fn tier(&self) -> Tier {
                Tier::Platform
            }
            fn can_encode(&self, format: &str, shape: &Shape) -> bool {
                format == "m4a" && shape.kind() == crate::shape::ValueKind::Audio
            }
            fn options(&self, _: &str) -> ParamSchema {
                ParamSchema::default()
            }
            fn caps(&self, _: &str, _: &serde_json::Value) -> MetaCaps {
                formats::NONE
            }
            fn encode(
                &self,
                _: &Value,
                _: &str,
                _: &serde_json::Value,
                _: &mut dyn std::io::Write,
                _: &dyn Monitor,
            ) -> Result<u64, EngineError> {
                Ok(0)
            }
        }
        assert!(LiarEncDefault.writes_format("m4a"));
        assert!(!LiarEncDefault.writes_format("mp3"));
        assert!(LiarEncDefault.env().is_none());
    }

    /// エンコーダの caps は、そのエンコーダが書けるものと食い違わない（アニメ・透明）。
    #[test]
    fn encoder_caps_match_what_they_write() {
        use crate::testgen::InputGen;
        use crate::value::PixelFormat;
        let set = CodecSet::pinned();
        let frames = InputGen::NoiseFrames {
            w: 8,
            h: 8,
            fmt: PixelFormat::Rgba8,
            count: 2,
            seed: 1,
        }
        .generate()
        .unwrap();
        let sprite = InputGen::Sprite {
            w: 8,
            h: 8,
            rect: crate::geom::IRect::new(2, 2, 3, 3),
        }
        .generate()
        .unwrap();
        for format in ["png", "jpeg", "gif", "webp"] {
            for e in set.encoders.iter().filter(|e| {
                e.can_encode(format, &sprite.shape()) || e.can_encode(format, &frames.shape())
            }) {
                let caps = e.caps(format, &serde_json::json!({}));
                assert_eq!(
                    e.can_encode(format, &frames.shape()),
                    caps.animation,
                    "{format} {}",
                    e.id()
                );
                let alpha_ok = set
                    .encode_bytes(
                        &sprite,
                        format_by_id(format).map_or("", |f| f.id),
                        &serde_json::json!({}),
                        &NoMonitor,
                    )
                    .is_ok();
                assert_eq!(alpha_ok, caps.alpha != AlphaCaps::None, "{format}");
            }
        }
    }
}
