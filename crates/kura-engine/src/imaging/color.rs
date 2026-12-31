//! 色の管理：ICC 行列＋TRC プロファイルの解析・作業色空間への決定的変換・標準 ICC 生成
//! （M20 段 6。docs/editing.md §5.2・§20.6・ADR-260）。
//!
//! - 測色変換は ICC PCS（D50・Relative Colorimetric）基準で行う。
//! - ICC v2 / v4 の RGB Matrix+TRC プロファイルの `rXYZ`・`gXYZ`・`bXYZ` タグは、仕様上すでに PCS D50 へ
//!   色順応済みのため、読み取った原色行列へ重ねて Bradford 変換を掛けない（二重色順応を防ぐ）。
//!   代わりに `rXYZ + gXYZ + bXYZ` が D50 近傍であることを検証したうえで、s15Fixed16 量子化誤差による
//!   白点のわずかなずれだけを厳密な D50（`[63190/65536, 1.0, 54061/65536]`）へ正規化し、白 `(1,1,1)` と
//!   無彩色グレー軸 `(v,v,v)` の完全保存を保証する。
//! - 超越関数は `crate::math::pow` のみ使用し、OS の libm は一切使わない。

use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

use crate::doc::WorkingColorSpace;
use crate::error::{EngineError, Issue, IssueCode};
use crate::geom::IRect;
use crate::imaging::icc::{
    self, CLUT_TAGS, DISPLAY_P3_PRIMARIES, IccKind, SRGB_PRIMARIES, TRC_SAMPLES, TRC_TOL, be16,
    be32, find_tag, has_tag_entry, is_srgb_trc, parse_xyz, primaries_close, s15_fixed16, tag_count,
    xyz_close,
};
use crate::imaging::linear::{self, srgb_to_linear};
use crate::imaging::pixels::is_gray;
use crate::math;
use crate::monitor::Monitor;
use crate::render::region::{FrameTiles, Tiles};
use crate::value::{Frame, Frames, Image, ImageMeta, Palette, PixelFormat, Raster, TILE, Value};

/// 変換先の標準色空間（`color.convert` v1 および内部変換核。docs/editing.md §20.6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum ColorSpace {
    Srgb,
    DisplayP3,
    AdobeRgb,
    ProPhoto,
}

impl From<WorkingColorSpace> for ColorSpace {
    fn from(ws: WorkingColorSpace) -> Self {
        match ws {
            WorkingColorSpace::Srgb => Self::Srgb,
            WorkingColorSpace::DisplayP3 => Self::DisplayP3,
        }
    }
}

/// ICC.1:2010 厳密 D50 PCS 白色点（`s15Fixed16Number`: `0x0000F6D6`, `0x00010000`, `0x0000D32D`）。
const WHITE_D50_EXACT: [f64; 3] = [63_190.0 / 65_536.0, 1.0, 54_061.0 / 65_536.0];
/// `rXYZ + gXYZ + bXYZ` が D50 と一致するとみなす許容誤差。
const WHITE_SUM_TOL: f64 = 0.02;
/// 非特異行列とみなす行列式の下限。
const MIN_DET: f64 = 1e-6;
/// `curv` 表で受け入れる要素数の上限（巨大・破損プロファイル防御）。
const MAX_CURV_ENTRIES: usize = 65_536;
/// `para` で受け入れる指数 `g` の上限（極端な破損値でのオーバーフロー防止）。
const MAX_GAMMA: f64 = 100.0;

/// Adobe RGB (1998) の仕様ガンマ（`u8Fixed8Number` `0x0233 = 563/256 ≈ 2.19921875`）。
const ADOBE_RGB_GAMMA: f64 = 563.0 / 256.0;

/// Adobe RGB (1998) 原色（Bradford D65→D50 順応後、列ベクトル `[rXYZ, gXYZ, bXYZ]`）。
const ADOBE_RGB_PRIMARIES: [[f64; 3]; 3] = [
    [0.609_74, 0.311_11, 0.019_47],
    [0.205_27, 0.625_67, 0.060_87],
    [0.149_19, 0.063_21, 0.744_57],
];

/// ProPhoto RGB（ROMM RGB）原色（D50 原生、列ベクトル `[rXYZ, gXYZ, bXYZ]`）。
const PROPHOTO_PRIMARIES: [[f64; 3]; 3] = [
    [0.797_67, 0.288_04, 0.0],
    [0.135_19, 0.711_88, 0.0],
    [0.031_34, 0.000_09, 0.824_91],
];

/// 凍結 RGB→XYZ(D50) 行列（行優先 `M[row][col]`、各行の和は厳密な `WHITE_D50_EXACT`）。
const M_SRGB: [[f64; 3]; 3] = [
    [
        0.436_042_041_654_144,
        0.385_114_130_327_590,
        0.143_046_708_877_641,
    ],
    [
        0.222_484_822_719_073,
        0.716_904_545_938_454,
        0.060_610_631_342_473,
    ],
    [
        0.013_920_284_402_028,
        0.097_067_599_867_025,
        0.713_917_511_238_760,
    ],
];

const M_DISPLAY_P3: [[f64; 3]; 3] = [
    [
        0.515_119_600_277_762,
        0.291_978_856_634_250,
        0.157_104_423_947_363,
    ],
    [
        0.241_189_531_359_805,
        0.692_243_412_348_880,
        0.066_567_056_291_315,
    ],
    [
        -0.001_050_446_122_036,
        0.041_879_086_357_978,
        0.784_076_755_271_871,
    ],
];

const M_ADOBE_RGB: [[f64; 3]; 3] = [
    [
        0.609_741_893_555_458,
        0.205_273_427_792_258,
        0.149_187_559_511_658,
    ],
    [
        0.311_112_929_793_312,
        0.625_674_485_720_183,
        0.063_212_584_486_505,
    ],
    [
        0.019_465_509_651_144,
        0.060_874_617_420_803,
        0.744_565_268_435_865,
    ],
];

const M_PROPHOTO: [[f64; 3]; 3] = [
    [
        0.797_668_983_789_303,
        0.135_192_116_237_947,
        0.031_341_780_832_125,
    ],
    [
        0.288_038_085_476_116,
        0.711_876_281_242_922,
        0.000_085_633_280_962,
    ],
    [0.0, 0.0, 0.824_905_395_507_812_5],
];

/// 標準色空間の凍結 RGB→XYZ(D50) 行列。
pub fn space_to_xyz(space: ColorSpace) -> [[f64; 3]; 3] {
    match space {
        ColorSpace::Srgb => M_SRGB,
        ColorSpace::DisplayP3 => M_DISPLAY_P3,
        ColorSpace::AdobeRgb => M_ADOBE_RGB,
        ColorSpace::ProPhoto => M_PROPHOTO,
    }
}

/// 3×3 行列の行列式。
fn mat3_det(m: [[f64; 3]; 3]) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

/// 3×3 行列の逆行列（特異または非有限なら None）。
fn mat3_inv(m: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let det = mat3_det(m);
    if !det.is_finite() || det.abs() <= MIN_DET {
        return None;
    }
    let inv_det = 1.0 / det;
    let out = [
        [
            (m[1][1] * m[2][2] - m[1][2] * m[2][1]) * inv_det,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * inv_det,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * inv_det,
        ],
        [
            (m[1][2] * m[2][0] - m[1][0] * m[2][2]) * inv_det,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * inv_det,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * inv_det,
        ],
        [
            (m[1][0] * m[2][1] - m[1][1] * m[2][0]) * inv_det,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * inv_det,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * inv_det,
        ],
    ];
    out.iter().flatten().all(|x| x.is_finite()).then_some(out)
}

/// 3×3 行列積 `A * B`。
fn mat3_mul(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    out
}

/// 標準色空間の凍結 3×3 変換行列 `from` → `to`（線形光 RGB、PCS D50 経由。M33b）。
pub fn rgb_to_rgb_matrix(from: ColorSpace, to: ColorSpace) -> [[f64; 3]; 3] {
    mat3_mul(xyz_to_space(to), space_to_xyz(from))
}

/// 標準色空間の凍結 XYZ(D50)→RGB 逆行列。
fn xyz_to_space(space: ColorSpace) -> [[f64; 3]; 3] {
    static INV_SRGB: OnceLock<[[f64; 3]; 3]> = OnceLock::new();
    static INV_P3: OnceLock<[[f64; 3]; 3]> = OnceLock::new();
    static INV_ADOBE: OnceLock<[[f64; 3]; 3]> = OnceLock::new();
    static INV_PROPHOTO: OnceLock<[[f64; 3]; 3]> = OnceLock::new();
    let compute = || mat3_inv(space_to_xyz(space)).unwrap_or(M_SRGB);
    match space {
        ColorSpace::Srgb => *INV_SRGB.get_or_init(compute),
        ColorSpace::DisplayP3 => *INV_P3.get_or_init(compute),
        ColorSpace::AdobeRgb => *INV_ADOBE.get_or_init(compute),
        ColorSpace::ProPhoto => *INV_PROPHOTO.get_or_init(compute),
    }
}

/// Adobe RGB (1998) の復号伝達関数（符号化値 → 線形光）。
pub fn adobe_rgb_to_linear(v: f64) -> f64 {
    if v <= 0.0 {
        0.0
    } else if v >= 1.0 {
        1.0
    } else {
        math::pow(v, ADOBE_RGB_GAMMA)
    }
}

/// ProPhoto RGB（ISO 22028-2 ROMM RGB）の復号伝達関数（符号化値 → 線形光）。
pub fn prophoto_to_linear(v: f64) -> f64 {
    if v <= 0.0 {
        0.0
    } else if v < 1.0 / 32.0 {
        v / 16.0
    } else if v >= 1.0 {
        1.0
    } else {
        math::pow(v, 1.8)
    }
}

/// 8・16 ビット高速符号化表（`imaging::linear::Tables` と同じしきい値探索・`OnceLock` で 1 度だけ構築）。
const ENCODE_BUCKETS_8: usize = 4_096;
const ENCODE_EST_16: usize = 1_024;

struct CustomEncodeTables {
    enc8: [f32; 255],
    buckets8: Vec<(u8, u8)>,
    enc16: Vec<f32>,
    est16: Vec<f32>,
}

#[inline]
fn encode_bucket8(l: f32) -> usize {
    ((l.sqrt() * ENCODE_BUCKETS_8 as f32) as usize).min(ENCODE_BUCKETS_8 - 1)
}

impl CustomEncodeTables {
    fn build(decode: fn(f64) -> f64) -> Self {
        let mut enc8 = [0.0f32; 255];
        for (v, slot) in enc8.iter_mut().enumerate() {
            *slot = decode((v as f64 + 0.5) / 255.0) as f32;
        }
        let mut buckets8 = vec![(0u8, 0u8); ENCODE_BUCKETS_8];
        let mut lo = 0usize;
        let mut hi = 0usize;
        for (b, slot) in buckets8.iter_mut().enumerate() {
            while lo < enc8.len() && encode_bucket8(enc8[lo]) < b {
                lo += 1;
            }
            if hi < lo {
                hi = lo;
            }
            while hi < enc8.len() && encode_bucket8(enc8[hi]) <= b {
                hi += 1;
            }
            *slot = (lo as u8, hi as u8);
        }
        let enc16: Vec<f32> = (0..65_535u32)
            .map(|v| decode((f64::from(v) + 0.5) / 65_535.0) as f32)
            .collect();
        let mut est16 = Vec::with_capacity(ENCODE_EST_16 + 1);
        for i in 0..=ENCODE_EST_16 {
            let u = i as f32 / ENCODE_EST_16 as f32;
            let l = u * u;
            let idx = enc16.partition_point(|&th| th <= l);
            est16.push(idx as f32);
        }
        Self {
            enc8,
            buckets8,
            enc16,
            est16,
        }
    }

    #[inline]
    fn encode_u8(&self, l: f32) -> u8 {
        if l.is_nan() || l <= 0.0 {
            return 0;
        }
        if l >= 1.0 {
            return 255;
        }
        let (b_lo, b_hi) = self.buckets8[encode_bucket8(l)];
        let lo = usize::from(b_lo);
        let hi = usize::from(b_hi);
        let mut c = lo as u32;
        for &th in &self.enc8[lo..hi] {
            c += u32::from(th <= l);
        }
        c as u8
    }

    #[inline]
    fn encode_u16(&self, l: f32) -> u16 {
        if l.is_nan() || l <= 0.0 {
            return 0;
        }
        if l >= 1.0 {
            return 65_535;
        }
        let max = self.enc16.len();
        let u = l.sqrt() * ENCODE_EST_16 as f32;
        let idx = (u as usize).min(ENCODE_EST_16 - 1);
        let frac = u - idx as f32;
        let e0 = self.est16[idx];
        let e1 = self.est16[idx + 1];
        let mut c = ((e0 + frac * (e1 - e0) + 0.5) as usize).min(max);
        while c > 0 && self.enc16[c - 1] > l {
            c -= 1;
        }
        while c < max && self.enc16[c] <= l {
            c += 1;
        }
        c as u16
    }
}

fn adobe_encode_tables() -> &'static CustomEncodeTables {
    static T: OnceLock<CustomEncodeTables> = OnceLock::new();
    T.get_or_init(|| CustomEncodeTables::build(adobe_rgb_to_linear))
}

fn prophoto_encode_tables() -> &'static CustomEncodeTables {
    static T: OnceLock<CustomEncodeTables> = OnceLock::new();
    T.get_or_init(|| CustomEncodeTables::build(prophoto_to_linear))
}

/// 変換先色空間の線形光 → 8 ビット符号化（`Srgb`/`DisplayP3` は `imaging::linear::Tables` とビット一致）。
#[inline]
fn encode_u8(space: ColorSpace, linear_val: f64) -> u8 {
    let l = linear_val.clamp(0.0, 1.0) as f32;
    match space {
        ColorSpace::Srgb | ColorSpace::DisplayP3 => linear::tables(false).encode(l) as u8,
        ColorSpace::AdobeRgb => adobe_encode_tables().encode_u8(l),
        ColorSpace::ProPhoto => prophoto_encode_tables().encode_u8(l),
    }
}

/// 変換先色空間の線形光 → 16 ビット符号化（`Srgb`/`DisplayP3` は `imaging::linear::Tables` とビット一致）。
#[inline]
fn encode_u16(space: ColorSpace, linear_val: f64) -> u16 {
    let l = linear_val.clamp(0.0, 1.0) as f32;
    match space {
        ColorSpace::Srgb | ColorSpace::DisplayP3 => linear::tables(true).encode(l) as u16,
        ColorSpace::AdobeRgb => adobe_encode_tables().encode_u16(l),
        ColorSpace::ProPhoto => prophoto_encode_tables().encode_u16(l),
    }
}

/// 解析した ICC 伝達関数（符号化値 `[0, 1]` → 線形光 `[0, 1]`）。
#[derive(Debug, Clone, PartialEq)]
pub enum Trc {
    Linear,
    Gamma(f64),
    Lut(Vec<u16>),
    Para0 {
        g: f64,
    },
    Para1 {
        g: f64,
        a: f64,
        b: f64,
    },
    Para2 {
        g: f64,
        a: f64,
        b: f64,
        c: f64,
    },
    Para3 {
        g: f64,
        a: f64,
        b: f64,
        c: f64,
        d: f64,
    },
    Para4 {
        g: f64,
        a: f64,
        b: f64,
        c: f64,
        d: f64,
        e: f64,
        f: f64,
    },
    /// 標準 sRGB 伝達関数（`desc` のみプロファイルや未指定入力用）。
    Srgb,
}

impl Trc {
    /// 符号化値 `x ∈ [0, 1]` を線形光へ評価する（負の底・非有限・極端な範囲外は None）。
    pub fn eval(&self, x: f64) -> Option<f64> {
        let pow_safe = |base: f64, g: f64| -> Option<f64> {
            if !base.is_finite() || base < 0.0 || !g.is_finite() || g <= 0.0 || g > MAX_GAMMA {
                return None;
            }
            if base == 0.0 {
                Some(0.0)
            } else {
                let y = math::pow(base, g);
                y.is_finite().then_some(y)
            }
        };
        let y = match self {
            Self::Linear => x,
            Self::Gamma(g) => pow_safe(x, *g)?,
            Self::Lut(entries) => {
                let n = entries.len();
                if n < 2 {
                    return None;
                }
                let pos = x.clamp(0.0, 1.0) * ((n - 1) as f64);
                let lo = (pos as usize).min(n - 1);
                let hi = (lo + 1).min(n - 1);
                let frac = pos - (lo as f64);
                let y0 = f64::from(entries[lo]) / 65_535.0;
                let y1 = f64::from(entries[hi]) / 65_535.0;
                y0 + (y1 - y0) * frac
            }
            Self::Para0 { g } => pow_safe(x, *g)?,
            Self::Para1 { g, a, b } => {
                let thresh = -b / a;
                if x >= thresh {
                    pow_safe(math::max(a * x + b, 0.0), *g)?
                } else {
                    0.0
                }
            }
            Self::Para2 { g, a, b, c } => {
                let thresh = -b / a;
                if x >= thresh {
                    pow_safe(math::max(a * x + b, 0.0), *g)? + c
                } else {
                    *c
                }
            }
            Self::Para3 { g, a, b, c, d } => {
                if x < *d {
                    c * x
                } else {
                    pow_safe(a * x + b, *g)?
                }
            }
            Self::Para4 {
                g,
                a,
                b,
                c,
                d,
                e,
                f,
            } => {
                if x < *d {
                    c * x + f
                } else {
                    pow_safe(a * x + b, *g)? + e
                }
            }
            Self::Srgb => srgb_to_linear(x),
        };
        (y.is_finite() && (-0.05..=1.05).contains(&y)).then_some(y.clamp(0.0, 1.0))
    }

    /// 1D 復号表（`steps + 1` 項目：`0..=steps`）を作る。
    fn build_lut(&self, steps: usize) -> Option<Vec<f64>> {
        let mut lut = Vec::new();
        lut.try_reserve_exact(steps.checked_add(1)?).ok()?;
        let denom = steps as f64;
        for i in 0..=steps {
            lut.push(self.eval(i as f64 / denom)?);
        }
        Some(lut)
    }

    fn matches_curve(&self, reference: fn(f64) -> f64) -> bool {
        TRC_SAMPLES.iter().all(|&v| {
            self.eval(v)
                .is_some_and(|y| (y - reference(v)).abs() <= TRC_TOL)
        })
    }
}

/// `curv`（`n == 0` / `1` / `2..=65536`）または `para`（`funcType 0..=4`）タグを解析する。
fn parse_trc(tag: &[u8]) -> Option<Trc> {
    let trc = match tag.get(0..4)? {
        b"curv" => {
            let n = be32(tag, 8)? as usize;
            if n > MAX_CURV_ENTRIES {
                return None;
            }
            match n {
                0 => Trc::Linear,
                1 => {
                    let raw = be16(tag, 12)?;
                    if raw == 0 {
                        return None;
                    }
                    let g = f64::from(raw) / 256.0;
                    if g <= 0.0 || g > MAX_GAMMA {
                        return None;
                    }
                    Trc::Gamma(g)
                }
                _ => {
                    let need = n.checked_mul(2)?.checked_add(12)?;
                    if tag.len() < need {
                        return None;
                    }
                    let mut entries = Vec::new();
                    entries.try_reserve_exact(n).ok()?;
                    for i in 0..n {
                        entries.push(be16(tag, 12 + i * 2)?);
                    }
                    Trc::Lut(entries)
                }
            }
        }
        b"para" => {
            let func = be16(tag, 8)?;
            match func {
                0 => {
                    if tag.len() < 16 {
                        return None;
                    }
                    let g = s15_fixed16(tag, 12)?;
                    if !g.is_finite() || g <= 0.0 || g > MAX_GAMMA {
                        return None;
                    }
                    Trc::Para0 { g }
                }
                1 => {
                    if tag.len() < 24 {
                        return None;
                    }
                    let g = s15_fixed16(tag, 12)?;
                    let a = s15_fixed16(tag, 16)?;
                    let b = s15_fixed16(tag, 20)?;
                    if !g.is_finite()
                        || g <= 0.0
                        || g > MAX_GAMMA
                        || !a.is_finite()
                        || a <= 0.0
                        || !b.is_finite()
                    {
                        return None;
                    }
                    Trc::Para1 { g, a, b }
                }
                2 => {
                    if tag.len() < 28 {
                        return None;
                    }
                    let g = s15_fixed16(tag, 12)?;
                    let a = s15_fixed16(tag, 16)?;
                    let b = s15_fixed16(tag, 20)?;
                    let c = s15_fixed16(tag, 24)?;
                    if !g.is_finite()
                        || g <= 0.0
                        || g > MAX_GAMMA
                        || !a.is_finite()
                        || a <= 0.0
                        || !b.is_finite()
                        || !c.is_finite()
                    {
                        return None;
                    }
                    Trc::Para2 { g, a, b, c }
                }
                3 => {
                    if tag.len() < 32 {
                        return None;
                    }
                    let g = s15_fixed16(tag, 12)?;
                    let a = s15_fixed16(tag, 16)?;
                    let b = s15_fixed16(tag, 20)?;
                    let c = s15_fixed16(tag, 24)?;
                    let d = s15_fixed16(tag, 28)?;
                    if !g.is_finite()
                        || g <= 0.0
                        || g > MAX_GAMMA
                        || ![a, b, c, d].iter().all(|v| v.is_finite())
                    {
                        return None;
                    }
                    Trc::Para3 { g, a, b, c, d }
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
                    if !g.is_finite()
                        || g <= 0.0
                        || g > MAX_GAMMA
                        || ![a, b, c, d, e, f].iter().all(|v| v.is_finite())
                    {
                        return None;
                    }
                    Trc::Para4 {
                        g,
                        a,
                        b,
                        c,
                        d,
                        e,
                        f,
                    }
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    // 全区間 [0, 1] で有限かつ妥当範囲に収まることを解析的に検証（サンプル点をすり抜ける破損・負底 para を入口で拒否）
    if !validate_trc(&trc) {
        return None;
    }
    Some(trc)
}

/// 任意の `x ∈ [0, 1]` に対して `Trc::eval(x)` が `Some`（有限かつ `[-0.05, 1.05]` 内）になることを解析的に検証する。
/// サンプルチェックをすり抜けて `build_lut` で失敗する区分 `para`（`funcType 3/4` 等）を入口で確実に拒否する。
fn validate_trc(trc: &Trc) -> bool {
    // `eval` の許容範囲 `[-0.05, 1.05]` に対し丸め誤差（ULP）の余裕を残した境界
    let in_range = |y: f64| y.is_finite() && (-0.049..=1.049).contains(&y);
    let pow_ok = |base: f64, g: f64, offset: f64| -> bool {
        if !base.is_finite() || base < 0.0 || !g.is_finite() || g <= 0.0 || g > MAX_GAMMA {
            return false;
        }
        let y = if base == 0.0 {
            offset
        } else {
            math::pow(base, g) + offset
        };
        in_range(y)
    };
    match *trc {
        Trc::Linear | Trc::Srgb => true,
        Trc::Gamma(g) | Trc::Para0 { g } => g.is_finite() && g > 0.0 && g <= MAX_GAMMA,
        Trc::Lut(ref entries) => entries.len() >= 2,
        Trc::Para1 { g, a, b } => {
            if !a.is_finite() || a <= 0.0 || !b.is_finite() || !(-b / a).is_finite() {
                return false;
            }
            // a > 0, g > 0 より [0, 1] 上で単調非減少 → 両端点の検査で全区間が保証される
            let thresh = -b / a;
            let eval_pt = |x: f64| -> bool {
                if x < thresh {
                    true
                } else {
                    pow_ok(math::max(a * x + b, 0.0), g, 0.0)
                }
            };
            eval_pt(0.0) && eval_pt(1.0)
        }
        Trc::Para2 { g, a, b, c } => {
            if !a.is_finite()
                || a <= 0.0
                || !b.is_finite()
                || !c.is_finite()
                || !(-b / a).is_finite()
            {
                return false;
            }
            // a > 0, g > 0 より [0, 1] 上で単調非減少 → 両端点の検査で全区間が保証される
            let thresh = -b / a;
            let eval_pt = |x: f64| -> bool {
                if x < thresh {
                    in_range(c)
                } else {
                    pow_ok(math::max(a * x + b, 0.0), g, c)
                }
            };
            eval_pt(0.0) && eval_pt(1.0)
        }
        Trc::Para3 { g, a, b, c, d } => {
            validate_piecewise_para(g, a, b, c, d, 0.0, 0.0, &in_range, &pow_ok)
        }
        Trc::Para4 {
            g,
            a,
            b,
            c,
            d,
            e,
            f,
        } => validate_piecewise_para(g, a, b, c, d, e, f, &in_range, &pow_ok),
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_piecewise_para(
    g: f64,
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
    in_range: &impl Fn(f64) -> bool,
    pow_ok: &impl Fn(f64, f64, f64) -> bool,
) -> bool {
    if !g.is_finite()
        || g <= 0.0
        || g > MAX_GAMMA
        || ![a, b, c, d, e, f].iter().all(|v| v.is_finite())
    {
        return false;
    }
    // 線形区間 [0, min(d, 1)]（d > 0 のとき非空）：アフィン関数は単調なので両端点で全区間が保証される
    if d > 0.0 {
        let hi = math::min(d, 1.0);
        if !in_range(f) || !in_range(c * hi + f) {
            return false;
        }
    }
    // 冪乗区間 [max(d, 0), 1]（d <= 1 のとき非空）：a*x + b も単調なので両端点が非負かつ値域内なら全区間安全
    if d <= 1.0 {
        let lo = math::max(d, 0.0);
        if !pow_ok(a * lo + b, g, e) || !pow_ok(a * 1.0 + b, g, e) {
            return false;
        }
    }
    true
}

/// 解析済み ICC プロファイル（変換可能な Matrix+TRC または GRAY+kTRC）。
#[derive(Debug, Clone, PartialEq)]
pub enum ParsedProfile {
    Rgb {
        /// 4 標準色空間のいずれかと一致すれば `Some`（恒等近道に使う）。
        standard: Option<ColorSpace>,
        /// 原色が sRGB 原色と一致するか（既定作業色空間の選定に使う）。
        srgb_primaries: bool,
        /// D50 PCS へ白点正規化済みの RGB→XYZ 3×3 行列（行優先）。
        to_xyz: Box<[[f64; 3]; 3]>,
        /// 各チャンネル（R・G・B）の復号 TRC。
        trc: Box<[Trc; 3]>,
    },
    Gray {
        is_srgb_trc: bool,
        trc: Trc,
    },
}

/// ICC プロファイルを解析し、変換可能な Matrix+TRC / GRAY+kTRC なら返す。
/// CLUT・CMYK・Lab・破損・非 D50 原色和・特異行列は `None`。
pub fn parse_profile(icc: &[u8]) -> Option<ParsedProfile> {
    tag_count(icc)?;
    if CLUT_TAGS.iter().any(|sig| has_tag_entry(icc, sig)) {
        return None;
    }
    let has_colorimetric = has_tag_entry(icc, b"rXYZ")
        || has_tag_entry(icc, b"gXYZ")
        || has_tag_entry(icc, b"bXYZ")
        || has_tag_entry(icc, b"rTRC")
        || has_tag_entry(icc, b"gTRC")
        || has_tag_entry(icc, b"bTRC")
        || has_tag_entry(icc, b"kTRC");

    if !has_colorimetric {
        // 測色タグがない最小合成プロファイルは `icc::classify` の判定に従う
        return match icc::classify(icc) {
            IccKind::Srgb => Some(ParsedProfile::Rgb {
                standard: Some(ColorSpace::Srgb),
                srgb_primaries: true,
                to_xyz: Box::new(M_SRGB),
                trc: Box::new([Trc::Srgb, Trc::Srgb, Trc::Srgb]),
            }),
            IccKind::DisplayP3 => Some(ParsedProfile::Rgb {
                standard: Some(ColorSpace::DisplayP3),
                srgb_primaries: false,
                to_xyz: Box::new(M_DISPLAY_P3),
                trc: Box::new([Trc::Srgb, Trc::Srgb, Trc::Srgb]),
            }),
            IccKind::GraySrgb => Some(ParsedProfile::Gray {
                is_srgb_trc: true,
                trc: Trc::Srgb,
            }),
            IccKind::Other => None,
        };
    }

    if icc.get(20..24) != Some(&b"XYZ "[..]) {
        return None;
    }
    if has_tag_entry(icc, b"wtpt") {
        let w = parse_xyz(find_tag(icc, b"wtpt")?)?;
        if !w.iter().all(|v| v.is_finite()) || w[1] <= 0.0 {
            return None;
        }
    }

    match icc.get(16..20)? {
        b"RGB " => {
            let r = parse_xyz(find_tag(icc, b"rXYZ")?)?;
            let g = parse_xyz(find_tag(icc, b"gXYZ")?)?;
            let b = parse_xyz(find_tag(icc, b"bXYZ")?)?;
            if !r.iter().chain(&g).chain(&b).all(|v| v.is_finite()) {
                return None;
            }
            let sum = [r[0] + g[0] + b[0], r[1] + g[1] + b[1], r[2] + g[2] + b[2]];
            if !xyz_close(sum, WHITE_D50_EXACT, WHITE_SUM_TOL) {
                return None;
            }
            if sum.iter().any(|&c| c <= 0.1) {
                return None;
            }
            let raw_m = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
            let inv_raw = mat3_inv(raw_m)?;
            // s15Fixed16 量子化による白点の微小誤差を、各原色の色度 (x, y) を保ったまま厳密な D50 へ列スケーリング正規化
            let col_scale = [
                inv_raw[0][0] * WHITE_D50_EXACT[0]
                    + inv_raw[0][1] * WHITE_D50_EXACT[1]
                    + inv_raw[0][2] * WHITE_D50_EXACT[2],
                inv_raw[1][0] * WHITE_D50_EXACT[0]
                    + inv_raw[1][1] * WHITE_D50_EXACT[1]
                    + inv_raw[1][2] * WHITE_D50_EXACT[2],
                inv_raw[2][0] * WHITE_D50_EXACT[0]
                    + inv_raw[2][1] * WHITE_D50_EXACT[1]
                    + inv_raw[2][2] * WHITE_D50_EXACT[2],
            ];
            if !col_scale
                .iter()
                .all(|&s| s.is_finite() && (0.5..=2.0).contains(&s))
            {
                return None;
            }
            let mut to_xyz = [[0.0; 3]; 3];
            for row in 0..3 {
                for col in 0..3 {
                    to_xyz[row][col] = raw_m[row][col] * col_scale[col];
                }
            }
            let det_norm = mat3_det(to_xyz);
            if !det_norm.is_finite()
                || det_norm.abs() <= MIN_DET
                || !to_xyz.iter().flatten().all(|v| v.is_finite())
            {
                return None;
            }
            let rt_raw = find_tag(icc, b"rTRC")?;
            let gt_raw = find_tag(icc, b"gTRC")?;
            let bt_raw = find_tag(icc, b"bTRC")?;
            let trc_r = parse_trc(rt_raw)?;
            let trc_g = parse_trc(gt_raw)?;
            let trc_b = parse_trc(bt_raw)?;
            let rgb = [r, g, b];
            let srgb_primaries = primaries_close(rgb, SRGB_PRIMARIES);
            let all_srgb_trc = is_srgb_trc(rt_raw) && is_srgb_trc(gt_raw) && is_srgb_trc(bt_raw);
            let standard = if all_srgb_trc && srgb_primaries {
                Some(ColorSpace::Srgb)
            } else if all_srgb_trc && primaries_close(rgb, DISPLAY_P3_PRIMARIES) {
                Some(ColorSpace::DisplayP3)
            } else if primaries_close(rgb, ADOBE_RGB_PRIMARIES)
                && trc_r.matches_curve(adobe_rgb_to_linear)
                && trc_g.matches_curve(adobe_rgb_to_linear)
                && trc_b.matches_curve(adobe_rgb_to_linear)
            {
                Some(ColorSpace::AdobeRgb)
            } else if primaries_close(rgb, PROPHOTO_PRIMARIES)
                && trc_r.matches_curve(prophoto_to_linear)
                && trc_g.matches_curve(prophoto_to_linear)
                && trc_b.matches_curve(prophoto_to_linear)
            {
                Some(ColorSpace::ProPhoto)
            } else {
                None
            };
            Some(ParsedProfile::Rgb {
                standard,
                srgb_primaries,
                to_xyz: Box::new(to_xyz),
                trc: Box::new([trc_r, trc_g, trc_b]),
            })
        }
        b"GRAY" => {
            let kt_raw = find_tag(icc, b"kTRC")?;
            let trc = parse_trc(kt_raw)?;
            let is_srgb = is_srgb_trc(kt_raw);
            Some(ParsedProfile::Gray {
                is_srgb_trc: is_srgb,
                trc,
            })
        }
        _ => None,
    }
}

/// 入力群から既定の作業の色空間を決める（docs/editing.md §20.6）。
/// いずれかの非グレー画像入力が Display P3・Adobe RGB・ProPhoto・その他 sRGB 原色以外の有効な Matrix+TRC を
/// 持てば `DisplayP3`、それ以外は `Srgb`。
pub fn default_working_color_space<'a>(
    inputs: impl IntoIterator<Item = &'a Value>,
) -> WorkingColorSpace {
    for v in inputs {
        let (fmt, icc) = match v {
            Value::Image(img) => (img.px.format(), img.meta.icc.as_deref()),
            Value::Frames(fr) => match fr.frames().first() {
                Some(f) => (f.px.format(), fr.meta.icc.as_deref()),
                None => continue,
            },
            Value::Audio(_) | Value::Font(_) | Value::Lut(_) => continue,
        };
        if is_gray(fmt) {
            continue;
        }
        let Some(icc) = icc else {
            continue;
        };
        if let Some(ParsedProfile::Rgb {
            srgb_primaries: false,
            ..
        }) = parse_profile(icc)
        {
            return WorkingColorSpace::DisplayP3;
        }
    }
    WorkingColorSpace::Srgb
}

// ── 凍結標準 ICC プロファイル生成 ────────────────────────────────────────────

fn pack_s15(v: f64) -> [u8; 4] {
    ((v * 65_536.0).round() as i32).to_be_bytes()
}

fn build_xyz_tag(v: [f64; 3]) -> Vec<u8> {
    let mut t = Vec::with_capacity(20);
    t.extend_from_slice(b"XYZ \0\0\0\0");
    t.extend_from_slice(&pack_s15(v[0]));
    t.extend_from_slice(&pack_s15(v[1]));
    t.extend_from_slice(&pack_s15(v[2]));
    t
}

fn build_mluc_en_us(text: &str) -> Vec<u8> {
    let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let mut t = Vec::with_capacity(28 + utf16.len());
    t.extend_from_slice(b"mluc\0\0\0\0");
    t.extend_from_slice(&1u32.to_be_bytes());
    t.extend_from_slice(&12u32.to_be_bytes());
    t.extend_from_slice(b"enUS");
    t.extend_from_slice(&(utf16.len() as u32).to_be_bytes());
    t.extend_from_slice(&28u32.to_be_bytes());
    t.extend_from_slice(&utf16);
    t
}

fn build_para_type3(g: f64, a: f64, b: f64, c: f64, d: f64) -> Vec<u8> {
    let mut t = Vec::with_capacity(32);
    t.extend_from_slice(b"para\0\0\0\0");
    t.extend_from_slice(&3u16.to_be_bytes());
    t.extend_from_slice(&0u16.to_be_bytes());
    for p in [g, a, b, c, d] {
        t.extend_from_slice(&pack_s15(p));
    }
    t
}

fn build_curv_gamma_fixed(raw_u8fixed8: u16) -> Vec<u8> {
    let mut t = Vec::with_capacity(14);
    t.extend_from_slice(b"curv\0\0\0\0");
    t.extend_from_slice(&1u32.to_be_bytes());
    t.extend_from_slice(&raw_u8fixed8.to_be_bytes());
    t
}

fn trc_tag_for(space: ColorSpace) -> Vec<u8> {
    match space {
        ColorSpace::Srgb | ColorSpace::DisplayP3 => {
            build_para_type3(2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.040_45)
        }
        ColorSpace::AdobeRgb => build_curv_gamma_fixed(563),
        ColorSpace::ProPhoto => build_para_type3(1.8, 1.0, 0.0, 1.0 / 16.0, 1.0 / 32.0),
    }
}

fn assemble_icc_v4(cspace: &[u8; 4], tags: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut header = [0u8; 128];
    // ICC v4.3.0
    header[8..12].copy_from_slice(&[4, 0x30, 0, 0]);
    // Display device class ("mntr")
    header[12..16].copy_from_slice(b"mntr");
    header[16..20].copy_from_slice(cspace);
    header[20..24].copy_from_slice(b"XYZ ");
    header[36..40].copy_from_slice(b"acsp");
    // PCS illuminant D50 (ICC.1:2010 §7.2.16)
    header[68..72].copy_from_slice(&63_190i32.to_be_bytes());
    header[72..76].copy_from_slice(&65_536i32.to_be_bytes());
    header[76..80].copy_from_slice(&54_061i32.to_be_bytes());

    let mut table = Vec::with_capacity(4 + tags.len() * 12);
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

fn build_standard_rgb_icc(space: ColorSpace) -> Arc<Vec<u8>> {
    let name = match space {
        ColorSpace::Srgb => "sRGB",
        ColorSpace::DisplayP3 => "Display P3",
        ColorSpace::AdobeRgb => "Adobe RGB (1998)",
        ColorSpace::ProPhoto => "ProPhoto RGB",
    };
    let m = space_to_xyz(space);
    let r = [m[0][0], m[1][0], m[2][0]];
    let g = [m[0][1], m[1][1], m[2][1]];
    let b = [m[0][2], m[1][2], m[2][2]];
    let desc = build_mluc_en_us(name);
    let cprt = build_mluc_en_us("Kura Standard Profile");
    let wtpt = build_xyz_tag(WHITE_D50_EXACT);
    let r_xyz = build_xyz_tag(r);
    let g_xyz = build_xyz_tag(g);
    let b_xyz = build_xyz_tag(b);
    let trc = trc_tag_for(space);
    let bytes = assemble_icc_v4(
        b"RGB ",
        &[
            (b"desc", &desc),
            (b"cprt", &cprt),
            (b"wtpt", &wtpt),
            (b"rXYZ", &r_xyz),
            (b"gXYZ", &g_xyz),
            (b"bXYZ", &b_xyz),
            (b"rTRC", &trc),
            (b"gTRC", &trc),
            (b"bTRC", &trc),
        ],
    );
    Arc::new(bytes)
}

fn build_standard_gray_icc(space: ColorSpace) -> Arc<Vec<u8>> {
    let name = match space {
        ColorSpace::Srgb | ColorSpace::DisplayP3 => "Gray sRGB",
        ColorSpace::AdobeRgb => "Gray Gamma 2.2 (Adobe RGB)",
        ColorSpace::ProPhoto => "Gray ROMM (ProPhoto)",
    };
    let desc = build_mluc_en_us(name);
    let cprt = build_mluc_en_us("Kura Standard Profile");
    let wtpt = build_xyz_tag(WHITE_D50_EXACT);
    let trc = trc_tag_for(space);
    let bytes = assemble_icc_v4(
        b"GRAY",
        &[
            (b"desc", &desc),
            (b"cprt", &cprt),
            (b"wtpt", &wtpt),
            (b"kTRC", &trc),
        ],
    );
    Arc::new(bytes)
}

/// 4 標準色空間の凍結最小 ICC v4 プロファイル（RGB）。
pub fn standard_icc(space: ColorSpace) -> Arc<Vec<u8>> {
    static SRGB: OnceLock<Arc<Vec<u8>>> = OnceLock::new();
    static P3: OnceLock<Arc<Vec<u8>>> = OnceLock::new();
    static ADOBE: OnceLock<Arc<Vec<u8>>> = OnceLock::new();
    static PROPHOTO: OnceLock<Arc<Vec<u8>>> = OnceLock::new();
    match space {
        ColorSpace::Srgb => Arc::clone(SRGB.get_or_init(|| build_standard_rgb_icc(space))),
        ColorSpace::DisplayP3 => Arc::clone(P3.get_or_init(|| build_standard_rgb_icc(space))),
        ColorSpace::AdobeRgb => Arc::clone(ADOBE.get_or_init(|| build_standard_rgb_icc(space))),
        ColorSpace::ProPhoto => Arc::clone(PROPHOTO.get_or_init(|| build_standard_rgb_icc(space))),
    }
}

/// グレースケール出力用の凍結最小 ICC v4 プロファイル（`GRAY` + `kTRC`）。
pub fn standard_gray_icc(space: ColorSpace) -> Arc<Vec<u8>> {
    static SRGB: OnceLock<Arc<Vec<u8>>> = OnceLock::new();
    static ADOBE: OnceLock<Arc<Vec<u8>>> = OnceLock::new();
    static PROPHOTO: OnceLock<Arc<Vec<u8>>> = OnceLock::new();
    match space {
        ColorSpace::Srgb | ColorSpace::DisplayP3 => {
            Arc::clone(SRGB.get_or_init(|| build_standard_gray_icc(ColorSpace::Srgb)))
        }
        ColorSpace::AdobeRgb => Arc::clone(ADOBE.get_or_init(|| build_standard_gray_icc(space))),
        ColorSpace::ProPhoto => Arc::clone(PROPHOTO.get_or_init(|| build_standard_gray_icc(space))),
    }
}

// ── 変換計画・画素変換 ────────────────────────────────────────────────────────

/// RGB 変換計画の本体。
#[derive(Debug, Clone)]
pub struct RgbConvertPlan {
    matrix: [[f64; 3]; 3],
    trc: [Trc; 3],
    target: ColorSpace,
    out_icc: Arc<Vec<u8>>,
}

/// 変換を実行する前に決まる計画（O(1) で画素を読まずに判定できる）。
#[derive(Debug, Clone)]
pub enum ConversionPlan {
    /// 画素も ICC もそのまま（ゼロコピー恒等近道）。
    Identity,
    /// 画素はそのまま、出力 ICC だけを差し替える（ゼロコピー。`color.convert` の同一空間タグ付け）。
    RetagOnly(Arc<Vec<u8>>),
    /// 変換不能プロファイル（CLUT・CMYK・破損・特異行列・不一致など）。無変換＋警告 1 回。
    Unconvertible(Issue),
    /// RGB 行列＋TRC 変換。
    Rgb(Box<RgbConvertPlan>),
    /// グレースケール TRC 変換。
    Gray {
        trc: Trc,
        target: ColorSpace,
        out_icc: Arc<Vec<u8>>,
    },
}

fn unconvertible_warning(icc: &[u8]) -> Issue {
    let msg = match icc::description(icc) {
        Some(name) if !name.trim().is_empty() => format!(
            "変換できない色空間のプロファイル（{}）のため、色変換せずそのまま扱いました",
            name.trim()
        ),
        _ => "変換できない色空間のプロファイルのため、色変換せずそのまま扱いました".into(),
    };
    Issue::warning(IssueCode::ColorSpaceAssumed, msg)
}

/// 画素形式とメタデータの ICC から変換計画を立てる（`boundary_mode == true` は入力境界の作業色空間変換、
/// `false` は明示的な `color.convert` 操作）。
pub fn plan_conversion(
    fmt: PixelFormat,
    meta: &ImageMeta,
    target: ColorSpace,
    boundary_mode: bool,
) -> ConversionPlan {
    if is_gray(fmt) {
        let target_is_srgb_trc = matches!(target, ColorSpace::Srgb | ColorSpace::DisplayP3);
        let out_icc = standard_gray_icc(target);
        let Some(icc) = meta.icc.as_deref() else {
            return if target_is_srgb_trc {
                if boundary_mode {
                    ConversionPlan::Identity
                } else {
                    ConversionPlan::RetagOnly(out_icc)
                }
            } else {
                ConversionPlan::Gray {
                    trc: Trc::Srgb,
                    target,
                    out_icc,
                }
            };
        };
        match icc::classify(icc) {
            IccKind::GraySrgb | IccKind::Srgb | IccKind::DisplayP3 => {
                if target_is_srgb_trc {
                    if boundary_mode {
                        ConversionPlan::Identity
                    } else {
                        ConversionPlan::RetagOnly(out_icc)
                    }
                } else {
                    ConversionPlan::Gray {
                        trc: Trc::Srgb,
                        target,
                        out_icc,
                    }
                }
            }
            IccKind::Other => match parse_profile(icc) {
                Some(ParsedProfile::Gray { trc, .. }) => ConversionPlan::Gray {
                    trc,
                    target,
                    out_icc,
                },
                Some(ParsedProfile::Rgb { trc, .. }) if trc[0] == trc[1] && trc[1] == trc[2] => {
                    ConversionPlan::Gray {
                        trc: trc[0].clone(),
                        target,
                        out_icc,
                    }
                }
                _ => ConversionPlan::Unconvertible(unconvertible_warning(icc)),
            },
        }
    } else {
        let out_icc = standard_icc(target);
        let Some(icc) = meta.icc.as_deref() else {
            if target == ColorSpace::Srgb {
                return if boundary_mode {
                    ConversionPlan::Identity
                } else {
                    ConversionPlan::RetagOnly(out_icc)
                };
            }
            return ConversionPlan::Rgb(Box::new(RgbConvertPlan {
                matrix: mat3_mul(xyz_to_space(target), M_SRGB),
                trc: [Trc::Srgb, Trc::Srgb, Trc::Srgb],
                target,
                out_icc,
            }));
        };
        match parse_profile(icc) {
            Some(ParsedProfile::Rgb {
                standard,
                to_xyz,
                trc,
                ..
            }) => {
                if standard == Some(target) {
                    if boundary_mode {
                        ConversionPlan::Identity
                    } else {
                        ConversionPlan::RetagOnly(out_icc)
                    }
                } else {
                    ConversionPlan::Rgb(Box::new(RgbConvertPlan {
                        matrix: mat3_mul(xyz_to_space(target), *to_xyz),
                        trc: *trc,
                        target,
                        out_icc,
                    }))
                }
            }
            Some(ParsedProfile::Gray { is_srgb_trc, trc }) => {
                if is_srgb_trc && target == ColorSpace::Srgb {
                    ConversionPlan::RetagOnly(out_icc)
                } else {
                    ConversionPlan::Rgb(Box::new(RgbConvertPlan {
                        matrix: mat3_mul(xyz_to_space(target), M_SRGB),
                        trc: [trc.clone(), trc.clone(), trc],
                        target,
                        out_icc,
                    }))
                }
            }
            _ => ConversionPlan::Unconvertible(unconvertible_warning(icc)),
        }
    }
}

/// 値の変換計画を立てる（音声は常に `Identity`）。
pub fn plan_value_conversion(v: &Value, target: ColorSpace, boundary_mode: bool) -> ConversionPlan {
    match v {
        Value::Image(img) => plan_conversion(img.px.format(), &img.meta, target, boundary_mode),
        Value::Frames(fr) => match fr.frames().first() {
            Some(f) => plan_conversion(f.px.format(), &fr.meta, target, boundary_mode),
            None => ConversionPlan::Identity,
        },
        Value::Audio(_) | Value::Font(_) | Value::Lut(_) => ConversionPlan::Identity,
    }
}

/// 1D 復号表の組（RGB は 3 チャンネル同一 TRC なら 1 つの表を共有）。
enum RgbLuts {
    Shared(Vec<f64>),
    Split(Vec<f64>, Vec<f64>, Vec<f64>),
}

impl RgbLuts {
    fn build(trc_r: &Trc, trc_g: &Trc, trc_b: &Trc, steps: usize) -> Option<Self> {
        if trc_r == trc_g && trc_g == trc_b {
            Some(Self::Shared(trc_r.build_lut(steps)?))
        } else {
            Some(Self::Split(
                trc_r.build_lut(steps)?,
                trc_g.build_lut(steps)?,
                trc_b.build_lut(steps)?,
            ))
        }
    }

    #[inline]
    fn decode(&self, r: usize, g: usize, b: usize) -> (f64, f64, f64) {
        match self {
            Self::Shared(t) => (t[r], t[g], t[b]),
            Self::Split(tr, tg, tb) => (tr[r], tg[g], tb[b]),
        }
    }

    fn zero_is_zero(&self) -> bool {
        match self {
            Self::Shared(t) => t[0] == 0.0,
            Self::Split(tr, tg, tb) => tr[0] == 0.0 && tg[0] == 0.0 && tb[0] == 0.0,
        }
    }
}

#[inline]
fn apply_matrix(m: &[[f64; 3]; 3], r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    (
        m[0][0] * r + m[0][1] * g + m[0][2] * b,
        m[1][0] * r + m[1][1] * g + m[1][2] * b,
        m[2][0] * r + m[2][1] * g + m[2][2] * b,
    )
}

/// 1 枚の `Raster` を RGB 行列＋TRC で変換する（`pick` が `Some` なら範囲描画）。
fn convert_raster_rgb(
    px: &Raster,
    plan: &RgbConvertPlan,
    mon: &dyn Monitor,
    region: Option<(&Tiles, Option<&Raster>)>,
) -> Result<Option<Raster>, EngineError> {
    let matrix = plan.matrix;
    let [trc_r, trc_g, trc_b] = &plan.trc;
    let target = plan.target;
    let fmt = px.format();
    if fmt == PixelFormat::Indexed8 {
        let Some(luts) = RgbLuts::build(trc_r, trc_g, trc_b, 255) else {
            return Ok(None);
        };
        let pal = px
            .palette()
            .ok_or_else(|| EngineError::Internal("Indexed8 にパレットがありません".into()))?;
        let mut colors = Vec::with_capacity(pal.colors.len());
        for &[r, g, b, a] in &pal.colors {
            let (lr, lg, lb) = luts.decode(usize::from(r), usize::from(g), usize::from(b));
            let (dr, dg, db) = apply_matrix(&matrix, lr, lg, lb);
            colors.push([
                encode_u8(target, dr),
                encode_u8(target, dg),
                encode_u8(target, db),
                a,
            ]);
        }
        let converted = px.with_palette(Palette { colors }, mon)?;
        return match region {
            None => Ok(Some(converted)),
            Some((pick, base)) => Ok(Some(Raster::splice(&converted, pick, base)?)),
        };
    }

    let sixteen = matches!(fmt, PixelFormat::Rgb16 | PixelFormat::Rgba16);
    let steps = if sixteen { 65_535 } else { 255 };
    let Some(luts) = RgbLuts::build(trc_r, trc_g, trc_b, steps) else {
        return Ok(None);
    };
    let zero_to_zero = luts.zero_is_zero();
    let tile_fn = move |rect: IRect, out: &mut [u8]| -> Result<(), EngineError> {
        let tx = u32::try_from(rect.x / i64::from(TILE)).unwrap_or(0);
        let ty = u32::try_from(rect.y / i64::from(TILE)).unwrap_or(0);
        if zero_to_zero && px.is_zero_tile(tx, ty) {
            out.fill(0);
            return Ok(());
        }
        let src = px.tile(tx, ty);
        match fmt {
            PixelFormat::Rgb8 => {
                for (s, d) in src
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(out.as_chunks_mut::<3>().0.iter_mut())
                {
                    let (lr, lg, lb) =
                        luts.decode(usize::from(s[0]), usize::from(s[1]), usize::from(s[2]));
                    let (dr, dg, db) = apply_matrix(&matrix, lr, lg, lb);
                    d[0] = encode_u8(target, dr);
                    d[1] = encode_u8(target, dg);
                    d[2] = encode_u8(target, db);
                }
            }
            PixelFormat::Rgba8 => {
                for (s, d) in src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(out.as_chunks_mut::<4>().0.iter_mut())
                {
                    let (lr, lg, lb) =
                        luts.decode(usize::from(s[0]), usize::from(s[1]), usize::from(s[2]));
                    let (dr, dg, db) = apply_matrix(&matrix, lr, lg, lb);
                    d[0] = encode_u8(target, dr);
                    d[1] = encode_u8(target, dg);
                    d[2] = encode_u8(target, db);
                    d[3] = s[3];
                }
            }
            PixelFormat::Rgb16 => {
                for (s, d) in src
                    .as_chunks::<6>()
                    .0
                    .iter()
                    .zip(out.as_chunks_mut::<6>().0.iter_mut())
                {
                    let r = usize::from(u16::from_le_bytes([s[0], s[1]]));
                    let g = usize::from(u16::from_le_bytes([s[2], s[3]]));
                    let b = usize::from(u16::from_le_bytes([s[4], s[5]]));
                    let (lr, lg, lb) = luts.decode(r, g, b);
                    let (dr, dg, db) = apply_matrix(&matrix, lr, lg, lb);
                    d[0..2].copy_from_slice(&encode_u16(target, dr).to_le_bytes());
                    d[2..4].copy_from_slice(&encode_u16(target, dg).to_le_bytes());
                    d[4..6].copy_from_slice(&encode_u16(target, db).to_le_bytes());
                }
            }
            PixelFormat::Rgba16 => {
                for (s, d) in src
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .zip(out.as_chunks_mut::<8>().0.iter_mut())
                {
                    let r = usize::from(u16::from_le_bytes([s[0], s[1]]));
                    let g = usize::from(u16::from_le_bytes([s[2], s[3]]));
                    let b = usize::from(u16::from_le_bytes([s[4], s[5]]));
                    let (lr, lg, lb) = luts.decode(r, g, b);
                    let (dr, dg, db) = apply_matrix(&matrix, lr, lg, lb);
                    d[0..2].copy_from_slice(&encode_u16(target, dr).to_le_bytes());
                    d[2..4].copy_from_slice(&encode_u16(target, dg).to_le_bytes());
                    d[4..6].copy_from_slice(&encode_u16(target, db).to_le_bytes());
                    d[6..8].copy_from_slice(&s[6..8]);
                }
            }
            _ => {
                return Err(EngineError::Internal(
                    "RGB 変換に非 RGB 形式が渡されました".into(),
                ));
            }
        }
        Ok(())
    };
    let out = match region {
        None => Raster::from_tile_fn(px.width(), px.height(), fmt, None, mon, tile_fn)?,
        Some((pick, base)) => {
            Raster::from_tiles_picked(px.width(), px.height(), fmt, None, mon, pick, base, tile_fn)?
        }
    };
    Ok(Some(out))
}

/// 1 枚のグレースケール `Raster` を TRC 変換する。
fn convert_raster_gray(
    px: &Raster,
    trc: &Trc,
    target: ColorSpace,
    mon: &dyn Monitor,
    region: Option<(&Tiles, Option<&Raster>)>,
) -> Result<Option<Raster>, EngineError> {
    let fmt = px.format();
    let sixteen = matches!(fmt, PixelFormat::Gray16 | PixelFormat::GrayA16);
    let steps = if sixteen { 65_535 } else { 255 };
    let Some(lut) = trc.build_lut(steps) else {
        return Ok(None);
    };
    let zero_to_zero = lut[0] == 0.0;
    // 1D 出力表に畳み込んで O(1) 引きにする
    let map8: Vec<u8> = if !sixteen {
        lut.iter().map(|&l| encode_u8(target, l)).collect()
    } else {
        Vec::new()
    };
    let map16: Vec<u16> = if sixteen {
        lut.iter().map(|&l| encode_u16(target, l)).collect()
    } else {
        Vec::new()
    };
    let tile_fn = move |rect: IRect, out: &mut [u8]| -> Result<(), EngineError> {
        let tx = u32::try_from(rect.x / i64::from(TILE)).unwrap_or(0);
        let ty = u32::try_from(rect.y / i64::from(TILE)).unwrap_or(0);
        if zero_to_zero && px.is_zero_tile(tx, ty) {
            out.fill(0);
            return Ok(());
        }
        let src = px.tile(tx, ty);
        match fmt {
            PixelFormat::Gray8 => {
                for (&s, d) in src.iter().zip(out.iter_mut()) {
                    *d = map8[usize::from(s)];
                }
            }
            PixelFormat::GrayA8 => {
                for (s, d) in src
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .zip(out.as_chunks_mut::<2>().0.iter_mut())
                {
                    d[0] = map8[usize::from(s[0])];
                    d[1] = s[1];
                }
            }
            PixelFormat::Gray16 => {
                for (s, d) in src
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .zip(out.as_chunks_mut::<2>().0.iter_mut())
                {
                    let v = usize::from(u16::from_le_bytes([s[0], s[1]]));
                    d.copy_from_slice(&map16[v].to_le_bytes());
                }
            }
            PixelFormat::GrayA16 => {
                for (s, d) in src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(out.as_chunks_mut::<4>().0.iter_mut())
                {
                    let v = usize::from(u16::from_le_bytes([s[0], s[1]]));
                    d[0..2].copy_from_slice(&map16[v].to_le_bytes());
                    d[2..4].copy_from_slice(&s[2..4]);
                }
            }
            _ => {
                return Err(EngineError::Internal(
                    "グレー変換に非グレー形式が渡されました".into(),
                ));
            }
        }
        Ok(())
    };
    let out = match region {
        None => Raster::from_tile_fn(px.width(), px.height(), fmt, None, mon, tile_fn)?,
        Some((pick, base)) => {
            Raster::from_tiles_picked(px.width(), px.height(), fmt, None, mon, pick, base, tile_fn)?
        }
    };
    Ok(Some(out))
}

fn retag_value(v: &Value, icc: Arc<Vec<u8>>) -> Value {
    match v {
        Value::Image(img) => {
            let mut meta = img.meta.clone();
            meta.icc = Some(icc);
            Value::Image(Arc::new(Image {
                px: img.px.clone(),
                meta,
            }))
        }
        Value::Frames(fr) => {
            let mut meta = fr.meta.clone();
            meta.icc = Some(icc);
            match Frames::new(fr.frames().to_vec(), fr.canvas(), meta, fr.loop_count) {
                Ok(out) => Value::Frames(Arc::new(out)),
                Err(_) => v.clone(),
            }
        }
        Value::Audio(_) | Value::Font(_) | Value::Lut(_) => v.clone(),
    }
}

fn splice_identity(
    v: &Value,
    out_icc: Option<Arc<Vec<u8>>>,
    tiles: &FrameTiles,
    base: Option<&Value>,
) -> Result<Value, EngineError> {
    let pick = |f: u32, w: u32, h: u32| {
        tiles
            .get(&f)
            .cloned()
            .unwrap_or_else(|| Tiles::none(w, h, TILE))
    };
    match v {
        Value::Image(img) => {
            let b = match base {
                Some(Value::Image(bi)) => Some(&bi.px),
                _ => None,
            };
            let px = Raster::splice(&img.px, &pick(0, img.px.width(), img.px.height()), b)?;
            let mut meta = img.meta.clone();
            if let Some(icc) = out_icc {
                meta.icc = Some(icc);
            }
            Ok(Value::Image(Arc::new(Image { px, meta })))
        }
        Value::Frames(fr) => {
            let b_frames = match base {
                Some(Value::Frames(bf)) => Some(bf.frames()),
                _ => None,
            };
            let mut out = Vec::with_capacity(fr.frames().len());
            for (i, f) in fr.frames().iter().enumerate() {
                let p = pick(i as u32, f.px.width(), f.px.height());
                let bf = b_frames.and_then(|fs| fs.get(i)).map(|bf| &bf.px);
                let px = Raster::splice(&f.px, &p, bf)?;
                out.push(Frame {
                    px,
                    offset: f.offset,
                    duration_ms: f.duration_ms,
                });
            }
            let mut meta = fr.meta.clone();
            if let Some(icc) = out_icc {
                meta.icc = Some(icc);
            }
            Ok(Value::Frames(Arc::new(Frames::new(
                out,
                fr.canvas(),
                meta,
                fr.loop_count,
            )?)))
        }
        Value::Audio(_) | Value::Font(_) | Value::Lut(_) => Ok(v.clone()),
    }
}

/// 値（`Image` / `Frames`）全体を指定色空間へ変換する（`(変換後の値, 警告があれば Some)`）。
pub fn convert_value(
    v: &Value,
    target: ColorSpace,
    boundary_mode: bool,
    mon: &dyn Monitor,
) -> Result<(Value, Option<Issue>), EngineError> {
    let plan = plan_value_conversion(v, target, boundary_mode);
    apply_plan(v, plan, None, mon)
}

/// 値（`Image` / `Frames`）の指定タイルだけを変換する（`color.convert` の `apply_region` 用）。
pub fn convert_value_region(
    v: &Value,
    target: ColorSpace,
    tiles: &FrameTiles,
    base: Option<&Value>,
    mon: &dyn Monitor,
) -> Result<(Value, Option<Issue>), EngineError> {
    let plan = plan_value_conversion(v, target, false);
    apply_plan(v, plan, Some((tiles, base)), mon)
}

/// 事前に立てた [`ConversionPlan`] を値へ適用する。
pub fn apply_plan(
    v: &Value,
    plan: ConversionPlan,
    region: Option<(&FrameTiles, Option<&Value>)>,
    mon: &dyn Monitor,
) -> Result<(Value, Option<Issue>), EngineError> {
    match plan {
        ConversionPlan::Identity => match region {
            None => Ok((v.clone(), None)),
            Some((tiles, base)) => Ok((splice_identity(v, None, tiles, base)?, None)),
        },
        ConversionPlan::RetagOnly(out_icc) => match region {
            None => Ok((retag_value(v, out_icc), None)),
            Some((tiles, base)) => Ok((splice_identity(v, Some(out_icc), tiles, base)?, None)),
        },
        ConversionPlan::Unconvertible(warn) => match region {
            None => Ok((v.clone(), Some(warn))),
            Some((tiles, base)) => Ok((splice_identity(v, None, tiles, base)?, Some(warn))),
        },
        ConversionPlan::Rgb(rgb) => {
            let out_icc = Arc::clone(&rgb.out_icc);
            let mut convert_one = |px: &Raster,
                                   reg: Option<(&Tiles, Option<&Raster>)>|
             -> Result<Option<Raster>, EngineError> {
                convert_raster_rgb(px, &rgb, mon, reg)
            };
            run_raster_conversion(v, out_icc, region, mon, &mut convert_one)
        }
        ConversionPlan::Gray {
            trc,
            target,
            out_icc,
        } => {
            let mut convert_one = |px: &Raster,
                                   reg: Option<(&Tiles, Option<&Raster>)>|
             -> Result<Option<Raster>, EngineError> {
                convert_raster_gray(px, &trc, target, mon, reg)
            };
            run_raster_conversion(v, out_icc, region, mon, &mut convert_one)
        }
    }
}

fn run_raster_conversion(
    v: &Value,
    out_icc: Arc<Vec<u8>>,
    region: Option<(&FrameTiles, Option<&Value>)>,
    mon: &dyn Monitor,
    convert_one: &mut impl FnMut(
        &Raster,
        Option<(&Tiles, Option<&Raster>)>,
    ) -> Result<Option<Raster>, EngineError>,
) -> Result<(Value, Option<Issue>), EngineError> {
    let pick_for = |tiles: &FrameTiles, f: u32, w: u32, h: u32| {
        tiles
            .get(&f)
            .cloned()
            .unwrap_or_else(|| Tiles::none(w, h, TILE))
    };
    let fallback_warn = |meta: &ImageMeta| -> Issue {
        meta.icc.as_deref().map_or_else(
            || {
                Issue::warning(
                    IssueCode::ColorSpaceAssumed,
                    "変換できない色空間のプロファイルのため、色変換せずそのまま扱いました",
                )
            },
            |icc| unconvertible_warning(icc),
        )
    };
    match v {
        Value::Image(img) => {
            let reg = region.map(|(tiles, base)| {
                let p = pick_for(tiles, 0, img.px.width(), img.px.height());
                let b = match base {
                    Some(Value::Image(bi)) => Some(&bi.px),
                    _ => None,
                };
                (p, b)
            });
            let converted = convert_one(&img.px, reg.as_ref().map(|(p, b)| (p, *b)))?;
            let Some(px) = converted else {
                let w = fallback_warn(&img.meta);
                return match region {
                    None => Ok((v.clone(), Some(w))),
                    Some((tiles, base)) => Ok((splice_identity(v, None, tiles, base)?, Some(w))),
                };
            };
            let mut meta = img.meta.clone();
            meta.icc = Some(out_icc);
            Ok((Value::Image(Arc::new(Image { px, meta })), None))
        }
        Value::Frames(fr) => {
            let b_frames = match region.and_then(|(_, b)| b) {
                Some(Value::Frames(bf)) => Some(bf.frames()),
                _ => None,
            };
            let mut out = Vec::with_capacity(fr.frames().len());
            for (i, f) in fr.frames().iter().enumerate() {
                if mon.canceled() {
                    return Err(EngineError::Canceled);
                }
                let reg = region.map(|(tiles, _)| {
                    let p = pick_for(tiles, i as u32, f.px.width(), f.px.height());
                    let b = b_frames.and_then(|fs| fs.get(i)).map(|bf| &bf.px);
                    (p, b)
                });
                let converted = convert_one(&f.px, reg.as_ref().map(|(p, b)| (p, *b)))?;
                let Some(px) = converted else {
                    let w = fallback_warn(&fr.meta);
                    return match region {
                        None => Ok((v.clone(), Some(w))),
                        Some((tiles, base)) => {
                            Ok((splice_identity(v, None, tiles, base)?, Some(w)))
                        }
                    };
                };
                out.push(Frame {
                    px,
                    offset: f.offset,
                    duration_ms: f.duration_ms,
                });
            }
            let mut meta = fr.meta.clone();
            meta.icc = Some(out_icc);
            Ok((
                Value::Frames(Arc::new(Frames::new(
                    out,
                    fr.canvas(),
                    meta,
                    fr.loop_count,
                )?)),
                None,
            ))
        }
        Value::Audio(_) | Value::Font(_) | Value::Lut(_) => Ok((v.clone(), None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::NoMonitor;

    #[test]
    fn encode_decode_round_trips_for_all_8bit_and_16bit_values() {
        for space in [
            ColorSpace::Srgb,
            ColorSpace::DisplayP3,
            ColorSpace::AdobeRgb,
            ColorSpace::ProPhoto,
        ] {
            let decode: fn(f64) -> f64 = match space {
                ColorSpace::Srgb | ColorSpace::DisplayP3 => srgb_to_linear,
                ColorSpace::AdobeRgb => adobe_rgb_to_linear,
                ColorSpace::ProPhoto => prophoto_to_linear,
            };
            for v in 0..=255u8 {
                let l = decode(f64::from(v) / 255.0);
                assert_eq!(encode_u8(space, l), v, "{space:?} 8-bit {v}");
            }
            for v in 0..=65_535u16 {
                let l = decode(f64::from(v) / 65_535.0);
                assert_eq!(encode_u16(space, l), v, "{space:?} 16-bit {v}");
            }
        }
    }

    #[test]
    fn standard_icc_profiles_round_trip_through_classify_and_parse() {
        for space in [
            ColorSpace::Srgb,
            ColorSpace::DisplayP3,
            ColorSpace::AdobeRgb,
            ColorSpace::ProPhoto,
        ] {
            let icc = standard_icc(space);
            let want_kind = match space {
                ColorSpace::Srgb => IccKind::Srgb,
                ColorSpace::DisplayP3 => IccKind::DisplayP3,
                ColorSpace::AdobeRgb | ColorSpace::ProPhoto => IccKind::Other,
            };
            assert_eq!(icc::classify(&icc), want_kind, "{space:?}");
            let parsed = parse_profile(&icc).expect("valid standard profile");
            match parsed {
                ParsedProfile::Rgb { standard, .. } => assert_eq!(standard, Some(space)),
                _ => panic!("expected Rgb for {space:?}"),
            }
        }
        let gray_srgb = standard_gray_icc(ColorSpace::Srgb);
        assert_eq!(icc::classify(&gray_srgb), IccKind::GraySrgb);
        assert!(matches!(
            parse_profile(&gray_srgb),
            Some(ParsedProfile::Gray {
                is_srgb_trc: true,
                ..
            })
        ));
    }

    #[test]
    fn white_and_neutral_gray_are_preserved_across_all_standard_spaces() {
        for src in [
            ColorSpace::Srgb,
            ColorSpace::DisplayP3,
            ColorSpace::AdobeRgb,
            ColorSpace::ProPhoto,
        ] {
            for dst in [
                ColorSpace::Srgb,
                ColorSpace::DisplayP3,
                ColorSpace::AdobeRgb,
                ColorSpace::ProPhoto,
            ] {
                let mut rows = Vec::new();
                for &v in &[0u16, 1024, 16_384, 32_768, 49_152, 65_535] {
                    rows.extend_from_slice(&v.to_le_bytes());
                    rows.extend_from_slice(&v.to_le_bytes());
                    rows.extend_from_slice(&v.to_le_bytes());
                }
                let px = Raster::from_rows(6, 1, PixelFormat::Rgb16, None, &rows).unwrap();
                let val = Value::Image(Arc::new(Image {
                    px,
                    meta: ImageMeta {
                        icc: Some(standard_icc(src)),
                        ..ImageMeta::default()
                    },
                }));
                let (out, warn) = convert_value(&val, dst, false, &NoMonitor).unwrap();
                assert!(warn.is_none(), "{src:?} -> {dst:?}");
                let Value::Image(out_img) = out else {
                    panic!("expected image");
                };
                let got = out_img.px.to_rows().unwrap();
                for x in 0..6 {
                    let r = u16::from_le_bytes([got[x * 6], got[x * 6 + 1]]);
                    let g = u16::from_le_bytes([got[x * 6 + 2], got[x * 6 + 3]]);
                    let b = u16::from_le_bytes([got[x * 6 + 4], got[x * 6 + 5]]);
                    assert_eq!((r, g, b), (r, r, r), "neutral gray {src:?}->{dst:?} px {x}");
                    if x == 0 {
                        assert_eq!((r, g, b), (0, 0, 0), "black {src:?}->{dst:?}");
                    }
                    if x == 5 {
                        assert_eq!(
                            (r, g, b),
                            (65_535, 65_535, 65_535),
                            "white {src:?}->{dst:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn real_macos_colorsync_profiles_preserve_white_and_classify_cleanly() {
        let profiles = [
            (
                "/System/Library/ColorSync/Profiles/sRGB Profile.icc",
                Some(ColorSpace::Srgb),
            ),
            (
                "/System/Library/ColorSync/Profiles/Display P3.icc",
                Some(ColorSpace::DisplayP3),
            ),
            (
                "/System/Library/ColorSync/Profiles/AdobeRGB1998.icc",
                Some(ColorSpace::AdobeRgb),
            ),
            (
                "/System/Library/ColorSync/Profiles/ROMM RGB.icc",
                Some(ColorSpace::ProPhoto),
            ),
        ];
        for (path, want) in profiles {
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            let parsed = parse_profile(&bytes).unwrap_or_else(|| panic!("parse failed: {path}"));
            match parsed {
                ParsedProfile::Rgb { standard, .. } => assert_eq!(standard, want, "{path}"),
                _ => panic!("expected Rgb: {path}"),
            }
            // 白 (255,255,255) と中立グレー (128,128,128) が DisplayP3 / sRGB へ変換しても無彩色を保つ
            let px = Raster::from_rows(
                3,
                1,
                PixelFormat::Rgb8,
                None,
                &[0, 0, 0, 128, 128, 128, 255, 255, 255],
            )
            .unwrap();
            let val = Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta {
                    icc: Some(Arc::new(bytes)),
                    ..ImageMeta::default()
                },
            }));
            for dst in [ColorSpace::Srgb, ColorSpace::DisplayP3] {
                let (out, warn) = convert_value(&val, dst, true, &NoMonitor).unwrap();
                assert!(warn.is_none(), "{path} -> {dst:?}");
                let Value::Image(img) = out else {
                    panic!("expected image");
                };
                let rows = img.px.to_rows().unwrap();
                assert_eq!(&rows[0..3], &[0, 0, 0], "black {path} -> {dst:?}");
                assert_eq!(rows[3], rows[4], "gray R==G {path} -> {dst:?}");
                assert_eq!(rows[4], rows[5], "gray G==B {path} -> {dst:?}");
                assert_eq!(&rows[6..9], &[255, 255, 255], "white {path} -> {dst:?}");
            }
        }
    }
}
