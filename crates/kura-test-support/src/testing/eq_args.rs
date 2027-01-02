//! ファズの対象 `eq_args`（M17 段 9。`fuzz/` の cargo-fuzz と `tests/fuzz_smoke.rs` の `eq_args`）：イコライザ（`audio.eq` v2。
//! docs/editing.md §18.5・§18.6・§18.8 の動くバンド）の引数だけを変異させて、短い音声に適用する。
//!
//! 入力のバイト列は、見出し（[`EQ_ARGS_HEADER`] バイト。[`EqArgsHead`]）と本文。本文が `{` で始まれば引数の JSON そのもの、
//! ほかは 8 バイトずつのバンド（[`EqArgsBand`]。64 個まで）から引数の JSON の本文を組み立てる（凍結した範囲の中・端・外、
//! ナイキストに対する位置、NaN・`1e999` のような JSON にない字句、型の違い、項目の省き、未知の項目、動き（[`DYNAMICS`]）を
//! 含む）。どちらも
//! 本文を生のまま 1 ノードの文書に差し込み、エンジンの読み込み（`Engine::load`）から通す（[`check_eq_text`]）。音声は
//! レート 8〜768 kHz・1〜3 チャンネル・0〜6,000 フレーム（ときどき状態の表の格子をまたぐ 65,533〜69,632 フレーム）で、
//! 形（雑音・三角波・衝撃・無音・直流・矩形・ナイキストの交番・とても小さい雑音）・大きさ・NaN と ±∞ を混ぜるかを
//! 見出しで決める。
//!
//! 確認すること（[`check_eq`]。見つけたい不具合は `Err`）：
//! - 読み込み・推論が拒否するなら、それで終わり（`Internal` は不具合）。拒否しなければ、曲線（`eq::curve`）が求まって有限で、
//!   見積もりと描画が通る。
//! - 描いた値：形が入力と同じ。有限な入力の位置は NaN にならず、利得の上限から f32 にあふれえない大きさなら有限。
//!   有限でない入力の位置は、段があれば元の値のまま（§18.5、§18.6 の P5）。
//! - 区間の切り方によらない（E18）：カーネルを 2 つの区切りで順に描いた値・組を一度に描く API・単独の区間が、実行器の描画と
//!   ビット一致。
//! - 確保のピーク（[`HeapMeter`] を渡したときだけ。cargo-fuzz の対象と `tests/eq_heap.rs` が数える確保器で測る）が、見積もり
//!   （`Engine::estimate` の描く間：作業領域 `work_bytes`・状態の表の解析・値）＋ [`EQ_HEAP_SLACK`] の内。

use std::collections::BTreeMap;
use std::sync::Arc;

use rand_chacha::rand_core::Rng;

use kura_engine::audio::state::STATE_GRID;
use kura_engine::digest::Digest;
use kura_engine::doc::{Graph, InputId};
use kura_engine::error::EngineError;
use kura_engine::monitor::NoMonitor;
use kura_engine::op::ApplyCx;
use kura_engine::ops::audio::eq::{self, EqParams, SLOPES};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::{Engine, InputValue};
use kura_engine::value::{AUDIO_CHUNK, Audio, AudioMeta, Value};

/// 確保のピークを測る API（数える確保器を持つバイナリが実装する。kura-engine は `unsafe` を書けないので、自分では数えない）。
pub trait HeapMeter: Sync {
    /// 今持っている量（バイト）。
    fn current(&self) -> u64;
    /// ピークを今の量に戻す。
    fn reset_peak(&self);
    /// `reset_peak` からのピーク（今持っている量を含む。バイト）。
    fn peak(&self) -> u64;
    /// 同時に描く処理の数（見積もりの `tasks`。描くプールのスレッドの数）。
    fn tasks(&self) -> u64;
}

/// 見出しのバイト数。
pub const EQ_ARGS_HEADER: usize = 12;

/// 本文から組み立てるバンドの数の上限（上限 24 を超える列も作る）。
pub const EQ_ARGS_MAX_BANDS: usize = 64;

/// 確保のピークが見積もりを超えてよい量（計画・カーネル・警告の文言・並列の処理の小さな確保）。値の 1 倍の申告漏れは、長い音声
/// （状態の表の格子をまたぐ長さ。2 チャンネルで約 0.5 MiB）ならこれを超える。短い音声（6,000 フレーム × 3 チャンネルで
/// 70 KiB）では数倍の漏れでも収まりうるので、見つかるのは長い音声か、値によらない大きな領域（設計の表など）の漏れ。
pub const EQ_HEAP_SLACK: u64 = 256 << 10;

/// カーネルを順に描く区切り（[`EqArgsHead::chunks`] の 4 ビットずつが番号）。
pub const EQ_CHUNKS: [usize; 16] = [
    1,
    7,
    37,
    256,
    1_000,
    4_095,
    4_096,
    6_000,
    AUDIO_CHUNK - 1,
    AUDIO_CHUNK,
    AUDIO_CHUNK + 1,
    2 * AUDIO_CHUNK,
    usize::MAX,
    3,
    64,
    12_345,
];

/// 見出し（[`EQ_ARGS_HEADER`] バイト。不足分は 0）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EqArgsHead {
    /// レート（Hz。8,000〜768,000 の外は 8,000 + 値 mod 760,001 に写像する。[`EqArgsHead::rate_hz`]）。
    pub rate: u32,
    /// チャンネル（1 + 値 mod 3）。
    pub channels: u8,
    /// 長さ（[`EqArgsHead::frame_count`]）。
    pub frames: u16,
    /// 信号：下位 3 ビットが形（0 雑音・1 三角波・2 衝撃・3 無音・4 直流・5 矩形・6 ナイキストの交番・7 とても小さい雑音）、
    /// 3〜5 ビットが大きさ（2^(−8k) 倍）、6 ビットが NaN・±∞ を混ぜる、7 ビットが長い音声（状態の表の格子をまたぐ）。
    pub signal: u8,
    /// カーネルを順に描く区切り 2 つ（下位・上位 4 ビットが [`EQ_CHUNKS`] の番号）。
    pub chunks: u8,
    /// 単独で描く区間：始まり（長さ × 値 / 256）と、残りに対する長さ（× 値 / 255）。
    pub sub: [u8; 2],
    /// 本文がバンドの列のとき：下位 2 ビットが位相（省く・`minimum`・`linear`・未知の綴り）、上位 6 ビットが出力の利得
    /// （0〜47 は −30〜+30 dB、48〜63 は利得の端の表）。
    pub mode: u8,
}

impl EqArgsHead {
    /// 見出しのバイト列。
    pub fn bytes(&self) -> [u8; EQ_ARGS_HEADER] {
        let r = self.rate.to_le_bytes();
        let f = self.frames.to_le_bytes();
        [
            r[0],
            r[1],
            r[2],
            r[3],
            self.channels,
            f[0],
            f[1],
            self.signal,
            self.chunks,
            self.sub[0],
            self.sub[1],
            self.mode,
        ]
    }

    /// バイト列の先頭から読む（不足分は 0）。
    pub fn read(data: &[u8]) -> Self {
        let mut h = [0u8; EQ_ARGS_HEADER];
        for (d, s) in h.iter_mut().zip(data) {
            *d = *s;
        }
        Self {
            rate: u32::from_le_bytes([h[0], h[1], h[2], h[3]]),
            channels: h[4],
            frames: u16::from_le_bytes([h[5], h[6]]),
            signal: h[7],
            chunks: h[8],
            sub: [h[9], h[10]],
            mode: h[11],
        }
    }

    /// レート（Hz）。
    pub fn rate_hz(&self) -> u32 {
        if (8_000..=768_000).contains(&self.rate) {
            self.rate
        } else {
            8_000 + self.rate % 760_001
        }
    }

    /// チャンネルの数。
    pub fn channel_count(&self) -> usize {
        1 + usize::from(self.channels % 3)
    }

    /// 長さ（フレーム）：値 mod 6,001。長い音声なら STATE_GRID − 3 + 値 mod 4,100。
    pub fn frame_count(&self) -> u64 {
        if self.signal & 0x80 != 0 {
            STATE_GRID - 3 + u64::from(self.frames) % 4_100
        } else {
            u64::from(self.frames) % 6_001
        }
    }
}

/// 本文のバンド（8 バイト）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EqArgsBand {
    /// 型：値 mod 9（8 は知らない綴り）。0xFF は `type` を省く。
    pub kind: u8,
    /// 周波数：0xF000 以上は端の表（下位 4 ビット）、ほかは 10 + 29,990·x³ Hz（x = 値 / 0xEFFF）。[`freq_code`]。
    pub freq: u16,
    /// 利得：0xF0 以上は端の表（下位 4 ビット）、ほかは −30 + 60·値 / 0xEF dB。
    pub gain: u8,
    /// Q：0xF0 以上は端の表（下位 4 ビット）、ほかは 0.1 + 範囲·x³（x = 値 / 0xEF。範囲はシェルフ 3.9、ほか 39.9）。
    pub q: u8,
    /// 傾き：0xF8 以上は凍結した値でないもの（下位 3 ビット）、ほかは `SLOPES[値 mod 8]`。
    pub slope: u8,
    /// チャンネル：0xFF は知らない綴り、ほかは all・left・right・mid・side・all・mid・side の値 mod 8 番。0xFF でなく 7 ビットが
    /// 立てば、動き（`dynamic`）を足す（3〜6 ビットで [`DYNAMICS`] の 16 通り。M18 段 4）。
    pub channel: u8,
    /// フラグ：0 ビットはオフ、1〜5 ビットは q・slope・gainDb・channel・enabled を省く、6 ビットは知らない項目を足す、
    /// 7 ビットは傾きを小数（12.0）で書く。
    pub flags: u8,
}

impl EqArgsBand {
    /// バイト列。
    pub fn bytes(&self) -> [u8; 8] {
        let f = self.freq.to_le_bytes();
        [
            self.kind,
            f[0],
            f[1],
            self.gain,
            self.q,
            self.slope,
            self.channel,
            self.flags,
        ]
    }

    /// バイト列から読む（不足分は 0）。
    pub fn read(b: &[u8]) -> Self {
        let at = |i: usize| b.get(i).copied().unwrap_or(0);
        Self {
            kind: at(0),
            freq: u16::from_le_bytes([at(1), at(2)]),
            gain: at(3),
            q: at(4),
            slope: at(5),
            channel: at(6),
            flags: at(7),
        }
    }
}

/// 周波数 `hz`（10〜30,000）に近い [`EqArgsBand::freq`] の値（シードを作る）。
pub fn freq_code(hz: f64) -> u16 {
    let x = kura_engine::math::max(0.0, kura_engine::math::min(1.0, (hz - 10.0) / 29_990.0));
    let c = kura_engine::math::pow(x, 1.0 / 3.0);
    (c * f64::from(0xEFFFu16)).round() as u16
}

/// 引数の JSON に書く値（`dyn_args` も使う）。
#[derive(Debug, Clone, Copy)]
pub(crate) enum Piece {
    Num(f64),
    /// レートに対する比（step が正なら次の浮動小数、負なら前）。
    Rel(f64, i8),
    /// そのまま書く字句（JSON にない NaN・1e999 も）。
    Tok(&'static str),
    Str(&'static str),
    Null,
}

const KINDS: [&str; 9] = [
    "bell",
    "lowShelf",
    "highShelf",
    "lowCut",
    "highCut",
    "notch",
    "bandPass",
    "tilt",
    "peak",
];

const CHANNELS: [&str; 8] = ["all", "left", "right", "mid", "side", "all", "mid", "side"];

/// バンドの動き（`dynamic` の値。M18 段 4）：既定・範囲の中・凍結した範囲の端（動かない比 1・動かない幅 0 を含む）・
/// 範囲の外・JSON にない字句・型の違い・未知の項目・`null`（動きなし）。
pub const DYNAMICS: [&str; 16] = [
    "{}",
    r#"{"thresholdDb":-24,"rangeDb":-6,"attackMs":10,"releaseMs":150,"ratio":4}"#,
    r#"{"thresholdDb":-60,"rangeDb":30,"attackMs":0.1,"releaseMs":10,"ratio":100}"#,
    r#"{"thresholdDb":0,"rangeDb":-30,"attackMs":250,"releaseMs":2500,"ratio":1}"#,
    r#"{"thresholdDb":-50,"rangeDb":-30,"attackMs":0.1,"releaseMs":10,"ratio":100}"#,
    r#"{"thresholdDb":-40,"rangeDb":0}"#,
    r#"{"thresholdDb":-60.000001,"rangeDb":-12}"#,
    r#"{"rangeDb":30.000001}"#,
    r#"{"ratio":0.5}"#,
    r#"{"attackMs":0}"#,
    r#"{"releaseMs":1e999}"#,
    r#"{"thresholdDb":NaN}"#,
    r#"{"rangeDb":"6"}"#,
    r#"{"x":1}"#,
    "null",
    "true",
];

const FREQ_EDGES: [Piece; 16] = [
    Piece::Num(10.0),
    Piece::Num(30_000.0),
    Piece::Num(9.999_999),
    Piece::Num(30_000.000_1),
    Piece::Num(0.0),
    Piece::Num(-1.0),
    Piece::Rel(0.49, 0),
    Piece::Rel(0.49, 1),
    Piece::Rel(0.5, 0),
    Piece::Rel(0.5, -1),
    Piece::Rel(1.0, 0),
    Piece::Num(20.0),
    Piece::Tok("NaN"),
    Piece::Tok("1e999"),
    Piece::Str("1000"),
    Piece::Null,
];

const GAIN_EDGES: [Piece; 16] = [
    Piece::Num(30.0),
    Piece::Num(-30.0),
    Piece::Num(30.000_001),
    Piece::Num(-30.000_001),
    Piece::Num(0.0),
    Piece::Num(-0.0),
    Piece::Num(1e-300),
    Piece::Num(5e-324),
    Piece::Num(1e308),
    Piece::Tok("NaN"),
    Piece::Tok("Infinity"),
    Piece::Tok("-1e999"),
    Piece::Str("3"),
    Piece::Null,
    Piece::Num(29.999_999),
    Piece::Num(0.05),
];

const Q_EDGES: [Piece; 16] = [
    Piece::Num(0.1),
    Piece::Num(40.0),
    Piece::Num(4.0),
    Piece::Num(4.000_001),
    Piece::Num(0.099_999),
    Piece::Num(40.000_01),
    Piece::Num(0.0),
    Piece::Num(-1.0),
    Piece::Num(1e-300),
    Piece::Num(std::f64::consts::FRAC_1_SQRT_2),
    Piece::Tok("NaN"),
    Piece::Null,
    Piece::Tok("1e999"),
    Piece::Num(39.999_99),
    Piece::Num(0.100_000_1),
    Piece::Str("q"),
];

const BAD_SLOPES: [&str; 8] = [
    "0",
    "5",
    "7",
    "13",
    "1000",
    "4294967296",
    "-12",
    "18446744073709551615",
];

/// JSON の物を書く（項目の区切りを数える）。
pub(crate) struct Obj<'a> {
    out: &'a mut String,
    first: bool,
}

impl<'a> Obj<'a> {
    pub(crate) fn open(out: &'a mut String) -> Self {
        out.push('{');
        Self { out, first: true }
    }

    pub(crate) fn key(&mut self, k: &str) -> &mut String {
        if !self.first {
            self.out.push(',');
        }
        self.first = false;
        self.out.push('"');
        self.out.push_str(k);
        self.out.push_str("\":");
        self.out
    }

    pub(crate) fn close(self) {
        self.out.push('}');
    }
}

pub(crate) fn write_num(out: &mut String, x: f64) {
    match serde_json::Number::from_f64(x) {
        Some(n) => out.push_str(&n.to_string()),
        None => out.push_str("null"),
    }
}

pub(crate) fn write_piece(out: &mut String, p: Piece, rate: f64) {
    match p {
        Piece::Num(x) => write_num(out, x),
        Piece::Rel(k, step) => {
            let x = k * rate;
            let x = match step {
                1.. => x.next_up(),
                0 => x,
                _ => x.next_down(),
            };
            write_num(out, x);
        }
        Piece::Tok(t) => out.push_str(t),
        Piece::Str(s) => {
            out.push('"');
            out.push_str(s);
            out.push('"');
        }
        Piece::Null => out.push_str("null"),
    }
}

fn unit(v: u8) -> f64 {
    f64::from(v) / f64::from(0xEFu8)
}

/// バンドの動き（[`EqArgsBand::channel`] の 7 ビットが立てば [`DYNAMICS`] の 1 つ）。
pub(crate) fn table_dynamic(b: &EqArgsBand) -> Option<&'static str> {
    (b.channel != 0xFF && b.channel & 0x80 != 0)
        .then(|| DYNAMICS[usize::from((b.channel >> 3) & 0x0F)])
}

/// バンド 1 つを書く（`dynamic` は動きの項目の値の字句。None は書かない）。
pub(crate) fn write_band(out: &mut String, b: &EqArgsBand, rate: f64, dynamic: Option<&str>) {
    let kind = (b.kind != 0xFF).then(|| usize::from(b.kind % 9));
    let shelf = matches!(kind, Some(1 | 2));
    let mut o = Obj::open(out);
    if let Some(k) = kind {
        write_piece(o.key("type"), Piece::Str(KINDS[k]), rate);
    }
    let freq = if b.freq >= 0xF000 {
        FREQ_EDGES[usize::from(b.freq & 0x0F)]
    } else {
        let x = f64::from(b.freq) / f64::from(0xEFFFu16);
        Piece::Num(10.0 + 29_990.0 * x * x * x)
    };
    write_piece(o.key("freq"), freq, rate);
    if b.flags & 0x08 == 0 {
        let gain = if b.gain >= 0xF0 {
            GAIN_EDGES[usize::from(b.gain & 0x0F)]
        } else {
            Piece::Num(-30.0 + 60.0 * unit(b.gain))
        };
        write_piece(o.key("gainDb"), gain, rate);
    }
    if b.flags & 0x02 == 0 {
        let q = if b.q >= 0xF0 {
            Q_EDGES[usize::from(b.q & 0x0F)]
        } else {
            let x = unit(b.q);
            let span = if shelf { 3.9 } else { 39.9 };
            Piece::Num(0.1 + span * x * x * x)
        };
        write_piece(o.key("q"), q, rate);
    }
    if b.flags & 0x04 == 0 {
        let out = o.key("slope");
        if b.slope >= 0xF8 {
            out.push_str(BAD_SLOPES[usize::from(b.slope & 0x07)]);
        } else {
            out.push_str(&SLOPES[usize::from(b.slope % 8)].to_string());
            if b.flags & 0x80 != 0 {
                out.push_str(".0");
            }
        }
    }
    if b.flags & 0x10 == 0 {
        let channel = if b.channel == 0xFF {
            Piece::Str("center")
        } else {
            Piece::Str(CHANNELS[usize::from(b.channel % 8)])
        };
        write_piece(o.key("channel"), channel, rate);
    }
    if b.flags & 0x20 == 0 {
        o.key("enabled")
            .push_str(if b.flags & 0x01 == 0 { "true" } else { "false" });
    }
    if let Some(d) = dynamic {
        o.key("dynamic").push_str(d);
    }
    if b.flags & 0x40 != 0 {
        o.key("x").push('1');
    }
    o.close();
}

/// 見出しとバンドの列（本文）から、引数の JSON の本文を組み立てる。
pub fn params_text(head: &EqArgsHead, body: &[u8]) -> String {
    let rate = f64::from(head.rate_hz());
    let mut out = String::new();
    let mut o = Obj::open(&mut out);
    {
        let bands = o.key("bands");
        bands.push('[');
        for (i, b) in body.chunks(8).take(EQ_ARGS_MAX_BANDS).enumerate() {
            if i > 0 {
                bands.push(',');
            }
            let band = EqArgsBand::read(b);
            write_band(bands, &band, rate, table_dynamic(&band));
        }
        bands.push(']');
    }
    match head.mode & 0x03 {
        0 => {}
        1 => write_piece(o.key("phase"), Piece::Str("minimum"), rate),
        2 => write_piece(o.key("phase"), Piece::Str("linear"), rate),
        _ => write_piece(o.key("phase"), Piece::Str("both"), rate),
    }
    let g = head.mode >> 2;
    let gain = if g < 48 {
        Piece::Num(-30.0 + 60.0 * f64::from(g) / 47.0)
    } else {
        GAIN_EDGES[usize::from(g - 48)]
    };
    write_piece(o.key("gainDb"), gain, rate);
    o.close();
    out
}

/// 見出しの音声（シード `seed`）。
pub fn eq_args_signal(head: &EqArgsHead, seed: u64) -> Result<Value, EngineError> {
    let n = head.frame_count() as usize;
    let kind = head.signal & 0x07;
    let scale = kura_engine::math::ldexp(1.0, -8 * i32::from((head.signal >> 3) & 0x07));
    let tiny = kura_engine::math::ldexp(1.0, -100);
    let period = 16 + (seed % 4_000) as usize;
    let mut r = kura_engine::determinism::rng(seed);
    let mut noise = move || f64::from(r.next_u32()) / 2_147_483_648.0 - 1.0;
    let mut planes = Vec::with_capacity(head.channel_count());
    for c in 0..head.channel_count() {
        let mut p = Vec::with_capacity(n);
        for i in 0..n {
            let x = match kind {
                0 => noise(),
                1 => {
                    let ph = (i % period) as f64 / period as f64;
                    4.0 * (ph - 0.5).abs() - 1.0
                }
                2 => {
                    if i == 0 || i == n / 2 || i as u64 == STATE_GRID {
                        1.0
                    } else {
                        0.0
                    }
                }
                3 => 0.0,
                4 => {
                    if c % 2 == 0 {
                        1.0
                    } else {
                        -1.0
                    }
                }
                5 => {
                    if (i / period).is_multiple_of(2) {
                        1.0
                    } else {
                        -1.0
                    }
                }
                6 => {
                    if i % 2 == 0 {
                        1.0
                    } else {
                        -1.0
                    }
                }
                _ => noise() * tiny,
            };
            p.push((x * scale) as f32);
        }
        if head.signal & 0x40 != 0 && n > 0 {
            let at = |k: u64| {
                (seed
                    .wrapping_mul(31)
                    .wrapping_add(k * 997 + c as u64 * 7_919)
                    % n as u64) as usize
            };
            p[at(1)] = f32::NAN;
            p[at(2)] = f32::INFINITY;
            p[at(3)] = f32::NEG_INFINITY;
        }
        planes.push(Arc::new(p));
    }
    Ok(Value::Audio(Arc::new(Audio::new(
        head.rate_hz(),
        planes,
        AudioMeta::default(),
    )?)))
}

/// [`check_eq`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EqOutcome {
    /// 読み込み・推論が拒否した。
    Refused,
    /// 描いた（段がない＝出力の利得だけか、最小位相か、最小位相で動くバンドがあるか、直線位相か）。
    Plain,
    Minimum,
    Dynamic,
    Linear,
}

/// 曲線を求める周波数（ISO の 1/3 オクターブの中心と、端・バンドの周波数・ナイキスト・レート）。
fn curve_freqs(p: &EqParams, rate: u32) -> Vec<f64> {
    let mut f = vec![
        0.0, 1.0, 10.0, 12.5, 16.0, 20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0,
        200.0, 250.0, 315.0, 400.0, 500.0, 630.0, 800.0, 1_000.0, 1_250.0, 1_600.0, 2_000.0,
        2_500.0, 3_150.0, 4_000.0, 5_000.0, 6_300.0, 8_000.0, 10_000.0, 12_500.0, 16_000.0,
        20_000.0, 25_000.0, 31_500.0, 40_000.0,
    ];
    f.extend(p.bands.iter().map(|b| b.freq));
    f.push(0.5 * f64::from(rate));
    f.push(f64::from(rate));
    f
}

pub(crate) fn first_diff(a: &[f32], b: &[f32]) -> Option<usize> {
    a.iter()
        .zip(b)
        .position(|(x, y)| x.to_bits() != y.to_bits())
}

/// 利得の上限（dB。有限な入力が f32 にあふれうるかの見積もり）：バンドごとの正の利得（動くバンドは幅の向きへ動いた先）・
/// シェルフの肩のこぶ・M/S から戻す 2 倍・段ごとの時間領域の行き過ぎの余裕と、出力の利得。
pub(crate) fn eq_bound_db(p: &EqParams, resolved: &eq::Resolved) -> f64 {
    resolved
        .bands
        .iter()
        .map(|b| {
            let band = p.bands.get(b.index);
            let gain = band
                .filter(|band| band.kind.has_gain())
                .map_or(0.0, |band| {
                    let moved = b
                        .dynamic
                        .map_or(0.0, |d| kura_engine::math::max(0.0, d.dynamic.range_db));
                    kura_engine::math::max(0.0, band.gain_db + moved)
                });
            // シェルフの肩のこぶ（Q が大きいと利得を約 20·log10(2Q) dB 超える）
            let shelf = band
                .filter(|band| {
                    matches!(band.kind, eq::BandType::LowShelf | eq::BandType::HighShelf)
                })
                .map_or(0.0, |band| {
                    kura_engine::math::gain_to_db(kura_engine::math::max(1.0, 2.0 * band.q))
                });
            // M/S から L/R へ戻すと、振幅は最大 2 倍
            let ms = if band.is_some_and(|band| {
                matches!(band.channel, eq::BandChannel::Mid | eq::BandChannel::Side)
            }) {
                6.03
            } else {
                0.0
            };
            // 段ごとの時間領域の行き過ぎ（1 に対する応答の絶対値の和は振幅のピークを超える）・共振の余裕
            gain + shelf + ms + 12.0 * b.sections.len() as f64
        })
        .sum::<f64>()
        + kura_engine::math::max(0.0, p.gain_db)
}

/// E18：カーネルを 2 つの区切りで順に描いた値・組を一度に描く API・単独の区間（長さに止める）が、実行器の描いた値 `outs` と
/// ビット一致する。違えばその場所の説明。
pub(crate) fn check_chunked(
    kernel: &dyn kura_engine::audio::AudioKernel,
    outs: &[Arc<Vec<f32>>],
    chunks: [usize; 2],
    sub: (u64, u64),
) -> Result<(), String> {
    let channels = outs.len();
    let len = outs.first().map_or(0, |p| p.len());
    let kerr = |e: EngineError| format!("カーネルが描けません: {e}");
    for chunk in chunks {
        let step = chunk.max(1);
        for (ch, want) in outs.iter().enumerate() {
            let mut got = vec![0f32; len];
            let mut start = 0usize;
            while start < len {
                let end = start.saturating_add(step).min(len);
                kernel
                    .render(ch, start as u64, &mut got[start..end])
                    .map_err(kerr)?;
                start = end;
            }
            if let Some(k) = first_diff(&got, want) {
                return Err(format!(
                    "区切り {chunk}・チャンネル {ch}・フレーム {k}：カーネル {} と実行器 {} が違います",
                    got[k], want[k]
                ));
            }
        }
    }
    let w = kernel.lane_width();
    if w == 0 || !channels.is_multiple_of(w) {
        return Err(format!(
            "組の幅 {w} が {channels} チャンネルを割り切りません"
        ));
    }
    let step = chunks[0].max(1);
    for lane in 0..channels / w {
        let mut got = vec![vec![0f32; len]; w];
        let mut start = 0usize;
        while start < len {
            let end = start.saturating_add(step).min(len);
            let mut refs: Vec<&mut [f32]> = got.iter_mut().map(|g| &mut g[start..end]).collect();
            kernel
                .render_lane(lane, start as u64, &mut refs)
                .map_err(kerr)?;
            start = end;
        }
        for (c, g) in got.iter().enumerate() {
            if let Some(k) = first_diff(g, &outs[lane * w + c]) {
                return Err(format!(
                    "組 {lane} のチャンネル {c}・フレーム {k}：組を一度に描く API が実行器と違います"
                ));
            }
        }
    }
    let s = (sub.0 as usize).min(len);
    let e = (sub.1 as usize).clamp(s, len);
    for (ch, want) in outs.iter().enumerate() {
        let mut got = vec![0f32; e - s];
        kernel.render(ch, s as u64, &mut got).map_err(kerr)?;
        if let Some(k) = first_diff(&got, &want[s..e]) {
            return Err(format!(
                "区間 [{s}, {e})・チャンネル {ch}・フレーム {}：単独で描いた値が実行器と違います",
                s + k
            ));
        }
    }
    Ok(())
}

/// イコライザの引数 `params`（JSON）を音声 `input` に適用して確認する（モジュールの説明）。`chunks` はカーネルを順に描く区切り 2 つ、
/// `sub` は単独で描く区間（長さに止める）。見つけた不具合は `Err`（`Internal`）。
pub fn check_eq(
    engine: &Engine,
    params: &serde_json::Value,
    input: &Value,
    chunks: [usize; 2],
    sub: (u64, u64),
    heap: Option<&dyn HeapMeter>,
) -> Result<EqOutcome, EngineError> {
    let text = serde_json::to_vec(params)
        .map_err(|e| EngineError::Internal(format!("audio.eq：引数を書けません: {e}")))?;
    check_eq_text(engine, &text, input, chunks, sub, heap)
}

/// 文書の型の中の、差し替える引数（`"params":` の後ろの `{"bands":[]}`）。
const PARAMS_MARK: &[u8] = br#""params":{"bands":[]}"#;

/// [`check_eq`] の、引数の JSON の本文 `params`（生のバイト列。JSON にない字句・深い入れ子・`12.0` のような書き方も
/// そのまま）を 1 ノードの文書に差し込み、エンジンの読み込み（`Engine::load`）から通すバージョン。本文が文書の形を変えるもの
/// （引数の外へ閉じて項目を足すなど）は、この対象の確認の外として `Refused`。
pub fn check_eq_text(
    engine: &Engine,
    params: &[u8],
    input: &Value,
    chunks: [usize; 2],
    sub: (u64, u64),
    heap: Option<&dyn HeapMeter>,
) -> Result<EqOutcome, EngineError> {
    let internal = |m: String| EngineError::Internal(format!("audio.eq：{m}"));
    let Value::Audio(audio) = input else {
        return Err(internal("入力が音声ではありません".into()));
    };
    let (rate, channels, len) = (audio.rate(), audio.channels(), audio.frames());
    let mut template = Graph::new_single();
    template.push_linear(
        "audio.eq",
        <kura_engine::ops::audio::eq::Eq as kura_engine::op::Op>::VERSION,
        serde_json::json!({ "bands": [] }),
        0,
    )?;
    let canon = template.to_canonical_json()?;
    let at = canon
        .windows(PARAMS_MARK.len())
        .position(|w| w == PARAMS_MARK)
        .ok_or_else(|| internal("文書の型に引数のフラグがありません".into()))?;
    let head = at + br#""params":"#.len();
    let mut raw = Vec::with_capacity(canon.len() + params.len());
    raw.extend_from_slice(&canon[..head]);
    raw.extend_from_slice(params);
    raw.extend_from_slice(&canon[at + PARAMS_MARK.len()..]);
    let g = match engine.load(&raw) {
        Ok(g) => g,
        Err(e @ EngineError::Internal(_)) => return Err(e),
        Err(_) => return Ok(EqOutcome::Refused),
    };
    let mut want = template;
    if let (Some(w), Some(n)) = (want.nodes.first_mut(), g.nodes.first()) {
        w.params = n.params.clone();
    }
    if g != want {
        return Ok(EqOutcome::Refused);
    }
    let shapes = BTreeMap::from([(InputId(0), input.shape())]);
    let Ok(plan) = engine.compile(&g, &shapes) else {
        return Ok(EqOutcome::Refused);
    };
    let node = g
        .nodes
        .first()
        .ok_or_else(|| internal("ノードがありません".into()))?;
    // エンジンと同じく、引数は正規の JSON に往復させてから読む（`12.0` は `12` になる）
    let params = kura_engine::op::canonical_params(&node.params)
        .map_err(|e| internal(format!("compile を通った引数が正規の形になりません: {e:?}")))?;
    let p: EqParams = serde_json::from_value(params.clone())
        .map_err(|e| internal(format!("compile を通った引数が読めません: {e}")))?;
    let resolved = eq::resolve(&p, rate, channels)
        .map_err(|e| internal(format!("compile を通った引数を推論の扱いが拒否します: {e}")))?;
    let moving = resolved.bands.iter().any(|b| b.dynamic.is_some());
    let outcome = match (resolved.bands.is_empty(), p.phase) {
        (true, _) => EqOutcome::Plain,
        (false, eq::Phase::Minimum) if moving => EqOutcome::Dynamic,
        (false, eq::Phase::Minimum) => EqOutcome::Minimum,
        (false, eq::Phase::Linear) => EqOutcome::Linear,
    };

    // 曲線（IPC の edit_eq_curve と同じ式）：求まって有限
    let freqs = curve_freqs(&p, rate);
    let c = eq::curve(&p, rate, channels, &freqs)
        .map_err(|e| internal(format!("compile を通ったのに曲線が求まりません: {e}")))?;
    let finite = c.total.len() == freqs.len()
        && c.total.iter().all(|d| d.is_finite())
        && c.bands
            .iter()
            .all(|b| b.db.len() == freqs.len() && b.db.iter().all(|d| d.is_finite()));
    if !finite {
        return Err(internal(
            "曲線に有限でない値か、数の違う列があります".into(),
        ));
    }

    // 見積もりと描画（確保のピークを測る）
    // 入力の値は測る前からある（ピークに入らない）ので、見積もりにも入れない（呼び出し側が持つ値 `Held`）
    let tasks = heap.map_or(1, |h| h.tasks());
    let spec = EstimateSpec::new(tasks).all_inputs(&plan, Source::Held);
    let est = engine.estimate(&plan, &spec, None)?;
    let values = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: input.clone(),
            source: Digest::default(),
        },
    )]);
    let base = heap.map(|h| {
        h.reset_peak();
        h.current()
    });
    let rendered = engine.render(&plan, &values, &NoMonitor);
    if let (Some(h), Some(base)) = (heap, base) {
        let used = h.peak().saturating_sub(base);
        if used > est.render.saturating_add(EQ_HEAP_SLACK) {
            return Err(internal(format!(
                "描く間の確保のピーク {used} バイトが見積もり {} バイト（＋{EQ_HEAP_SLACK}）を超えました（{outcome:?}・{} スレッド）",
                est.render, tasks
            )));
        }
    }
    let rendered =
        rendered.map_err(|e| internal(format!("compile を通ったのに描けません: {e}")))?;
    let out = rendered
        .outputs
        .first()
        .ok_or_else(|| internal("出力がありません".into()))?;
    let Value::Audio(out) = &out.value else {
        return Err(internal("出力が音声ではありません".into()));
    };
    if (out.rate(), out.channels(), out.frames()) != (rate, channels, len) {
        return Err(internal(format!(
            "出力の形 {:?} が入力 {:?} と違います",
            (out.rate(), out.channels(), out.frames()),
            (rate, channels, len)
        )));
    }
    let ins = audio.to_planes()?;
    let outs = out.to_planes()?;

    // 値：有限な入力は NaN にならない（あふれえない大きさなら有限）。有限でない入力は、段があれば元の値のまま
    let peak_in = ins
        .iter()
        .flat_map(|p| p.iter())
        .filter(|x| x.is_finite())
        .fold(0.0f64, |m, x| kura_engine::math::max(m, f64::from(x.abs())));
    let bound_db = eq_bound_db(&p, &resolved);
    let may_overflow =
        peak_in * kura_engine::math::db_to_gain(bound_db) >= f64::from(f32::MAX) / 2.0;
    for (ch, (i, o)) in ins.iter().zip(&outs).enumerate() {
        for (k, (x, y)) in i.iter().zip(o.iter()).enumerate() {
            if x.is_finite() {
                if y.is_nan() || (!may_overflow && !y.is_finite()) {
                    return Err(internal(format!(
                        "チャンネル {ch}・フレーム {k}：有限な入力 {x} が {y} になりました（{outcome:?}）"
                    )));
                }
            } else if outcome != EqOutcome::Plain && x.to_bits() != y.to_bits() {
                return Err(internal(format!(
                    "チャンネル {ch}・フレーム {k}：有限でない入力 {x} の位置が {y} になりました（{outcome:?}）"
                )));
            }
        }
    }

    // E18：カーネルを区切って描いても実行器の描画とビット一致
    let op = engine
        .registry()
        .get(
            "audio.eq",
            <kura_engine::ops::audio::eq::Eq as kura_engine::op::Op>::VERSION,
        )
        .ok_or_else(|| internal("登録表にありません".into()))?;
    let any = op
        .parse(&params)
        .map_err(|e| internal(format!("compile を通った引数を parse が拒否します: {e}")))?;
    let limits = kura_engine::Limits::default();
    let mut cx = ApplyCx::new(&NoMonitor, &limits, node.seed, kura_engine::doc::RULES);
    let kernel = match op.audio_kernel(any.as_ref(), &[input], &mut cx) {
        Some(Ok(k)) => k,
        Some(Err(e)) => return Err(internal(format!("カーネルが作れません: {e}"))),
        None => return Err(internal("カーネルがありません".into())),
    };
    if (kernel.rate(), kernel.channels(), kernel.frames()) != (rate, channels, len as u64) {
        return Err(internal("カーネルの形が入力と違います".into()));
    }
    check_chunked(kernel.as_ref(), &outs, chunks, sub)
        .map_err(|m| internal(format!("{m}（{outcome:?}）")))?;
    Ok(outcome)
}

/// ファズの対象（モジュールの説明）。確保は測らない。
pub fn fuzz_eq_args(data: &[u8]) -> Result<(), String> {
    fuzz_eq_args_with(data, None)
}

/// [`fuzz_eq_args`] の、確保のピークを `heap` で測るバージョン（cargo-fuzz の対象と `tests/eq_heap.rs`）。
pub fn fuzz_eq_args_with(data: &[u8], heap: Option<&dyn HeapMeter>) -> Result<(), String> {
    let r = super::catch_own_panic(|| eq_args_case(data, heap).map(|_| ()));
    match r {
        Err(at) => Err(format!("eq_args: 自前のコードの panic（{at}）")),
        Ok(Err(e)) => Err(format!("eq_args: {e}")),
        Ok(Ok(())) => Ok(()),
    }
}

/// 入力を 1 つ流す（[`check_eq_text`] の結果。引数の本文は生のまま文書に差し込み、エンジンの読み込みに渡す）。
pub fn eq_args_case(data: &[u8], heap: Option<&dyn HeapMeter>) -> Result<EqOutcome, EngineError> {
    let head = EqArgsHead::read(data);
    let body = data.get(EQ_ARGS_HEADER..).unwrap_or(&[]);
    let text = if body.first() == Some(&b'{') {
        body.to_vec()
    } else {
        params_text(&head, body).into_bytes()
    };
    let input = eq_args_signal(&head, kura_engine::determinism::fnv1a64(data))?;
    let engine = Engine::with_limits(super::fuzz_limits())?;
    let frames = head.frame_count();
    // 長い音声で 1 フレームずつ描くと遅いので、短い区切りは伸ばす
    let pick = |k: u8| {
        let c = EQ_CHUNKS[usize::from(k & 0x0F)];
        if frames > 8_192 { c.max(997) } else { c }
    };
    let s = frames * u64::from(head.sub[0]) / 256;
    let e = s + (frames - s) * u64::from(head.sub[1]) / 255;
    check_eq_text(
        &engine,
        &text,
        &input,
        [pick(head.chunks), pick(head.chunks >> 4)],
        (s, e),
        heap,
    )
}

/// 確保を測る前に 1 度流す入力（48 kHz ステレオ 1,000 フレームの最小位相のベル 1 つ。描くプール・パニックの受け手の
/// 初めの確保を、測るピークに入れない）。
pub fn eq_args_warm_input() -> Vec<u8> {
    let head = EqArgsHead {
        rate: 48_000,
        channels: 1,
        frames: 1_000,
        mode: 1,
        ..EqArgsHead::default()
    };
    let band = EqArgsBand {
        freq: freq_code(1_000.0),
        gain: 0x90,
        q: 0x40,
        slope: 1,
        ..EqArgsBand::default()
    };
    eq_args_input(&head, &band.bytes())
}

/// 見出し `head` と本文 `body`（引数の JSON か、バンドの列）をつないだ入力。
pub fn eq_args_input(head: &EqArgsHead, body: &[u8]) -> Vec<u8> {
    let mut v = head.bytes().to_vec();
    v.extend_from_slice(body);
    v
}

/// シード：操作の例の引数（JSON の本文。見出しを替えて）と、上限・端を突くバンドの列。
pub fn eq_args_seeds() -> Result<Vec<Vec<u8>>, EngineError> {
    let head =
        |rate: u32, channels: u8, frames: u16, signal: u8, chunks: u8, mode: u8| EqArgsHead {
            rate,
            channels,
            frames,
            signal,
            chunks,
            sub: [77, 200],
            mode,
        };
    let band = |kind: u8, hz: f64, gain: u8, q: u8, slope: u8, channel: u8, flags: u8| {
        EqArgsBand {
            kind,
            freq: freq_code(hz),
            gain,
            q,
            slope,
            channel,
            flags,
        }
        .bytes()
    };
    let bands = |list: &[[u8; 8]]| list.concat();
    let mut seeds = Vec::new();
    // 操作の例（JSON の本文）：レート・チャンネル・長さ・信号・区切りを替える
    let heads = [
        head(48_000, 1, 4_000, 0, 0x91, 0),
        head(44_100, 0, 3_000, 0x40, 0x5A, 0),
        head(8_000, 2, 1_500, 1, 0x3C, 0),
        head(768_000, 1, 5_000, 2, 0x81, 0),
        head(96_000, 1, 2_048, 0x81, 0xA4, 0),
        head(22_050, 0, 600, 0x18, 0x27, 0),
    ];
    let engine = Engine::new()?;
    let op = engine
        .registry()
        .get(
            "audio.eq",
            <kura_engine::ops::audio::eq::Eq as kura_engine::op::Op>::VERSION,
        )
        .ok_or_else(|| EngineError::Internal("audio.eq がありません".into()))?;
    for (i, ex) in op.examples()?.iter().enumerate() {
        let body = kura_engine::digest::canonical(&ex.params)?;
        seeds.push(eq_args_input(&heads[i % heads.len()], &body));
    }
    // 24 本のベル（768 kHz・M/S を含む。最小位相と直線位相）と、25 本（上限を 1 つ超える）
    let bells: Vec<[u8; 8]> = (0..24u8)
        .map(|i| {
            band(
                0,
                20.0 * f64::from(i + 1) * f64::from(i + 1),
                0x30 + i * 7,
                0x60,
                1,
                [0, 3, 4, 1, 2][usize::from(i % 5)],
                0,
            )
        })
        .collect();
    seeds.push(eq_args_input(
        &head(768_000, 1, 4_096, 0, 0x60, 1 | 40 << 2),
        &bands(&bells),
    ));
    seeds.push(eq_args_input(
        &head(48_000, 1, 3_000, 0, 0x16, 2 | 30 << 2),
        &bands(&bells),
    ));
    let mut over = bells.clone();
    over.push(band(0, 1_000.0, 0x80, 0x50, 1, 0, 0));
    seeds.push(eq_args_input(
        &head(48_000, 1, 1_000, 0, 0x10, 1),
        &bands(&over),
    ));
    // 段の数の上限：96 dB/oct のカット 6 本（48 段）と、ベルを 1 つ足した 49 段。オフのカットは数えない
    let cuts: Vec<[u8; 8]> = (0..6u8)
        .map(|i| band(3 + i % 2, 40.0 + 500.0 * f64::from(i), 0, 0, 7, 0, 0))
        .chain([band(4, 9_000.0, 0, 0, 7, 0, 1)])
        .collect();
    seeds.push(eq_args_input(
        &head(48_000, 1, 5_000, 0, 0x29, 1 | 20 << 2),
        &bands(&cuts),
    ));
    let mut more = cuts.clone();
    more.push(band(0, 2_000.0, 0xA0, 0x40, 1, 0, 0));
    seeds.push(eq_args_input(
        &head(48_000, 1, 5_000, 0, 0x29, 1),
        &bands(&more),
    ));
    // 低い周波数・狭い Q（10 Hz・Q 40・768 kHz）：最小位相と、長さの上限に届く直線位相
    let narrow = [
        band(0, 10.0, 0xF0, 0xF1, 1, 0, 0),
        band(6, 10.0, 0, 0xF1, 1, 3, 0),
        band(5, 11.0, 0, 0xF1, 1, 4, 0),
        band(3, 10.0, 0, 0, 7, 0, 0),
    ];
    seeds.push(eq_args_input(
        &head(768_000, 1, 6_000, 2, 0x70, 1),
        &bands(&narrow),
    ));
    seeds.push(eq_args_input(
        &head(768_000, 1, 6_000, 2, 0x70, 2),
        &bands(&narrow),
    ));
    // ナイキストの前後（8 kHz に 30 kHz・0.49 × レートの前後・ナイキストの直前とちょうど・レート）：止める・外す
    // （ベル 30 kHz・ローシェルフ 0.49・ハイシェルフ 0.49 の次・ローカット ナイキストの前・ハイカット ナイキスト・
    // ノッチ レート・バンドパス ナイキストの前・チルト 0.49 の次）。最小位相と直線位相
    let edge_band = |kind: u8, freq: u8| {
        EqArgsBand {
            kind,
            freq: 0xF000 | u16::from(freq),
            gain: 0x90,
            q: 0x40,
            slope: kind,
            channel: 0,
            flags: 0,
        }
        .bytes()
    };
    let nyquist: Vec<[u8; 8]> = [1u8, 6, 7, 9, 8, 10, 9, 7]
        .iter()
        .zip(0u8..)
        .map(|(&f, kind)| edge_band(kind, f))
        .collect();
    seeds.push(eq_args_input(
        &head(8_000, 1, 2_000, 0, 0x11, 1),
        &bands(&nyquist),
    ));
    seeds.push(eq_args_input(
        &head(8_000, 1, 2_000, 0, 0x11, 2),
        &bands(&nyquist),
    ));
    // 拒否する：ナイキストちょうどのローカット・30 kHz のバンドパス
    seeds.push(eq_args_input(
        &head(8_000, 1, 500, 0, 0x11, 1),
        &edge_band(3, 8),
    ));
    seeds.push(eq_args_input(
        &head(8_000, 1, 500, 0, 0x11, 1),
        &edge_band(6, 1),
    ));
    // M/S・L・R のバンドを、モノラル・3 チャンネルに
    let ms = [
        band(0, 500.0, 0xB0, 0x50, 1, 3, 0),
        band(2, 6_000.0, 0x40, 0x30, 1, 4, 0),
        band(0, 2_500.0, 0xA0, 0x80, 1, 1, 0),
        band(0, 7_000.0, 0xA0, 0x60, 1, 2, 0),
    ];
    seeds.push(eq_args_input(
        &head(48_000, 0, 3_000, 0, 0x32, 1),
        &bands(&ms),
    ));
    seeds.push(eq_args_input(
        &head(48_000, 2, 3_000, 0, 0x32, 2),
        &bands(&ms),
    ));
    // 状態の表の格子をまたぐ長い音声（M/S を含む 8 段の最小位相）と、NaN・±∞ のサンプル
    let eight = [
        band(1, 120.0, 0xA0, 0x30, 1, 0, 0),
        band(0, 900.0, 0x50, 0x60, 1, 3, 0),
        band(0, 3_000.0, 0x90, 0x40, 1, 4, 0),
        band(2, 9_000.0, 0x60, 0x30, 1, 0, 0),
        band(3, 40.0, 0, 0, 3, 0, 0),
        band(4, 15_000.0, 0, 0, 4, 0, 0),
        band(5, 60.0, 0, 0xA0, 1, 1, 0),
        band(7, 1_000.0, 0x90, 0, 1, 2, 0),
    ];
    seeds.push(eq_args_input(
        &head(48_000, 1, 1_000, 0x80, 0x9A, 1),
        &bands(&eight),
    ));
    seeds.push(eq_args_input(
        &head(44_100, 1, 4_000, 0x40, 0x45, 1),
        &bands(&eight),
    ));
    seeds.push(eq_args_input(
        &head(44_100, 1, 4_000, 0x41, 0x45, 2),
        &bands(&eight),
    ));
    // 値の端：周波数・利得・Q（ベルとシェルフ）の端の表を 1 つずつ（ほかの項目は範囲の中。受け付ける端も拒否する端も）、
    // 傾きのすべて（ローカット 8 本で 27 段）と範囲の外の傾き、項目の省き・未知の項目・`12.0`・型の省き・未知の綴り
    let plain = EqArgsBand {
        kind: 0,
        freq: freq_code(1_000.0),
        gain: 0xA0,
        q: 0x40,
        slope: 1,
        channel: 0,
        flags: 0,
    };
    let one = |b: EqArgsBand| eq_args_input(&head(48_000, 1, 500, 0, 0x10, 1), &b.bytes());
    for k in 0..16u8 {
        seeds.push(one(EqArgsBand {
            freq: 0xF000 | u16::from(k),
            ..plain
        }));
        seeds.push(one(EqArgsBand {
            gain: 0xF0 | k,
            ..plain
        }));
        seeds.push(one(EqArgsBand {
            q: 0xF0 | k,
            ..plain
        }));
    }
    for k in [0u8, 1, 2, 3, 9, 14] {
        seeds.push(one(EqArgsBand {
            kind: 1 + k % 2,
            q: 0xF0 | k,
            ..plain
        }));
    }
    let slopes: Vec<[u8; 8]> = (0..8u8)
        .map(|k| {
            EqArgsBand {
                kind: 3,
                freq: freq_code(30.0 + 40.0 * f64::from(k)),
                slope: k,
                ..plain
            }
            .bytes()
        })
        .collect();
    seeds.push(eq_args_input(
        &head(48_000, 1, 500, 0, 0x10, 1),
        &bands(&slopes),
    ));
    for k in 0..8u8 {
        seeds.push(one(EqArgsBand {
            kind: 4,
            slope: 0xF8 | k,
            ..plain
        }));
        seeds.push(one(EqArgsBand {
            kind: 3,
            flags: 1 << k,
            ..plain
        }));
    }
    seeds.push(one(EqArgsBand {
        kind: 0xFF,
        ..plain
    }));
    seeds.push(one(EqArgsBand {
        channel: 0xFF,
        ..plain
    }));
    // 動き（M18 段 4）：表の 16 通りを 1 つずつベルに（受け付けるものも拒否するものも）、動かせない型の動き（拒否する）、
    // L/R・M/S の動くバンドの組を最小位相（短い音声と状態の表の格子をまたぐ長い音声）と直線位相（拒否する）で
    for k in 0..16u8 {
        seeds.push(one(EqArgsBand {
            channel: 0x80 | k << 3,
            ..plain
        }));
    }
    seeds.push(one(EqArgsBand {
        kind: 3,
        channel: 0x88,
        ..plain
    }));
    let moving = [
        band(0, 1_000.0, 0x90, 0x40, 1, 0x88, 0),
        band(1, 150.0, 0xB0, 0x30, 1, 0x93, 0),
        band(2, 6_000.0, 0x50, 0x30, 1, 0xA4, 0),
        band(0, 3_000.0, 0x70, 0x80, 1, 0x91, 0),
        band(0, 500.0, 0xEF, 0x40, 1, 0x90, 0),
        band(3, 40.0, 0, 0, 3, 0, 0),
    ];
    seeds.push(eq_args_input(
        &head(48_000, 1, 3_000, 0, 0x32, 1),
        &bands(&moving),
    ));
    seeds.push(eq_args_input(
        &head(48_000, 1, 1_000, 0x80, 0x9A, 1),
        &bands(&moving),
    ));
    seeds.push(eq_args_input(
        &head(44_100, 1, 4_000, 0x41, 0x45, 1),
        &bands(&moving),
    ));
    seeds.push(eq_args_input(
        &head(48_000, 1, 3_000, 0, 0x32, 2),
        &bands(&moving),
    ));
    // 段のない引数（出力の利得だけ・オフのバンドだけ・0 dB のベルだけ）
    seeds.push(eq_args_input(
        &head(16_000, 1, 800, 0, 0x21, 2 | 10 << 2),
        &[],
    ));
    seeds.push(eq_args_input(
        &head(16_000, 1, 800, 0x40, 0x21, 1),
        &bands(&[
            band(0, 1_000.0, 0xF4, 0x40, 1, 0, 0),
            band(4, 2_000.0, 0, 0, 3, 0, 1),
        ]),
    ));
    Ok(seeds)
}
