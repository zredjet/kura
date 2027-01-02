//! ファズの対象 `dyn_args`（M18 段 6。`fuzz/` の cargo-fuzz と `tests/fuzz_smoke.rs` の `dyn_args`）：ダイナミクスの操作
//! （コンプ `audio.compress` v1・リミッター `audio.limit` v1・ダイナミック EQ `audio.eq` v2 の動くバンド。docs/editing.md
//! §18.8）の引数だけを変異させて、短い音声に適用する。[`super::eq_args`] と同じ型。
//!
//! 入力のバイト列は、見出し（[`DYN_ARGS_HEADER`] バイト。[`DynArgsHead`]。先頭の 12 バイトは [`EqArgsHead`] と同じ並びで、
//! 13 バイト目が操作）と本文。本文が `{` で始まれば引数の JSON そのもの、ほかは操作ごとの記録から引数の JSON の本文を
//! 組み立てる（[`params_text`]。凍結した範囲の中・端・すぐ外・NaN・`1e999` のような JSON にない字句・型の違い・項目の
//! 省き・未知の項目を含む）：
//! - コンプ：[`COMPRESS_RECORD`] バイトの記録（スタイル clean・punch・opto と未知の綴り、検出 peak・rms と未知の綴り、
//!   数の引数 11 個（比は数・`"inf"`・端）、M/S、項目を省くフラグ）と、残りを 8 バイトずつのサイドチェーンのバンド
//!   （[`EqArgsBand`]。動き（`dynamic`）を持つものは凍結した v1 の契約として拒否される）。
//! - リミッター：[`LIMIT_RECORD`] バイトの記録（ceilingDb・inputGainDb・lookaheadMs・releaseMs・link と、項目を省くフラグ）。
//! - イコライザ：見出しの `mode` で位相と出力の利得（[`EqArgsHead::mode`] と同じ）、本文を [`EQ_DYN_BAND`] バイトずつの
//!   バンド（8 バイトの [`EqArgsBand`] と、入れ子の `dynamic` の 5 つの数・省くフラグ・`null`・未知の項目）。
//!
//! 音声はレート 8〜768 kHz・1〜3 チャンネル・0〜6,000 フレーム（ときどき状態の表の格子をまたぐ長さ）で、形・大きさ・
//! NaN と ±∞ を見出しで決める（[`eq_args_signal`]）。本文は生のまま 1 ノードの文書に差し込み、`Engine::load` から通す。
//!
//! 確認すること（[`check_dyn_text`]。見つけたい不具合は `Err`）：
//! - 範囲の外は検証で弾かれる：本文が JSON として読め、凍結した範囲（[`COMPRESS_RANGES`]・[`LIMIT_RANGES`]・
//!   [`DYNAMIC_RANGES`]・バンドの列。引数の記述 `OpParams::schema` と別に docs/editing.md §18.6・§18.8 から書いたもの）の
//!   外の値・型の違う値・未知の項目・未知の綴りがあるのに、読み込みと compile が通れば不具合（[`out_of_frozen_range`]）。
//! - 落ちない・値が有限：描いた値の形が入力と同じ。有限な入力の位置は NaN にならず、利得の上限から f32 にあふれえない
//!   大きさなら有限。有限でない入力の位置は、状態を運ぶカーネルなら元の値のまま。
//! - 2 回で同じ（決定的）：新しいエンジンで描き直しても、値（ビット）と警告が同じ。
//! - 区間の切り方によらない（E18）：カーネルを 2 つの区切り・組を一度に描く API・単独の区間で描いた値が実行器とビット一致。
//! - 表示だけの系列（圧縮量）：数が申告（`series_layout`）と同じで、有限、区切って描いても同じ。コンプ・リミッターは 0 以下
//!   （コンプは −range 以上）、動く EQ は ±60 dB の内。
//! - 確保のピーク（[`HeapMeter`] を渡したときだけ）が見積もり ＋ [`EQ_HEAP_SLACK`] の内。

use std::collections::BTreeMap;

use rand_chacha::ChaCha8Rng;

use super::eq_args::{
    EQ_CHUNKS, EQ_HEAP_SLACK, EqArgsBand, EqArgsHead, HeapMeter, Obj, Piece, check_chunked,
    eq_args_signal, eq_bound_db, first_diff, freq_code, table_dynamic, write_band, write_piece,
};
use super::region::below;
use kura_engine::digest::Digest;
use kura_engine::doc::{Graph, InputId};
use kura_engine::error::EngineError;
use kura_engine::monitor::NoMonitor;
use kura_engine::op::{ApplyCx, Op};
use kura_engine::ops::audio::compress::{Compress, CompressParams, Ratio};
use kura_engine::ops::audio::eq::{self, Eq, EqParams};
use kura_engine::ops::audio::limit::{Limit, LimitParams};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::{Engine, InputValue};
use kura_engine::value::Value;

/// 見出しのバイト数。
pub const DYN_ARGS_HEADER: usize = 13;

/// 本文から組み立てるバンド（サイドチェーン・イコライザ）の数の上限（上限 24 を超える列も作る）。
pub const DYN_ARGS_MAX_BANDS: usize = 26;

/// コンプの記録のバイト数。
pub const COMPRESS_RECORD: usize = 16;

/// リミッターの記録のバイト数。
pub const LIMIT_RECORD: usize = 8;

/// イコライザのバンド 1 つのバイト数（[`EqArgsBand`] の 8 バイトと、動きの 6 バイト）。
pub const EQ_DYN_BAND: usize = 14;

/// コンプの数の引数の凍結した範囲（docs/editing.md §18.8。引数の記述と別に書き、範囲の外が拒否されることを照合する）。
/// 記録の 2 バイト目からこの順。比は数の範囲で、ほかに `"inf"` を受け付ける。
pub const COMPRESS_RANGES: [(&str, f64, f64); 11] = [
    ("thresholdDb", -60.0, 0.0),
    ("ratio", 1.0, 100.0),
    ("kneeDb", 0.0, 72.0),
    ("rangeDb", 0.0, 60.0),
    ("attackMs", 0.005, 250.0),
    ("releaseMs", 10.0, 2_500.0),
    ("holdMs", 0.0, 500.0),
    ("lookaheadMs", 0.0, 20.0),
    ("link", 0.0, 100.0),
    ("mix", 0.0, 100.0),
    ("gainDb", -24.0, 24.0),
];

/// リミッターの引数の凍結した範囲（記録の先頭からこの順）。
pub const LIMIT_RANGES: [(&str, f64, f64); 5] = [
    ("ceilingDb", -30.0, 0.0),
    ("inputGainDb", 0.0, 24.0),
    ("lookaheadMs", 0.0, 20.0),
    ("releaseMs", 1.0, 1_000.0),
    ("link", 0.0, 100.0),
];

/// イコライザのバンドの動き（`dynamic`）の凍結した範囲（動きの記録の先頭からこの順）。
pub const DYNAMIC_RANGES: [(&str, f64, f64); 5] = [
    ("thresholdDb", -60.0, 0.0),
    ("rangeDb", -30.0, 30.0),
    ("attackMs", 0.1, 250.0),
    ("releaseMs", 10.0, 2_500.0),
    ("ratio", 1.0, 100.0),
];

const STYLES: [&str; 4] = ["clean", "punch", "opto", "fast"];
const DETECTIONS: [&str; 3] = ["peak", "rms", "avg"];

/// 操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DynOp {
    Compress,
    Limit,
    Eq,
}

impl DynOp {
    /// 見出しの値から（値 mod 3：0 コンプ・1 リミッター・2 イコライザ）。
    pub fn of(v: u8) -> Self {
        match v % 3 {
            0 => Self::Compress,
            1 => Self::Limit,
            _ => Self::Eq,
        }
    }

    /// 見出しの値。
    pub fn code(self) -> u8 {
        match self {
            Self::Compress => 0,
            Self::Limit => 1,
            Self::Eq => 2,
        }
    }

    /// 操作の識別子。
    pub fn id(self) -> &'static str {
        match self {
            Self::Compress => Compress::ID,
            Self::Limit => Limit::ID,
            Self::Eq => Eq::ID,
        }
    }

    /// 操作の今のバージョン。
    pub fn version(self) -> u16 {
        match self {
            Self::Compress => Compress::VERSION,
            Self::Limit => Limit::VERSION,
            Self::Eq => Eq::VERSION,
        }
    }

    /// 文書の型の引数（差し替えるフラグ）。
    fn template(self) -> serde_json::Value {
        match self {
            Self::Eq => serde_json::json!({ "bands": [] }),
            _ => serde_json::json!({}),
        }
    }
}

/// 見出し（[`DYN_ARGS_HEADER`] バイト。不足分は 0）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DynArgsHead {
    /// レート・チャンネル・長さ・信号・区切り・単独で描く区間・イコライザの位相と出力の利得（[`EqArgsHead`] と同じ）。
    pub eq: EqArgsHead,
    /// 操作（[`DynOp::of`]）。
    pub op: u8,
}

impl DynArgsHead {
    /// 見出しのバイト列。
    pub fn bytes(&self) -> [u8; DYN_ARGS_HEADER] {
        let mut b = [0u8; DYN_ARGS_HEADER];
        b[..DYN_ARGS_HEADER - 1].copy_from_slice(&self.eq.bytes());
        b[DYN_ARGS_HEADER - 1] = self.op;
        b
    }

    /// バイト列の先頭から読む（不足分は 0）。
    pub fn read(data: &[u8]) -> Self {
        Self {
            eq: EqArgsHead::read(data),
            op: data.get(DYN_ARGS_HEADER - 1).copied().unwrap_or(0),
        }
    }

    /// 操作。
    pub fn op(&self) -> DynOp {
        DynOp::of(self.op)
    }
}

/// 範囲 [lo, hi] に対する端の値（16 通り）：両端・すぐ外・0・−0・JSON にない字句・型の違い・`null`・外・巨大・最小の正。
fn edge(k: u8, lo: f64, hi: f64) -> Piece {
    match k & 0x0F {
        0 => Piece::Num(lo),
        1 => Piece::Num(hi),
        2 => Piece::Num(lo.next_down()),
        3 => Piece::Num(hi.next_up()),
        4 => Piece::Num(0.0),
        5 => Piece::Num(-0.0),
        6 => Piece::Tok("NaN"),
        7 => Piece::Tok("1e999"),
        8 => Piece::Tok("-Infinity"),
        9 => Piece::Str("1"),
        10 => Piece::Null,
        11 => Piece::Num(lo - 1.0),
        12 => Piece::Num(hi + 1.0),
        13 => Piece::Num(1e308),
        14 => Piece::Num(-1e308),
        _ => Piece::Num(5e-324),
    }
}

/// 数の引数の 1 バイト：0xF0 以上は端（[`edge`]）、ほかは範囲の中（`cube` なら lo + (hi − lo)·x³、x = 値 / 0xEF）。
fn num(code: u8, lo: f64, hi: f64, cube: bool) -> Piece {
    if code >= 0xF0 {
        return edge(code, lo, hi);
    }
    let x = f64::from(code) / f64::from(0xEFu8);
    let x = if cube { x * x * x } else { x };
    Piece::Num(kura_engine::math::min(hi, lo + (hi - lo) * x))
}

/// 時間の引数か（3 乗で振る）。
fn is_time(key: &str) -> bool {
    key.ends_with("Ms")
}

/// 比の 1 バイト：0xE0 未満は 1 + 99·x³（x = 値 / 0xDF）、0xE0〜0xEF は `"inf"`、0xF0 以上は端。
fn ratio_piece(code: u8) -> Piece {
    match code {
        0xF0.. => edge(code, 1.0, 100.0),
        0xE0.. => Piece::Str("inf"),
        _ => {
            let x = f64::from(code) / f64::from(0xDFu8);
            Piece::Num(kura_engine::math::min(100.0, 1.0 + 99.0 * x * x * x))
        }
    }
}

/// コンプの記録（[`COMPRESS_RECORD`] バイト）：0 スタイル（値 mod 4。3 は知らない綴り）・1 検出（値 mod 3。2 は知らない綴り）・
/// 2〜12 [`COMPRESS_RANGES`] の数（比は [`ratio_piece`]）・13 フラグ（0 ビット M/S、1 ビット M/S を数 1 で書く、2 ビット知らない
/// 項目、3 ビット sidechain を `null`）・14〜15 省くフラグ（u16。ビット 0〜12 は記録の同じ番号の項目、13 は M/S、14 は
/// sidechain）。残りは 8 バイトずつのサイドチェーンのバンド。
fn compress_text(body: &[u8], rate: f64) -> String {
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let omit = u16::from_le_bytes([at(14), at(15)]);
    let on = |bit: usize| omit & (1 << bit) == 0;
    let flags = at(13);
    let mut out = String::new();
    let mut o = Obj::open(&mut out);
    if on(0) {
        write_piece(
            o.key("style"),
            Piece::Str(STYLES[usize::from(at(0) % 4)]),
            rate,
        );
    }
    if on(1) {
        write_piece(
            o.key("detection"),
            Piece::Str(DETECTIONS[usize::from(at(1) % 3)]),
            rate,
        );
    }
    for (i, (key, lo, hi)) in COMPRESS_RANGES.iter().enumerate() {
        if !on(2 + i) {
            continue;
        }
        let code = at(2 + i);
        let p = if *key == "ratio" {
            ratio_piece(code)
        } else {
            num(code, *lo, *hi, is_time(key))
        };
        write_piece(o.key(key), p, rate);
    }
    if on(13) {
        o.key("midSide").push_str(if flags & 0x02 != 0 {
            "1"
        } else if flags & 0x01 != 0 {
            "true"
        } else {
            "false"
        });
    }
    if on(14) {
        let side = o.key("sidechain");
        if flags & 0x08 != 0 {
            side.push_str("null");
        } else {
            side.push('[');
            let rest = body.get(COMPRESS_RECORD..).unwrap_or(&[]);
            for (i, b) in rest.chunks(8).take(DYN_ARGS_MAX_BANDS).enumerate() {
                if i > 0 {
                    side.push(',');
                }
                let band = EqArgsBand::read(b);
                write_band(side, &band, rate, table_dynamic(&band));
            }
            side.push(']');
        }
    }
    if flags & 0x04 != 0 {
        o.key("x").push('1');
    }
    o.close();
    out
}

/// リミッターの記録（[`LIMIT_RECORD`] バイト）：0〜4 [`LIMIT_RANGES`] の数・5 省くフラグ（ビット 0〜4）・6 フラグ（0 ビット知らない
/// 項目、1 ビット持たない引数 `mix`）。残りは使わない。
fn limit_text(body: &[u8], rate: f64) -> String {
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let omit = at(5);
    let flags = at(6);
    let mut out = String::new();
    let mut o = Obj::open(&mut out);
    for (i, (key, lo, hi)) in LIMIT_RANGES.iter().enumerate() {
        if omit & (1 << i) != 0 {
            continue;
        }
        write_piece(o.key(key), num(at(i), *lo, *hi, is_time(key)), rate);
    }
    if flags & 0x01 != 0 {
        o.key("x").push('1');
    }
    if flags & 0x02 != 0 {
        o.key("mix").push_str("50");
    }
    o.close();
    out
}

/// 動き 1 つ（6 バイト）：0〜4 [`DYNAMIC_RANGES`] の数・5 フラグ（ビット 0〜4 は同じ番号の項目を省く、5 ビット未知の項目、
/// 6 ビット `null`、7 ビット動きを書かない）。
fn dynamic_text(d: &[u8], rate: f64) -> Option<String> {
    let at = |i: usize| d.get(i).copied().unwrap_or(0);
    let flags = at(5);
    if flags & 0x80 != 0 {
        return None;
    }
    if flags & 0x40 != 0 {
        return Some("null".into());
    }
    let mut out = String::new();
    let mut o = Obj::open(&mut out);
    for (i, (key, lo, hi)) in DYNAMIC_RANGES.iter().enumerate() {
        if flags & (1 << i) != 0 {
            continue;
        }
        write_piece(o.key(key), num(at(i), *lo, *hi, is_time(key)), rate);
    }
    if flags & 0x20 != 0 {
        o.key("x").push('1');
    }
    o.close();
    Some(out)
}

/// イコライザ：見出しの `mode` の下位 2 ビットが位相（省く・`minimum`・`linear`・未知の綴り）、上位 6 ビットが出力の利得
/// （0〜47 は −30〜+30 dB、48〜63 は ±30 の端の表）。本文は [`EQ_DYN_BAND`] バイトずつのバンド。
fn eq_text(head: &EqArgsHead, body: &[u8], rate: f64) -> String {
    let mut out = String::new();
    let mut o = Obj::open(&mut out);
    {
        let bands = o.key("bands");
        bands.push('[');
        for (i, b) in body
            .chunks(EQ_DYN_BAND)
            .take(DYN_ARGS_MAX_BANDS)
            .enumerate()
        {
            if i > 0 {
                bands.push(',');
            }
            let band = EqArgsBand::read(b);
            let d = dynamic_text(b.get(8..).unwrap_or(&[]), rate);
            write_band(bands, &band, rate, d.as_deref());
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
        edge(g - 48, -30.0, 30.0)
    };
    write_piece(o.key("gainDb"), gain, rate);
    o.close();
    out
}

/// 見出しと本文（記録）から、引数の JSON の本文を組み立てる。
pub fn params_text(head: &DynArgsHead, body: &[u8]) -> String {
    let rate = f64::from(head.eq.rate_hz());
    match head.op() {
        DynOp::Compress => compress_text(body, rate),
        DynOp::Limit => limit_text(body, rate),
        DynOp::Eq => eq_text(&head.eq, body, rate),
    }
}

/// `key` の値が数でないか、凍結した範囲の外（有限でない・lo 未満・hi 超え）。項目がなければ偽。
fn bad_number(v: &serde_json::Value, key: &str, lo: f64, hi: f64) -> bool {
    match v.get(key) {
        None => false,
        Some(x) => x
            .as_f64()
            .is_none_or(|n| !n.is_finite() || n < lo || n > hi),
    }
}

/// `key` の値が文字列でないか、`allowed` のどれでもない。項目がなければ偽。
fn bad_word(v: &serde_json::Value, key: &str, allowed: &[&str]) -> bool {
    v.get(key)
        .is_some_and(|x| x.as_str().is_none_or(|s| !allowed.contains(&s)))
}

/// `key` の値が真偽でない。項目がなければ偽。
fn bad_bool(v: &serde_json::Value, key: &str) -> bool {
    v.get(key).is_some_and(|x| !x.is_boolean())
}

/// object でないか、`allowed` にない項目を持てば、その名前（object でなければ空）。
fn unknown_key(v: &serde_json::Value, allowed: &[&str]) -> Option<String> {
    let Some(o) = v.as_object() else {
        return Some(String::new());
    };
    o.keys().find(|k| !allowed.contains(&k.as_str())).cloned()
}

/// コンプの項目（[`COMPRESS_RANGES`] の数と、スタイル・検出・M/S・サイドチェーン）。
const COMPRESS_KEYS: [&str; 15] = [
    "thresholdDb",
    "ratio",
    "kneeDb",
    "rangeDb",
    "attackMs",
    "releaseMs",
    "holdMs",
    "lookaheadMs",
    "link",
    "mix",
    "gainDb",
    "style",
    "detection",
    "midSide",
    "sidechain",
];
/// バンドの項目・型・チャンネル・傾き（docs/editing.md §18.6 の凍結した引数）。
const BAND_KEYS: [&str; 8] = [
    "type", "freq", "gainDb", "q", "slope", "channel", "enabled", "dynamic",
];
const BAND_TYPES: [&str; 8] = [
    "bell",
    "lowShelf",
    "highShelf",
    "lowCut",
    "highCut",
    "notch",
    "bandPass",
    "tilt",
];
const BAND_CHANNELS: [&str; 5] = ["all", "left", "right", "mid", "side"];
const BAND_SLOPES: [f64; 8] = [6.0, 12.0, 18.0, 24.0, 36.0, 48.0, 72.0, 96.0];
/// バンドの数・2 次の段の数の上限（凍結）。
const BAND_LIMIT: usize = 24;
const SECTION_LIMIT: u64 = 48;

/// バンドの列（`sidechain`・`bands`）の凍結した範囲の外の最初のもの（`dynamic` は `movable` の箇所だけ。動かせるのは
/// ベル・シェルフ、動かせない部分は `null` も外）。`linear` は直線位相のイコライザ（オンで幅が 0 でない動きは外。幅を書かなければ
/// 既定の −6）。`at` はエラーの名前の先頭。
fn bad_bands(list: &serde_json::Value, movable: bool, linear: bool, at: &str) -> Option<String> {
    let Some(list) = list.as_array() else {
        return Some(format!("{at}（列でない）"));
    };
    if list.len() > BAND_LIMIT {
        return Some(format!("{at}（{} 本）", list.len()));
    }
    let mut sections = 0u64;
    for (i, b) in list.iter().enumerate() {
        let name = |what: &str| format!("{at}[{i}].{what}");
        if let Some(k) = unknown_key(b, &BAND_KEYS) {
            return Some(name(&k));
        }
        if bad_word(b, "type", &BAND_TYPES) {
            return Some(name("type"));
        }
        if bad_word(b, "channel", &BAND_CHANNELS) {
            return Some(name("channel"));
        }
        if bad_bool(b, "enabled") {
            return Some(name("enabled"));
        }
        let kind = b.get("type").and_then(serde_json::Value::as_str);
        let shelf = matches!(kind, Some("lowShelf" | "highShelf"));
        let q_max = if shelf { 4.0 } else { 40.0 };
        for (key, lo, hi) in [
            ("freq", 10.0, 30_000.0),
            ("gainDb", -30.0, 30.0),
            ("q", 0.1, q_max),
        ] {
            if bad_number(b, key, lo, hi) {
                return Some(name(key));
            }
        }
        let slope = b.get("slope").map(serde_json::Value::as_f64);
        if slope.is_some_and(|s| s.is_none_or(|s| !BAND_SLOPES.contains(&s))) {
            return Some(name("slope"));
        }
        if let Some(d) = b.get("dynamic") {
            if !movable {
                return Some(name("dynamic（動きを持てない部分）"));
            }
            if !d.is_null() {
                if !matches!(kind, Some("bell" | "lowShelf" | "highShelf")) {
                    return Some(name("dynamic（動かせない型）"));
                }
                let keys: Vec<&str> = DYNAMIC_RANGES.iter().map(|(k, _, _)| *k).collect();
                if let Some(k) = unknown_key(d, &keys) {
                    return Some(name(&format!("dynamic.{k}")));
                }
                if let Some((key, _, _)) = DYNAMIC_RANGES
                    .iter()
                    .find(|(key, lo, hi)| bad_number(d, key, *lo, *hi))
                {
                    return Some(name(&format!("dynamic.{key}")));
                }
                let enabled = b.get("enabled").and_then(serde_json::Value::as_bool) != Some(false);
                let range = d
                    .get("rangeDb")
                    .map_or(Some(-6.0), serde_json::Value::as_f64);
                if linear && enabled && range != Some(0.0) {
                    return Some(name("dynamic（直線位相）"));
                }
            }
        }
        if b.get("enabled").and_then(serde_json::Value::as_bool) != Some(false) {
            sections += match kind {
                Some("lowCut" | "highCut") => {
                    let order =
                        kura_engine::math::max(1.0, slope.flatten().unwrap_or(12.0) / 6.0) as u64;
                    order / 2 + order % 2
                }
                _ => 1,
            };
        }
    }
    (sections > SECTION_LIMIT).then(|| format!("{at}（{sections} 段）"))
}

/// 引数の JSON `v` が凍結した範囲の外の値を持てば、その項目の名前。範囲（[`COMPRESS_RANGES`]・[`LIMIT_RANGES`]・
/// [`DYNAMIC_RANGES`]・バンドの列）と、型の違う値・未知の項目・未知の綴り（スタイル・検出・位相・バンドの型と
/// チャンネル）・凍結した契約に入れない項目（リミッターの `mix` など。未知の項目として）を見る。引数の記述
/// （`OpParams::schema`）とは別に、docs/editing.md の凍結した引数から書いたもの。
pub fn out_of_frozen_range(op: DynOp, v: &serde_json::Value) -> Option<String> {
    match op {
        DynOp::Compress => {
            if let Some(k) = unknown_key(v, &COMPRESS_KEYS) {
                return Some(k);
            }
            for (key, lo, hi) in COMPRESS_RANGES {
                let bad = if key == "ratio" {
                    match v.get(key) {
                        Some(serde_json::Value::String(s)) => s != "inf",
                        _ => bad_number(v, key, lo, hi),
                    }
                } else {
                    bad_number(v, key, lo, hi)
                };
                if bad {
                    return Some(key.into());
                }
            }
            if bad_word(v, "style", &STYLES[..3]) {
                return Some("style".into());
            }
            if bad_word(v, "detection", &DETECTIONS[..2]) {
                return Some("detection".into());
            }
            if bad_bool(v, "midSide") {
                return Some("midSide".into());
            }
            v.get("sidechain")
                .and_then(|list| bad_bands(list, false, false, "sidechain"))
        }
        DynOp::Limit => {
            let keys: Vec<&str> = LIMIT_RANGES.iter().map(|(k, _, _)| *k).collect();
            if let Some(k) = unknown_key(v, &keys) {
                return Some(k);
            }
            LIMIT_RANGES
                .iter()
                .find(|(key, lo, hi)| bad_number(v, key, *lo, *hi))
                .map(|(key, _, _)| (*key).into())
        }
        DynOp::Eq => {
            if let Some(k) = unknown_key(v, &["bands", "phase", "gainDb"]) {
                return Some(k);
            }
            if bad_word(v, "phase", &["minimum", "linear"]) {
                return Some("phase".into());
            }
            if bad_number(v, "gainDb", -30.0, 30.0) {
                return Some("gainDb".into());
            }
            let linear = v.get("phase").and_then(serde_json::Value::as_str) == Some("linear");
            v.get("bands")
                .and_then(|list| bad_bands(list, true, linear, "bands"))
        }
    }
}

/// [`check_dyn_text`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DynOutcome {
    /// 読み込み・compile が拒否した。
    Refused,
    /// 状態の表を使わずに描いた（コンプの何も変えない引数・利得だけ、段のないイコライザ）。
    Plain,
    /// コンプ（状態の表）。
    Compress,
    /// リミッター。
    Limit,
    /// イコライザ：動くバンドのない最小位相・動くバンドのある最小位相・直線位相。
    EqStatic,
    EqDynamic,
    EqLinear,
}

impl DynOutcome {
    /// 状態を運ぶカーネルで描くか（有限でない入力の位置は元の値のまま）。
    fn stateful(self) -> bool {
        !matches!(self, Self::Refused | Self::Plain)
    }
}

/// 読んだ引数（推論の材料）。
enum Parsed {
    Compress(CompressParams),
    Limit(LimitParams),
    Eq(EqParams, eq::Resolved),
}

/// 1 ノードの文書に本文を差し込んで読み込む（文書の形が変わるもの・拒否するものは None）。
fn load_single(engine: &Engine, op: DynOp, params: &[u8]) -> Result<Option<Graph>, EngineError> {
    let internal = |m: String| EngineError::Internal(format!("{}：{m}", op.id()));
    let mut template = Graph::new_single();
    template.push_linear(op.id(), op.version(), op.template(), 0)?;
    let canon = template.to_canonical_json()?;
    let mut mark = br#""params":"#.to_vec();
    mark.extend_from_slice(&kura_engine::digest::canonical(&op.template())?);
    let at = canon
        .windows(mark.len())
        .position(|w| w == mark.as_slice())
        .ok_or_else(|| internal("文書の型に引数のフラグがありません".into()))?;
    let head = at + br#""params":"#.len();
    let mut raw = Vec::with_capacity(canon.len() + params.len());
    raw.extend_from_slice(&canon[..head]);
    raw.extend_from_slice(params);
    raw.extend_from_slice(&canon[at + mark.len()..]);
    let g = match engine.load(&raw) {
        Ok(g) => g,
        Err(e @ EngineError::Internal(_)) => return Err(e),
        Err(_) => return Ok(None),
    };
    let mut want = template;
    if let (Some(w), Some(n)) = (want.nodes.first_mut(), g.nodes.first()) {
        w.params = n.params.clone();
    }
    Ok((g == want).then_some(g))
}

/// 1 回描く（値と警告の Debug の字句）。
fn render_once(
    engine: &Engine,
    plan: &kura_engine::render::Plan,
    input: &Value,
) -> Result<(Value, Vec<String>), EngineError> {
    let values = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: input.clone(),
            source: Digest::default(),
        },
    )]);
    let r = engine.render(plan, &values, &NoMonitor)?;
    let out = r
        .outputs
        .first()
        .ok_or_else(|| EngineError::Internal("出力がありません".into()))?;
    Ok((
        out.value.clone(),
        r.warnings.iter().map(|w| format!("{w:?}")).collect(),
    ))
}

/// ダイナミクスの操作 `op` の引数 `params`（JSON）を音声 `input` に適用して確認する（モジュールの説明）。`chunks` はカーネルを順に
/// 描く区切り 2 つ、`sub` は単独で描く区間（長さに止める）。見つけた不具合は `Err`（`Internal`）。
pub fn check_dyn(
    engine: &Engine,
    op: DynOp,
    params: &serde_json::Value,
    input: &Value,
    chunks: [usize; 2],
    sub: (u64, u64),
    heap: Option<&dyn HeapMeter>,
) -> Result<DynOutcome, EngineError> {
    let text = serde_json::to_vec(params)
        .map_err(|e| EngineError::Internal(format!("{}：引数を書けません: {e}", op.id())))?;
    check_dyn_text(engine, op, &text, input, chunks, sub, heap)
}

/// [`check_dyn`] の、引数の JSON の本文 `params`（生のバイト列）を 1 ノードの文書に差し込み、エンジンの読み込みから通すバージョン。
#[allow(clippy::too_many_lines)]
pub fn check_dyn_text(
    engine: &Engine,
    op: DynOp,
    params: &[u8],
    input: &Value,
    chunks: [usize; 2],
    sub: (u64, u64),
    heap: Option<&dyn HeapMeter>,
) -> Result<DynOutcome, EngineError> {
    let internal = |m: String| EngineError::Internal(format!("{}：{m}", op.id()));
    let Value::Audio(audio) = input else {
        return Err(internal("入力が音声ではありません".into()));
    };
    let (rate, channels, len) = (audio.rate(), audio.channels(), audio.frames());
    let Some(g) = load_single(engine, op, params)? else {
        return Ok(DynOutcome::Refused);
    };
    let shapes = BTreeMap::from([(InputId(0), input.shape())]);
    let Ok(plan) = engine.compile(&g, &shapes) else {
        return Ok(DynOutcome::Refused);
    };
    // 範囲の外は検証で弾かれる（JSON として読めるときだけ。読めない字句は読み込みが拒否している）
    if let Some(key) = serde_json::from_slice::<serde_json::Value>(params)
        .ok()
        .and_then(|v| out_of_frozen_range(op, &v))
    {
        return Err(internal(format!(
            "凍結した範囲の外の {key} を受け付けました"
        )));
    }
    let node = g
        .nodes
        .first()
        .ok_or_else(|| internal("ノードがありません".into()))?;
    // エンジンと同じく、引数は正規の JSON に往復させてから読む
    let params = kura_engine::op::canonical_params(&node.params)
        .map_err(|e| internal(format!("compile を通った引数が正規の形になりません: {e:?}")))?;
    let read_err =
        |e: serde_json::Error| internal(format!("compile を通った引数が読めません: {e}"));
    let parsed = match op {
        DynOp::Compress => {
            Parsed::Compress(serde_json::from_value(params.clone()).map_err(read_err)?)
        }
        DynOp::Limit => Parsed::Limit(serde_json::from_value(params.clone()).map_err(read_err)?),
        DynOp::Eq => {
            let p: EqParams = serde_json::from_value(params.clone()).map_err(read_err)?;
            let r = eq::resolve(&p, rate, channels).map_err(|e| {
                internal(format!("compile を通った引数を推論の扱いが拒否します: {e}"))
            })?;
            Parsed::Eq(p, r)
        }
    };
    // 状態の表を使わない引数の倍率（docs/editing.md §18.8 の `audio.compress` v1 から：mix 0 は 1、比 1 か range 0 は
    // mix·G + (1 − mix)。実装の `plain_factor` は使わない。段のないイコライザは出力の利得 G）
    let plain = match &parsed {
        Parsed::Compress(p) => {
            let m = p.mix / 100.0;
            let flat = p.range_db <= 0.0 || matches!(p.ratio, Ratio::Finite(r) if r <= 1.0);
            if m == 0.0 {
                Some(1.0)
            } else {
                flat.then(|| m * kura_engine::math::db_to_gain(p.gain_db) + (1.0 - m))
            }
        }
        Parsed::Eq(p, r) if r.bands.is_empty() => Some(kura_engine::math::db_to_gain(p.gain_db)),
        _ => None,
    };
    let outcome = match &parsed {
        _ if plain.is_some() => DynOutcome::Plain,
        Parsed::Compress(_) => DynOutcome::Compress,
        Parsed::Limit(_) => DynOutcome::Limit,
        Parsed::Eq(p, _) if p.phase == eq::Phase::Linear => DynOutcome::EqLinear,
        Parsed::Eq(_, r) if r.has_dynamic() => DynOutcome::EqDynamic,
        Parsed::Eq(..) => DynOutcome::EqStatic,
    };

    // 見積もりと描画（確保のピークを測る。入力の値は測る前からあるので見積もりにも入れない）
    let tasks = heap.map_or(1, |h| h.tasks());
    let spec = EstimateSpec::new(tasks).all_inputs(&plan, Source::Held);
    let est = engine.estimate(&plan, &spec, None)?;
    let base = heap.map(|h| {
        h.reset_peak();
        h.current()
    });
    let rendered = render_once(engine, &plan, input);
    if let (Some(h), Some(base)) = (heap, base) {
        let used = h.peak().saturating_sub(base);
        if used > est.render.saturating_add(EQ_HEAP_SLACK) {
            return Err(internal(format!(
                "描く間の確保のピーク {used} バイトが見積もり {} バイト（＋{EQ_HEAP_SLACK}）を超えました（{outcome:?}・{} スレッド）",
                est.render, tasks
            )));
        }
    }
    let (out, warnings) =
        rendered.map_err(|e| internal(format!("compile を通ったのに描けません: {e}")))?;
    let Value::Audio(out) = &out else {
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

    // 値：有限な入力は NaN にならない（あふれえない大きさなら有限）。有限でない入力は、状態を運ぶカーネルなら元の値のまま
    let peak_in = ins
        .iter()
        .flat_map(|p| p.iter())
        .filter(|x| x.is_finite())
        .fold(0.0f64, |m, x| kura_engine::math::max(m, f64::from(x.abs())));
    // 利得の上限（dB）：コンプは出力の利得 ＋ 並列の和（2 倍）＋ M/S から戻す 2 倍、リミッターは入力の利得（下げるだけ）
    let bound_db = match &parsed {
        Parsed::Compress(p) => kura_engine::math::max(0.0, p.gain_db) + 12.1,
        Parsed::Limit(p) => kura_engine::math::max(0.0, p.input_gain_db) + 6.0,
        Parsed::Eq(p, r) => eq_bound_db(p, r),
    };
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
            } else if outcome.stateful() && x.to_bits() != y.to_bits() {
                return Err(internal(format!(
                    "チャンネル {ch}・フレーム {k}：有限でない入力 {x} の位置が {y} になりました（{outcome:?}）"
                )));
            }
            // 状態の表を使わない引数：倍率 1 なら入力そのもの（ビット）、ほかは f32(倍率·x)（有限でない入力は NaN のまま・
            // ±∞ は同じ符号の ∞。倍率は正）
            if let Some(f) = plain {
                let ok = if f == 1.0 {
                    x.to_bits() == y.to_bits()
                } else if x.is_finite() {
                    (f64::from(*x) * f) as f32 == *y
                } else {
                    x.is_nan() == y.is_nan() && (x.is_nan() || x == y)
                };
                if !ok {
                    return Err(internal(format!(
                        "チャンネル {ch}・フレーム {k}：倍率 {f} の引数で {x} が {y} になりました（{outcome:?}）"
                    )));
                }
            }
        }
    }

    // 2 回で同じ：新しいエンジンで描き直しても、値と警告が同じ
    let again = Engine::with_limits(engine.limits().clone())?;
    let plan2 = again
        .compile(&g, &shapes)
        .map_err(|e| internal(format!("2 回めの compile が拒否しました: {e:?}")))?;
    let (out2, warnings2) = render_once(&again, &plan2, input)
        .map_err(|e| internal(format!("2 回めが描けません: {e}")))?;
    let Value::Audio(out2) = &out2 else {
        return Err(internal("2 回めの出力が音声ではありません".into()));
    };
    if (out2.rate(), out2.channels(), out2.frames()) != (rate, channels, len) {
        return Err(internal("2 回めの出力の形が 1 回めと違います".into()));
    }
    for (ch, (a, b)) in outs.iter().zip(&out2.to_planes()?).enumerate() {
        if let Some(k) = first_diff(a, b) {
            return Err(internal(format!(
                "チャンネル {ch}・フレーム {k}：2 回めの値 {} が 1 回め {} と違います（{outcome:?}）",
                b[k], a[k]
            )));
        }
    }
    if warnings != warnings2 {
        return Err(internal(format!(
            "2 回めの警告 {warnings2:?} が 1 回め {warnings:?} と違います"
        )));
    }

    // E18：カーネルを区切って描いても実行器の描画とビット一致
    let reg = engine
        .registry()
        .get(op.id(), op.version())
        .ok_or_else(|| internal("登録表にありません".into()))?;
    let any = reg
        .parse(&params)
        .map_err(|e| internal(format!("compile を通った引数を parse が拒否します: {e}")))?;
    let limits = kura_engine::Limits::default();
    let make_kernel = |reg: &dyn kura_engine::op::DynOp| {
        let any = reg
            .parse(&params)
            .map_err(|e| internal(format!("compile を通った引数を parse が拒否します: {e}")))?;
        let mut cx = ApplyCx::new(&NoMonitor, &limits, node.seed, kura_engine::doc::RULES);
        match reg.audio_kernel(any.as_ref(), &[input], &mut cx) {
            Some(Ok(k)) => Ok(k),
            Some(Err(e)) => Err(internal(format!("カーネルが作れません: {e}"))),
            None => Err(internal("カーネルがありません".into())),
        }
    };
    let kernel = make_kernel(reg.as_ref())?;
    if (kernel.rate(), kernel.channels(), kernel.frames()) != (rate, channels, len as u64) {
        return Err(internal("カーネルの形が入力と違います".into()));
    }
    check_chunked(kernel.as_ref(), &outs, chunks, sub)
        .map_err(|m| internal(format!("{m}（{outcome:?}）")))?;

    // 表示だけの系列：数が申告と同じで、有限、区切っても同じ。コンプ・リミッターは 0 以下（コンプは −range 以上）
    let declared = reg.series_layout(any.as_ref(), &[input.shape()])?.len();
    let sw = kernel.series_width();
    let w = kernel.lane_width().max(1);
    let lanes = channels / w;
    if declared != sw * lanes {
        return Err(internal(format!(
            "系列の申告 {declared} 本がカーネルの {sw} × {lanes} 組と違います（{outcome:?}）"
        )));
    }
    if sw > 0 {
        let low = match &parsed {
            Parsed::Compress(p) => (0.0 - p.range_db) as f32,
            Parsed::Eq(..) => -60.0,
            Parsed::Limit(_) => f32::NEG_INFINITY,
        };
        let high = if matches!(parsed, Parsed::Eq(..)) {
            60.0
        } else {
            0.0
        };
        let step = chunks[1].max(1);
        let kerr = |e: EngineError| internal(format!("系列が描けません: {e}"));
        // 2 回めのエンジン（値の決定性と同じ）のカーネルでも系列が同じ
        let reg2 = again
            .registry()
            .get(op.id(), op.version())
            .ok_or_else(|| internal("2 回めの登録表にありません".into()))?;
        let kernel2 = make_kernel(reg2.as_ref())?;
        for lane in 0..lanes {
            let mut whole = vec![vec![0f32; len]; sw];
            let mut refs: Vec<&mut [f32]> = whole.iter_mut().map(Vec::as_mut_slice).collect();
            kernel.render_series(lane, 0, &mut refs).map_err(kerr)?;
            let mut again_whole = vec![vec![0f32; len]; sw];
            let mut refs: Vec<&mut [f32]> = again_whole.iter_mut().map(Vec::as_mut_slice).collect();
            kernel2.render_series(lane, 0, &mut refs).map_err(kerr)?;
            for (i, (a, b)) in whole.iter().zip(&again_whole).enumerate() {
                if let Some(k) = first_diff(a, b) {
                    return Err(internal(format!(
                        "組 {lane} の系列 {i}・フレーム {k}：2 回めの {} が 1 回め {} と違います（{outcome:?}）",
                        b[k], a[k]
                    )));
                }
            }
            let mut parts = vec![vec![0f32; len]; sw];
            let mut start = 0usize;
            while start < len {
                let end = start.saturating_add(step).min(len);
                let mut refs: Vec<&mut [f32]> =
                    parts.iter_mut().map(|p| &mut p[start..end]).collect();
                kernel
                    .render_series(lane, start as u64, &mut refs)
                    .map_err(kerr)?;
                start = end;
            }
            for (i, (a, b)) in whole.iter().zip(&parts).enumerate() {
                if let Some(k) = first_diff(a, b) {
                    return Err(internal(format!(
                        "組 {lane} の系列 {i}・フレーム {k}：区切り {step} で描いた {} が一度に描いた {} と違います（{outcome:?}）",
                        b[k], a[k]
                    )));
                }
                if let Some(k) = a
                    .iter()
                    .position(|v| !v.is_finite() || *v > high || *v < low)
                {
                    return Err(internal(format!(
                        "組 {lane} の系列 {i}・フレーム {k}：圧縮量 {} が [{low}, {high}] の外です（{outcome:?}）",
                        a[k]
                    )));
                }
            }
        }
    }
    Ok(outcome)
}

/// ファズの対象（モジュールの説明）。確保は測らない。
pub fn fuzz_dyn_args(data: &[u8]) -> Result<(), String> {
    fuzz_dyn_args_with(data, None)
}

/// [`fuzz_dyn_args`] の、確保のピークを `heap` で測るバージョン（cargo-fuzz の対象）。
pub fn fuzz_dyn_args_with(data: &[u8], heap: Option<&dyn HeapMeter>) -> Result<(), String> {
    let r = super::catch_own_panic(|| dyn_args_case(data, heap).map(|_| ()));
    match r {
        Err(at) => Err(format!("dyn_args: 自前のコードの panic（{at}）")),
        Ok(Err(e)) => Err(format!("dyn_args: {e}")),
        Ok(Ok(())) => Ok(()),
    }
}

/// 入力を 1 つ流す（[`check_dyn_text`] の結果）。
pub fn dyn_args_case(data: &[u8], heap: Option<&dyn HeapMeter>) -> Result<DynOutcome, EngineError> {
    let head = DynArgsHead::read(data);
    let body = data.get(DYN_ARGS_HEADER..).unwrap_or(&[]);
    let text = if body.first() == Some(&b'{') {
        body.to_vec()
    } else {
        params_text(&head, body).into_bytes()
    };
    let input = eq_args_signal(&head.eq, kura_engine::determinism::fnv1a64(data))?;
    let engine = Engine::with_limits(super::fuzz_limits())?;
    let frames = head.eq.frame_count();
    // 長い音声で 1 フレームずつ描くと遅いので、短い区切りは伸ばす（リミッターは区間ごとに覆うブロック（K ＋ 前後の V）を
    // 修正し直すので、もっと伸ばす。2,048 フレームを超えたら 257 以上：1 フレームずつでは ASan の下で 1 件 10 秒を超えた）
    let least = match (head.op(), frames) {
        (DynOp::Limit, 8_193..) => 16_381,
        (DynOp::Limit, 2_049..) => 257,
        (_, 8_193..) => 997,
        _ => 1,
    };
    let pick = |k: u8| EQ_CHUNKS[usize::from(k & 0x0F)].max(least);
    let s = frames * u64::from(head.eq.sub[0]) / 256;
    let e = s + (frames - s) * u64::from(head.eq.sub[1]) / 255;
    check_dyn_text(
        &engine,
        head.op(),
        &text,
        &input,
        [pick(head.eq.chunks), pick(head.eq.chunks >> 4)],
        (s, e),
        heap,
    )
}

/// 見出し `head` と本文 `body` をつないだ入力。
pub fn dyn_args_input(head: &DynArgsHead, body: &[u8]) -> Vec<u8> {
    let mut v = head.bytes().to_vec();
    v.extend_from_slice(body);
    v
}

/// 確保を測る前に 1 度ずつ流す入力（48 kHz ステレオ 1,000 フレームのコンプ・リミッター・動くバンド。描くプール・パニックの
/// 受け手の初めの確保を、測るピークに入れない）。
pub fn dyn_args_warm_inputs() -> Vec<Vec<u8>> {
    let head = |op: DynOp, mode: u8| DynArgsHead {
        eq: EqArgsHead {
            rate: 48_000,
            channels: 1,
            frames: 1_000,
            mode,
            ..EqArgsHead::default()
        },
        op: op.code(),
    };
    vec![
        dyn_args_input(&head(DynOp::Compress, 0), &compress_record(&[])),
        dyn_args_input(
            &head(DynOp::Limit, 0),
            &[0x80, 0x40, 0x40, 0x40, 0x80, 0, 0, 0],
        ),
        dyn_args_input(
            &head(DynOp::Eq, 1),
            &eq_band(
                EqArgsBand {
                    freq: freq_code(1_000.0),
                    gain: 0x90,
                    q: 0x40,
                    slope: 1,
                    ..EqArgsBand::default()
                },
                [0x80, 0x40, 0x40, 0x40, 0x40, 0],
            ),
        ),
    ]
}

/// コンプの記録（既定の中ほどの値。`set` の（番号, 値）で書き換える）。
fn compress_record(set: &[(usize, u8)]) -> Vec<u8> {
    // スタイル clean・検出 peak・しきい値 約 −30・比 約 7.5（1 + 99·(0x5A/0xDF)³）・ニー 6・range 60・attack・release・
    // hold 0・先読み 0・リンク 100・mix 100・出力の利得 約 +0.1 dB、フラグなし、省くフラグなし
    let mut r = vec![
        0, 0, 0x78, 0x5A, 0x14, 0xEF, 0x30, 0x40, 0, 0, 0xEF, 0xEF, 0x78, 0, 0, 0,
    ];
    for &(i, v) in set {
        if let Some(b) = r.get_mut(i) {
            *b = v;
        }
    }
    r
}

/// イコライザのバンド 1 つ（[`EQ_DYN_BAND`] バイト）。
fn eq_band(b: EqArgsBand, d: [u8; 6]) -> Vec<u8> {
    let mut v = b.bytes().to_vec();
    v.extend_from_slice(&d);
    v
}

/// シード：操作の例の引数（JSON の本文。見出しを替えて）と、凍結した範囲の端・外を 1 つずつ突く記録、スタイル・検出・比 ∞・
/// M/S・サイドチェーン・長い音声・NaN と ±∞ のサンプル・上限を超えるバンドの数。
#[allow(clippy::too_many_lines)]
pub fn dyn_args_seeds() -> Result<Vec<Vec<u8>>, EngineError> {
    let head =
        |op: DynOp, rate: u32, channels: u8, frames: u16, signal: u8, chunks: u8, mode: u8| {
            DynArgsHead {
                eq: EqArgsHead {
                    rate,
                    channels,
                    frames,
                    signal,
                    chunks,
                    sub: [77, 200],
                    mode,
                },
                op: op.code(),
            }
        };
    let mut seeds = Vec::new();
    // 操作の例（JSON の本文）：レート・チャンネル・長さ・信号・区切りを替える
    let engine = Engine::new()?;
    for (k, op) in [DynOp::Compress, DynOp::Limit, DynOp::Eq]
        .into_iter()
        .enumerate()
    {
        let heads = [
            head(op, 48_000, 1, 4_000, 0, 0x91, 0),
            head(op, 44_100, 0, 3_000, 0x40, 0x5A, 0),
            head(op, 8_000, 2, 1_500, 1, 0x3C, 0),
            head(op, 768_000, 1, 5_000, 2, 0x81, 0),
            // 長い音声（格子をまたぐ）はコンプとイコライザだけ（リミッターはデバッグのビルドで 1 個数秒かかるので、下の
            // 1 個（モノラル）だけにする）
            head(
                op,
                96_000,
                1,
                2_048,
                if op == DynOp::Limit { 0x01 } else { 0x81 },
                0xA4,
                0,
            ),
            head(op, 22_050, 0, 600, 0x18, 0x27, 0),
        ];
        let reg = engine
            .registry()
            .get(op.id(), op.version())
            .ok_or_else(|| EngineError::Internal(format!("{} がありません", op.id())))?;
        for (i, ex) in reg.examples()?.iter().enumerate() {
            let body = kura_engine::digest::canonical(&ex.params)?;
            seeds.push(dyn_args_input(&heads[(i + k) % heads.len()], &body));
        }
    }

    // コンプ：スタイル 4 つ × 検出 3 つ（未知の綴りは拒否する）、比 ∞
    let comp = |set: &[(usize, u8)], channels: u8, frames: u16, signal: u8| {
        dyn_args_input(
            &head(DynOp::Compress, 48_000, channels, frames, signal, 0x32, 0),
            &compress_record(set),
        )
    };
    for style in 0..4u8 {
        for det in 0..3u8 {
            seeds.push(comp(&[(0, style), (1, det)], 1, 2_000, 0));
        }
    }
    seeds.push(comp(&[(3, 0xE0), (0, 1)], 1, 2_000, 0));
    seeds.push(comp(&[(3, 0xE7), (0, 2), (2, 0xC0)], 0, 2_000, 0));
    // 数の引数 11 個の端の表を 1 つずつ（ほかは範囲の中。受け付ける端も拒否する端も）
    for i in 0..COMPRESS_RANGES.len() {
        for k in 0..16u8 {
            seeds.push(comp(&[(2 + i, 0xF0 | k)], 1, 500, 0));
        }
    }
    // M/S（ステレオ・モノラル・3 チャンネル）・M/S を数で書く・未知の項目・sidechain を null・項目をすべて省く
    for channels in 0..3u8 {
        seeds.push(comp(&[(13, 0x01), (0, 2)], channels, 2_000, 0));
    }
    seeds.push(comp(&[(13, 0x02)], 1, 500, 0));
    seeds.push(comp(&[(13, 0x04)], 1, 500, 0));
    seeds.push(comp(&[(13, 0x08)], 1, 500, 0));
    seeds.push(comp(&[(14, 0xFF), (15, 0x7F)], 1, 500, 0));
    // 先読み 20 ms（768 kHz で 15,360 フレーム。入力より長い）・hold 500 ms・attack の端・release の端（区切りは 256 と
    // 1,000：区切りごとに先読みの過去を読み直すので、細かい区切りはデバッグのビルドで重い）
    seeds.push(dyn_args_input(
        &head(DynOp::Compress, 768_000, 1, 6_000, 0, 0x43, 0),
        &compress_record(&[(9, 0xF1), (8, 0xF1), (6, 0xF0), (7, 0xF1)]),
    ));
    // 何も変えない（mix 0）・利得だけ（比 1・出力の利得 −24）・range 0
    seeds.push(comp(&[(11, 0xF0)], 1, 1_000, 0));
    seeds.push(comp(&[(3, 0), (12, 0xF0), (11, 0x70)], 1, 1_000, 0));
    seeds.push(comp(&[(5, 0xF0)], 1, 1_000, 0));
    // サイドチェーン：ローカット・ベル・ハイシェルフ（M/S と NaN のサンプル・長い音声）、ナイキストちょうどのローカット（拒否する）、
    // 動きを持つバンド（凍結した v1 の契約として拒否する）、25 本（拒否する）
    let side = |kind: u8, hz: f64, gain: u8, slope: u8, channel: u8| {
        EqArgsBand {
            kind,
            freq: freq_code(hz),
            gain,
            q: 0x40,
            slope,
            channel,
            flags: 0,
        }
        .bytes()
    };
    let chain = [
        side(3, 150.0, 0, 1, 0),
        side(0, 3_000.0, 0xB0, 1, 3),
        side(2, 8_000.0, 0x50, 1, 1),
    ]
    .concat();
    for (channels, frames, signal) in [(1u8, 3_000u16, 0x40u8), (1, 1_000, 0x80), (2, 2_000, 0x41)]
    {
        let mut b = compress_record(&[(13, 0x01), (0, 2), (1, 1)]);
        b.extend_from_slice(&chain);
        seeds.push(dyn_args_input(
            &head(DynOp::Compress, 44_100, channels, frames, signal, 0x9A, 0),
            &b,
        ));
    }
    let nyquist = EqArgsBand {
        kind: 3,
        freq: 0xF000 | 8,
        q: 0x40,
        slope: 1,
        ..EqArgsBand::default()
    }
    .bytes();
    for band in [nyquist, side(0, 1_000.0, 0xA0, 1, 0x88)] {
        let mut b = compress_record(&[]);
        b.extend_from_slice(&band);
        seeds.push(dyn_args_input(
            &head(DynOp::Compress, 8_000, 1, 500, 0, 0x11, 0),
            &b,
        ));
    }
    let mut many = compress_record(&[]);
    for i in 0..25u8 {
        many.extend_from_slice(&side(0, 100.0 + 400.0 * f64::from(i), 0x80, 1, 0));
    }
    seeds.push(dyn_args_input(
        &head(DynOp::Compress, 48_000, 1, 500, 0, 0x11, 0),
        &many,
    ));
    // パンチ・オプトで比 ∞・ニー 72・長い音声（状態の表の格子をまたぐ）と NaN・±∞ のサンプル
    seeds.push(comp(&[(0, 1), (3, 0xE0), (4, 0xF1)], 1, 1_000, 0x80));
    seeds.push(comp(&[(0, 2), (1, 1), (9, 0x40)], 2, 4_000, 0x41));

    // リミッター：数の引数 5 個の端の表を 1 つずつ、項目を省く・未知の項目・持たない引数、上限 −30・入力の利得 24・
    // 先読み 0 と 20 ms（768 kHz）・release 1 ms、リンク 0・50・100（1〜3 チャンネル）、長い音声と NaN・±∞ のサンプル
    let lim_record = |set: &[(usize, u8)]| {
        let mut r = vec![0xC0u8, 0x80, 0x60, 0x50, 0xEF, 0, 0, 0];
        for &(i, v) in set {
            if let Some(b) = r.get_mut(i) {
                *b = v;
            }
        }
        r
    };
    let lim = |set: &[(usize, u8)], rate: u32, channels: u8, frames: u16, signal: u8| {
        dyn_args_input(
            &head(DynOp::Limit, rate, channels, frames, signal, 0x32, 0),
            &lim_record(set),
        )
    };
    for i in 0..LIMIT_RANGES.len() {
        for k in 0..16u8 {
            seeds.push(lim(&[(i, 0xF0 | k)], 48_000, 1, 500, 0));
        }
    }
    seeds.push(lim(&[(5, 0x1F)], 48_000, 1, 1_000, 0));
    seeds.push(lim(&[(6, 0x01)], 48_000, 1, 500, 0));
    seeds.push(lim(&[(6, 0x02)], 48_000, 1, 500, 0));
    seeds.push(lim(
        &[(0, 0xF0), (1, 0xF1), (2, 0xF0), (3, 0xF0)],
        48_000,
        1,
        3_000,
        0,
    ));
    seeds.push(lim(&[(1, 0xF1), (2, 0xF1)], 768_000, 1, 6_000, 0));
    for (i, link) in [0xF0u8, 0x78, 0xF1].into_iter().enumerate() {
        seeds.push(lim(&[(4, link), (1, 0xC0)], 44_100, i as u8, 3_000, 5));
    }
    seeds.push(lim(&[(1, 0xA0)], 48_000, 0, 1_000, 0x80));
    seeds.push(lim(&[(1, 0xA0)], 96_000, 2, 4_000, 0x46));

    // イコライザ：動きの数 5 個の端の表を 1 つずつ（ベル）、動きを省く・null・未知の項目・書かない、動かせない型の動き
    // （拒否する）、幅 0（動かない）、M/S の動くバンド、直線位相の動くバンド（拒否する）、24 本・25 本、長い音声と NaN・±∞ のサンプル
    let bell = EqArgsBand {
        freq: freq_code(1_000.0),
        gain: 0x90,
        q: 0x40,
        slope: 1,
        ..EqArgsBand::default()
    };
    let mid = [0x80u8, 0x40, 0x40, 0x40, 0x40, 0];
    let eqs = |bands: &[Vec<u8>], channels: u8, frames: u16, signal: u8, mode: u8| {
        dyn_args_input(
            &head(DynOp::Eq, 48_000, channels, frames, signal, 0x32, mode),
            &bands.concat(),
        )
    };
    for i in 0..DYNAMIC_RANGES.len() {
        for k in 0..16u8 {
            let mut d = mid;
            d[i] = 0xF0 | k;
            seeds.push(eqs(&[eq_band(bell, d)], 1, 500, 0, 1));
        }
    }
    for flags in [0x1Fu8, 0x20, 0x40, 0x80] {
        let mut d = mid;
        d[5] = flags;
        seeds.push(eqs(&[eq_band(bell, d)], 1, 500, 0, 1));
    }
    for kind in 3..9u8 {
        seeds.push(eqs(
            &[eq_band(EqArgsBand { kind, ..bell }, mid)],
            1,
            500,
            0,
            1,
        ));
    }
    let mut still = mid;
    still[1] = 0xF4;
    seeds.push(eqs(&[eq_band(bell, still)], 1, 1_000, 0, 1));
    let moving = [
        eq_band(bell, [0x40, 0x10, 0x10, 0x60, 0xA0, 0]),
        eq_band(
            EqArgsBand {
                kind: 1,
                freq: freq_code(150.0),
                channel: 3,
                ..bell
            },
            [0x30, 0xE0, 0x30, 0x30, 0x60, 0],
        ),
        eq_band(
            EqArgsBand {
                kind: 2,
                freq: freq_code(6_000.0),
                channel: 4,
                ..bell
            },
            [0x20, 0x20, 0x08, 0x20, 0xEF, 0],
        ),
        eq_band(
            EqArgsBand {
                kind: 3,
                freq: freq_code(40.0),
                slope: 3,
                ..bell
            },
            [0, 0, 0, 0, 0, 0x80],
        ),
    ];
    seeds.push(eqs(&moving, 1, 3_000, 0, 1));
    seeds.push(eqs(&moving, 1, 1_000, 0x80, 1));
    seeds.push(eqs(&moving, 1, 4_000, 0x41, 1 | 40 << 2));
    seeds.push(eqs(&moving, 0, 2_000, 0, 0));
    seeds.push(eqs(&moving, 1, 2_000, 0, 2));
    let full: Vec<Vec<u8>> = (0..25u8)
        .map(|i| {
            eq_band(
                EqArgsBand {
                    freq: freq_code(20.0 * f64::from(i + 1) * f64::from(i + 1)),
                    gain: 0x30 + i * 7,
                    channel: [0, 3, 4, 1, 2][usize::from(i % 5)],
                    ..bell
                },
                [0x40 + i, 0x30 + i * 5, 0x20, 0x40, 0x50, 0],
            )
        })
        .collect();
    seeds.push(eqs(&full[..24], 1, 2_000, 0, 1));
    seeds.push(eqs(&full, 1, 1_000, 0, 1));
    // 768 kHz・8 kHz（ナイキストに止める周波数）の動くバンド
    seeds.push(dyn_args_input(
        &head(DynOp::Eq, 768_000, 1, 6_000, 2, 0x70, 1),
        &moving.concat(),
    ));
    seeds.push(dyn_args_input(
        &head(DynOp::Eq, 8_000, 1, 2_000, 0, 0x11, 1),
        &[
            eq_band(
                EqArgsBand {
                    freq: 0xF000 | 7,
                    ..bell
                },
                mid,
            ),
            eq_band(
                EqArgsBand {
                    kind: 2,
                    freq: 0xF000 | 1,
                    ..bell
                },
                mid,
            ),
        ]
        .concat(),
    ));
    Ok(seeds)
}

/// ランダムなコンプの引数（M18 段 6 の性質テスト。凍結した範囲の中で、端を多めに）：スタイル・検出・しきい値・比（4 回に
/// 1 回は ∞）・ニー・range・attack・release・hold・先読み・リンク・M/S・サイドチェーン（0〜3 本のカット・ベル・シェルフ）・
/// mix・出力の利得。
pub fn random_compress_params(r: &mut ChaCha8Rng) -> serde_json::Value {
    let pick = |r: &mut ChaCha8Rng, lo: f64, hi: f64| match below(r, 8) {
        0 => lo,
        1 => hi,
        _ => {
            let x = below(r, 1_001) as f64 / 1_000.0;
            lo + (hi - lo) * x * x * x
        }
    };
    let style = ["clean", "punch", "opto"][below(r, 3) as usize];
    let detection = ["peak", "rms"][below(r, 2) as usize];
    let ratio = if below(r, 4) == 0 {
        serde_json::json!("inf")
    } else {
        serde_json::json!(pick(r, 1.0, 100.0))
    };
    let sidechain: Vec<serde_json::Value> = (0..below(r, 4))
        .map(|_| {
            let kind = ["lowCut", "highCut", "bell", "lowShelf", "highShelf"][below(r, 5) as usize];
            serde_json::json!({
                "type": kind,
                "freq": 40.0 + below(r, 3_000) as f64,
                "gainDb": below(r, 25) as f64 - 12.0,
                "q": 0.3 + below(r, 30) as f64 / 10.0,
                "slope": eq::SLOPES[below(r, 4) as usize],
            })
        })
        .collect();
    serde_json::json!({
        "style": style,
        "detection": detection,
        "thresholdDb": pick(r, -60.0, 0.0),
        "ratio": ratio,
        "kneeDb": pick(r, 0.0, 72.0),
        "rangeDb": pick(r, 0.0, 60.0),
        "attackMs": pick(r, 0.005, 250.0),
        "releaseMs": pick(r, 10.0, 2_500.0),
        "holdMs": if below(r, 2) == 0 { 0.0 } else { pick(r, 0.0, 500.0) },
        "lookaheadMs": pick(r, 0.0, 20.0),
        "link": pick(r, 0.0, 100.0),
        "midSide": below(r, 3) == 0,
        "sidechain": sidechain,
        "mix": if below(r, 2) == 0 { 100.0 } else { pick(r, 0.0, 100.0) },
        "gainDb": if below(r, 2) == 0 { 0.0 } else { pick(r, -24.0, 24.0) },
    })
}

/// ランダムなリミッターの引数（M18 段 6 の性質テスト。凍結した範囲の中で、端を多めに）。
pub fn random_limit_params(r: &mut ChaCha8Rng) -> serde_json::Value {
    let pick = |r: &mut ChaCha8Rng, lo: f64, hi: f64| match below(r, 6) {
        0 => lo,
        1 => hi,
        _ => lo + (hi - lo) * below(r, 1_001) as f64 / 1_000.0,
    };
    serde_json::json!({
        "ceilingDb": pick(r, -30.0, 0.0),
        "inputGainDb": pick(r, 0.0, 24.0),
        "lookaheadMs": pick(r, 0.0, 20.0),
        "releaseMs": pick(r, 1.0, 1_000.0),
        "link": pick(r, 0.0, 100.0),
    })
}

/// チャンネル（系列）ごとのサンプルの列。
pub type Planes = Vec<Vec<f32>>;

/// 操作 `op` の引数 `params` を音声 `input` に適用したカーネルで、全体の出力と表示だけの系列（組の順に、組ごとの系列を並べたもの）を
/// 描く（M18 段 6 の性質テスト。カーネルは実行器と同じ API `Op::audio_kernel` で作る）。
pub fn render_kernel(
    op: DynOp,
    params: &serde_json::Value,
    input: &Value,
) -> Result<(Planes, Planes), EngineError> {
    let engine = Engine::new()?;
    let reg = engine
        .registry()
        .get(op.id(), op.version())
        .ok_or_else(|| EngineError::Internal(format!("{} がありません", op.id())))?;
    let any = reg.parse(params).map_err(EngineError::Invalid)?;
    let limits = kura_engine::Limits::default();
    let mut cx = ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
    let kernel = reg
        .audio_kernel(any.as_ref(), &[input], &mut cx)
        .ok_or_else(|| EngineError::Internal(format!("{} のカーネルがありません", op.id())))??;
    let meta = match input {
        Value::Audio(a) => a.meta.clone(),
        _ => return Err(EngineError::Internal("入力が音声ではありません".into())),
    };
    let Value::Audio(out) = kura_engine::audio::render_all(kernel.as_ref(), meta, &NoMonitor)?
    else {
        return Err(EngineError::Internal("出力が音声ではありません".into()));
    };
    let audio = out.to_planes()?.iter().map(|p| p.to_vec()).collect();
    let series = if kernel.series_width() == 0 {
        Vec::new()
    } else {
        kura_engine::audio::render_series_span(kernel.as_ref(), 0, kernel.frames(), &NoMonitor)?
    };
    Ok((audio, series))
}
