//! ICC プロファイルの最小限の読み取りと分類（sRGB・Display P3・グレースケール sRGB 伝達関数かどうかの判定）。
//! 行列＋TRC 変換と標準プロファイル生成は兄弟モジュール [`crate::imaging::color`] が担う（docs/editing.md §5.2・§19.6・§20.6）。

use crate::imaging::linear::srgb_to_linear;
use crate::math;

/// ICC プロファイルの分類（M19 段 6。docs/editing.md §19.6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IccKind {
    /// sRGB（D65・sRGB 原色＋sRGB 伝達関数）。
    Srgb,
    /// Display P3（D65・Display P3 原色＋sRGB 伝達関数）。
    DisplayP3,
    /// グレースケール sRGB 伝達関数（macOS 標準の Generic Gray Gamma 2.2 Profile など）。
    /// 伝達関数は sRGB と同じで、表示は sRGB と同じ。
    GraySrgb,
    /// 上記以外（Adobe RGB・ProPhoto RGB・DCI-P3・BT.709・線形・ガンマ 1.8・CLUT・破損など）。
    Other,
}

/// ICC ヘッダ＋タグ数フィールドの最小長。
const HEADER_LEN: usize = 132;
/// 受け入れるタグ数の上限（破損プロファイルでの過大走査を防ぐ）。
const MAX_TAGS: usize = 1_024;
/// 受け入れる `mluc` レコード数の上限。
const MAX_MLUC_RECORDS: usize = 1_024;
/// 説明文（`desc` / `mluc`）の読み取りバイト上限（巨大プロファイルでのメモリ増幅と IPC 肥大を防ぐ）。
const MAX_DESC_BYTES: usize = 1_024;

/// マトリクス+TRC 単純プロファイルではない CLUT / 多段変換タグの一覧。
pub(crate) const CLUT_TAGS: [&[u8; 4]; 8] = [
    b"A2B0", b"A2B1", b"A2B2", b"B2A0", b"B2A1", b"B2A2", b"D2B0", b"B2D0",
];

/// 原色 XYZ（D50 順応）の比較許容誤差。
const PRIMARY_TOL: f64 = 0.005;
/// 白色点 `wtpt`（D50 / D65）の比較許容誤差。
const WHITE_TOL: f64 = 0.01;
/// 伝達関数（TRC）サンプル点の sRGB 曲線との比較許容誤差。
pub(crate) const TRC_TOL: f64 = 0.003;

/// sRGB 原色（Bradford D65→D50 順応後）。
pub(crate) const SRGB_PRIMARIES: [[f64; 3]; 3] = [
    [0.436_07, 0.222_50, 0.013_93],
    [0.385_06, 0.716_87, 0.097_10],
    [0.143_07, 0.060_61, 0.714_17],
];

/// Display P3 原色（Bradford D65→D50 順応後。`rXYZ.z` は負値）。
pub(crate) const DISPLAY_P3_PRIMARIES: [[f64; 3]; 3] = [
    [0.515_12, 0.241_20, -0.001_05],
    [0.291_98, 0.692_25, 0.041_89],
    [0.157_10, 0.066_57, 0.784_07],
];

/// ICC PCS の基準白色点 D50 と、v2 プロファイルの媒体白色点 D65。
const WHITE_D50: [f64; 3] = [0.964_2, 1.0, 0.824_9];
const WHITE_D65: [f64; 3] = [0.950_45, 1.0, 1.089_05];

/// TRC 照合の固定サンプル点（低輝度の直線区間・折れ点・中間調・白点を網羅）。
pub(crate) const TRC_SAMPLES: [f64; 11] = [
    0.0, 0.02, 0.040_45, 0.06, 0.1, 0.2, 0.35, 0.5, 0.65, 0.8, 1.0,
];

pub(crate) fn be16(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

pub(crate) fn be32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn be_i32(b: &[u8], i: usize) -> Option<i32> {
    Some(i32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// ICC `s15Fixed16Number`（符号付き 32 ビット固定小数点）。負値（例：Display P3 の `rXYZ.z`）を正しく読む。
pub(crate) fn s15_fixed16(b: &[u8], i: usize) -> Option<f64> {
    Some(f64::from(be_i32(b, i)?) / 65_536.0)
}

/// タグ数（上限超えや短い入力は None）。
pub(crate) fn tag_count(icc: &[u8]) -> Option<usize> {
    if icc.len() < HEADER_LEN {
        return None;
    }
    let count = be32(icc, 128)? as usize;
    if count > MAX_TAGS {
        return None;
    }
    let table_end = HEADER_LEN.checked_add(count.checked_mul(12)?)?;
    if table_end > icc.len() {
        return None;
    }
    Some(count)
}

/// 指定シグネチャのタグ本体を返す（範囲外・破損は None）。
pub(crate) fn find_tag<'a>(icc: &'a [u8], sig: &[u8; 4]) -> Option<&'a [u8]> {
    let count = tag_count(icc)?;
    for k in 0..count {
        let at = HEADER_LEN + k * 12;
        if icc.get(at..at + 4)? != sig {
            continue;
        }
        let off = be32(icc, at + 4)? as usize;
        let size = be32(icc, at + 8)? as usize;
        return icc.get(off..off.checked_add(size)?);
    }
    None
}

/// タグ表に指定シグネチャの項目が存在するか（オフセット破損を含む存在検査）。
pub(crate) fn has_tag_entry(icc: &[u8], sig: &[u8; 4]) -> bool {
    let Some(count) = tag_count(icc) else {
        return false;
    };
    for k in 0..count {
        let at = HEADER_LEN + k * 12;
        if icc.get(at..at + 4) == Some(&sig[..]) {
            return true;
        }
    }
    false
}

/// `XYZ ` タグの 3 成分を読む。
pub(crate) fn parse_xyz(tag: &[u8]) -> Option<[f64; 3]> {
    if tag.get(0..4)? != b"XYZ " || tag.len() < 20 {
        return None;
    }
    Some([
        s15_fixed16(tag, 8)?,
        s15_fixed16(tag, 12)?,
        s15_fixed16(tag, 16)?,
    ])
}

pub(crate) fn xyz_close(a: [f64; 3], b: [f64; 3], tol: f64) -> bool {
    (a[0] - b[0]).abs() <= tol && (a[1] - b[1]).abs() <= tol && (a[2] - b[2]).abs() <= tol
}

pub(crate) fn primaries_close(rgb: [[f64; 3]; 3], want: [[f64; 3]; 3]) -> bool {
    xyz_close(rgb[0], want[0], PRIMARY_TOL)
        && xyz_close(rgb[1], want[1], PRIMARY_TOL)
        && xyz_close(rgb[2], want[2], PRIMARY_TOL)
}

fn white_ok(icc: &[u8]) -> bool {
    match find_tag(icc, b"wtpt") {
        None => !has_tag_entry(icc, b"wtpt"),
        Some(tag) => parse_xyz(tag).is_some_and(|w| {
            xyz_close(w, WHITE_D50, WHITE_TOL) || xyz_close(w, WHITE_D65, WHITE_TOL)
        }),
    }
}

/// `para`（funcType 3・4）の安全評価（`crate::math::pow` のみ使用）。
fn eval_para(tag: &[u8], v: f64) -> Option<f64> {
    let func = be16(tag, 8)?;
    match func {
        3 => {
            if tag.len() < 32 {
                return None;
            }
            let g = s15_fixed16(tag, 12)?;
            let a = s15_fixed16(tag, 16)?;
            let b = s15_fixed16(tag, 20)?;
            let c = s15_fixed16(tag, 24)?;
            let d = s15_fixed16(tag, 28)?;
            let y = if v < d {
                c * v
            } else {
                let base = a * v + b;
                if !base.is_finite() || base < 0.0 {
                    return None;
                }
                if base == 0.0 {
                    if g > 0.0 { 0.0 } else { return None }
                } else {
                    math::pow(base, g)
                }
            };
            y.is_finite().then_some(y)
        }
        4 => {
            if tag.len() < 40 {
                return None;
            }
            let g = s15_fixed16(tag, 12)?;
            let a = s15_fixed16(tag, 16)?;
            let b = s15_fixed16(tag, 20)?;
            let c = s15_fixed16(tag, 24)?;
            let d = s15_fixed16(tag, 28)?;
            let e = s15_fixed16(tag, 32)?;
            let f = s15_fixed16(tag, 36)?;
            let y = if v < d {
                c * v + f
            } else {
                let base = a * v + b;
                if !base.is_finite() || base < 0.0 {
                    return None;
                }
                let p = if base == 0.0 {
                    if g > 0.0 { 0.0 } else { return None }
                } else {
                    math::pow(base, g)
                };
                p + e
            };
            y.is_finite().then_some(y)
        }
        _ => None,
    }
}

/// `curv`（`n >= 2` の表）を固定サンプル点 `v ∈ [0, 1]` で折れ線補間して評価する（O(1)）。
fn eval_curv(tag: &[u8], n: usize, v: f64) -> Option<f64> {
    let pos = v * ((n - 1) as f64);
    let lo = (pos as usize).min(n - 1);
    let hi = (lo + 1).min(n - 1);
    let frac = pos - (lo as f64);
    let y0 = f64::from(be16(tag, 12 + lo * 2)?) / 65_535.0;
    let y1 = f64::from(be16(tag, 12 + hi * 2)?) / 65_535.0;
    Some(y0 + (y1 - y0) * frac)
}

/// TRC タグ（`para` 3/4 または `curv` n ≥ 2）が sRGB 伝達関数と一致するか。
pub(crate) fn is_srgb_trc(tag: &[u8]) -> bool {
    match tag.get(0..4) {
        Some(b"para") => {
            for v in TRC_SAMPLES {
                let Some(y) = eval_para(tag, v) else {
                    return false;
                };
                if (y - srgb_to_linear(v)).abs() > TRC_TOL {
                    return false;
                }
            }
            true
        }
        Some(b"curv") => {
            let Some(n) = be32(tag, 8).map(|v| v as usize) else {
                return false;
            };
            if n < 2 {
                // n == 0（線形）・n == 1（純粋ガンマ）は sRGB 伝達関数ではない
                return false;
            }
            let Some(need) = n.checked_mul(2).and_then(|b| 12usize.checked_add(b)) else {
                return false;
            };
            if tag.len() < need {
                return false;
            }
            for v in TRC_SAMPLES {
                let Some(y) = eval_curv(tag, n, v) else {
                    return false;
                };
                if (y - srgb_to_linear(v)).abs() > TRC_TOL {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

fn decode_utf16be_capped(raw: &[u8]) -> String {
    let capped = &raw[..raw.len().min(MAX_DESC_BYTES & !1)];
    let mut s = String::with_capacity(capped.len());
    for r in char::decode_utf16(
        capped
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c)),
    ) {
        s.push(r.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
    while s.ends_with('\0') {
        s.pop();
    }
    s
}

fn decode_ascii_capped(raw: &[u8]) -> String {
    let capped = &raw[..raw.len().min(MAX_DESC_BYTES)];
    let mut s = String::from_utf8_lossy(capped).into_owned();
    while s.ends_with('\0') {
        s.pop();
    }
    s
}

fn mluc_rank(lang: &[u8], country: &[u8]) -> u8 {
    if lang == b"ja" && country == b"JP" {
        0
    } else if lang == b"ja" {
        1
    } else if lang == b"en" && country == b"US" {
        2
    } else if lang == b"en" {
        3
    } else {
        4
    }
}

/// `mluc` タグから言語優先順位（`jaJP` → `ja*` → `enUS` → `en*` → 先頭有効記録）で文字列を読む。
/// デコード前に `rank` で枝刈りし、バイト長も [`MAX_DESC_BYTES`] で打ち切る。
fn parse_mluc(tag: &[u8]) -> Option<String> {
    let records = be32(tag, 8)? as usize;
    let record_size = be32(tag, 12)? as usize;
    if records == 0 || record_size < 12 {
        return None;
    }
    let limit = records.min(MAX_MLUC_RECORDS);
    let mut best: Option<(u8, String)> = None;
    for i in 0..limit {
        let Some(at) = i
            .checked_mul(record_size)
            .and_then(|o| 16usize.checked_add(o))
        else {
            break;
        };
        let Some(rec) = tag.get(at..at.checked_add(12)?) else {
            break;
        };
        let rank = mluc_rank(&rec[0..2], &rec[2..4]);
        // 既に同等以上の優先順位の有効文字列を得ている場合はデコードせずにスキップする
        if best.as_ref().is_some_and(|(r, _)| rank >= *r) {
            continue;
        }
        let len = be32(rec, 4)? as usize;
        let start = be32(rec, 8)? as usize;
        let Some(raw) = start.checked_add(len).and_then(|end| tag.get(start..end)) else {
            continue;
        };
        let text = decode_utf16be_capped(raw);
        if text.is_empty() {
            continue;
        }
        best = Some((rank, text));
        if rank == 0 {
            break;
        }
    }
    best.map(|(_, s)| s)
}

/// プロファイルの説明（`desc` タグ）。`desc`（ASCII）と `mluc`（UTF-16BE、日本語・英語優先）を読む。読めなければ None。
pub fn description(icc: &[u8]) -> Option<String> {
    let tag = find_tag(icc, b"desc")?;
    let s = match tag.get(0..4)? {
        b"desc" => {
            let n = be32(tag, 8)? as usize;
            let text = tag.get(12..12usize.checked_add(n)?)?;
            decode_ascii_capped(text)
        }
        b"mluc" => parse_mluc(tag)?,
        _ => return None,
    };
    (!s.is_empty()).then_some(s)
}

/// 測色タグがない最小合成プロファイルの `desc` / `mluc` フォールバック判定。
/// `mluc` は多言語レコード（例：`jaJP` + `enUS`）を横断し、除外語が 1 つでもあれば `Other`、
/// そうでなければ英語識別子で `DisplayP3` / `Srgb` を判定する。
fn classify_desc_fallback(icc: &[u8]) -> IccKind {
    let Some(tag) = find_tag(icc, b"desc") else {
        return IccKind::Other;
    };
    let mut saw_p3 = false;
    let mut saw_srgb = false;
    let mut inspect = |text: &str| -> bool {
        let lower = text.to_ascii_lowercase();
        if lower.contains("linear")
            || lower.contains("pq")
            || lower.contains("hlg")
            || lower.contains("scrgb")
            || lower.contains("1.8")
            || lower.contains("dci")
        {
            return false;
        }
        if lower.contains("display p3") {
            saw_p3 = true;
        }
        if lower.contains("srgb") {
            saw_srgb = true;
        }
        true
    };

    match tag.get(0..4) {
        Some(b"desc") => {
            let Some(n) = be32(tag, 8).map(|v| v as usize) else {
                return IccKind::Other;
            };
            let Some(raw) = 12usize.checked_add(n).and_then(|end| tag.get(12..end)) else {
                return IccKind::Other;
            };
            let s = decode_ascii_capped(raw);
            if !s.is_empty() && !inspect(&s) {
                return IccKind::Other;
            }
        }
        Some(b"mluc") => {
            let (Some(records), Some(record_size)) = (
                be32(tag, 8).map(|v| v as usize),
                be32(tag, 12).map(|v| v as usize),
            ) else {
                return IccKind::Other;
            };
            if records == 0 || record_size < 12 {
                return IccKind::Other;
            }
            for i in 0..records.min(MAX_MLUC_RECORDS) {
                let Some(at) = i
                    .checked_mul(record_size)
                    .and_then(|o| 16usize.checked_add(o))
                else {
                    break;
                };
                let Some(rec) = at.checked_add(12).and_then(|end| tag.get(at..end)) else {
                    break;
                };
                let (Some(len), Some(start)) = (
                    be32(rec, 4).map(|v| v as usize),
                    be32(rec, 8).map(|v| v as usize),
                ) else {
                    continue;
                };
                let Some(raw) = start.checked_add(len).and_then(|end| tag.get(start..end)) else {
                    continue;
                };
                let s = decode_utf16be_capped(raw);
                if !s.is_empty() && !inspect(&s) {
                    return IccKind::Other;
                }
            }
        }
        _ => return IccKind::Other,
    }

    match (saw_p3, saw_srgb) {
        (true, false) => IccKind::DisplayP3,
        (false, true) => IccKind::Srgb,
        _ => IccKind::Other,
    }
}

/// ICC プロファイルを分類する（タグの原色・TRC 優先、測色タグが全くない合成最小プロファイルのみ `desc` で補う）。
pub fn classify(icc: &[u8]) -> IccKind {
    if tag_count(icc).is_none() {
        return IccKind::Other;
    }
    // CLUT / 多段変換タグを持つプロファイルはマトリクス+TRC 単純プロファイルではない
    if CLUT_TAGS.iter().any(|sig| has_tag_entry(icc, sig)) {
        return IccKind::Other;
    }

    let cspace = icc.get(16..20);
    let pcs = icc.get(20..24);
    let has_colorimetric = has_tag_entry(icc, b"rXYZ")
        || has_tag_entry(icc, b"gXYZ")
        || has_tag_entry(icc, b"bXYZ")
        || has_tag_entry(icc, b"rTRC")
        || has_tag_entry(icc, b"gTRC")
        || has_tag_entry(icc, b"bTRC")
        || has_tag_entry(icc, b"kTRC");

    if has_colorimetric {
        if pcs != Some(&b"XYZ "[..]) || !white_ok(icc) {
            return IccKind::Other;
        }
        match cspace {
            Some(b"RGB ") => {
                let (Some(r), Some(g), Some(b)) = (
                    find_tag(icc, b"rXYZ").and_then(parse_xyz),
                    find_tag(icc, b"gXYZ").and_then(parse_xyz),
                    find_tag(icc, b"bXYZ").and_then(parse_xyz),
                ) else {
                    return IccKind::Other;
                };
                let (Some(rt), Some(gt), Some(bt)) = (
                    find_tag(icc, b"rTRC"),
                    find_tag(icc, b"gTRC"),
                    find_tag(icc, b"bTRC"),
                ) else {
                    return IccKind::Other;
                };
                if !is_srgb_trc(rt) || !is_srgb_trc(gt) || !is_srgb_trc(bt) {
                    return IccKind::Other;
                }
                let rgb = [r, g, b];
                if primaries_close(rgb, DISPLAY_P3_PRIMARIES) {
                    return IccKind::DisplayP3;
                }
                if primaries_close(rgb, SRGB_PRIMARIES) {
                    return IccKind::Srgb;
                }
                return IccKind::Other;
            }
            Some(b"GRAY") => {
                let Some(kt) = find_tag(icc, b"kTRC") else {
                    return IccKind::Other;
                };
                if is_srgb_trc(kt) {
                    return IccKind::GraySrgb;
                }
                return IccKind::Other;
            }
            _ => return IccKind::Other,
        }
    }

    // 測色タグがない最小合成プロファイルのみ `desc` / `mluc` で見当を付ける（線形・HDR 系は除外）
    if !matches!(cspace, Some(b"\0\0\0\0" | b"RGB ")) {
        return IccKind::Other;
    }
    classify_desc_fallback(icc)
}

/// sRGB のプロファイルとみなせるか。読めないプロファイルは sRGB とみなさない。
pub fn is_srgb(icc: &[u8]) -> bool {
    classify(icc) == IccKind::Srgb
}

/// Display P3（sRGB 伝達関数）のプロファイルか。
pub fn is_display_p3(icc: &[u8]) -> bool {
    classify(icc) == IccKind::DisplayP3
}

/// sRGB と同じ伝達関数（sRGB・Display P3・グレースケール sRGB）を持つプロファイルか。
pub fn has_srgb_transfer(icc: &[u8]) -> bool {
    matches!(
        classify(icc),
        IccKind::Srgb | IccKind::DisplayP3 | IccKind::GraySrgb
    )
}

#[cfg(test)]
mod tests {
    use rand_chacha::ChaCha8Rng;
    use rand_chacha::rand_core::{Rng, SeedableRng};

    use super::*;
    use crate::determinism::key_from_seed;

    fn pack_s15(v: f64) -> [u8; 4] {
        ((v * 65_536.0).round() as i32).to_be_bytes()
    }

    fn xyz_tag(v: [f64; 3]) -> Vec<u8> {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        t.extend_from_slice(&pack_s15(v[0]));
        t.extend_from_slice(&pack_s15(v[1]));
        t.extend_from_slice(&pack_s15(v[2]));
        t
    }

    fn desc_ascii(text: &str) -> Vec<u8> {
        let mut b = text.as_bytes().to_vec();
        b.push(0);
        let mut t = b"desc\0\0\0\0".to_vec();
        t.extend_from_slice(&(b.len() as u32).to_be_bytes());
        t.extend_from_slice(&b);
        t
    }

    fn mluc_tag(entries: &[(&[u8; 4], &str)]) -> Vec<u8> {
        let mut t = b"mluc\0\0\0\0".to_vec();
        t.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        t.extend_from_slice(&12u32.to_be_bytes());
        let mut strings = Vec::new();
        let base = 16 + entries.len() * 12;
        for (locale, text) in entries {
            let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            let off = base + strings.len();
            t.extend_from_slice(*locale);
            t.extend_from_slice(&(utf16.len() as u32).to_be_bytes());
            t.extend_from_slice(&(off as u32).to_be_bytes());
            strings.extend_from_slice(&utf16);
        }
        t.extend_from_slice(&strings);
        t
    }

    fn para_srgb_type3(d: f64) -> Vec<u8> {
        let mut t = b"para\0\0\0\0".to_vec();
        t.extend_from_slice(&3u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        for p in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, d] {
            t.extend_from_slice(&pack_s15(p));
        }
        t
    }

    fn para_srgb_type4() -> Vec<u8> {
        let mut t = b"para\0\0\0\0".to_vec();
        t.extend_from_slice(&4u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        for p in [
            2.4,
            1.0 / 1.055,
            0.055 / 1.055,
            1.0 / 12.92,
            0.040_45,
            0.0,
            0.0,
        ] {
            t.extend_from_slice(&pack_s15(p));
        }
        t
    }

    fn para_gamma(g: f64) -> Vec<u8> {
        let mut t = b"para\0\0\0\0".to_vec();
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&pack_s15(g));
        t
    }

    fn curv_srgb(n: usize) -> Vec<u8> {
        let mut t = b"curv\0\0\0\0".to_vec();
        t.extend_from_slice(&(n as u32).to_be_bytes());
        for i in 0..n {
            let v = i as f64 / (n - 1) as f64;
            let y = (srgb_to_linear(v) * 65_535.0).round() as u16;
            t.extend_from_slice(&y.to_be_bytes());
        }
        t
    }

    fn curv_gamma(g: f64) -> Vec<u8> {
        let mut t = b"curv\0\0\0\0".to_vec();
        t.extend_from_slice(&1u32.to_be_bytes());
        let fixed = (g * 256.0).round() as u16;
        t.extend_from_slice(&fixed.to_be_bytes());
        t
    }

    fn build_icc(cspace: &[u8; 4], pcs: &[u8; 4], tags: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut header = vec![0u8; 128];
        header[16..20].copy_from_slice(cspace);
        header[20..24].copy_from_slice(pcs);
        header[36..40].copy_from_slice(b"acsp");
        let mut table = Vec::new();
        table.extend_from_slice(&(tags.len() as u32).to_be_bytes());
        let mut body = Vec::new();
        let data_base = 128 + 4 + tags.len() * 12;
        for (sig, data) in tags {
            let off = data_base + body.len();
            table.extend_from_slice(*sig);
            table.extend_from_slice(&(off as u32).to_be_bytes());
            table.extend_from_slice(&(data.len() as u32).to_be_bytes());
            body.extend_from_slice(data);
            while body.len() % 4 != 0 {
                body.push(0);
            }
        }
        let mut out = Vec::with_capacity(header.len() + table.len() + body.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(&table);
        out.extend_from_slice(&body);
        let len = out.len() as u32;
        out[0..4].copy_from_slice(&len.to_be_bytes());
        out
    }

    /// タグの表に `desc` だけを持つ、最小のプロファイル。
    fn desc_only_profile(tag: &[u8]) -> Vec<u8> {
        let mut p = vec![0u8; 128];
        p.extend_from_slice(&1u32.to_be_bytes());
        p.extend_from_slice(b"desc");
        p.extend_from_slice(&144u32.to_be_bytes());
        p.extend_from_slice(&(tag.len() as u32).to_be_bytes());
        p.extend_from_slice(tag);
        p
    }

    fn sample_display_p3() -> Vec<u8> {
        let trc = para_srgb_type3(0.040_45);
        build_icc(
            b"RGB ",
            b"XYZ ",
            &[
                (b"desc", mluc_tag(&[(b"enUS", "Display P3")])),
                (b"wtpt", xyz_tag(WHITE_D50)),
                (b"rXYZ", xyz_tag([0.515_121, 0.241_196, -0.001_053])),
                (b"gXYZ", xyz_tag([0.291_977, 0.692_245, 0.041_885])),
                (b"bXYZ", xyz_tag([0.157_104, 0.066_574, 0.784_073])),
                (b"rTRC", trc.clone()),
                (b"gTRC", trc.clone()),
                (b"bTRC", trc),
            ],
        )
    }

    #[test]
    fn reads_desc_and_mluc_with_locale_priority() {
        let p = desc_only_profile(&desc_ascii("sRGB IEC61966-2.1"));
        assert_eq!(description(&p).as_deref(), Some("sRGB IEC61966-2.1"));
        assert!(is_srgb(&p));
        assert!(has_srgb_transfer(&p));

        let p3_desc = desc_only_profile(&mluc_tag(&[(b"enUS", "Display P3")]));
        assert_eq!(description(&p3_desc).as_deref(), Some("Display P3"));
        assert!(is_display_p3(&p3_desc));
        assert!(!is_srgb(&p3_desc));
        assert!(has_srgb_transfer(&p3_desc));

        // 言語優先順位：jaJP > ja* > enUS > en* > 先頭
        let multi = desc_only_profile(&mluc_tag(&[
            (b"frFR", "Affichage P3"),
            (b"enGB", "Display P3 UK"),
            (b"enUS", "Display P3 US"),
            (b"jaJP", "ディスプレイ P3"),
        ]));
        assert_eq!(description(&multi).as_deref(), Some("ディスプレイ P3"));

        let en_priority = desc_only_profile(&mluc_tag(&[
            (b"deDE", "Anzeige P3"),
            (b"enGB", "Display P3 UK"),
            (b"enUS", "Display P3 US"),
        ]));
        assert_eq!(description(&en_priority).as_deref(), Some("Display P3 US"));

        let fallback_first =
            desc_only_profile(&mluc_tag(&[(b"frFR", "Premier"), (b"deDE", "Zweiter")]));
        assert_eq!(description(&fallback_first).as_deref(), Some("Premier"));

        // 壊れたもの・短いものは読まない
        assert!(!is_srgb(&[0u8; 10]));
        assert!(!is_srgb(&p3_desc[..150]));
        assert_eq!(description(&[0u8; 10]), None);
    }

    #[test]
    fn classifies_display_p3_with_negative_rxyz_z_and_srgb_variants() {
        // Apple 実物同等の Display P3（rXYZ.z = -0.001053 の負の s15Fixed16Number）
        let p3 = sample_display_p3();
        assert_eq!(classify(&p3), IccKind::DisplayP3);
        assert!(is_display_p3(&p3));
        assert!(!is_srgb(&p3));
        assert!(has_srgb_transfer(&p3));

        // Display P3 + para type 4（lcms2/skcms 形式）
        let trc4 = para_srgb_type4();
        let p3_t4 = build_icc(
            b"RGB ",
            b"XYZ ",
            &[
                (b"desc", mluc_tag(&[(b"enUS", "Custom P3")])),
                (b"wtpt", xyz_tag(WHITE_D50)),
                (b"rXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[0])),
                (b"gXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[1])),
                (b"bXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[2])),
                (b"rTRC", trc4.clone()),
                (b"gTRC", trc4.clone()),
                (b"bTRC", trc4),
            ],
        );
        // 説明文に "Display P3" がなくてもタグから Display P3 と判定する
        assert_eq!(classify(&p3_t4), IccKind::DisplayP3);

        // sRGB v2（1024 点 curv LUT + D65 wtpt）
        let lut = curv_srgb(1024);
        let srgb_v2 = build_icc(
            b"RGB ",
            b"XYZ ",
            &[
                (b"desc", desc_ascii("sRGB Profile")),
                (b"wtpt", xyz_tag(WHITE_D65)),
                (b"rXYZ", xyz_tag(SRGB_PRIMARIES[0])),
                (b"gXYZ", xyz_tag(SRGB_PRIMARIES[1])),
                (b"bXYZ", xyz_tag(SRGB_PRIMARIES[2])),
                (b"rTRC", lut.clone()),
                (b"gTRC", lut.clone()),
                (b"bTRC", lut),
            ],
        );
        assert_eq!(classify(&srgb_v2), IccKind::Srgb);
        assert!(is_srgb(&srgb_v2));
        assert!(has_srgb_transfer(&srgb_v2));

        // IEC 1998 の d = 0.03928 も sRGB として受理
        let trc98 = para_srgb_type3(0.039_28);
        let srgb_98 = build_icc(
            b"RGB ",
            b"XYZ ",
            &[
                (b"wtpt", xyz_tag(WHITE_D50)),
                (b"rXYZ", xyz_tag(SRGB_PRIMARIES[0])),
                (b"gXYZ", xyz_tag(SRGB_PRIMARIES[1])),
                (b"bXYZ", xyz_tag(SRGB_PRIMARIES[2])),
                (b"rTRC", trc98.clone()),
                (b"gTRC", trc98.clone()),
                (b"bTRC", trc98),
            ],
        );
        assert_eq!(classify(&srgb_98), IccKind::Srgb);
    }

    #[test]
    fn classifies_gray_srgb_and_rejects_other_profiles() {
        // macOS 標準 Generic Gray Gamma 2.2 Profile（cspace = GRAY, kTRC = 1024 点 sRGB LUT）
        let gray22 = build_icc(
            b"GRAY",
            b"XYZ ",
            &[
                (b"desc", desc_ascii("Generic Gray Gamma 2.2 Profile")),
                (b"wtpt", xyz_tag(WHITE_D65)),
                (b"kTRC", curv_srgb(1024)),
            ],
        );
        assert_eq!(classify(&gray22), IccKind::GraySrgb);
        assert!(!is_srgb(&gray22));
        assert!(!is_display_p3(&gray22));
        assert!(has_srgb_transfer(&gray22));

        // Generic Gray Profile（ガンマ 1.8）は Other
        let gray18 = build_icc(
            b"GRAY",
            b"XYZ ",
            &[
                (b"desc", desc_ascii("Generic Gray Profile")),
                (b"wtpt", xyz_tag(WHITE_D65)),
                (b"kTRC", curv_gamma(1.8)),
            ],
        );
        assert_eq!(classify(&gray18), IccKind::Other);
        assert!(!has_srgb_transfer(&gray18));

        // curv n == 2（線形 [0, 65535]）は Other（誤認しない）
        let mut linear_curv = b"curv\0\0\0\0".to_vec();
        linear_curv.extend_from_slice(&2u32.to_be_bytes());
        linear_curv.extend_from_slice(&0u16.to_be_bytes());
        linear_curv.extend_from_slice(&65_535u16.to_be_bytes());
        let p3_linear = build_icc(
            b"RGB ",
            b"XYZ ",
            &[
                (b"desc", mluc_tag(&[(b"enUS", "Display P3")])),
                (b"wtpt", xyz_tag(WHITE_D50)),
                (b"rXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[0])),
                (b"gXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[1])),
                (b"bXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[2])),
                (b"rTRC", linear_curv.clone()),
                (b"gTRC", linear_curv.clone()),
                (b"bTRC", linear_curv),
            ],
        );
        assert_eq!(classify(&p3_linear), IccKind::Other);

        // Adobe RGB 1998 → Other
        let g22 = curv_gamma(2.2);
        let adobe = build_icc(
            b"RGB ",
            b"XYZ ",
            &[
                (b"desc", desc_ascii("Adobe RGB (1998)")),
                (b"wtpt", xyz_tag(WHITE_D65)),
                (b"rXYZ", xyz_tag([0.609_741, 0.311_111, 0.019_470])),
                (b"gXYZ", xyz_tag([0.205_276, 0.625_671, 0.060_867])),
                (b"bXYZ", xyz_tag([0.149_185, 0.063_217, 0.744_568])),
                (b"rTRC", g22.clone()),
                (b"gTRC", g22.clone()),
                (b"bTRC", g22),
            ],
        );
        assert_eq!(classify(&adobe), IccKind::Other);
        assert_eq!(description(&adobe).as_deref(), Some("Adobe RGB (1998)"));

        // DCI-P3（ガンマ 2.6・異なる原色）→ Other
        let g26 = para_gamma(2.6);
        let dci = build_icc(
            b"RGB ",
            b"XYZ ",
            &[
                (b"desc", mluc_tag(&[(b"enUS", "DCI(P3) RGB")])),
                (b"wtpt", xyz_tag(WHITE_D50)),
                (b"rXYZ", xyz_tag([0.486_160, 0.226_685, -0.000_809])),
                (b"gXYZ", xyz_tag([0.323_853, 0.710_327, 0.043_228])),
                (b"bXYZ", xyz_tag([0.154_190, 0.062_988, 0.782_471])),
                (b"rTRC", g26.clone()),
                (b"gTRC", g26.clone()),
                (b"bTRC", g26),
            ],
        );
        assert_eq!(classify(&dci), IccKind::Other);

        // ITU-709（sRGB 原色だが BT.709 TRC）→ Other
        let mut bt709_trc = b"para\0\0\0\0".to_vec();
        bt709_trc.extend_from_slice(&3u16.to_be_bytes());
        bt709_trc.extend_from_slice(&0u16.to_be_bytes());
        for p in [1.0 / 0.45, 1.0 / 1.099, 0.099 / 1.099, 1.0 / 4.5, 0.081] {
            bt709_trc.extend_from_slice(&pack_s15(p));
        }
        let bt709 = build_icc(
            b"RGB ",
            b"XYZ ",
            &[
                (b"desc", desc_ascii("sRGB-looking BT.709")),
                (b"wtpt", xyz_tag(WHITE_D50)),
                (b"rXYZ", xyz_tag(SRGB_PRIMARIES[0])),
                (b"gXYZ", xyz_tag(SRGB_PRIMARIES[1])),
                (b"bXYZ", xyz_tag(SRGB_PRIMARIES[2])),
                (b"rTRC", bt709_trc.clone()),
                (b"gTRC", bt709_trc.clone()),
                (b"bTRC", bt709_trc),
            ],
        );
        assert_eq!(classify(&bt709), IccKind::Other);

        // CLUT（A2B0..A2B2 / B2A0..B2A2 / D2B0 / B2D0）付きは原色・TRC が一致しても Other
        let trc = para_srgb_type3(0.040_45);
        for clut in CLUT_TAGS {
            let with_clut = build_icc(
                b"RGB ",
                b"XYZ ",
                &[
                    (b"desc", mluc_tag(&[(b"enUS", "Display P3")])),
                    (b"wtpt", xyz_tag(WHITE_D50)),
                    (b"rXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[0])),
                    (b"gXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[1])),
                    (b"bXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[2])),
                    (b"rTRC", trc.clone()),
                    (b"gTRC", trc.clone()),
                    (b"bTRC", trc.clone()),
                    (clut, vec![0u8; 32]),
                ],
            );
            assert_eq!(classify(&with_clut), IccKind::Other, "clut={clut:?}");
        }

        // wtpt 欠落（タグなし）は原色・TRC 一致なら許容、wtpt が存在して D50/D65 以外や破損なら Other
        let p3_no_wtpt = build_icc(
            b"RGB ",
            b"XYZ ",
            &[
                (b"rXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[0])),
                (b"gXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[1])),
                (b"bXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[2])),
                (b"rTRC", trc.clone()),
                (b"gTRC", trc.clone()),
                (b"bTRC", trc.clone()),
            ],
        );
        assert_eq!(classify(&p3_no_wtpt), IccKind::DisplayP3);
        let p3_bad_wtpt = build_icc(
            b"RGB ",
            b"XYZ ",
            &[
                (b"wtpt", xyz_tag([0.894_59, 1.0, 0.954_42])), // DCI 白色点
                (b"rXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[0])),
                (b"gXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[1])),
                (b"bXYZ", xyz_tag(DISPLAY_P3_PRIMARIES[2])),
                (b"rTRC", trc.clone()),
                (b"gTRC", trc.clone()),
                (b"bTRC", trc),
            ],
        );
        assert_eq!(classify(&p3_bad_wtpt), IccKind::Other);

        // desc のみでも Linear / PQ / HLG / scRGB / 1.8 / DCI は Other
        for bad in [
            "Display P3 Linear",
            "Linear sRGB",
            "Display P3 PQ",
            "sRGB HLG",
            "scRGB",
            "sRGB Gamma 1.8",
            "DCI Display P3",
        ] {
            assert_eq!(
                classify(&desc_only_profile(&desc_ascii(bad))),
                IccKind::Other,
                "bad={bad}"
            );
        }
    }

    #[test]
    fn mluc_fallback_handles_multilingual_and_caps_huge_records() {
        // jaJP と enUS が共存する測色タグなし最小合成プロファイル：description は jaJP、classify は enUS を見て DisplayP3
        let ja_en_p3 = desc_only_profile(&mluc_tag(&[
            (b"jaJP", "ディスプレイ P3"),
            (b"enUS", "Display P3"),
        ]));
        assert_eq!(description(&ja_en_p3).as_deref(), Some("ディスプレイ P3"));
        assert_eq!(classify(&ja_en_p3), IccKind::DisplayP3);

        // どちらかの言語に除外語があれば Other
        let ja_en_linear = desc_only_profile(&mluc_tag(&[
            (b"jaJP", "ディスプレイ P3"),
            (b"enUS", "Display P3 Linear"),
        ]));
        assert_eq!(classify(&ja_en_linear), IccKind::Other);

        // 1,024 レコードが同じ巨大な領域（64 KiB）を指す mluc でも上限で切り詰められ高速に終わる
        let huge_payload: Vec<u8> = "A"
            .repeat(32_768)
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        let mut tag = b"mluc\0\0\0\0".to_vec();
        let n = 1_024u32;
        tag.extend_from_slice(&n.to_be_bytes());
        tag.extend_from_slice(&12u32.to_be_bytes());
        let payload_off = 16 + (n as usize) * 12;
        for i in 0..n {
            // 先頭は frFR、末尾に enUS・jaJP を置いて全走査させる
            let loc = if i == n - 1 {
                b"jaJP"
            } else if i == n - 2 {
                b"enUS"
            } else {
                b"frFR"
            };
            tag.extend_from_slice(loc);
            tag.extend_from_slice(&(huge_payload.len() as u32).to_be_bytes());
            tag.extend_from_slice(&(payload_off as u32).to_be_bytes());
        }
        tag.extend_from_slice(&huge_payload);
        let p = desc_only_profile(&tag);
        let d = description(&p).unwrap();
        // UTF-16BE MAX_DESC_BYTES = 1024 B → 512 文字に切り詰められる
        assert_eq!(d.len(), MAX_DESC_BYTES / 2);
        assert_eq!(classify(&p), IccKind::Other);

        // ASCII desc の長大文字列も MAX_DESC_BYTES で切り詰められる
        let huge_ascii = desc_only_profile(&desc_ascii(&"B".repeat(8_192)));
        let da = description(&huge_ascii).unwrap();
        assert_eq!(da.len(), MAX_DESC_BYTES);
    }

    /// 決定的な ChaCha8 ランダム破損変異でパニック・無限ループが起きないこと（.claude/rules/engine.md）。
    #[test]
    fn random_corruption_never_panics() {
        let seeds = [
            sample_display_p3(),
            build_icc(
                b"GRAY",
                b"XYZ ",
                &[
                    (b"desc", desc_ascii("Gray")),
                    (b"wtpt", xyz_tag(WHITE_D65)),
                    (b"kTRC", curv_srgb(64)),
                ],
            ),
            desc_only_profile(&mluc_tag(&[(b"jaJP", "テスト"), (b"enUS", "Test")])),
        ];
        let mut rng = ChaCha8Rng::from_seed(key_from_seed(0x5033_1CC0));
        for case in 0..2_000usize {
            let base = &seeds[case % seeds.len()];
            let mut buf = base.clone();
            match case % 5 {
                0 => {
                    // ランダム位置を切り詰め
                    let cut = (rng.next_u32() as usize) % (buf.len() + 1);
                    buf.truncate(cut);
                }
                1 => {
                    // 複数バイトをランダム書き換え
                    let flips = 1 + (rng.next_u32() as usize) % 16;
                    for _ in 0..flips {
                        let i = (rng.next_u32() as usize) % buf.len();
                        buf[i] = rng.next_u32() as u8;
                    }
                }
                2 => {
                    // 完全にランダムなバイト列
                    let len = (rng.next_u32() as usize) % 512;
                    buf = (0..len).map(|_| rng.next_u32() as u8).collect();
                }
                3 => {
                    // ヘッダ・タグ表の数値に境界値（0xFFFF_FFFF, 0x8000_0000 等）を注入
                    let at = ((rng.next_u32() as usize) % (buf.len().saturating_sub(4).max(1)))
                        .min(buf.len().saturating_sub(4));
                    let extreme: u32 = match rng.next_u32() % 4 {
                        0 => u32::MAX,
                        1 => 0x8000_0000,
                        2 => 0,
                        _ => 0x7FFF_FFFF,
                    };
                    if at + 4 <= buf.len() {
                        buf[at..at + 4].copy_from_slice(&extreme.to_be_bytes());
                    }
                }
                _ => {
                    // 末尾へランダム拡張＋1 箇所反転
                    let extra = (rng.next_u32() as usize) % 64;
                    buf.extend((0..extra).map(|_| rng.next_u32() as u8));
                    let i = (rng.next_u32() as usize) % buf.len();
                    buf[i] ^= 0xFF;
                }
            }
            let _ = classify(&buf);
            let _ = description(&buf);
            let _ = has_srgb_transfer(&buf);
        }
    }
}
