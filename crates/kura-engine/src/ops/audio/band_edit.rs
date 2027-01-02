//! `audio.band_edit` v1：スペクトログラム上の時間×周波数領域の選択的な減衰・消去・ブースト
//! （M34a。docs/editing.md、ADR-294）。式と窓・重なり加算は v1 として凍結する。
//!
//! - **方式**：周期 Hann 窓 `w[i] = 0.5 − 0.5·cos(2πi/N)`、ホップ `H = N/4`（75% 重なり、`N ∈ {2048, 4096}`）による
//!   決定的チャンク分割 COLA Hann² 差分 STFT/iSTFT。
//!   - すべての出力サンプル `t ∈ [0, frames)` をちょうど 4 つのフレーム `j ∈ {⌊t/H⌋ − 3 ..= ⌊t/H⌋}` が覆い、
//!     `Σ w[t − jH]² = 1.5` が端（`t = 0`・`t = frames − 1`、範囲外ゼロ詰め）まで厳密に成り立つ。
//!   - 各フレーム `j`（中心 `t_j = jH + N/2`）に有効な領域が 1 つもかからなければ差分は恒等的に 0（FFT/iFFT をスキップする）。
//!   - かかるフレームだけ `ΔX_k = (g(j, k) − 1) X_k` を逆変換し、必ずフレーム番号の昇順 `j_min..=j_max` に
//!     `w[t − jH] / 1.5` を掛けて加算するため、チャンク分割・スレッド数によらず 1 ビット完全一致する（E18・NFR-16）。
//! - **依存範囲**：非恒等時は `Reach::Window { before: 3H, after: 3H, align: H, frames }`。
//!   恒等時（領域が空、または全領域の `gainDb == 0`、または有効領域が `[0, frames)` に重ならない）は
//!   `Identity` カーネルと `Reach::SameTime`。
//! - **非有限入力の無害化**：FFT 窓の読み込みと最終出力の双方で非有限サンプル（NaN・±∞）を 0.0 として扱い、
//!   FFT 汚染や NaN 伝播を起こさない。

use std::f64::consts::PI;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::audio::fft::{FftWork, RealFft};
use crate::audio::{AudioKernel, Identity, render_all, render_all_work};
use crate::codec::try_vec;
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::mapping::{SpaceMap, TimeMap};
use crate::math;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::audio::eq::BandChannel;
use crate::ops::util::{MAX_FRAME_PARAM, audio_of, audio_shape, bad_param, param_issue};
use crate::render::region::Reach;
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::{InputGen, NonFiniteSample};
use crate::value::{AUDIO_CHUNK, Audio, Value};

/// 1 ノードに置ける領域の数の上限。
pub const MAX_REGIONS: usize = 64;
/// FFT 長の既定。
pub const DEFAULT_FFT_SIZE: u32 = 2048;
/// 許す FFT 長。
pub const FFT_SIZES: &[u32] = &[2048, 4096];
/// 周波数の範囲（Hz）。処理時はナイキストへ丸める。
pub const FREQ_MIN_HZ: f64 = 0.0;
pub const FREQ_MAX_HZ: f64 = 30_000.0;
/// 利得の範囲（dB）。
pub const GAIN_MIN_DB: f64 = -120.0;
pub const GAIN_MAX_DB: f64 = 24.0;
/// 利得の既定（dB）。
pub const DEFAULT_GAIN_DB: f64 = -48.0;
/// これ以下（-120 dB 相当）は完全消去（倍率 0.0）とみなす。
pub const ERASE_FLOOR_DB: f64 = -119.999;
/// 時間フェザーの範囲（ms）。
pub const FEATHER_MS_MIN: f64 = 0.0;
pub const FEATHER_MS_MAX: f64 = 200.0;
/// 時間フェザーの既定（ms）。
pub const DEFAULT_FEATHER_MS: f64 = 10.0;
/// 周波数フェザーの範囲（オクターブ）。
pub const FEATHER_OCT_MIN: f64 = 0.0;
pub const FEATHER_OCT_MAX: f64 = 2.0;
/// 周波数フェザーの既定（オクターブ）。
pub const DEFAULT_FEATHER_OCT: f64 = 0.15;
/// 複数領域の重なり時の合成利得の上限（約 +60 dB。極端な多重ブーストでの f64 発散を防ぐ）。
const MAX_COMBINED_GAIN: f64 = 1024.0;
/// Hann² 75% オーバーラップ（hop = N/4）の厳密な COLA 定数。
const HANN2_COLA_SUM: f64 = 1.5;

fn default_fft_size() -> u32 {
    DEFAULT_FFT_SIZE
}

fn default_gain_db() -> f64 {
    DEFAULT_GAIN_DB
}

fn default_feather_ms() -> f64 {
    DEFAULT_FEATHER_MS
}

fn default_feather_oct() -> f64 {
    DEFAULT_FEATHER_OCT
}

/// 時間×周波数の編集領域 1 つ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BandRegion {
    pub start_frame: u64,
    pub end_frame: u64,
    pub low_hz: f64,
    pub high_hz: f64,
    #[serde(default = "default_gain_db")]
    pub gain_db: f64,
    #[serde(default = "default_feather_ms")]
    pub feather_ms: f64,
    #[serde(default = "default_feather_oct")]
    pub feather_oct: f64,
    #[serde(default)]
    pub channel: BandChannel,
}

/// `audio.band_edit` v1 の引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BandEditParams {
    #[serde(default = "default_fft_size")]
    pub fft_size: u32,
    #[serde(default)]
    pub regions: Vec<BandRegion>,
}

impl Default for BandEditParams {
    fn default() -> Self {
        Self {
            fft_size: DEFAULT_FFT_SIZE,
            regions: Vec::new(),
        }
    }
}

impl OpParams for BandEditParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "fftSize",
                    ParamKind::Int {
                        min: 2048,
                        max: 4096,
                        step: 2048,
                    },
                    Unit::None,
                    json!(DEFAULT_FFT_SIZE),
                )
                .advanced(),
                spec("regions", ParamKind::BandRegions, Unit::None, json!([])).source(),
            ],
        }
    }
}

/// `ParamSchema::check_ranges` 用の `ParamKind::BandRegions` 軽量 JSON 検査。
///
/// 64 個超えは [`IssueCode::BadParams`]、個別フィールドの範囲違反は [`IssueCode::OutOfRange`] を返す。
/// 型違いや未知キーは serde に任せる。
pub(crate) fn check_regions_json(key: &'static str, v: &serde_json::Value) -> Issues {
    let mut issues = Issues::none();
    let Some(arr) = v.as_array() else {
        return issues;
    };
    if arr.len() > MAX_REGIONS {
        issues.push(
            Issue::error(
                IssueCode::BadParams,
                format!("帯域領域は {MAX_REGIONS} 個までです"),
            )
            .param(key),
        );
        return issues;
    }
    for r in arr {
        let Some(obj) = r.as_object() else {
            continue;
        };
        let start = obj.get("startFrame").and_then(serde_json::Value::as_u64);
        let end = obj.get("endFrame").and_then(serde_json::Value::as_u64);
        let bad_frames = match (start, end) {
            (Some(s), Some(e)) => s >= e || e > MAX_FRAME_PARAM as u64,
            _ => false,
        };
        let low = obj.get("lowHz").and_then(serde_json::Value::as_f64);
        let high = obj.get("highHz").and_then(serde_json::Value::as_f64);
        let bad_freq = match (low, high) {
            (Some(lo), Some(hi)) => {
                !lo.is_finite()
                    || !hi.is_finite()
                    || lo < FREQ_MIN_HZ
                    || hi > FREQ_MAX_HZ
                    || lo >= hi
            }
            _ => false,
        };
        let bad_f = |k: &str, lo: f64, hi: f64| {
            obj.get(k)
                .and_then(serde_json::Value::as_f64)
                .is_some_and(|x| !x.is_finite() || x < lo || x > hi)
        };
        if bad_frames
            || bad_freq
            || bad_f("gainDb", GAIN_MIN_DB, GAIN_MAX_DB)
            || bad_f("featherMs", FEATHER_MS_MIN, FEATHER_MS_MAX)
            || bad_f("featherOct", FEATHER_OCT_MIN, FEATHER_OCT_MAX)
        {
            issues.push(
                Issue::error(IssueCode::OutOfRange, format!("{key} が範囲の外です")).param(key),
            );
            return issues;
        }
    }
    issues
}

/// 引数の完全な検証（`infer`・`apply`・`audio_kernel` 共通）。
fn validate_params(p: &BandEditParams) -> Result<(), Issues> {
    if !FFT_SIZES.contains(&p.fft_size) {
        return Err(bad_param(
            "fftSize",
            format!("fftSize は 2048 または 4096 にします（{}）", p.fft_size),
        ));
    }
    if p.regions.len() > MAX_REGIONS {
        return Err(param_issue(
            "regions",
            IssueCode::BadParams,
            format!("帯域領域は {MAX_REGIONS} 個までです"),
        ));
    }
    for (i, r) in p.regions.iter().enumerate() {
        let idx = i + 1;
        if r.start_frame >= r.end_frame || r.end_frame > MAX_FRAME_PARAM as u64 {
            return Err(bad_param(
                "regions",
                format!(
                    "領域 {idx} のフレーム範囲が不正です（{}..{}）",
                    r.start_frame, r.end_frame
                ),
            ));
        }
        if !r.low_hz.is_finite()
            || !r.high_hz.is_finite()
            || r.low_hz < FREQ_MIN_HZ
            || r.high_hz > FREQ_MAX_HZ
            || r.low_hz >= r.high_hz
        {
            return Err(bad_param(
                "regions",
                format!(
                    "領域 {idx} の周波数範囲が不正です（{}..{} Hz）",
                    r.low_hz, r.high_hz
                ),
            ));
        }
        if !r.gain_db.is_finite() || !(GAIN_MIN_DB..=GAIN_MAX_DB).contains(&r.gain_db) {
            return Err(bad_param(
                "regions",
                format!("領域 {idx} の利得が範囲の外です（{} dB）", r.gain_db),
            ));
        }
        if !r.feather_ms.is_finite() || !(FEATHER_MS_MIN..=FEATHER_MS_MAX).contains(&r.feather_ms) {
            return Err(bad_param(
                "regions",
                format!(
                    "領域 {idx} の時間フェザーが範囲の外です（{} ms）",
                    r.feather_ms
                ),
            ));
        }
        if !r.feather_oct.is_finite()
            || !(FEATHER_OCT_MIN..=FEATHER_OCT_MAX).contains(&r.feather_oct)
        {
            return Err(bad_param(
                "regions",
                format!(
                    "領域 {idx} の周波数フェザーが範囲の外です（{} oct）",
                    r.feather_oct
                ),
            ));
        }
    }
    Ok(())
}

/// 領域を適用する信号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    All,
    Channel(usize),
    Mid,
    Side,
}

impl Target {
    fn is_ms(self) -> bool {
        matches!(self, Self::Mid | Self::Side)
    }

    fn applies_to_single_channel(self, ch: usize) -> bool {
        match self {
            Self::All => true,
            Self::Channel(c) => c == ch,
            Self::Mid | Self::Side => false,
        }
    }
}

/// 推論・核生成のために解決した領域。
#[derive(Debug, Clone)]
struct ResolvedRegion {
    start_frame: f64,
    end_frame: f64,
    /// `start_frame == 0` ならクリップ先頭の負中心フレームにも重み 1.0 を与える。
    starts_at_zero: bool,
    /// `end_frame >= frames` ならクリップ末尾以降のフレームにも重み 1.0 を与える。
    ends_at_clip_end: bool,
    feather_frames: f64,
    /// 目標線形利得（`-120 dB` 付近は厳密に `0.0`）。
    target_gain: f64,
    target: Target,
    /// 各 FFT ビン `k ∈ 0..=n/2` の周波数重み `[0.0, 1.0]`。
    freq_weights: Vec<f64>,
}

impl ResolvedRegion {
    /// STFT フレーム `j`（中心 `t_c = j * hop + n/2`）での時間重み `[0.0, 1.0]`。
    #[inline]
    fn time_weight(&self, t_c: f64) -> f64 {
        let before_start = !self.starts_at_zero && t_c < self.start_frame;
        let after_end = !self.ends_at_clip_end
            && if self.feather_frames == 0.0 {
                t_c >= self.end_frame
            } else {
                t_c > self.end_frame
            };
        if !before_start && !after_end {
            return 1.0;
        }
        if self.feather_frames <= 0.0 {
            return 0.0;
        }
        let dist = if before_start {
            self.start_frame - t_c
        } else {
            t_c - self.end_frame
        };
        if dist >= self.feather_frames {
            0.0
        } else {
            0.5 * (1.0 + math::cos(PI * dist / self.feather_frames))
        }
    }
}

struct Resolved {
    regions: Vec<ResolvedRegion>,
    warnings: Vec<Issue>,
    has_ms: bool,
}

/// 単一周波数ビン `f` の重みを計算する（`build_freq_weights`・`freq_weights_nonzero` 共通）。
#[inline]
fn freq_bin_weight(f: f64, lo: f64, hi: f64, f_oct: f64) -> f64 {
    if f >= lo && f <= hi {
        1.0
    } else if f_oct <= 0.0 {
        0.0
    } else if f < lo {
        if f <= 0.0 {
            0.0
        } else {
            let oct = math::log2(lo / f);
            if oct >= f_oct {
                0.0
            } else {
                0.5 * (1.0 + math::cos(PI * oct / f_oct))
            }
        }
    } else {
        let oct = math::log2(f / hi);
        if oct >= f_oct {
            0.0
        } else {
            0.5 * (1.0 + math::cos(PI * oct / f_oct))
        }
    }
}

/// 周波数ビン `0..=n/2` のいずれかに非ゼロの重みがあるかを割り当てなしで判定する（`build_freq_weights` と完全一致）。
fn freq_weights_nonzero(r: &BandRegion, rate: u32, n: usize) -> bool {
    let fs = f64::from(rate.max(1));
    let nyquist = 0.5 * fs;
    if r.low_hz >= nyquist {
        return false;
    }
    let lo = math::max(r.low_hz, 0.0);
    let hi = math::min(r.high_hz, nyquist);
    if lo >= hi {
        return false;
    }
    let half = n / 2 + 1;
    let f_oct = math::max(r.feather_oct, 0.0);
    for k in 0..half {
        let f = (k as f64) * fs / (n as f64);
        if freq_bin_weight(f, lo, hi, f_oct) > 0.0 {
            return true;
        }
    }
    false
}

/// 周波数ビン `0..=n/2` の重みを計算する。すべて 0 なら `None`。
fn build_freq_weights(
    r: &BandRegion,
    rate: u32,
    n: usize,
) -> Result<Option<Vec<f64>>, EngineError> {
    let fs = f64::from(rate.max(1));
    let nyquist = 0.5 * fs;
    if r.low_hz >= nyquist {
        return Ok(None);
    }
    let lo = math::max(r.low_hz, 0.0);
    let hi = math::min(r.high_hz, nyquist);
    if lo >= hi {
        return Ok(None);
    }
    let half = n / 2 + 1;
    let mut weights = try_vec(half, 0.0f64)?;
    let f_oct = math::max(r.feather_oct, 0.0);
    let mut any_nonzero = false;
    for (k, slot) in weights.iter_mut().enumerate() {
        let f = (k as f64) * fs / (n as f64);
        let w = freq_bin_weight(f, lo, hi, f_oct);
        if w > 0.0 {
            any_nonzero = true;
        }
        *slot = w;
    }
    Ok(any_nonzero.then_some(weights))
}

/// 領域のリストをチャンネル数・サンプルレート・クリップ長に照合して解決する。
fn resolve(
    p: &BandEditParams,
    rate: u32,
    channels: usize,
    frames: u64,
    build_weights: bool,
) -> Result<Resolved, EngineError> {
    let n = p.fft_size as usize;
    let fs = f64::from(rate.max(1));
    let mut regions = Vec::new();
    let mut warnings = Vec::new();
    let mut has_ms = false;

    for (i, r) in p.regions.iter().enumerate() {
        if r.gain_db == 0.0 {
            continue;
        }
        let target = match (r.channel, channels) {
            (BandChannel::All, _) => Target::All,
            (BandChannel::Side, 1) | (BandChannel::Mid | BandChannel::Side, 3..) => {
                warnings.push(Issue::warning(
                    IssueCode::BandDropped,
                    format!(
                        "領域 {} の M/S は {channels} チャンネルの音声に適用できないので外しました",
                        i + 1
                    ),
                ));
                continue;
            }
            (_, 1) => Target::All,
            (BandChannel::Left, _) => Target::Channel(0),
            (BandChannel::Right, _) => Target::Channel(1),
            (BandChannel::Mid, _) => Target::Mid,
            (BandChannel::Side, _) => Target::Side,
        };
        // クリップ末尾以降から始まる領域は [0, frames) と交わらないため即座に除外する
        // （ends_at_clip_end が誤発動してクリップ末尾を消去しないように先に交差を取る）。
        if frames == 0 || r.start_frame >= frames {
            continue;
        }
        let start = r.start_frame;
        let end = r.end_frame.min(frames);
        if start >= end {
            continue;
        }
        let feather_frames = math::max(r.feather_ms * fs / 1000.0, 0.0);
        // 領域のフェザーを含めた時間サポートが [0, frames) を覆うフレームに全く重ならないなら除外
        let hop = (n / 4) as f64;
        let max_t_c = ((frames - 1) / (n as u64 / 4)) as f64 * hop + 0.5 * (n as f64);
        let min_t_c = -3.0 * hop + 0.5 * (n as f64);
        let starts_at_zero = start == 0;
        let ends_at_clip_end = end == frames;
        let active_lo = if starts_at_zero {
            f64::NEG_INFINITY
        } else {
            start as f64 - feather_frames
        };
        let active_hi = if ends_at_clip_end {
            f64::INFINITY
        } else {
            end as f64 + feather_frames
        };
        if active_lo > max_t_c || active_hi < min_t_c {
            continue;
        }
        let freq_weights = if build_weights {
            let Some(w) = build_freq_weights(r, rate, n)? else {
                continue;
            };
            w
        } else {
            if !freq_weights_nonzero(r, rate, n) {
                continue;
            }
            Vec::new()
        };
        if target.is_ms() {
            has_ms = true;
        }
        let target_gain = if r.gain_db <= ERASE_FLOOR_DB {
            0.0
        } else {
            math::db_to_gain(r.gain_db)
        };
        regions.push(ResolvedRegion {
            start_frame: start as f64,
            end_frame: end as f64,
            starts_at_zero,
            ends_at_clip_end,
            feather_frames,
            target_gain,
            target,
            freq_weights,
        });
    }

    Ok(Resolved {
        regions,
        warnings,
        has_ms,
    })
}

/// 引数だけで恒等（Exact）か判定する（`Op::numeric_for` 用）。
fn params_are_identity(p: &BandEditParams) -> bool {
    p.regions.is_empty() || p.regions.iter().all(|r| r.gain_db == 0.0)
}

/// 入力を有限の `f64` へ無害化して `as f32` 出力を安全に丸める。
#[inline]
fn finalize_sample(orig: f32, delta: f64) -> f32 {
    let max_f = f64::from(f32::MAX);
    if !orig.is_finite() {
        if delta.is_finite() {
            delta.clamp(-max_f, max_f) as f32
        } else {
            0.0
        }
    } else if delta == 0.0 {
        orig
    } else {
        let y = f64::from(orig) + delta;
        if y.is_finite() {
            y.clamp(-max_f, max_f) as f32
        } else {
            0.0
        }
    }
}

/// 1 フレーム分の重み付き時間領域差分（`delta[i] * synth_window[i]`。値に効かないキャッシュ）。
#[derive(Clone)]
enum FrameDelta {
    Zero,
    Active(Arc<Vec<Vec<f64>>>),
}

type FrameMemoSlot = Option<(i64, FrameDelta)>;

/// 決定的チャンク分割 COLA Hann² 差分 STFT/iSTFT のカーネル。
struct BandEditKernel {
    audio: Arc<Audio>,
    fft: RealFft,
    n: usize,
    hop: usize,
    /// 周期 Hann 窓 `w[i]`（長さ `n`）。
    window: Vec<f64>,
    /// 合成窓 `w[i] / 1.5`（長さ `n`）。
    synth_window: Vec<f64>,
    regions: Vec<ResolvedRegion>,
    width: usize,
    /// 組ごとの直近 4 フレーム（`j.rem_euclid(4)`）のキャッシュ（小チャンク分割でも 1 フレーム 1 回で済む。値に効かない）。
    memo: Vec<Mutex<[FrameMemoSlot; 4]>>,
}

impl BandEditKernel {
    fn new(audio: Arc<Audio>, fft_size: usize, resolved: Resolved) -> Result<Self, EngineError> {
        let fft = RealFft::new(fft_size)?;
        let hop = fft_size / 4;
        let mut window = try_vec(fft_size, 0.0f64)?;
        let mut synth_window = try_vec(fft_size, 0.0f64)?;
        let inv_n = 2.0 * PI / (fft_size as f64);
        for i in 0..fft_size {
            let w = 0.5 - 0.5 * math::cos(inv_n * (i as f64));
            window[i] = w;
            synth_window[i] = w / HANN2_COLA_SUM;
        }
        let width = if resolved.has_ms && audio.channels() == 2 {
            2
        } else {
            1
        };
        let lanes = audio.channels() / width.max(1);
        let memo = (0..lanes)
            .map(|_| Mutex::new([None, None, None, None]))
            .collect();
        Ok(Self {
            audio,
            fft,
            n: fft_size,
            hop,
            window,
            synth_window,
            regions: resolved.regions,
            width,
            memo,
        })
    }

    /// 入力チャンネル `ch` のフレーム `j` の窓掛け済み信号 `x[0..n]` を読む（範囲外ゼロ詰め・非有限は 0.0）。
    fn read_windowed(
        &self,
        ch: usize,
        win_start: i64,
        raw: &mut [f32],
        x: &mut [f64],
    ) -> Result<(), EngineError> {
        let frames_i64 = self.audio.frames() as i64;
        let win_end = win_start + self.n as i64;
        let read_lo = win_start.max(0);
        let read_hi = win_end.min(frames_i64);
        x.fill(0.0);
        if read_lo < read_hi {
            let skip = (read_lo - win_start) as usize;
            let count = (read_hi - read_lo) as usize;
            let slice = &mut raw[..count];
            self.audio.read(ch, read_lo as u64, slice)?;
            for (i, &s) in slice.iter().enumerate() {
                let v = if s.is_finite() { f64::from(s) } else { 0.0 };
                x[skip + i] = v * self.window[skip + i];
            }
        }
        Ok(())
    }

    /// 組 `lane`・フレーム `j` の重み付き差分を取得する（キャッシュにあれば返し、なければロックの外で計算して保持する）。
    fn frame_delta(&self, lane: usize, j: i64) -> Result<FrameDelta, EngineError> {
        let slot_idx = j.rem_euclid(4) as usize;
        let ring = self
            .memo
            .get(lane)
            .ok_or_else(|| EngineError::Internal(format!("帯域編集の組 {lane} はありません")))?;
        {
            let guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((at, ref delta)) = guard[slot_idx]
                && at == j
            {
                return Ok(delta.clone());
            }
        }
        let computed = if self.width == 1 {
            self.compute_single_frame(lane, j)?
        } else {
            self.compute_stereo_ms_frame(j)?
        };
        {
            let mut guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
            guard[slot_idx] = Some((j, computed.clone()));
        }
        Ok(computed)
    }

    /// 幅 1 のチャンネル `ch`・フレーム `j` の重み付き時間領域差分を計算する。
    fn compute_single_frame(&self, ch: usize, j: i64) -> Result<FrameDelta, EngineError> {
        let win_start = j * (self.hop as i64);
        let t_c = (win_start as f64) + 0.5 * (self.n as f64);
        let half = self.n / 2 + 1;
        let mut active = false;
        let mut gains = try_vec(half, 1.0f64)?;
        for r in &self.regions {
            if !r.target.applies_to_single_channel(ch) {
                continue;
            }
            let wt = r.time_weight(t_c);
            if wt <= 0.0 {
                continue;
            }
            active = true;
            let dg = r.target_gain - 1.0;
            for (g, &wf) in gains.iter_mut().zip(&r.freq_weights) {
                if wf > 0.0 {
                    *g = math::min(*g * (1.0 + wt * wf * dg), MAX_COMBINED_GAIN);
                }
            }
        }
        if !active {
            return Ok(FrameDelta::Zero);
        }
        let mut raw = try_vec(self.n, 0.0f32)?;
        let mut x = try_vec(self.n, 0.0f64)?;
        let mut re = try_vec(half, 0.0f64)?;
        let mut im = try_vec(half, 0.0f64)?;
        let mut delta = try_vec(self.n, 0.0f64)?;
        let mut work = FftWork::default();

        self.read_windowed(ch, win_start, &mut raw, &mut x)?;
        self.fft.forward(&x, &mut re, &mut im, &mut work);
        for k in 0..half {
            let d = gains[k] - 1.0;
            re[k] *= d;
            im[k] *= d;
        }
        self.fft.inverse(&re, &im, &mut delta, &mut work);
        for (d, &sw) in delta.iter_mut().zip(&self.synth_window) {
            *d *= sw;
        }
        Ok(FrameDelta::Active(Arc::new(vec![delta])))
    }

    /// 幅 2（ステレオ M/S 混在）・フレーム `j` の重み付き時間領域差分を計算する。
    fn compute_stereo_ms_frame(&self, j: i64) -> Result<FrameDelta, EngineError> {
        let win_start = j * (self.hop as i64);
        let t_c = (win_start as f64) + 0.5 * (self.n as f64);
        let half = self.n / 2 + 1;
        let mut active = false;
        let mut g_all = try_vec(half, 1.0f64)?;
        let mut g_l = try_vec(half, 1.0f64)?;
        let mut g_r = try_vec(half, 1.0f64)?;
        let mut g_m = try_vec(half, 1.0f64)?;
        let mut g_s = try_vec(half, 1.0f64)?;

        for r in &self.regions {
            let wt = r.time_weight(t_c);
            if wt <= 0.0 {
                continue;
            }
            active = true;
            let dg = r.target_gain - 1.0;
            let dst = match r.target {
                Target::All => &mut g_all,
                Target::Channel(0) => &mut g_l,
                Target::Channel(_) => &mut g_r,
                Target::Mid => &mut g_m,
                Target::Side => &mut g_s,
            };
            for (g, &wf) in dst.iter_mut().zip(&r.freq_weights) {
                if wf > 0.0 {
                    *g = math::min(*g * (1.0 + wt * wf * dg), MAX_COMBINED_GAIN);
                }
            }
        }
        if !active {
            return Ok(FrameDelta::Zero);
        }

        let mut raw = try_vec(self.n, 0.0f32)?;
        let mut x = try_vec(self.n, 0.0f64)?;
        let mut l_re = try_vec(half, 0.0f64)?;
        let mut l_im = try_vec(half, 0.0f64)?;
        let mut r_re = try_vec(half, 0.0f64)?;
        let mut r_im = try_vec(half, 0.0f64)?;
        let mut dl_re = try_vec(half, 0.0f64)?;
        let mut dl_im = try_vec(half, 0.0f64)?;
        let mut dr_re = try_vec(half, 0.0f64)?;
        let mut dr_im = try_vec(half, 0.0f64)?;
        let mut delta_l = try_vec(self.n, 0.0f64)?;
        let mut delta_r = try_vec(self.n, 0.0f64)?;
        let mut work = FftWork::default();

        self.read_windowed(0, win_start, &mut raw, &mut x)?;
        self.fft.forward(&x, &mut l_re, &mut l_im, &mut work);
        self.read_windowed(1, win_start, &mut raw, &mut x)?;
        self.fft.forward(&x, &mut r_re, &mut r_im, &mut work);

        for k in 0..half {
            let gl = math::min(g_all[k] * g_l[k], MAX_COMBINED_GAIN);
            let gr = math::min(g_all[k] * g_r[k], MAX_COMBINED_GAIN);
            let gm = g_m[k];
            let gs = g_s[k];

            // 合成 2×2 ゲイン行列の ∞-ノルム（最大行絶対値和）を MAX_COMBINED_GAIN に統一制限し、
            // All/L/R と Mid/Side の重複加算で MAX_COMBINED_GAIN を超える暴走を防ぐ。
            let mut a_ll = 0.5 * (gm + gs) * gl;
            let mut a_lr = 0.5 * (gm - gs) * gr;
            let mut a_rl = 0.5 * (gm - gs) * gl;
            let mut a_rr = 0.5 * (gm + gs) * gr;
            let norm = math::max(a_ll.abs() + a_lr.abs(), a_rl.abs() + a_rr.abs());
            if norm > MAX_COMBINED_GAIN {
                let scale = MAX_COMBINED_GAIN / norm;
                a_ll *= scale;
                a_lr *= scale;
                a_rl *= scale;
                a_rr *= scale;
            }

            dl_re[k] = (a_ll * l_re[k] + a_lr * r_re[k]) - l_re[k];
            dl_im[k] = (a_ll * l_im[k] + a_lr * r_im[k]) - l_im[k];
            dr_re[k] = (a_rl * l_re[k] + a_rr * r_re[k]) - r_re[k];
            dr_im[k] = (a_rl * l_im[k] + a_rr * r_im[k]) - r_im[k];
        }

        self.fft.inverse(&dl_re, &dl_im, &mut delta_l, &mut work);
        self.fft.inverse(&dr_re, &dr_im, &mut delta_r, &mut work);
        for i in 0..self.n {
            let sw = self.synth_window[i];
            delta_l[i] *= sw;
            delta_r[i] *= sw;
        }
        Ok(FrameDelta::Active(Arc::new(vec![delta_l, delta_r])))
    }

    /// 組の幅 1（独立チャンネル）の区間 `[start, start + len)` を描く。
    fn render_single(&self, ch: usize, start: u64, out: &mut [f32]) -> Result<(), EngineError> {
        let len = out.len();
        if len == 0 {
            return Ok(());
        }
        self.audio.read(ch, start, out)?;
        let mut acc = try_vec(len, 0.0f64)?;
        let hop_u64 = self.hop as u64;
        let hop_i64 = self.hop as i64;
        let n_i64 = self.n as i64;
        let start_i64 = start as i64;
        let end_i64 = start_i64 + len as i64;
        let j_min = (start / hop_u64) as i64 - 3;
        let j_max = ((start + len as u64 - 1) / hop_u64) as i64;

        for j in j_min..=j_max {
            let FrameDelta::Active(planes) = self.frame_delta(ch, j)? else {
                continue;
            };
            let delta = &planes[0];
            let win_start = j * hop_i64;
            let ov_lo = win_start.max(start_i64);
            let ov_hi = (win_start + n_i64).min(end_i64);
            for t in ov_lo..ov_hi {
                let w_idx = (t - win_start) as usize;
                let o_idx = (t - start_i64) as usize;
                acc[o_idx] += delta[w_idx];
            }
        }

        for (slot, &d) in out.iter_mut().zip(&acc) {
            *slot = finalize_sample(*slot, d);
        }
        Ok(())
    }

    /// 組の幅 2（ステレオ M/S 混在）の区間 `[start, start + len)` を描く。
    fn render_stereo_ms(
        &self,
        start: u64,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) -> Result<(), EngineError> {
        let len = out_l.len();
        if out_r.len() != len {
            return Err(EngineError::Internal(
                "帯域編集の組の出力の長さがそろっていません".into(),
            ));
        }
        if len == 0 {
            return Ok(());
        }
        self.audio.read(0, start, out_l)?;
        self.audio.read(1, start, out_r)?;
        let mut acc_l = try_vec(len, 0.0f64)?;
        let mut acc_r = try_vec(len, 0.0f64)?;

        let hop_u64 = self.hop as u64;
        let hop_i64 = self.hop as i64;
        let n_i64 = self.n as i64;
        let start_i64 = start as i64;
        let end_i64 = start_i64 + len as i64;
        let j_min = (start / hop_u64) as i64 - 3;
        let j_max = ((start + len as u64 - 1) / hop_u64) as i64;

        for j in j_min..=j_max {
            let FrameDelta::Active(planes) = self.frame_delta(0, j)? else {
                continue;
            };
            let (delta_l, delta_r) = (&planes[0], &planes[1]);
            let win_start = j * hop_i64;
            let ov_lo = win_start.max(start_i64);
            let ov_hi = (win_start + n_i64).min(end_i64);
            for t in ov_lo..ov_hi {
                let w_idx = (t - win_start) as usize;
                let o_idx = (t - start_i64) as usize;
                acc_l[o_idx] += delta_l[w_idx];
                acc_r[o_idx] += delta_r[w_idx];
            }
        }

        for (slot, &d) in out_l.iter_mut().zip(&acc_l) {
            *slot = finalize_sample(*slot, d);
        }
        for (slot, &d) in out_r.iter_mut().zip(&acc_r) {
            *slot = finalize_sample(*slot, d);
        }
        Ok(())
    }
}

impl AudioKernel for BandEditKernel {
    fn rate(&self) -> u32 {
        self.audio.rate()
    }

    fn channels(&self) -> usize {
        self.audio.channels()
    }

    fn frames(&self) -> u64 {
        self.audio.frames() as u64
    }

    fn lane_width(&self) -> usize {
        self.width
    }

    fn render(&self, ch: usize, start: u64, out: &mut [f32]) -> Result<(), EngineError> {
        if self.width == 1 {
            self.render_single(ch, start, out)
        } else {
            let mut l = try_vec(out.len(), 0.0f32)?;
            let mut r = try_vec(out.len(), 0.0f32)?;
            self.render_stereo_ms(start, &mut l, &mut r)?;
            if ch.is_multiple_of(2) {
                out.copy_from_slice(&l);
            } else {
                out.copy_from_slice(&r);
            }
            Ok(())
        }
    }

    fn render_lane(
        &self,
        lane: usize,
        start: u64,
        outs: &mut [&mut [f32]],
    ) -> Result<(), EngineError> {
        if self.width == 1 {
            let Some(out) = outs.first_mut() else {
                return Ok(());
            };
            self.render_single(lane, start, out)
        } else {
            let [out_l, out_r] = outs else {
                return Err(EngineError::Internal(
                    "帯域編集の M/S 組に 2 チャンネル揃っていません".into(),
                ));
            };
            self.render_stereo_ms(start, out_l, out_r)
        }
    }
}

/// `audio.band_edit` v1 操作。
pub struct BandEdit;

impl BandEdit {
    fn kernel(
        p: &BandEditParams,
        input: &Value,
        cx: &mut ApplyCx<'_>,
    ) -> Result<Box<dyn AudioKernel>, EngineError> {
        validate_params(p).map_err(EngineError::Invalid)?;
        let audio = audio_of(input, Self::ID)?;
        let resolved = resolve(
            p,
            audio.rate(),
            audio.channels(),
            audio.frames() as u64,
            true,
        )?;
        for w in resolved.warnings.iter().cloned() {
            cx.warn(w);
        }
        if resolved.regions.is_empty() {
            return Ok(Box::new(Identity(audio.clone())));
        }
        Ok(Box::new(BandEditKernel::new(
            audio.clone(),
            p.fft_size as usize,
            resolved,
        )?))
    }

    fn effective_reach(p: &BandEditParams, inputs: &[Shape]) -> Reach {
        if params_are_identity(p) {
            return Reach::SameTime;
        }
        let Some((rate, channels, frames)) = inputs.first().and_then(audio_shape) else {
            return Reach::Global;
        };
        let Dim::Exact(n_frames) = frames else {
            return Reach::Global;
        };
        let Ok(resolved) = resolve(p, rate, usize::from(channels), n_frames, false) else {
            return Reach::Global;
        };
        if resolved.regions.is_empty() {
            return Reach::SameTime;
        }
        let hop = u64::from(p.fft_size / 4);
        Reach::Window {
            before: 3 * hop,
            after: 3 * hop,
            align: hop,
            frames: n_frames,
        }
    }
}

impl Op for BandEdit {
    const ID: &'static str = "audio.band_edit";
    const VERSION: u16 = 1;
    type Params = BandEditParams;

    fn signature() -> Signature {
        const INPUTS: &[PortSpec] = &[PortSpec::required("audio", &[ValueKind::Audio])];
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Map,
        }
    }

    fn numeric_for(p: &BandEditParams) -> Numeric {
        if params_are_identity(p) {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(p: &BandEditParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        validate_params(p)?;
        let Some((_, channels, frames)) = audio_shape(&inputs[0]) else {
            return Err(Issues::none());
        };
        let per = if params_are_identity(p) {
            1
        } else {
            let log_n = u64::from(p.fft_size.trailing_zeros());
            (log_n * 4).saturating_add(p.regions.len() as u64)
        };
        Ok(Inferred {
            shape: inputs[0],
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: frames
                .max()
                .saturating_mul(u64::from(channels))
                .saturating_mul(per),
        })
    }

    fn apply(
        p: &BandEditParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let audio = audio_of(inputs[0], Self::ID)?;
        let k = Self::kernel(p, inputs[0], cx)?;
        if k.passthrough() == Some(0) {
            cx.check()?;
            return Ok(Applied::value(Value::Audio(audio.clone())));
        }
        Ok(Applied::value(render_all(
            k.as_ref(),
            audio.meta.clone(),
            cx.mon,
        )?))
    }

    fn audio_kernel(
        p: &BandEditParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Box<dyn AudioKernel>, EngineError>> {
        Some(Self::kernel(p, inputs[0], cx))
    }

    fn work_bytes(p: &BandEditParams, inputs: &[Shape], out: &Shape) -> Work {
        if params_are_identity(p) {
            return Work::ZERO;
        }
        let n = u64::from(p.fft_size);
        let half = n / 2 + 1;
        let fft_tables = (n / 2) * 4 + (n / 4 + half) * 16;
        let windows = n * 8 * 2;
        let weights = (p.regions.len() as u64).saturating_mul(half * 8);
        let channels = inputs
            .first()
            .and_then(audio_shape)
            .map_or(1, |(_, ch, _)| u64::from(ch));
        let has_ms = channels == 2
            && p.regions
                .iter()
                .any(|r| matches!(r.channel, BandChannel::Mid | BandChannel::Side));
        let w = if has_ms { 2u64 } else { 1u64 };
        let lanes = (channels / w).max(1);
        let memo_slot_overhead = 128u64;
        let memo_lane_overhead = 128u64;
        let memo_bytes = lanes.saturating_mul(
            memo_lane_overhead.saturating_add(4u64.saturating_mul(memo_slot_overhead + w * n * 8)),
        );
        let chunk_acc = (AUDIO_CHUNK as u64).saturating_mul(8).saturating_mul(w);
        let delta_buf = w.saturating_mul(n * 8);
        let fft_scratch =
            n * 4 + n * 8 + (n / 2) * 16 + half * 16 * (w * 2) + half * 8 * 5 + delta_buf;
        let base = render_all_work(out);
        Work {
            shared: base
                .shared
                .saturating_add(fft_tables)
                .saturating_add(windows)
                .saturating_add(weights)
                .saturating_add(memo_bytes),
            per_task: base
                .per_task
                .saturating_add(chunk_acc)
                .saturating_add(fft_scratch),
        }
    }

    fn kernel_ns_per_frame(p: &BandEditParams, inputs: &[Shape]) -> f64 {
        if params_are_identity(p) {
            return 0.0;
        }
        let channels = inputs
            .first()
            .and_then(audio_shape)
            .map_or(1, |(_, c, _)| usize::from(c));
        let factor = if p.fft_size >= 4096 { 1.4 } else { 1.0 };
        channels as f64 * 12.0 * factor
    }

    fn reach(p: &BandEditParams, inputs: &[Shape]) -> Reach {
        Self::effective_reach(p, inputs)
    }

    fn audio_reach(p: &BandEditParams, inputs: &[Shape]) -> Reach {
        Self::effective_reach(p, inputs)
    }

    fn examples() -> Vec<Example<BandEditParams>> {
        let noise = |rate, channels, frames, seed| InputGen::AudioNoise {
            rate,
            channels,
            frames,
            seed,
        };
        let reg = |start_frame, end_frame, low_hz, high_hz, gain_db| BandRegion {
            start_frame,
            end_frame,
            low_hz,
            high_hz,
            gain_db,
            feather_ms: DEFAULT_FEATHER_MS,
            feather_oct: DEFAULT_FEATHER_OCT,
            channel: BandChannel::All,
        };
        let on = |mut r: BandRegion, channel| {
            r.channel = channel;
            r
        };
        vec![
            Example {
                name: "single-band-erase",
                params: BandEditParams {
                    fft_size: 2048,
                    regions: vec![reg(2_000, 10_000, 800.0, 2_400.0, -120.0)],
                },
                inputs: vec![noise(48_000, 2, 16_000, 341)],
            },
            Example {
                name: "multi-region-fft4096",
                params: BandEditParams {
                    fft_size: 4096,
                    regions: vec![
                        BandRegion {
                            feather_ms: 15.0,
                            feather_oct: 0.25,
                            ..reg(1_000, 12_000, 200.0, 600.0, -24.0)
                        },
                        BandRegion {
                            feather_ms: 5.0,
                            feather_oct: 0.1,
                            ..reg(6_000, 14_000, 3_000.0, 6_000.0, 6.0)
                        },
                    ],
                },
                inputs: vec![noise(44_100, 2, 18_000, 342)],
            },
            Example {
                name: "mid-side-and-lr",
                params: BandEditParams {
                    fft_size: 2048,
                    regions: vec![
                        on(reg(500, 8_000, 400.0, 1_600.0, -36.0), BandChannel::Mid),
                        on(
                            reg(2_000, 10_000, 2_000.0, 8_000.0, -18.0),
                            BandChannel::Side,
                        ),
                        on(reg(3_000, 9_000, 120.0, 450.0, 4.5), BandChannel::Left),
                        on(
                            reg(4_000, 11_000, 4_000.0, 10_000.0, -12.0),
                            BandChannel::Right,
                        ),
                    ],
                },
                inputs: vec![noise(48_000, 2, 12_000, 343)],
            },
            Example {
                name: "mono-drops-side",
                params: BandEditParams {
                    fft_size: 2048,
                    regions: vec![
                        on(reg(0, 6_000, 500.0, 2_000.0, -24.0), BandChannel::Mid),
                        on(
                            reg(1_000, 5_000, 2_000.0, 5_000.0, -48.0),
                            BandChannel::Side,
                        ),
                    ],
                },
                inputs: vec![noise(22_050, 1, 8_000, 344)],
            },
            Example {
                name: "three-channels",
                params: BandEditParams {
                    fft_size: 2048,
                    regions: vec![
                        on(reg(500, 6_000, 400.0, 1_800.0, -18.0), BandChannel::Right),
                        on(reg(1_000, 5_000, 1_000.0, 3_000.0, -24.0), BandChannel::Mid),
                    ],
                },
                inputs: vec![noise(16_000, 3, 7_000, 345)],
            },
            Example {
                name: "crosses-audio-chunks",
                params: BandEditParams {
                    fft_size: 2048,
                    regions: vec![
                        BandRegion {
                            feather_ms: 0.0,
                            feather_oct: 0.0,
                            ..reg(0, AUDIO_CHUNK as u64 + 300, 300.0, 1_500.0, -48.0)
                        },
                        reg(
                            AUDIO_CHUNK as u64 - 200,
                            2 * AUDIO_CHUNK as u64 + 555,
                            1_200.0,
                            3_000.0,
                            -12.0,
                        ),
                    ],
                },
                inputs: vec![noise(8_000, 2, 2 * AUDIO_CHUNK as u64 + 555, 346)],
            },
            Example {
                name: "non-finite-samples",
                params: BandEditParams {
                    fft_size: 2048,
                    regions: vec![reg(0, 6_000, 400.0, 2_000.0, -24.0)],
                },
                inputs: vec![InputGen::NonFinite {
                    base: Box::new(noise(8_000, 2, 6_000, 347)),
                    at: vec![
                        (0, 128, NonFiniteSample::Nan),
                        (1, 3_000, NonFiniteSample::Inf),
                        (0, 5_900, NonFiniteSample::NegInf),
                    ],
                }],
            },
            Example {
                name: "identity",
                params: BandEditParams::default(),
                inputs: vec![noise(8_000, 2, 4_000, 348)],
            },
            Example {
                name: "overlapping-all-and-mid-boost",
                params: BandEditParams {
                    fft_size: 2048,
                    regions: vec![
                        on(reg(500, 6_000, 400.0, 2_000.0, 24.0), BandChannel::All),
                        on(reg(500, 6_000, 400.0, 2_000.0, 24.0), BandChannel::All),
                        on(reg(500, 6_000, 400.0, 2_000.0, 24.0), BandChannel::All),
                        on(reg(500, 6_000, 400.0, 2_000.0, 24.0), BandChannel::Mid),
                        on(reg(500, 6_000, 400.0, 2_000.0, 24.0), BandChannel::Mid),
                        on(reg(500, 6_000, 400.0, 2_000.0, 24.0), BandChannel::Mid),
                    ],
                },
                inputs: vec![noise(48_000, 2, 8_000, 350)],
            },
            Example {
                name: "zero-gain-identity",
                params: BandEditParams {
                    fft_size: 2048,
                    regions: vec![reg(500, 3_000, 200.0, 1_000.0, 0.0)],
                },
                inputs: vec![noise(8_000, 1, 4_000, 349)],
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::determinism;
    use crate::doc::InputId;
    use crate::limits::Limits;
    use crate::monitor::NoMonitor;
    use crate::render::Engine;
    use crate::test_helpers::{render_full, single_node_graph};
    use crate::value::AudioMeta;

    fn run(p: &BandEditParams, input: &Value) -> Vec<Vec<f32>> {
        let engine = Engine::new().unwrap();
        let g = single_node_graph(BandEdit::ID, 1, serde_json::to_value(p).unwrap()).unwrap();
        let r = render_full(
            &engine,
            &g,
            input.clone(),
            crate::Digest::default(),
            &NoMonitor,
        )
        .unwrap();
        let Value::Audio(a) = &r.outputs[0].value else {
            panic!("音声ではありません")
        };
        (0..a.channels())
            .map(|c| {
                let mut v = vec![0f32; a.frames()];
                a.read(c, 0, &mut v).unwrap();
                v
            })
            .collect()
    }

    fn make_audio(rate: u32, planes: Vec<Vec<f32>>) -> Value {
        Value::Audio(Arc::new(
            Audio::new(
                rate,
                planes.into_iter().map(Arc::new).collect(),
                AudioMeta::default(),
            )
            .unwrap(),
        ))
    }

    fn goertzel_rms(samples: &[f32], rate: f64, freq: f64) -> f64 {
        let n = samples.len();
        if n == 0 {
            return 0.0;
        }
        let mut re = 0.0;
        let mut im = 0.0;
        let step = 2.0 * PI * freq / rate;
        for (i, &s) in samples.iter().enumerate() {
            let a = step * (i as f64);
            re += f64::from(s) * math::cos(a);
            im -= f64::from(s) * math::sin(a);
        }
        math::hypot(re, im) / (n as f64)
    }

    /// 3 音（250 Hz + 1 kHz + 4 kHz）のうち中央区間だけ 1 kHz を消去すると、
    /// 区間内で 1 kHz が 40 dB 以上減衰し、250 Hz / 4 kHz と十分外側の区間は保たれる（外側はビット一致）。
    #[test]
    fn single_tone_erasure_preserves_other_bands_and_outside_samples() {
        let rate = 48_000u32;
        let fs = f64::from(rate);
        let frames = 48_000usize;
        let sig: Vec<f32> = (0..frames)
            .map(|i| {
                let t = (i as f64) / fs;
                (0.25 * math::sin(2.0 * PI * 250.0 * t)
                    + 0.25 * math::sin(2.0 * PI * 1_000.0 * t)
                    + 0.25 * math::sin(2.0 * PI * 4_000.0 * t)) as f32
            })
            .collect();
        let input = make_audio(rate, vec![sig.clone()]);
        let params = BandEditParams {
            fft_size: 2048,
            regions: vec![BandRegion {
                start_frame: 14_000,
                end_frame: 34_000,
                low_hz: 800.0,
                high_hz: 1_250.0,
                gain_db: -120.0,
                feather_ms: 10.0,
                feather_oct: 0.15,
                channel: BandChannel::All,
            }],
        };
        let out = run(&params, &input);
        let y = &out[0];

        // 区間の中央（20_000..28_000）で各周波数の振幅を測る
        let in_250 = goertzel_rms(&sig[20_000..28_000], fs, 250.0);
        let in_1k = goertzel_rms(&sig[20_000..28_000], fs, 1_000.0);
        let in_4k = goertzel_rms(&sig[20_000..28_000], fs, 4_000.0);

        let out_250 = goertzel_rms(&y[20_000..28_000], fs, 250.0);
        let out_1k = goertzel_rms(&y[20_000..28_000], fs, 1_000.0);
        let out_4k = goertzel_rms(&y[20_000..28_000], fs, 4_000.0);

        let drop_1k_db = math::gain_to_db(out_1k / in_1k);
        assert!(
            drop_1k_db < -40.0,
            "1 kHz の減衰が不十分です: {drop_1k_db:.2} dB"
        );
        assert!(
            (math::gain_to_db(out_250 / in_250)).abs() < 0.2,
            "250 Hz が影響を受けています"
        );
        assert!(
            (math::gain_to_db(out_4k / in_4k)).abs() < 0.2,
            "4 kHz が影響を受けています"
        );

        // 十分外側（0..8_000 と 40_000..48_000）はビット完全一致
        for i in 0..8_000 {
            assert_eq!(y[i].to_bits(), sig[i].to_bits(), "先頭外側 {i} が変化");
        }
        for i in 40_000..frames {
            assert_eq!(y[i].to_bits(), sig[i].to_bits(), "末尾外側 {i} が変化");
        }
    }

    /// 恒等（空領域・利得 0 dB）は入力とビット完全一致し、Identity カーネル・Reach::SameTime を使う。
    #[test]
    fn identity_and_zero_gain_are_exact_passthrough() {
        let input = InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: 8_000,
            seed: 7,
        }
        .generate()
        .unwrap();
        let Value::Audio(a) = &input else { panic!() };
        let mut orig = vec![0f32; a.frames()];
        a.read(0, 0, &mut orig).unwrap();

        for p in [
            BandEditParams::default(),
            BandEditParams {
                fft_size: 2048,
                regions: vec![BandRegion {
                    start_frame: 100,
                    end_frame: 7_000,
                    low_hz: 100.0,
                    high_hz: 5_000.0,
                    gain_db: 0.0,
                    feather_ms: 10.0,
                    feather_oct: 0.15,
                    channel: BandChannel::All,
                }],
            },
        ] {
            assert_eq!(BandEdit::numeric_for(&p), Numeric::Exact);
            assert_eq!(BandEdit::reach(&p, &[input.shape()]), Reach::SameTime);
            let out = run(&p, &input);
            assert_eq!(out[0].len(), orig.len());
            for (i, (&got, &want)) in out[0].iter().zip(&orig).enumerate() {
                assert_eq!(got.to_bits(), want.to_bits(), "サンプル {i}");
            }
        }
    }

    /// 領域の端（startFrame・endFrame）およびクリップ端（0・frames−1）で不連続クリックが起きない。
    #[test]
    fn boundary_continuity_has_no_clicks() {
        let rate = 48_000u32;
        let fs = f64::from(rate);
        let frames = 24_000usize;
        let sig: Vec<f32> = (0..frames)
            .map(|i| (0.4 * math::sin(2.0 * PI * 500.0 * (i as f64) / fs)) as f32)
            .collect();
        let input = make_audio(rate, vec![sig.clone()]);

        // 1) 中間区間
        let p_mid = BandEditParams {
            fft_size: 2048,
            regions: vec![BandRegion {
                start_frame: 6_000,
                end_frame: 18_000,
                low_hz: 300.0,
                high_hz: 800.0,
                gain_db: -48.0,
                feather_ms: 10.0,
                feather_oct: 0.15,
                channel: BandChannel::All,
            }],
        };
        let out_mid = &run(&p_mid, &input)[0];
        let max_step_in = sig
            .windows(2)
            .map(|w| f64::from((w[1] - w[0]).abs()))
            .fold(0.0f64, math::max);
        let max_step_out = out_mid
            .windows(2)
            .map(|w| f64::from((w[1] - w[0]).abs()))
            .fold(0.0f64, math::max);
        assert!(
            max_step_out <= max_step_in * 1.5,
            "境界に不連続な段差があります: out={max_step_out}, in={max_step_in}"
        );

        // 2) クリップ全域（0..frames）を消去：先頭・末尾とも綺麗に消去される
        let p_full = BandEditParams {
            fft_size: 2048,
            regions: vec![BandRegion {
                start_frame: 0,
                end_frame: frames as u64,
                low_hz: 300.0,
                high_hz: 800.0,
                gain_db: -120.0,
                feather_ms: 0.0,
                feather_oct: 0.2,
                channel: BandChannel::All,
            }],
        };
        let out_full = &run(&p_full, &input)[0];
        let rms_start: f64 = (out_full[..2000]
            .iter()
            .map(|&v| f64::from(v) * f64::from(v))
            .sum::<f64>()
            / 2000.0)
            .sqrt();
        let rms_end: f64 = (out_full[frames - 2000..]
            .iter()
            .map(|&v| f64::from(v) * f64::from(v))
            .sum::<f64>()
            / 2000.0)
            .sqrt();
        assert!(rms_start < 0.05, "先頭端に漏れが残っています: {rms_start}");
        assert!(rms_end < 0.05, "末尾端に漏れが残っています: {rms_end}");
    }

    /// Left/Right および Mid/Side のチャンネル分離が正確である。
    #[test]
    fn channel_isolation_left_right_mid_side() {
        let rate = 48_000u32;
        let fs = f64::from(rate);
        let frames = 16_000usize;
        let tone = |freq: f64| -> Vec<f32> {
            (0..frames)
                .map(|i| (0.25 * math::sin(2.0 * PI * freq * (i as f64) / fs)) as f32)
                .collect()
        };
        let s1 = tone(1_000.0);
        let s2 = tone(2_000.0);

        // Left のみ消去 -> Right はビット完全一致
        let lr_in = make_audio(rate, vec![s1.clone(), s2.clone()]);
        let p_left = BandEditParams {
            fft_size: 2048,
            regions: vec![BandRegion {
                start_frame: 0,
                end_frame: frames as u64,
                low_hz: 700.0,
                high_hz: 1_400.0,
                gain_db: -120.0,
                feather_ms: 0.0,
                feather_oct: 0.1,
                channel: BandChannel::Left,
            }],
        };
        let out_lr = run(&p_left, &lr_in);
        let l_rms = goertzel_rms(&out_lr[0][4_000..12_000], fs, 1_000.0);
        assert!(l_rms < 0.005, "Left 1 kHz が消えていません: {l_rms}");
        for i in 0..frames {
            assert_eq!(out_lr[1][i].to_bits(), s2[i].to_bits(), "Right {i} が変化");
        }

        // Mid = 1 kHz (L = +s1, R = +s1), Side = 2 kHz (L = +s2, R = -s2)
        let l_ms: Vec<f32> = s1.iter().zip(&s2).map(|(a, b)| a + b).collect();
        let r_ms: Vec<f32> = s1.iter().zip(&s2).map(|(a, b)| a - b).collect();
        let ms_in = make_audio(rate, vec![l_ms, r_ms]);
        // Side のみ 2 kHz を消去 -> 出力の Mid (1 kHz) は残り、Side (2 kHz) は消える
        let p_side = BandEditParams {
            fft_size: 2048,
            regions: vec![BandRegion {
                start_frame: 0,
                end_frame: frames as u64,
                low_hz: 1_500.0,
                high_hz: 2_600.0,
                gain_db: -120.0,
                feather_ms: 0.0,
                feather_oct: 0.1,
                channel: BandChannel::Side,
            }],
        };
        let out_ms = run(&p_side, &ms_in);
        let mid_out: Vec<f32> = out_ms[0]
            .iter()
            .zip(&out_ms[1])
            .map(|(l, r)| 0.5 * (l + r))
            .collect();
        let side_out: Vec<f32> = out_ms[0]
            .iter()
            .zip(&out_ms[1])
            .map(|(l, r)| 0.5 * (l - r))
            .collect();
        let mid_1k = goertzel_rms(&mid_out[4_000..12_000], fs, 1_000.0);
        let side_2k = goertzel_rms(&side_out[4_000..12_000], fs, 2_000.0);
        assert!(mid_1k > 0.10, "Mid 1 kHz が損なわれました: {mid_1k}");
        assert!(side_2k < 0.005, "Side 2 kHz が消えていません: {side_2k}");
    }

    /// NaN / ±∞ が入力にあっても伝播せず、全出力サンプルが有限になる。
    #[test]
    fn non_finite_inputs_are_sanitized_without_propagation() {
        let input = InputGen::NonFinite {
            base: Box::new(InputGen::AudioNoise {
                rate: 16_000,
                channels: 2,
                frames: 8_000,
                seed: 55,
            }),
            at: vec![
                (0, 0, NonFiniteSample::Nan),
                (0, 2_000, NonFiniteSample::Inf),
                (1, 2_001, NonFiniteSample::NegInf),
                (1, 7_999, NonFiniteSample::Nan),
            ],
        }
        .generate()
        .unwrap();
        let p = BandEditParams {
            fft_size: 2048,
            regions: vec![BandRegion {
                start_frame: 1_000,
                end_frame: 4_000,
                low_hz: 500.0,
                high_hz: 3_000.0,
                gain_db: 12.0,
                feather_ms: 10.0,
                feather_oct: 0.15,
                channel: BandChannel::Mid,
            }],
        };
        let out = run(&p, &input);
        for (ch, plane) in out.iter().enumerate() {
            for (i, &v) in plane.iter().enumerate() {
                assert!(v.is_finite(), "ch={ch} frame={i} に非有限値 {v}");
            }
        }
    }

    /// 不正な引数は厳密に拒否される（65 領域は BadParams）。
    #[test]
    fn invalid_params_are_rejected() {
        let engine = Engine::new().unwrap();
        let input = InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: 4_000,
            seed: 1,
        }
        .generate()
        .unwrap();
        let shapes = std::collections::BTreeMap::from([(InputId(0), input.shape())]);

        // 1) 65 領域 -> IssueCode::BadParams
        let many: Vec<serde_json::Value> = (0..=MAX_REGIONS)
            .map(|i| {
                json!({
                    "startFrame": i * 10,
                    "endFrame": i * 10 + 5,
                    "lowHz": 200.0,
                    "highHz": 400.0,
                    "gainDb": -12.0,
                    "featherMs": 5.0,
                    "featherOct": 0.1,
                    "channel": "all"
                })
            })
            .collect();
        let g_many =
            single_node_graph(BandEdit::ID, 1, json!({ "fftSize": 2048, "regions": many }))
                .unwrap();
        let Err(err) = engine.compile(&g_many, &shapes) else {
            panic!("65 領域が通ってしまいました");
        };
        assert!(
            err.0.iter().any(|i| i.code == IssueCode::BadParams),
            "65 領域は BadParams のはず: {err}"
        );

        // 2) 不正な fftSize・start >= end・low >= high・範囲外 gain / feather
        let bad_cases = [
            json!({ "fftSize": 1024, "regions": [] }),
            json!({ "fftSize": 3072, "regions": [] }),
            json!({
                "fftSize": 2048,
                "regions": [{
                    "startFrame": 500, "endFrame": 500,
                    "lowHz": 200.0, "highHz": 400.0
                }]
            }),
            json!({
                "fftSize": 2048,
                "regions": [{
                    "startFrame": 100, "endFrame": 500,
                    "lowHz": 500.0, "highHz": 500.0
                }]
            }),
            json!({
                "fftSize": 2048,
                "regions": [{
                    "startFrame": 100, "endFrame": 500,
                    "lowHz": 100.0, "highHz": 500.0,
                    "gainDb": -130.0
                }]
            }),
            json!({
                "fftSize": 2048,
                "regions": [{
                    "startFrame": 100, "endFrame": 500,
                    "lowHz": 100.0, "highHz": 500.0,
                    "featherMs": 250.0
                }]
            }),
            json!({
                "fftSize": 2048,
                "regions": [{
                    "startFrame": 100, "endFrame": 500,
                    "lowHz": 100.0, "highHz": 500.0,
                    "featherOct": 3.0
                }]
            }),
        ];
        for params in bad_cases {
            let g = single_node_graph(BandEdit::ID, 1, params.clone()).unwrap();
            assert!(
                engine.compile(&g, &shapes).is_err(),
                "不正な引数が通ってしまいました: {params}"
            );
        }

        // 直接 validate_params で非有限値も拒否される
        let nan_p = BandEditParams {
            fft_size: 2048,
            regions: vec![BandRegion {
                start_frame: 0,
                end_frame: 100,
                low_hz: f64::NAN,
                high_hz: 1000.0,
                gain_db: -12.0,
                feather_ms: 10.0,
                feather_oct: 0.15,
                channel: BandChannel::All,
            }],
        };
        assert!(validate_params(&nan_p).is_err());
    }

    /// ランダムなチャンク分割（1, 7, 511, 512, 513, 4096, ランダム長）で
    /// `render`・`render_lane` ともに全体描画と 1 ビット完全一致する。
    #[test]
    fn random_chunk_splits_are_bit_identical() {
        let input = InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: 10_000,
            seed: 909,
        }
        .generate()
        .unwrap();
        let params = BandEditParams {
            fft_size: 2048,
            regions: vec![
                BandRegion {
                    start_frame: 333,
                    end_frame: 7_777,
                    low_hz: 400.0,
                    high_hz: 2_500.0,
                    gain_db: -36.0,
                    feather_ms: 12.0,
                    feather_oct: 0.2,
                    channel: BandChannel::Mid,
                },
                BandRegion {
                    start_frame: 2_000,
                    end_frame: 9_500,
                    low_hz: 3_000.0,
                    high_hz: 8_000.0,
                    gain_db: 6.0,
                    feather_ms: 5.0,
                    feather_oct: 0.1,
                    channel: BandChannel::Left,
                },
            ],
        };
        let full = run(&params, &input);
        let limits = Limits::default();
        let mut cx = ApplyCx::new(&NoMonitor, &limits, 0, crate::doc::RULES);
        let kernel = BandEdit::kernel(&params, &input, &mut cx).unwrap();
        assert_eq!(kernel.lane_width(), 2);

        let frames = kernel.frames() as usize;
        let mut rng = determinism::rng(34_001);
        let mut pos = 0usize;
        let mut got_l = vec![0f32; frames];
        let mut got_r = vec![0f32; frames];
        let mut got_single_l = vec![0f32; frames];
        let mut got_single_r = vec![0f32; frames];

        let preset = [1usize, 7, 511, 512, 513, 1024, 2047, 4096];
        let mut step_idx = 0usize;
        while pos < frames {
            use rand_chacha::rand_core::Rng;
            let len = if step_idx < preset.len() {
                preset[step_idx]
            } else {
                1 + (rng.next_u64() as usize % 997)
            }
            .min(frames - pos);
            step_idx += 1;
            let (sl, sr) = (&mut got_l[pos..pos + len], &mut got_r[pos..pos + len]);
            kernel.render_lane(0, pos as u64, &mut [sl, sr]).unwrap();
            kernel
                .render(0, pos as u64, &mut got_single_l[pos..pos + len])
                .unwrap();
            kernel
                .render(1, pos as u64, &mut got_single_r[pos..pos + len])
                .unwrap();
            pos += len;
        }
        for i in 0..frames {
            assert_eq!(got_l[i].to_bits(), full[0][i].to_bits(), "L lane {i}");
            assert_eq!(got_r[i].to_bits(), full[1][i].to_bits(), "R lane {i}");
            assert_eq!(
                got_single_l[i].to_bits(),
                full[0][i].to_bits(),
                "L single {i}"
            );
            assert_eq!(
                got_single_r[i].to_bits(),
                full[1][i].to_bits(),
                "R single {i}"
            );
        }
    }

    /// クリップ末尾以降から始まる領域は完全に無視され、Reach::SameTime / Identity となって
    /// 出力がビット完全一致する（部分的に末尾をはみ出す領域のみ末尾まで交差して処理する）。
    #[test]
    fn out_of_clip_regions_do_not_erase_tail() {
        // 1) 48 kHz・4,096 フレーム・N=2048・全帯域消去 [4096, 4608), feather=0 -> ビット完全一致
        let input_4k = InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: 4_096,
            seed: 4_096,
        }
        .generate()
        .unwrap();
        let Value::Audio(ref orig_4k) = input_4k else {
            unreachable!();
        };
        let p_at_end = BandEditParams {
            fft_size: 2048,
            regions: vec![BandRegion {
                start_frame: 4_096,
                end_frame: 4_608,
                low_hz: 0.0,
                high_hz: 24_000.0,
                gain_db: -120.0,
                feather_ms: 0.0,
                feather_oct: 0.0,
                channel: BandChannel::All,
            }],
        };
        assert_eq!(
            BandEdit::reach(&p_at_end, &[input_4k.shape()]),
            Reach::SameTime
        );
        assert_eq!(
            BandEdit::audio_reach(&p_at_end, &[input_4k.shape()]),
            Reach::SameTime
        );
        let out_4k = run(&p_at_end, &input_4k);
        for (ch, plane) in out_4k.iter().enumerate() {
            let mut want = vec![0f32; 4_096];
            orig_4k.read(ch, 0, &mut want).unwrap();
            for i in 0..4_096 {
                assert_eq!(
                    plane[i].to_bits(),
                    want[i].to_bits(),
                    "4k ch={ch} frame={i} が変化"
                );
            }
        }

        // 2) 48 kHz・48,000 フレーム・[48100, 48600) -> ビット完全一致
        let input_48k = InputGen::AudioNoise {
            rate: 48_000,
            channels: 1,
            frames: 48_000,
            seed: 48_000,
        }
        .generate()
        .unwrap();
        let Value::Audio(ref orig_48k) = input_48k else {
            unreachable!();
        };
        let p_past_end = BandEditParams {
            fft_size: 2048,
            regions: vec![BandRegion {
                start_frame: 48_100,
                end_frame: 48_600,
                low_hz: 20.0,
                high_hz: 24_000.0,
                gain_db: -120.0,
                feather_ms: 50.0,
                feather_oct: 0.2,
                channel: BandChannel::All,
            }],
        };
        assert_eq!(
            BandEdit::reach(&p_past_end, &[input_48k.shape()]),
            Reach::SameTime
        );
        let out_48k = run(&p_past_end, &input_48k);
        let mut want_48k = vec![0f32; 48_000];
        orig_48k.read(0, 0, &mut want_48k).unwrap();
        for i in 0..48_000 {
            assert_eq!(
                out_48k[0][i].to_bits(),
                want_48k[i].to_bits(),
                "48k frame={i} が変化"
            );
        }

        // 3) 部分重なり [3584, 5000) は [3584, 4096) と交差して末尾まで作用し、先頭は無傷
        let p_partial = BandEditParams {
            fft_size: 2048,
            regions: vec![BandRegion {
                start_frame: 3_584,
                end_frame: 5_000,
                low_hz: 0.0,
                high_hz: 24_000.0,
                gain_db: -120.0,
                feather_ms: 0.0,
                feather_oct: 0.0,
                channel: BandChannel::All,
            }],
        };
        assert!(matches!(
            BandEdit::reach(&p_partial, &[input_4k.shape()]),
            Reach::Window { .. }
        ));
        let out_partial = run(&p_partial, &input_4k);
        let mut want_ch0 = vec![0f32; 4_096];
        orig_4k.read(0, 0, &mut want_ch0).unwrap();
        for i in 0..1_024 {
            assert_eq!(
                out_partial[0][i].to_bits(),
                want_ch0[i].to_bits(),
                "部分重なりの先頭 frame={i} が変化"
            );
        }
        let tail_rms = (out_partial[0][3_800..4_096]
            .iter()
            .map(|&v| f64::from(v) * f64::from(v))
            .sum::<f64>()
            / 296.0)
            .sqrt();
        assert!(
            tail_rms < 0.05,
            "部分重なり末尾が消去されていません: {tail_rms}"
        );
    }

    /// 同一 L=R 信号へ +24 dB All × 3 と +24 dB Mid × 3 を重ねても合成ゲインが
    /// MAX_COMBINED_GAIN (1024.0) の統一上限を超えない。
    #[test]
    fn stereo_ms_combined_gain_respects_unified_ceiling() {
        let rate = 48_000u32;
        let fs = f64::from(rate);
        let frames = 16_384usize;
        let amp = 1.0e-4f64;
        let tone: Vec<f32> = (0..frames)
            .map(|i| (amp * math::sin(2.0 * PI * 1_000.0 * (i as f64) / fs)) as f32)
            .collect();
        let input = make_audio(rate, vec![tone.clone(), tone]);
        let reg = |channel| BandRegion {
            start_frame: 0,
            end_frame: frames as u64,
            low_hz: 200.0,
            high_hz: 4_000.0,
            gain_db: 24.0,
            feather_ms: 0.0,
            feather_oct: 0.1,
            channel,
        };
        let p = BandEditParams {
            fft_size: 2048,
            regions: vec![
                reg(BandChannel::All),
                reg(BandChannel::All),
                reg(BandChannel::All),
                reg(BandChannel::Mid),
                reg(BandChannel::Mid),
                reg(BandChannel::Mid),
            ],
        };
        let out = run(&p, &input);
        let max_out = out
            .iter()
            .flat_map(|ch| ch[4_096..12_288].iter())
            .map(|&v| f64::from(v.abs()))
            .fold(0.0f64, math::max);
        let ratio = max_out / amp;
        assert!(
            ratio <= MAX_COMBINED_GAIN * 1.05,
            "合成ゲイン上限 1024 を超過しました: ratio={ratio}"
        );
        assert!(
            ratio >= MAX_COMBINED_GAIN * 0.90,
            "統一上限近傍まで増幅されていません: ratio={ratio}"
        );
    }

    /// `work_bytes` が合成 `delta` バッファ（`w * n * 8`）とリングキャッシュ管理領域を含む。
    #[test]
    fn work_bytes_accounts_for_delta_and_memo_overhead() {
        let shape = Shape::Audio {
            rate: 48_000,
            channels: 2,
            frames: Dim::Exact(48_000),
        };
        let p_ms = BandEditParams {
            fft_size: 2048,
            regions: vec![BandRegion {
                start_frame: 0,
                end_frame: 10_000,
                low_hz: 200.0,
                high_hz: 2_000.0,
                gain_db: -12.0,
                feather_ms: 10.0,
                feather_oct: 0.15,
                channel: BandChannel::Mid,
            }],
        };
        let work = BandEdit::work_bytes(&p_ms, &[shape], &shape);
        let n = 2048u64;
        let half = n / 2 + 1;
        let w = 2u64;
        let old_per_task_no_delta = render_all_work(&shape).per_task
            + (AUDIO_CHUNK as u64) * 8 * w
            + n * 4
            + n * 8
            + (n / 2) * 16
            + half * 16 * (w * 2)
            + half * 8 * 5;
        assert_eq!(
            work.per_task,
            old_per_task_no_delta + w * n * 8,
            "per_task に delta バッファ w*n*8 が含まれる"
        );
        let old_shared_no_overhead = render_all_work(&shape).shared
            + ((n / 2) * 4 + (n / 4 + half) * 16)
            + n * 8 * 2
            + half * 8
            + 4 * w * n * 8;
        assert!(
            work.shared > old_shared_no_overhead,
            "shared にリングキャッシュ管理領域が含まれる"
        );
    }
}
