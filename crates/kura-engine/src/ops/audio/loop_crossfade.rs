//! `audio.loop_crossfade` v1：シームレスループ用クロスフェード（M34b）。
//!
//! - ループ区間 `[start, end)`（`end` は含まない）の末尾 `[end - fade, end)` に、ループ開始直前の
//!   ドナー区間 `[start - fade, start)` をクロスフェード合成する。
//!   - `intro -> start`（`start - 1 -> start`）の接続は 1 ビットも変えずそのまま保つ。
//!   - `end - 1 -> start` の折り返しは `input[start - 1] -> input[start]` へ滑らかに着地する。
//! - 実効フェード長：`fade = req_fade.min(start).min((end - start) / 2)`。
//!   - `req_fade > 0 && fade < req_fade` のときは警告（`IssueCode::OutOfRange` / `Severity::Warning`）を
//!     `apply` と `audio_kernel` の双方で同じように出す。
//!   - `loop` が `None` または `fade == 0` のときはサンプルを一切変えず（`WithMeta`、
//!     `passthrough() == Some(0)`、`Reach::SameTime`、`Numeric::Exact`、`Work::ZERO`）、負フレーム読み出しを起こさない。
//! - 依存範囲：`fade > 0` のときは有界な `Reach::Segments`（全体恒等セグメント＋ドナーセグメント 1 本）を申告し、
//!   **絶対に `Reach::Global` を返さない**。
//! - メタデータ：`MetaAccess::Write`。`loop` が `Some(r)` のときは `AudioMeta.loop_range = Some(LoopRange { start, end })`
//!   を書き、`None` のときは `AudioMeta.loop_range = None` へ消去する（`audio.set_loop` と同じ意味）。

use std::f64::consts::FRAC_PI_2;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::audio::{AudioKernel, WithMeta, render_all, render_all_work};
use crate::codec::try_vec;
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::mapping::{Seg, SpaceMap, TimeMap};
use crate::math;
use crate::op::{
    Applied, ApplyCx, BindKind, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op,
    OpParams, ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::audio::set_loop::FrameRange;
use crate::ops::util::{audio_of, audio_shape, bad_param};
use crate::render::region::{Area, Reach};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{Audio, AudioMeta, LoopRange, Value};

/// クロスフェード長の下限・上限・既定（ミリ秒）。
pub const MIN_FADE_MS: f64 = 0.0;
pub const MAX_FADE_MS: f64 = 10_000.0;
pub const DEFAULT_FADE_MS: f64 = 50.0;

fn default_fade_ms() -> f64 {
    DEFAULT_FADE_MS
}

/// ループクロスフェードの曲線。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LoopCrossfadeCurve {
    /// 等パワー（`sin(πu/2)` / `cos(πu/2)`）。
    #[default]
    EqualPower,
    /// 直線（`u` / `1 - u`）。
    Linear,
}

/// `audio.loop_crossfade` v1 の引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoopCrossfadeParams {
    #[serde(rename = "loop", default)]
    pub loop_range: Option<FrameRange>,
    #[serde(default = "default_fade_ms")]
    pub fade_ms: f64,
    #[serde(default)]
    pub curve: LoopCrossfadeCurve,
}

impl Default for LoopCrossfadeParams {
    fn default() -> Self {
        Self {
            loop_range: None,
            fade_ms: DEFAULT_FADE_MS,
            curve: LoopCrossfadeCurve::EqualPower,
        }
    }
}

impl OpParams for LoopCrossfadeParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec("loop", ParamKind::FrameRange, Unit::Samples, json!(null))
                    .source()
                    .binds(&[BindKind::Loop, BindKind::Time]),
                spec(
                    "fadeMs",
                    ParamKind::Float {
                        min: MIN_FADE_MS,
                        max: MAX_FADE_MS,
                        step: 1.0,
                    },
                    Unit::Ms,
                    json!(DEFAULT_FADE_MS),
                ),
                spec(
                    "curve",
                    ParamKind::Enum {
                        values: &["equalPower", "linear"],
                    },
                    Unit::None,
                    json!("equalPower"),
                ),
            ],
        }
    }
}

/// シームレスループクロスフェード操作。
pub struct LoopCrossfade;

fn bad_range() -> Issues {
    bad_param("loop", "ループの区間が空か、音声の長さを超えています")
}

fn bad_fade_ms() -> Issues {
    bad_param(
        "fadeMs",
        "クロスフェード長は 0〜10,000 ms の有限の値にしてください",
    )
}

fn fits(r: FrameRange, frames: u64) -> bool {
    r.start < r.end && r.end <= frames
}

fn validate_params(p: &LoopCrossfadeParams) -> Result<(), Issues> {
    if !p.fade_ms.is_finite() || !(MIN_FADE_MS..=MAX_FADE_MS).contains(&p.fade_ms) {
        return Err(bad_fade_ms());
    }
    if let Some(r) = p.loop_range
        && r.start >= r.end
    {
        return Err(bad_range());
    }
    Ok(())
}

/// ミリ秒をサンプル数へ決定的に丸める（四捨五入）。
pub(crate) fn fade_ms_to_frames(fade_ms: f64, rate: u32) -> u64 {
    if !fade_ms.is_finite() || fade_ms <= 0.0 {
        return 0;
    }
    ((fade_ms * f64::from(rate) / 1000.0) + 0.5) as u64
}

/// 要求フェード長と実効フェード長 `(req_fade, effective_fade)`。
fn effective_fade(r: FrameRange, fade_ms: f64, rate: u32) -> (u64, u64) {
    let req = fade_ms_to_frames(fade_ms, rate);
    let eff = req.min(r.start).min((r.end - r.start) / 2);
    (req, eff)
}

/// 非有限サンプル（NaN・±∞）を 0.0 へ無害化する。
#[inline]
fn clean_sample(s: f32) -> f64 {
    if s.is_finite() { f64::from(s) } else { 0.0 }
}

/// ループメタデータと警告の検証・構築（`apply` と `audio_kernel` 共通）。
struct Resolved {
    meta: AudioMeta,
    active: Option<(FrameRange, u64)>,
}

fn resolve(
    p: &LoopCrossfadeParams,
    audio: &Audio,
    cx: &mut ApplyCx<'_>,
) -> Result<Resolved, EngineError> {
    validate_params(p).map_err(EngineError::Invalid)?;
    let frames = audio.frames() as u64;
    let Some(r) = p.loop_range else {
        let mut meta = audio.meta.clone();
        meta.loop_range = None;
        return Ok(Resolved { meta, active: None });
    };
    if !fits(r, frames) {
        return Err(EngineError::Invalid(bad_range()));
    }
    let mut meta = audio.meta.clone();
    meta.loop_range = Some(LoopRange {
        start: r.start,
        end: r.end,
    });
    let (req, eff) = effective_fade(r, p.fade_ms, audio.rate());
    if req > 0 && eff < req {
        let message = if r.start == 0 {
            "ループの開始位置が先頭（0）のため、クロスフェードを行わずループ点のみを設定しました"
                .to_string()
        } else {
            format!(
                "開始位置やループ長が短いため、クロスフェード長を {eff} サンプル（要求 {req} サンプル）に短縮しました"
            )
        };
        cx.warn(Issue::warning(IssueCode::OutOfRange, message).param("fadeMs"));
    }
    let active = (eff > 0).then_some((r, eff));
    Ok(Resolved { meta, active })
}

struct LoopCrossfadeKernel {
    audio: Arc<Audio>,
    meta: AudioMeta,
    loop_start: u64,
    loop_end: u64,
    fade: u64,
    fade_start: u64,
    curve: LoopCrossfadeCurve,
}

impl AudioKernel for LoopCrossfadeKernel {
    fn rate(&self) -> u32 {
        self.audio.rate()
    }

    fn channels(&self) -> usize {
        self.audio.channels()
    }

    fn frames(&self) -> u64 {
        self.audio.frames() as u64
    }

    fn meta(&self) -> Option<AudioMeta> {
        Some(self.meta.clone())
    }

    fn render(&self, ch: usize, start: u64, out: &mut [f32]) -> Result<(), EngineError> {
        self.audio.read(ch, start, out)?;
        let out_end = start.saturating_add(out.len() as u64);
        let ov_lo = start.max(self.fade_start);
        let ov_hi = out_end.min(self.loop_end);
        if ov_lo >= ov_hi {
            return Ok(());
        }
        let count = (ov_hi - ov_lo) as usize;
        let donor_start = self.loop_start - self.fade + (ov_lo - self.fade_start);
        let mut donor = try_vec(count, 0.0f32)?;
        self.audio.read(ch, donor_start, &mut donor)?;
        let fade_f = self.fade as f64;
        for (k, &d) in donor.iter().enumerate() {
            let i = (ov_lo - self.fade_start) + k as u64;
            let u = (i as f64 + 0.5) / fade_f;
            let (w_in, w_out) = match self.curve {
                LoopCrossfadeCurve::EqualPower => {
                    let angle = FRAC_PI_2 * u;
                    (math::sin(angle), math::cos(angle))
                }
                LoopCrossfadeCurve::Linear => (u, 1.0 - u),
            };
            let out_idx = (ov_lo - start) as usize + k;
            let tail = clean_sample(out[out_idx]);
            let donor_s = clean_sample(d);
            let mixed = tail * w_out + donor_s * w_in;
            out[out_idx] = if mixed.is_finite() {
                mixed.clamp(-f64::from(f32::MAX), f64::from(f32::MAX)) as f32
            } else {
                0.0
            };
        }
        Ok(())
    }
}

impl LoopCrossfade {
    fn effective_reach(p: &LoopCrossfadeParams, inputs: &[Shape]) -> Reach {
        if validate_params(p).is_err() {
            return Reach::SameTime;
        }
        let Some(r) = p.loop_range else {
            return Reach::SameTime;
        };
        let Some((rate, _, frames_dim)) = inputs.first().and_then(audio_shape) else {
            return Reach::SameTime;
        };
        let frames = match frames_dim {
            Dim::Exact(n) | Dim::AtMost(n) => n,
        };
        if !fits(r, frames) {
            return Reach::SameTime;
        }
        let (_, fade) = effective_fade(r, p.fade_ms, rate);
        if fade == 0 {
            return Reach::SameTime;
        }
        Reach::Segments(vec![
            Seg {
                src_start: 0,
                src_end: frames,
                dst_start: 0,
            },
            Seg {
                src_start: r.start - fade,
                src_end: r.start,
                dst_start: r.end - fade,
            },
        ])
    }
}

impl Op for LoopCrossfade {
    const ID: &'static str = "audio.loop_crossfade";
    const VERSION: u16 = 1;
    type Params = LoopCrossfadeParams;

    fn signature() -> Signature {
        Signature {
            inputs: &[PortSpec {
                name: "audio",
                accepts: &[ValueKind::Audio],
                optional: false,
            }],
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Write,
        }
    }

    fn numeric_for(p: &LoopCrossfadeParams) -> Numeric {
        match p.loop_range {
            None => Numeric::Exact,
            Some(r) if p.fade_ms == 0.0 || r.start == 0 || r.end.saturating_sub(r.start) < 2 => {
                Numeric::Exact
            }
            _ => Numeric::Float,
        }
    }

    fn infer(
        p: &LoopCrossfadeParams,
        inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        validate_params(p)?;
        let Some((rate, channels, frames)) = audio_shape(&inputs[0]) else {
            return Err(Issues::none());
        };
        let n = match frames {
            Dim::Exact(n) | Dim::AtMost(n) => n,
        };
        let cost = if let Some(r) = p.loop_range {
            if !fits(r, n) {
                return Err(bad_range());
            }
            let (_, fade) = effective_fade(r, p.fade_ms, rate);
            fade.saturating_mul(u64::from(channels)).max(1)
        } else {
            1
        };
        Ok(Inferred {
            shape: inputs[0],
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost,
        })
    }

    fn apply(
        p: &LoopCrossfadeParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let audio = audio_of(inputs[0], Self::ID)?;
        let res = resolve(p, audio, cx)?;
        let Some((r, fade)) = res.active else {
            return Ok(Applied::value(Value::Audio(Arc::new(
                audio.with_meta(res.meta),
            ))));
        };
        let k = LoopCrossfadeKernel {
            audio: audio.clone(),
            meta: res.meta.clone(),
            loop_start: r.start,
            loop_end: r.end,
            fade,
            fade_start: r.end - fade,
            curve: p.curve,
        };
        Ok(Applied::value(render_all(&k, res.meta, cx.mon)?))
    }

    fn work_bytes(p: &LoopCrossfadeParams, _inputs: &[Shape], out: &Shape) -> Work {
        let Some(r) = p.loop_range else {
            return Work::ZERO;
        };
        let Some((rate, _, frames_dim)) = audio_shape(out) else {
            return Work::ZERO;
        };
        let frames = match frames_dim {
            Dim::Exact(n) | Dim::AtMost(n) => n,
        };
        if !fits(r, frames) || effective_fade(r, p.fade_ms, rate).1 == 0 {
            Work::ZERO
        } else {
            render_all_work(out)
        }
    }

    fn audio_kernel(
        p: &LoopCrossfadeParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Box<dyn AudioKernel>, EngineError>> {
        let mut run = || -> Result<Box<dyn AudioKernel>, EngineError> {
            let audio = audio_of(inputs[0], Self::ID)?;
            let res = resolve(p, audio, cx)?;
            if let Some((r, fade)) = res.active {
                Ok(Box::new(LoopCrossfadeKernel {
                    audio: audio.clone(),
                    meta: res.meta,
                    loop_start: r.start,
                    loop_end: r.end,
                    fade,
                    fade_start: r.end - fade,
                    curve: p.curve,
                }))
            } else {
                Ok(Box::new(WithMeta {
                    meta: res.meta,
                    audio: audio.clone(),
                }))
            }
        };
        Some(run())
    }

    fn reach(p: &LoopCrossfadeParams, inputs: &[Shape]) -> Reach {
        Self::effective_reach(p, inputs)
    }

    fn audio_reach(p: &LoopCrossfadeParams, inputs: &[Shape]) -> Reach {
        Self::effective_reach(p, inputs)
    }

    fn param_change(
        old: &LoopCrossfadeParams,
        new: &LoopCrossfadeParams,
        inputs: &[Shape],
    ) -> Area {
        let Some((rate, _, frames_dim)) = inputs.first().and_then(audio_shape) else {
            return Area::All;
        };
        let Some(frames) = frames_dim.exact() else {
            return Area::All;
        };
        if old == new {
            return Area::Empty;
        }
        let span_of = |p: &LoopCrossfadeParams| -> Area {
            let Some(r) = p.loop_range.filter(|r| fits(*r, frames)) else {
                return Area::Empty;
            };
            let (_, fade) = effective_fade(r, p.fade_ms, rate);
            if fade == 0 {
                Area::Empty
            } else {
                Area::span(r.end - fade, r.end)
            }
        };
        span_of(old).union(&span_of(new))
    }

    fn effect(p: &LoopCrossfadeParams, inputs: &[Shape]) -> Area {
        let Some((rate, _, frames_dim)) = inputs.first().and_then(audio_shape) else {
            return Area::All;
        };
        let Some(frames) = frames_dim.exact() else {
            return Area::All;
        };
        let Some(r) = p.loop_range.filter(|r| fits(*r, frames)) else {
            return Area::Empty;
        };
        let (_, fade) = effective_fade(r, p.fade_ms, rate);
        if fade == 0 {
            Area::Empty
        } else {
            Area::span(r.end - fade, r.end)
        }
    }

    fn audio_length_change(
        old: &LoopCrossfadeParams,
        new: &LoopCrossfadeParams,
        old_in: &[Shape],
        new_in: &[Shape],
    ) -> Option<Area> {
        let old_shape = old_in.first().and_then(audio_shape)?;
        let new_shape = new_in.first().and_then(audio_shape)?;
        let (old_rate, _, old_dim) = old_shape;
        let (new_rate, _, new_dim) = new_shape;
        let old_n = old_dim.exact()?;
        let new_n = new_dim.exact()?;
        let span = |p: &LoopCrossfadeParams, rate: u32, n: u64| -> Area {
            let Some(r) = p.loop_range.filter(|r| fits(*r, n)) else {
                return Area::Empty;
            };
            let (_, fade) = effective_fade(r, p.fade_ms, rate);
            if fade == 0 {
                Area::Empty
            } else {
                Area::span(r.end - fade, r.end)
            }
        };
        Some(span(old, old_rate, old_n).union(&span(new, new_rate, new_n)))
    }

    fn examples() -> Vec<Example<LoopCrossfadeParams>> {
        let noise = |rate, channels, frames, seed| InputGen::AudioNoise {
            rate,
            channels,
            frames,
            seed,
        };
        vec![
            Example {
                name: "equal-power",
                params: LoopCrossfadeParams {
                    loop_range: Some(FrameRange {
                        start: 4_000,
                        end: 14_000,
                    }),
                    fade_ms: 50.0,
                    curve: LoopCrossfadeCurve::EqualPower,
                },
                inputs: vec![noise(48_000, 2, 16_000, 342)],
            },
            Example {
                name: "linear",
                params: LoopCrossfadeParams {
                    loop_range: Some(FrameRange {
                        start: 2_000,
                        end: 12_000,
                    }),
                    fade_ms: 25.0,
                    curve: LoopCrossfadeCurve::Linear,
                },
                inputs: vec![noise(44_100, 2, 16_000, 343)],
            },
            Example {
                name: "clamped-short-intro",
                params: LoopCrossfadeParams {
                    loop_range: Some(FrameRange {
                        start: 200,
                        end: 4_000,
                    }),
                    fade_ms: 50.0,
                    curve: LoopCrossfadeCurve::EqualPower,
                },
                inputs: vec![noise(48_000, 1, 5_000, 344)],
            },
            Example {
                name: "zero-fade-meta-only",
                params: LoopCrossfadeParams {
                    loop_range: Some(FrameRange {
                        start: 1_000,
                        end: 4_000,
                    }),
                    fade_ms: 0.0,
                    curve: LoopCrossfadeCurve::EqualPower,
                },
                inputs: vec![noise(48_000, 2, 5_000, 345)],
            },
            Example {
                name: "crosses-audio-chunks",
                params: LoopCrossfadeParams {
                    loop_range: Some(FrameRange {
                        start: 60_000,
                        end: 130_000,
                    }),
                    fade_ms: 500.0,
                    curve: LoopCrossfadeCurve::EqualPower,
                },
                inputs: vec![noise(8_000, 2, 131_109, 346)],
            },
            Example {
                name: "clear-loop",
                params: LoopCrossfadeParams {
                    loop_range: None,
                    fade_ms: 50.0,
                    curve: LoopCrossfadeCurve::EqualPower,
                },
                inputs: vec![InputGen::Sine {
                    rate: 22_050,
                    channels: 2,
                    frames: 8_000,
                    freq: 220,
                    loop_range: Some(LoopRange { start: 10, end: 20 }),
                }],
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::CodecSet;
    use crate::monitor::NoMonitor;
    use crate::test_helpers::render_value;
    use std::f64::consts::PI;

    fn sine_audio(rate: u32, channels: u16, frames: u64, freq: f64, phase: f64) -> Value {
        let planes: Vec<Vec<f32>> = (0..channels)
            .map(|ch| {
                let ch_phase = phase + f64::from(ch) * 0.3;
                (0..frames)
                    .map(|i| {
                        (0.6 * math::sin(2.0 * PI * freq * (i as f64) / f64::from(rate) + ch_phase))
                            as f32
                    })
                    .collect()
            })
            .collect();
        Value::Audio(Arc::new(
            Audio::new(
                rate,
                planes.into_iter().map(Arc::new).collect(),
                AudioMeta::default(),
            )
            .unwrap(),
        ))
    }

    #[test]
    fn both_sided_continuity_on_sine_and_harmonics() {
        let rate = 48_000u32;
        let frames = 48_000u64;
        // 非整数周期になるよう任意位置を選び、素の接続では大きな段差がある状態にする
        let start = 12_000u64;
        let end = 36_055u64;
        let mut planes = vec![vec![0f32; frames as usize]; 2];
        for (ch, plane) in planes.iter_mut().enumerate() {
            for (i, sample) in plane.iter_mut().enumerate() {
                let t = i as f64 / f64::from(rate);
                let s = 0.4 * math::sin(2.0 * PI * 220.0 * t + ch as f64 * 0.25)
                    + 0.2 * math::sin(2.0 * PI * 440.0 * t + 0.7)
                    + 0.1 * math::sin(2.0 * PI * 660.0 * t - 0.4);
                *sample = s as f32;
            }
        }
        let input = Value::Audio(Arc::new(
            Audio::new(
                rate,
                planes.iter().cloned().map(Arc::new).collect(),
                AudioMeta::default(),
            )
            .unwrap(),
        ));
        let raw_wrap_jump = (planes[0][(end - 1) as usize] - planes[0][start as usize]).abs();
        assert!(
            raw_wrap_jump > 0.05,
            "raw jump should be large: {raw_wrap_jump}"
        );

        for curve in ["equalPower", "linear"] {
            let out = render_value(
                LoopCrossfade::ID,
                1,
                json!({
                    "loop": { "start": start, "end": end },
                    "fadeMs": 50.0,
                    "curve": curve,
                }),
                input.clone(),
            )
            .unwrap();
            let Value::Audio(a) = out else { panic!() };
            let out_planes = a.to_planes().unwrap();
            assert_eq!(a.frames() as u64, frames);
            assert_eq!(a.meta.loop_range, Some(LoopRange { start, end }));

            let fade = fade_ms_to_frames(50.0, rate);
            for ch in 0..2 {
                // intro -> start 接続およびクロスフェード外の全サンプルがビット完全一致
                for i in 0..(end - fade) as usize {
                    assert_eq!(
                        out_planes[ch][i].to_bits(),
                        planes[ch][i].to_bits(),
                        "{curve} ch {ch} i {i}"
                    );
                }
                for i in end as usize..frames as usize {
                    assert_eq!(
                        out_planes[ch][i].to_bits(),
                        planes[ch][i].to_bits(),
                        "{curve} ch {ch} i {i}"
                    );
                }
                // intro -> start と end - 1 -> start の両側がクリックなし
                let intro_jump =
                    (out_planes[ch][(start - 1) as usize] - out_planes[ch][start as usize]).abs();
                let wrap_jump =
                    (out_planes[ch][(end - 1) as usize] - out_planes[ch][start as usize]).abs();
                assert!(
                    intro_jump < 0.06,
                    "{curve} ch {ch} intro jump: {intro_jump}"
                );
                assert!(wrap_jump < 0.06, "{curve} ch {ch} wrap jump: {wrap_jump}");
                assert!(
                    wrap_jump < raw_wrap_jump * 0.5,
                    "{curve} ch {ch} wrap {wrap_jump} vs raw {raw_wrap_jump}"
                );
            }
        }
    }

    #[test]
    fn linear_preserves_phase_aligned_sine_and_equal_power_preserves_rms() {
        let rate = 48_000u32;
        let frames = 24_000u64;
        // 100 Hz は 480 サンプル周期。start=4800, end=19200 は完全同相（14400 = 30 周期）
        let sine = sine_audio(rate, 1, frames, 100.0, 0.2);
        let lin = render_value(
            LoopCrossfade::ID,
            1,
            json!({
                "loop": { "start": 4_800, "end": 19_200 },
                "fadeMs": 40.0,
                "curve": "linear",
            }),
            sine.clone(),
        )
        .unwrap();
        let (Value::Audio(src_a), Value::Audio(lin_a)) = (&sine, &lin) else {
            panic!()
        };
        let sp = src_a.to_planes().unwrap();
        let lp = lin_a.to_planes().unwrap();
        let max_err = sp[0]
            .iter()
            .zip(lp[0].iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, |acc, v| if v > acc { v } else { acc });
        assert!(max_err < 1e-6, "linear phase-aligned max_err={max_err}");

        // 無相関な前後信号で EqualPower が RMS を保存すること
        let mut l = vec![0f32; frames as usize];
        let mut rng = crate::determinism::rng(999);
        use rand_chacha::rand_core::Rng;
        for s in &mut l {
            *s = (f64::from(rng.next_u32()) / f64::from(u32::MAX) * 2.0 - 1.0) as f32 * 0.5;
        }
        let noise = Value::Audio(Arc::new(
            Audio::new(rate, vec![Arc::new(l.clone())], AudioMeta::default()).unwrap(),
        ));
        let start = 8_000u64;
        let end = 20_000u64;
        let fade_ms = 100.0;
        let fade = fade_ms_to_frames(fade_ms, rate);
        let ep = render_value(
            LoopCrossfade::ID,
            1,
            json!({
                "loop": { "start": start, "end": end },
                "fadeMs": fade_ms,
                "curve": "equalPower",
            }),
            noise,
        )
        .unwrap();
        let Value::Audio(ep_a) = ep else { panic!() };
        let ep_p = ep_a.to_planes().unwrap();
        let rms = |xs: &[f32]| -> f64 {
            let sum: f64 = xs.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
            (sum / xs.len() as f64).sqrt()
        };
        let tail_rms = rms(&l[(end - fade) as usize..end as usize]);
        let donor_rms = rms(&l[(start - fade) as usize..start as usize]);
        let expected_rms = 0.5 * (tail_rms + donor_rms);
        let actual_rms = rms(&ep_p[0][(end - fade) as usize..end as usize]);
        assert!(
            (actual_rms - expected_rms).abs() < 0.03,
            "equalPower rms={actual_rms} expected={expected_rms}"
        );
    }

    #[test]
    fn short_intro_zero_start_and_warning_match_kernel() {
        let engine = crate::render::Engine::new().unwrap();
        let op = engine
            .registry()
            .all()
            .into_iter()
            .find(|o| o.id() == LoopCrossfade::ID && o.version() == 1)
            .unwrap();
        let limits = crate::limits::Limits::default();
        let input = sine_audio(48_000, 2, 10_000, 440.0, 0.0);

        // start == 0: fade == 0, warning emitted, samples untouched, meta written
        for (start, end, fade_ms, want_warn) in [
            (0u64, 8_000u64, 50.0, true),
            (100u64, 8_000u64, 50.0, true),
            (4_000u64, 4_200u64, 50.0, true),
            (4_000u64, 9_000u64, 0.0, false),
        ] {
            let p = op
                .parse(&json!({
                    "loop": { "start": start, "end": end },
                    "fadeMs": fade_ms,
                    "curve": "equalPower",
                }))
                .unwrap();
            let mut apply_cx = ApplyCx::new(&NoMonitor, &limits, 0, crate::doc::RULES);
            let applied = op.apply(p.as_ref(), &[&input], &mut apply_cx).unwrap();
            let mut kern_cx = ApplyCx::new(&NoMonitor, &limits, 0, crate::doc::RULES);
            let kernel = op
                .audio_kernel(p.as_ref(), &[&input], &mut kern_cx)
                .unwrap()
                .unwrap();
            assert_eq!(
                apply_cx.warnings, kern_cx.warnings,
                "({start}, {end}, {fade_ms})"
            );
            assert_eq!(!apply_cx.warnings.is_empty(), want_warn);
            let Value::Audio(a) = applied.value else {
                panic!()
            };
            assert_eq!(a.meta.loop_range, Some(LoopRange { start, end }));
            assert_eq!(kernel.meta(), Some(a.meta.clone()));
            if start == 0 || fade_ms == 0.0 {
                let Value::Audio(src) = &input else { panic!() };
                assert_eq!(a.to_planes().unwrap(), src.to_planes().unwrap());
                assert_eq!(kernel.passthrough(), Some(0));
            }
        }
    }

    #[test]
    fn random_chunk_splits_are_bit_exact() {
        let input = sine_audio(48_000, 2, 20_000, 330.0, 0.1);
        let engine = crate::render::Engine::new().unwrap();
        let op = engine
            .registry()
            .all()
            .into_iter()
            .find(|o| o.id() == LoopCrossfade::ID && o.version() == 1)
            .unwrap();
        let limits = crate::limits::Limits::default();
        let p = op
            .parse(&json!({
                "loop": { "start": 5_000, "end": 18_000 },
                "fadeMs": 75.0,
                "curve": "equalPower",
            }))
            .unwrap();
        let mut cx = ApplyCx::new(&NoMonitor, &limits, 0, crate::doc::RULES);
        let kernel = op
            .audio_kernel(p.as_ref(), &[&input], &mut cx)
            .unwrap()
            .unwrap();
        let mut want = vec![vec![0f32; 20_000]; 2];
        for (ch, row) in want.iter_mut().enumerate() {
            kernel.render(ch, 0, row).unwrap();
        }
        let mut rng = crate::determinism::rng(0x34B1_0001);
        use rand_chacha::rand_core::Rng;
        for (ch, exp_row) in want.iter().enumerate() {
            let mut pos = 0u64;
            while pos < 20_000 {
                let len = (1 + (rng.next_u64() % 1_024)).min(20_000 - pos);
                let mut got = vec![0f32; len as usize];
                kernel.render(ch, pos, &mut got).unwrap();
                let exp = &exp_row[pos as usize..(pos + len) as usize];
                assert!(
                    got.iter().zip(exp).all(|(a, b)| a.to_bits() == b.to_bits()),
                    "ch {ch} pos {pos} len {len}"
                );
                pos += len;
            }
        }
    }

    #[test]
    fn loop_metadata_round_trips_wav_ogg_and_flac() {
        let input = sine_audio(44_100, 2, 16_000, 440.0, 0.0);
        let range = LoopRange {
            start: 4_000,
            end: 14_000,
        };
        let out = render_value(
            LoopCrossfade::ID,
            1,
            json!({
                "loop": { "start": range.start, "end": range.end },
                "fadeMs": 50.0,
                "curve": "equalPower",
            }),
            input,
        )
        .unwrap();
        let codecs = CodecSet::pinned();
        for (fmt, opts) in [
            ("wav", json!({ "bits": 16 })),
            ("ogg", json!({ "quality": 5 })),
            ("flac", json!({ "bits": 16 })),
        ] {
            let (bytes, _) = codecs.encode_bytes(&out, fmt, &opts, &NoMonitor).unwrap();
            let (decoded, _) = codecs
                .decode(
                    &mut std::io::Cursor::new(&bytes),
                    fmt,
                    &crate::doc::DecodeOptions::default(),
                    &limits(),
                    &NoMonitor,
                )
                .unwrap();
            let Value::Audio(a) = decoded else {
                panic!("{fmt}: not audio")
            };
            assert_eq!(a.meta.loop_range, Some(range), "{fmt}");
        }
    }

    #[test]
    fn rejects_invalid_params_and_never_uses_global_reach() {
        let input = sine_audio(48_000, 2, 8_000, 440.0, 0.0);
        for bad in [
            json!({ "loop": { "start": 5, "end": 5 }, "fadeMs": 50.0 }),
            json!({ "loop": { "start": 6, "end": 5 }, "fadeMs": 50.0 }),
            json!({ "loop": { "start": 0, "end": 8_001 }, "fadeMs": 50.0 }),
            json!({ "loop": { "start": 100, "end": 5_000 }, "fadeMs": -1.0 }),
            json!({ "loop": { "start": 100, "end": 5_000 }, "fadeMs": 10_001.0 }),
            json!({ "loop": { "start": 100, "end": 5_000 }, "fadeMs": 50.0, "extra": 1 }),
        ] {
            assert!(
                render_value(LoopCrossfade::ID, 1, bad.clone(), input.clone()).is_err(),
                "{bad}"
            );
        }
        let reach = LoopCrossfade::audio_reach(
            &LoopCrossfadeParams {
                loop_range: Some(FrameRange {
                    start: 1_000,
                    end: 6_000,
                }),
                fade_ms: 50.0,
                curve: LoopCrossfadeCurve::EqualPower,
            },
            &[input.shape()],
        );
        assert_ne!(reach, Reach::Global);
        assert!(matches!(reach, Reach::Segments(segs) if segs.len() == 2));
    }

    #[test]
    fn non_finite_inputs_are_sanitized() {
        let mut l = vec![0.25f32; 4_000];
        l[1_990] = f32::NAN;
        l[3_990] = f32::INFINITY;
        let input = Value::Audio(Arc::new(
            Audio::new(48_000, vec![Arc::new(l)], AudioMeta::default()).unwrap(),
        ));
        let out = render_value(
            LoopCrossfade::ID,
            1,
            json!({
                "loop": { "start": 2_000, "end": 4_000 },
                "fadeMs": 20.0,
                "curve": "equalPower",
            }),
            input,
        )
        .unwrap();
        let Value::Audio(a) = out else { panic!() };
        let p = a.to_planes().unwrap();
        for &s in &p[0][3_040..4_000] {
            assert!(s.is_finite(), "crossfade output must be finite: {s}");
        }
    }

    fn limits() -> crate::limits::Limits {
        crate::limits::Limits::default()
    }

    #[test]
    fn mid_file_crossfade_stream_estimate_accounts_for_donor_span() {
        use crate::doc::{Graph, InputId, OutputId};
        use crate::render::estimate::{EstimateSpec, Source};
        let engine = crate::render::Engine::new().unwrap();
        let rate = 48_000u32;
        let frames = 60 * 60 * u64::from(rate);
        let shape = Shape::Audio {
            rate,
            channels: 2,
            frames: Dim::Exact(frames),
        };
        let make_est = |fade_ms: f64| {
            let mut g = Graph::new_single();
            g.push_linear("audio.gain", 1, json!({ "db": -1.0 }), 1)
                .unwrap();
            g.push_linear(
                LoopCrossfade::ID,
                1,
                json!({
                    "loop": { "start": 5 * 60 * u64::from(rate), "end": 30 * 60 * u64::from(rate) },
                    "fadeMs": fade_ms,
                    "curve": "equalPower",
                }),
                2,
            )
            .unwrap();
            let plan = engine
                .compile(&g, &std::collections::BTreeMap::from([(InputId(0), shape)]))
                .unwrap();
            let spec = EstimateSpec::new(3)
                .stream(OutputId(0))
                .input(InputId(0), Source::Lazy { resident: 64 << 20 });
            engine.estimate(&plan, &spec, None).unwrap().peak
        };
        let zero_fade_peak = make_est(0.0);
        let large_fade_peak = make_est(10_000.0);
        assert!(
            large_fade_peak > zero_fade_peak,
            "10s mid-file crossfade estimate ({large_fade_peak}) must exceed 0ms ({zero_fade_peak})"
        );
    }

    #[test]
    fn clear_loop_clears_upstream_set_loop_and_embedded_meta() {
        let engine = crate::render::Engine::new().unwrap();
        let op = engine
            .registry()
            .all()
            .into_iter()
            .find(|o| o.id() == LoopCrossfade::ID && o.version() == 1)
            .unwrap();
        let embedded = AudioMeta {
            loop_range: Some(LoopRange {
                start: 1_000,
                end: 4_000,
            }),
            ..AudioMeta::default()
        };
        let input = Value::Audio(Arc::new(
            Audio::new(48_000, vec![Arc::new(vec![0.25f32; 8_000])], embedded).unwrap(),
        ));
        let p = op
            .parse(&json!({ "loop": null, "fadeMs": 50.0, "curve": "equalPower" }))
            .unwrap();
        let lim = limits();
        let mut apply_cx = ApplyCx::new(&NoMonitor, &lim, 0, crate::doc::RULES);
        let applied = op.apply(p.as_ref(), &[&input], &mut apply_cx).unwrap();
        let Value::Audio(a) = applied.value else {
            panic!()
        };
        assert_eq!(a.meta.loop_range, None);

        let mut kern_cx = ApplyCx::new(&NoMonitor, &lim, 0, crate::doc::RULES);
        let kernel = op
            .audio_kernel(p.as_ref(), &[&input], &mut kern_cx)
            .unwrap()
            .unwrap();
        assert_eq!(kernel.passthrough(), Some(0));
        assert_eq!(kernel.meta().and_then(|m| m.loop_range), None);

        // audio.set_loop -> audio.loop_crossfade { loop: null }
        let plain = sine_audio(48_000, 1, 8_000, 440.0, 0.0);
        let mut g = crate::doc::Graph::new_single();
        g.push_linear(
            "audio.set_loop",
            1,
            json!({ "loop": { "start": 500, "end": 5_000 } }),
            1,
        )
        .unwrap();
        g.push_linear(
            LoopCrossfade::ID,
            1,
            json!({ "loop": null, "fadeMs": 50.0, "curve": "equalPower" }),
            2,
        )
        .unwrap();
        let plan = engine
            .compile(
                &g,
                &std::collections::BTreeMap::from([(crate::doc::InputId(0), plain.shape())]),
            )
            .unwrap();
        let rendered = engine
            .render(
                &plan,
                &std::collections::BTreeMap::from([(
                    crate::doc::InputId(0),
                    crate::render::InputValue {
                        value: plain,
                        source: crate::digest::Digest([0; 32]),
                    },
                )]),
                &NoMonitor,
            )
            .unwrap();
        let Value::Audio(out_a) = &rendered.outputs[0].value else {
            panic!()
        };
        assert_eq!(out_a.meta.loop_range, None);
    }

    #[test]
    fn equal_power_f32_max_clamps_without_infinity() {
        let input = Value::Audio(Arc::new(
            Audio::new(
                1_000,
                vec![Arc::new(vec![f32::MAX; 10])],
                AudioMeta::default(),
            )
            .unwrap(),
        ));
        let out = render_value(
            LoopCrossfade::ID,
            1,
            json!({
                "loop": { "start": 2, "end": 8 },
                "fadeMs": 1.0,
                "curve": "equalPower",
            }),
            input,
        )
        .unwrap();
        let Value::Audio(a) = out else { panic!() };
        let planes = a.to_planes().unwrap();
        assert!(planes[0][7].is_finite(), "got {}", planes[0][7]);
        assert_eq!(planes[0][7], f32::MAX);
    }

    #[test]
    fn numeric_for_and_work_bytes_are_exact_when_fade_is_zero() {
        let shape = Shape::Audio {
            rate: 48_000,
            channels: 2,
            frames: Dim::Exact(10_000),
        };
        let cases = [
            LoopCrossfadeParams {
                loop_range: None,
                fade_ms: 50.0,
                curve: LoopCrossfadeCurve::EqualPower,
            },
            LoopCrossfadeParams {
                loop_range: Some(FrameRange {
                    start: 1_000,
                    end: 5_000,
                }),
                fade_ms: 0.0,
                curve: LoopCrossfadeCurve::EqualPower,
            },
            LoopCrossfadeParams {
                loop_range: Some(FrameRange {
                    start: 0,
                    end: 5_000,
                }),
                fade_ms: 50.0,
                curve: LoopCrossfadeCurve::EqualPower,
            },
            LoopCrossfadeParams {
                loop_range: Some(FrameRange {
                    start: 100,
                    end: 101,
                }),
                fade_ms: 50.0,
                curve: LoopCrossfadeCurve::EqualPower,
            },
        ];
        for p in &cases {
            assert_eq!(LoopCrossfade::numeric_for(p), Numeric::Exact, "{p:?}");
            assert_eq!(
                LoopCrossfade::work_bytes(p, &[shape], &shape),
                Work::ZERO,
                "{p:?}"
            );
            assert_eq!(LoopCrossfade::reach(p, &[shape]), Reach::SameTime, "{p:?}");
        }
        let active = LoopCrossfadeParams {
            loop_range: Some(FrameRange {
                start: 1_000,
                end: 5_000,
            }),
            fade_ms: 50.0,
            curve: LoopCrossfadeCurve::EqualPower,
        };
        assert_eq!(LoopCrossfade::numeric_for(&active), Numeric::Float);
        assert_ne!(
            LoopCrossfade::work_bytes(&active, &[shape], &shape),
            Work::ZERO
        );

        // 1 フレームのループも apply / audio_kernel 双方でサンプル不変・メタデータ更新
        let input = sine_audio(48_000, 1, 1_000, 440.0, 0.0);
        let out = render_value(
            LoopCrossfade::ID,
            1,
            json!({ "loop": { "start": 100, "end": 101 }, "fadeMs": 50.0 }),
            input.clone(),
        )
        .unwrap();
        let (Value::Audio(src), Value::Audio(dst)) = (&input, &out) else {
            panic!()
        };
        assert_eq!(
            dst.meta.loop_range,
            Some(LoopRange {
                start: 100,
                end: 101
            })
        );
        assert_eq!(dst.to_planes().unwrap(), src.to_planes().unwrap());
    }
}
