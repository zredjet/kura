//! Adobe Cube LUT 1.0（`.cube`）の純 Rust デコーダ `cube-kura-dec/1` および決定的シリアライザ（M33b）。
//!
//! - `.cube` は `codec::formats::FORMATS` へ登録せず（ライブラリ素材 `items` として取り込まない）、
//!   文書に紐づく一時固定資源としてのみ読み込む。
//! - 1D LUT（`LUT_1D_SIZE`）・重複ヘッダ・不明なキーワード・要素数不一致・非有限値・
//!   `DOMAIN_MAX <= DOMAIN_MIN`・上限超過を厳密に拒否する。
//! - 読み込み中は `mon.canceled()` を定期検査する。

use std::io::SeekFrom;
use std::sync::Arc;

use crate::codec::{Decoder, ReadSeek, Stage, Tier, contain};
use crate::doc::DecodeOptions;
use crate::error::EngineError;
use crate::limits::Limits;
use crate::monitor::Monitor;
use crate::shape::Shape;
use crate::value::lut::{MAX_LUT_SIZE, MIN_LUT_SIZE};
use crate::value::{Lut3d, Value};

/// デコーダ識別子。
pub const DEC_ID: &str = "cube-kura-dec/1";
/// 固定資源フォーマット ID（`FORMATS` には登録しない）。
pub const FORMAT: &str = "cube";

/// 読み込みチャンクサイズ（中止検査の間隔）。
const READ_CHUNK: usize = 64 * 1024;
/// 中止を調べる行数間隔。
const CANCEL_LINE_INTERVAL: usize = 1024;

/// 3D LUT（`.cube`）の固定デコーダ（`cube-kura-dec/1`）。
#[derive(Debug, Clone, Copy, Default)]
pub struct CubeCodec;

fn decode_err(msg: impl Into<String>) -> EngineError {
    EngineError::Decode {
        codec: DEC_ID.to_string(),
        message: msg.into(),
    }
}

fn stream_len(src: &mut dyn ReadSeek) -> Result<u64, EngineError> {
    let len = src.seek(SeekFrom::End(0))?;
    src.rewind()?;
    Ok(len)
}

fn read_all_bounded(
    src: &mut dyn ReadSeek,
    limit: u64,
    mon: &dyn Monitor,
) -> Result<Vec<u8>, EngineError> {
    let len = stream_len(src)?;
    if len == 0 {
        return Err(decode_err(".cube ファイルが空です"));
    }
    if len > limit {
        return Err(EngineError::Limit(format!(
            ".cube ファイル（{len} B）が上限 {limit} B を超えます"
        )));
    }
    let mut buf = Vec::with_capacity(len.min(64 * 1024) as usize);
    let mut chunk = [0u8; READ_CHUNK];
    loop {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let n = src.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        if (buf.len() as u64).saturating_add(n as u64) > limit {
            return Err(EngineError::Limit(format!(
                ".cube ファイルが上限 {limit} B を超えます"
            )));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    if buf.is_empty() {
        return Err(decode_err(".cube ファイルが空です"));
    }
    Ok(buf)
}

fn parse_title(rest: &str) -> Result<Option<String>, EngineError> {
    let rest = rest.trim();
    let Some(inner) = rest.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return Err(decode_err("TITLE の値はダブルクォートで囲んでください"));
    };
    if inner.contains('"') {
        return Err(decode_err(
            "TITLE の文字列内に未エスケープのダブルクォートが含まれています",
        ));
    }
    if inner.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(decode_err("TITLE に制御文字が含まれています"));
    }
    if inner.is_empty() {
        Ok(None)
    } else {
        Ok(Some(inner.to_string()))
    }
}

fn parse_size_token(token: &str) -> Result<u32, EngineError> {
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return Err(decode_err(format!("LUT_3D_SIZE の値が不正です（{token}）")));
    }
    let n: u32 = token
        .parse()
        .map_err(|_| decode_err(format!("LUT_3D_SIZE の値が不正です（{token}）")))?;
    if !(MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&n) {
        return Err(decode_err(format!(
            "LUT_3D_SIZE は {MIN_LUT_SIZE}〜{MAX_LUT_SIZE} の範囲です（{n}）"
        )));
    }
    Ok(n)
}

fn parse_f32_token(token: &str, what: &str, line_no: usize) -> Result<f32, EngineError> {
    if token.is_empty() || !token.is_ascii() {
        return Err(decode_err(format!(
            "{line_no} 行目の {what} の数値が不正です（{token}）"
        )));
    }
    let v: f32 = token.parse().map_err(|_| {
        decode_err(format!(
            "{line_no} 行目の {what} の数値が不正です（{token}）"
        ))
    })?;
    if !v.is_finite() {
        return Err(decode_err(format!(
            "{line_no} 行目の {what} が有限ではありません（{token}）"
        )));
    }
    Ok(v)
}

fn parse_triple<'a>(
    mut parts: impl Iterator<Item = &'a str>,
    what: &str,
    line_no: usize,
) -> Result<[f32; 3], EngineError> {
    let r = parts
        .next()
        .ok_or_else(|| decode_err(format!("{line_no} 行目の {what} の要素が足りません")))?;
    let g = parts
        .next()
        .ok_or_else(|| decode_err(format!("{line_no} 行目の {what} の要素が足りません")))?;
    let b = parts
        .next()
        .ok_or_else(|| decode_err(format!("{line_no} 行目の {what} の要素が足りません")))?;
    if parts.next().is_some() {
        return Err(decode_err(format!(
            "{line_no} 行目の {what} に余分な要素があります"
        )));
    }
    Ok([
        parse_f32_token(r, what, line_no)?,
        parse_f32_token(g, what, line_no)?,
        parse_f32_token(b, what, line_no)?,
    ])
}

fn validate_domain(domain_min: [f32; 3], domain_max: [f32; 3]) -> Result<(), EngineError> {
    for c in 0..3 {
        if domain_max[c] <= domain_min[c] {
            return Err(decode_err(
                "DOMAIN_MAX は各チャンネルで DOMAIN_MIN より大きくしてください",
            ));
        }
    }
    Ok(())
}

/// ダブルクォート文字列外のインライン `#` コメントを取り除く（`TITLE "A # B" # note` 対応）。
fn strip_inline_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_cube_bytes(
    bytes: &[u8],
    limits: &Limits,
    mon: &dyn Monitor,
) -> Result<Lut3d, EngineError> {
    let raw_len = bytes.len() as u64;
    if raw_len == 0 {
        return Err(decode_err(".cube ファイルが空です"));
    }
    if raw_len > limits.max_lut_bytes {
        return Err(EngineError::Limit(format!(
            ".cube ファイル（{raw_len} B）が上限 {} B を超えます",
            limits.max_lut_bytes
        )));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| decode_err(".cube ファイルは UTF-8 テキストである必要があります"))?;
    // 先頭 UTF-8 BOM は 1 つだけ除去し、`raw_bytes` には元バイト列をそのまま残す
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut title: Option<String> = None;
    let mut saw_title = false;
    let mut size: Option<u32> = None;
    let mut domain_min: Option<[f32; 3]> = None;
    let mut domain_max: Option<[f32; 3]> = None;
    let mut entries: Vec<[f32; 3]> = Vec::new();
    let mut expected: usize = 0;
    let mut in_data = false;

    for (idx, raw_line) in text.split('\n').enumerate() {
        if idx % CANCEL_LINE_INTERVAL == 0 && mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let line_no = idx + 1;
        let stripped = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let line = strip_inline_comment(stripped).trim();
        if line.is_empty() {
            continue;
        }
        let mut ws = line.split_ascii_whitespace();
        let Some(first) = ws.next() else {
            continue;
        };
        let is_keyword = first
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
        if is_keyword {
            if in_data {
                return Err(decode_err(format!(
                    "{line_no} 行目：データ開始後にヘッダキーワード {first} は置けません"
                )));
            }
            match first {
                "TITLE" => {
                    if saw_title {
                        return Err(decode_err("TITLE が重複しています"));
                    }
                    saw_title = true;
                    let rest = line.strip_prefix("TITLE").unwrap_or("");
                    title = parse_title(rest)?;
                }
                "LUT_3D_SIZE" => {
                    if size.is_some() {
                        return Err(decode_err("LUT_3D_SIZE が重複しています"));
                    }
                    let tok = ws
                        .next()
                        .ok_or_else(|| decode_err("LUT_3D_SIZE の値がありません"))?;
                    if ws.next().is_some() {
                        return Err(decode_err("LUT_3D_SIZE に余分な要素があります"));
                    }
                    let n = parse_size_token(tok)?;
                    let count = (n as usize)
                        .checked_mul(n as usize)
                        .and_then(|v| v.checked_mul(n as usize))
                        .ok_or_else(|| decode_err("LUT_3D_SIZE の要素数が溢れました"))?;
                    let title_bytes = title.as_deref().map_or(0, |t| t.len() as u64);
                    let total_bytes = (count as u64)
                        .saturating_mul(12)
                        .saturating_add(raw_len)
                        .saturating_add(title_bytes);
                    if total_bytes > limits.max_lut_bytes || total_bytes > limits.max_value_bytes {
                        return Err(EngineError::Limit(format!(
                            "3D LUT の大きさ（{total_bytes} B）が上限を超えます"
                        )));
                    }
                    size = Some(n);
                    expected = count;
                    entries.reserve_exact(count);
                }
                "DOMAIN_MIN" => {
                    if domain_min.is_some() {
                        return Err(decode_err("DOMAIN_MIN が重複しています"));
                    }
                    domain_min = Some(parse_triple(ws, "DOMAIN_MIN", line_no)?);
                }
                "DOMAIN_MAX" => {
                    if domain_max.is_some() {
                        return Err(decode_err("DOMAIN_MAX が重複しています"));
                    }
                    domain_max = Some(parse_triple(ws, "DOMAIN_MAX", line_no)?);
                }
                "LUT_1D_SIZE" => {
                    return Err(EngineError::Unsupported(
                        "1D LUT（LUT_1D_SIZE）には対応していません。3D LUT（LUT_3D_SIZE）を読み込んでください"
                            .into(),
                    ));
                }
                other => {
                    return Err(decode_err(format!(
                        "{line_no} 行目：未対応のキーワードです（{other}）"
                    )));
                }
            }
        } else {
            let Some(_n) = size else {
                return Err(decode_err(format!(
                    "{line_no} 行目：LUT_3D_SIZE より前にデータ行があります"
                )));
            };
            in_data = true;
            if entries.len() >= expected {
                return Err(decode_err(format!(
                    "3D LUT のエントリ数が多すぎます（期待 {expected}）"
                )));
            }
            let triple = parse_triple(line.split_ascii_whitespace(), "RGB", line_no)?;
            entries.push(triple);
        }
    }

    let Some(size) = size else {
        return Err(decode_err("LUT_3D_SIZE がありません"));
    };
    let domain_min = domain_min.unwrap_or([0.0, 0.0, 0.0]);
    let domain_max = domain_max.unwrap_or([1.0, 1.0, 1.0]);
    validate_domain(domain_min, domain_max)?;
    if entries.len() != expected {
        return Err(decode_err(format!(
            "3D LUT のエントリ数が一致しません（期待 {expected}、実際 {}）",
            entries.len()
        )));
    }
    let raw_bytes: Arc<[u8]> = Arc::from(bytes);
    let entries: Arc<[[f32; 3]]> = Arc::from(entries);
    let lut = Lut3d::new(size, domain_min, domain_max, title, entries, raw_bytes)?;
    let total_bytes = lut.byte_len();
    if total_bytes > limits.max_lut_bytes || total_bytes > limits.max_value_bytes {
        return Err(EngineError::Limit(format!(
            "3D LUT の大きさ（{total_bytes} B）が上限を超えます"
        )));
    }
    Ok(lut)
}

/// `-0.0` を `+0.0` に正規化して 6 桁小数で書く。
#[inline]
fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

fn sanitize_title(raw: &str) -> String {
    raw.chars()
        .map(|c| if c == '"' || c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// [`Lut3d`] を決定的な Adobe `.cube` 1.0 テキスト（LF 改行・小数 6 桁・R 最速 / G 中間 / B 最遅）へ変換する。
pub fn format_cube(lut: &Lut3d) -> String {
    format_cube_monitored(lut, &crate::monitor::NoMonitor).unwrap_or_default()
}

/// キャンセルを監視しながら [`Lut3d`] を Adobe `.cube` 1.0 テキストへ変換する。
pub fn format_cube_monitored(lut: &Lut3d, mon: &dyn Monitor) -> Result<String, EngineError> {
    use std::fmt::Write as _;
    let entries = lut.entries();
    let mut out = String::with_capacity(entries.len().saturating_mul(28) + 128);
    if let Some(title) = lut.title() {
        let clean = sanitize_title(title);
        if !clean.is_empty() {
            let _ = writeln!(out, "TITLE \"{clean}\"");
        }
    }
    let _ = writeln!(out, "LUT_3D_SIZE {}", lut.size());
    let dmin = lut.domain_min();
    let dmax = lut.domain_max();
    let _ = writeln!(
        out,
        "DOMAIN_MIN {:.6} {:.6} {:.6}",
        clean_zero(dmin[0]),
        clean_zero(dmin[1]),
        clean_zero(dmin[2])
    );
    let _ = writeln!(
        out,
        "DOMAIN_MAX {:.6} {:.6} {:.6}",
        clean_zero(dmax[0]),
        clean_zero(dmax[1]),
        clean_zero(dmax[2])
    );
    for (idx, e) in entries.iter().enumerate() {
        if idx % CANCEL_LINE_INTERVAL == 0 && mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let _ = writeln!(
            out,
            "{:.6} {:.6} {:.6}",
            clean_zero(e[0]),
            clean_zero(e[1]),
            clean_zero(e[2])
        );
    }
    Ok(out)
}

impl Decoder for CubeCodec {
    fn id(&self) -> &'static str {
        DEC_ID
    }

    fn tier(&self) -> Tier {
        Tier::Pinned
    }

    fn reproducible(&self) -> bool {
        true
    }

    fn can_decode(&self, format: &str) -> bool {
        format == FORMAT
    }

    fn shape_work_bytes(&self, format: &str, len: u64) -> u64 {
        if format == FORMAT {
            len.saturating_mul(3).saturating_add(4096)
        } else {
            0
        }
    }

    fn shape(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
    ) -> Result<Shape, EngineError> {
        self.shape_monitored(src, format, opts, limits, &crate::monitor::NoMonitor)
    }

    fn shape_monitored(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        _opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Shape, EngineError> {
        if format != FORMAT {
            return Err(EngineError::Unsupported(format!(
                "{DEC_ID} は {format} を読めません"
            )));
        }
        contain(DEC_ID, Stage::Decode, || {
            let bytes = read_all_bounded(src, limits.max_lut_bytes, mon)?;
            let lut = parse_cube_bytes(&bytes, limits, mon)?;
            let shape = Shape::Lut {
                bytes: lut.byte_len(),
                size: lut.size(),
            };
            limits.check(&shape).map_err(EngineError::Limit)?;
            Ok(shape)
        })
    }

    fn decode(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        _opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Value, EngineError> {
        if format != FORMAT {
            return Err(EngineError::Unsupported(format!(
                "{DEC_ID} は {format} を読めません"
            )));
        }
        contain(DEC_ID, Stage::Decode, || {
            let bytes = read_all_bounded(src, limits.max_lut_bytes, mon)?;
            let lut = parse_cube_bytes(&bytes, limits, mon)?;
            let shape = Shape::Lut {
                bytes: lut.byte_len(),
                size: lut.size(),
            };
            limits.check(&shape).map_err(EngineError::Limit)?;
            Ok(Value::Lut(Arc::new(lut)))
        })
    }
}
