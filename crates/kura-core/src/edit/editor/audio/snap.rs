//! ゼロ交差への吸着（M13 段 4。`edit_snap`）。
//!
//! - 読む区間は `[f − r − 1, f + r + 1) ∩ [0, n)`（r は [`SNAP_MAX_RADIUS`] で切る）。公開した今の表示の値が覆っていれば
//!   そこから読み、覆っていなければ錠の中で区間だけを描いて読む（`render_area`）。
//! - `Latest` の世代を払い出さない（スポイトと同じ。描いている途中の表示を止めない）。止まるのは閉じたときだけ。
//! - ゼロ交差（[`nearest_zero_crossing`]）：チャンネルの和 m について、g は「m[g] == 0、または m[g−1] と m[g] の符号が違う」
//!   位置で、|g − f| ≤ r のもの（読む区間の左端 f − r − 1 は前の標本との比べのためだけに読む）。|g − f| が最も小さいもの
//!   （同じなら小さい g）。なければ `found: false` で f を返す。

use kura_engine::Shape;
use kura_engine::budget::Class;
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::NodeCache;
use kura_engine::render::estimate::{CacheProbe, EstimateSpec, Source};
use kura_engine::render::region::{Area, PartialValue};

use super::super::{EditorEnv, EditorError, ProblemCode, editor_of, settle};

/// ゼロ交差を探す半径の上限（フレーム）。
pub const SNAP_MAX_RADIUS: u32 = 4_096;

/// スマート・ループ点探索の半径上限（フレーム。48 kHz で 0.5 秒）。
pub const LOOP_SNAP_MAX_RADIUS: u64 = 24_000;

/// 探索候補数の上限（ゼロ交差優先・不足時は均等補完）。
const LOOP_CANDIDATE_CAP: usize = 64;
const LOOP_MIN_ZERO_CROSSINGS: usize = 8;
const LOOP_FALLBACK_CANDIDATES: usize = 32;
const LOOP_CORR_MAX_WIN: u64 = 2_048;
const LOOP_CORR_MIN_WIN: u64 = 64;

/// 吸着の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapped {
    /// 寄せた位置（見つからなければ頼んだ位置）。
    pub frame: u64,
    pub found: bool,
}

/// スマート・ループ点探索の結果（M34b）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FoundLoopPoints {
    pub start: u64,
    pub end: u64,
    /// 正規化相互相関スコア（`[-1.0, 1.0]`。無音・計算不可時は `0.0`）。
    pub correlation: f64,
    /// 計算に使った確定済み文書リビジョン。
    pub head_rev: u64,
}

/// `planes`（フレーム `offset` から。チャンネルの順・同じ長さ）の中で、`f` に最も近い半径 `radius` 以内のゼロ交差
/// （モジュールの説明）。
pub fn nearest_zero_crossing(planes: &[&[f32]], offset: u64, f: u64, radius: u64) -> Option<u64> {
    let n = planes.first().map_or(0, |p| p.len());
    let mix = |i: usize| -> f32 { planes.iter().map(|p| p[i]).sum() };
    let mut best: Option<u64> = None;
    let mut prev: Option<f32> = None;
    for i in 0..n {
        let m = mix(i);
        let g = offset + i as u64;
        let crossing =
            m == 0.0 || prev.is_some_and(|p| (p < 0.0 && m > 0.0) || (p > 0.0 && m < 0.0));
        if crossing && g.abs_diff(f) <= radius && best.is_none_or(|b| g.abs_diff(f) < b.abs_diff(f))
        {
            best = Some(g);
        }
        prev = Some(m);
    }
    best
}

/// 区間の全チャンネルを読む。
fn read(
    value: &PartialValue,
    channels: usize,
    a: u64,
    b: u64,
) -> Result<Vec<Vec<f32>>, EditorError> {
    (0..channels)
        .map(|ch| {
            let mut v = vec![0f32; (b - a) as usize];
            value
                .audio_read(ch, a, &mut v)
                .map(|()| v)
                .map_err(|e| EditorError::from_engine("標本を読めません", e))
        })
        .collect()
}

/// 今の rev の出力で、`frame` に最も近いゼロ交差（半径 `radius`）。
pub fn snap(
    env: &EditorEnv<'_>,
    session: &str,
    frame: u64,
    radius: u32,
) -> Result<Snapped, EditorError> {
    let editor = editor_of(env, session)?;
    let mut guard = editor.lock_state();
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    if st.plan_rev != st.session.rev() {
        return Err(EditorError::Invalid {
            message: "今の文書の計画を作れません".into(),
            issues: Vec::new(),
        });
    }
    // 流し解きの間（握る計画で描いた表示を出している間。M17 段 3）は、表示の rev とその計画で読む（今の計画で描くと錠の中で
    // 入力の全体を流し直す）
    let (plan, rev) = match st
        .audio
        .as_ref()
        .filter(|a| a.stale)
        .and_then(|a| a.held.as_ref())
    {
        Some(h) => (h.plan.clone(), h.rev),
        None => (st.plan.clone(), st.session.rev().0),
    };
    let Some(Shape::Audio {
        channels, frames, ..
    }) = plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
    else {
        return Err(EditorError::Invalid {
            message: "音声ではありません".into(),
            issues: Vec::new(),
        });
    };
    let n = frames.max();
    let r = u64::from(radius.min(SNAP_MAX_RADIUS));
    let f = frame.min(n);
    let (a, b) = (f.saturating_sub(r + 1), f.saturating_add(r + 1).min(n));
    if a >= b {
        return Ok(Snapped {
            frame: f,
            found: false,
        });
    }
    let channels = usize::from(channels);
    let span = Area::span(a, b);
    let planes = match editor.published_audio_covering(rev, &span) {
        Some((value, _)) => read(&value, channels, a, b)?,
        None => {
            let spec = EstimateSpec::new(0)
                .all_inputs(&plan, Source::Held)
                .area(st.output, span.clone());
            if let Err(e) = editor.runtime.admit_preview(
                &plan,
                spec.clone(),
                &st.inputs,
                &mut st.cache,
                &mut st.lease,
            ) {
                let problem = editor.admit_problem(&plan, spec, st, e);
                settle(st);
                return Err(match problem.code {
                    ProblemCode::TooLarge => EditorError::TooLarge(problem.message),
                    _ => EditorError::Busy(problem.message),
                });
            }
            let req = AreaRequest {
                output: st.output,
                area: span,
            };
            let (inputs, cache, mon) = (&st.inputs, &mut st.cache, editor.cancel.as_ref());
            let r = editor
                .runtime
                .preview(|e| e.render_area(&plan, inputs, cache, &req, None, mon));
            settle(st);
            let drawn = r.map_err(|e| EditorError::from_engine("区間を描けません", e))?;
            read(&drawn.value, channels, a, b)?
        }
    };
    let views: Vec<&[f32]> = planes.iter().map(Vec::as_slice).collect();
    Ok(match nearest_zero_crossing(&views, a, f, r) {
        Some(g) => Snapped {
            frame: g,
            found: true,
        },
        None => Snapped {
            frame: f,
            found: false,
        },
    })
}

/// チャンネル配列を非有限無害化済みモノラル平均（`f64`）へ変換する。
fn mix_mono(planes: &[Vec<f32>]) -> Vec<f64> {
    let ch = planes.len();
    let n = planes.first().map_or(0, Vec::len);
    if ch == 0 || n == 0 {
        return Vec::new();
    }
    let inv = 1.0 / (ch as f64);
    (0..n)
        .map(|i| {
            let mut sum = 0.0;
            for p in planes {
                let s = p[i];
                if s.is_finite() {
                    sum += f64::from(s);
                }
            }
            sum * inv
        })
        .collect()
}

/// 候補位置と傾き符号（`+1` 立ち上がり、`-1` 立ち下がり、`0` その他）を集める。
fn collect_candidates(
    mono: &[f64],
    offset: u64,
    target: u64,
    min_pos: u64,
    max_pos: u64,
    radius: u64,
) -> Vec<(u64, i8)> {
    let lo = target.saturating_sub(radius).max(min_pos);
    let hi = target.saturating_add(radius).min(max_pos);
    if lo > hi {
        return Vec::new();
    }
    let win_end = offset + mono.len() as u64;
    let mut crossings: Vec<(u64, i8)> = Vec::new();
    for g in lo..=hi {
        if g < offset || g > win_end {
            continue;
        }
        if g == win_end {
            // クリップ終端（`end == frames`）の直前サンプル
            continue;
        }
        let idx = (g - offset) as usize;
        let m = mono[idx];
        let prev = if idx > 0 { Some(mono[idx - 1]) } else { None };
        let (cand_g, slope) = if let Some(p) = prev {
            if p < 0.0 && m > 0.0 {
                (if p.abs() < m.abs() { g - 1 } else { g }, 1)
            } else if p > 0.0 && m < 0.0 {
                (if p.abs() < m.abs() { g - 1 } else { g }, -1)
            } else if m == 0.0 {
                let sl = if p < 0.0 {
                    1
                } else if p > 0.0 {
                    -1
                } else {
                    0
                };
                (g, sl)
            } else {
                continue;
            }
        } else if m == 0.0 {
            (g, 0)
        } else {
            continue;
        };
        if cand_g < min_pos || cand_g > max_pos {
            continue;
        }
        if crossings
            .last()
            .is_some_and(|&(prev_g, _)| prev_g == cand_g)
        {
            continue;
        }
        crossings.push((cand_g, slope));
    }
    crossings.sort_by_key(|&(g, slope)| {
        let rising_rank = if slope > 0 { 0u8 } else { 1u8 };
        (g.abs_diff(target), rising_rank, g)
    });
    crossings.truncate(LOOP_CANDIDATE_CAP);

    if crossings.len() < LOOP_MIN_ZERO_CROSSINGS {
        let clamped_target = target.clamp(lo, hi);
        if !crossings.iter().any(|&(g, _)| g == clamped_target) {
            crossings.push((clamped_target, 0));
        }
        let span = hi - lo;
        let step_count = (LOOP_FALLBACK_CANDIDATES - 1).max(1) as u64;
        for k in 0..=step_count {
            if crossings.len() >= LOOP_FALLBACK_CANDIDATES {
                break;
            }
            let g = lo + span.saturating_mul(k) / step_count;
            if !crossings.iter().any(|&(x, _)| x == g) {
                crossings.push((g, 0));
            }
        }
        if max_pos == win_end && hi == max_pos && !crossings.iter().any(|&(x, _)| x == max_pos) {
            crossings.push((max_pos, 0));
        }
    }
    crossings
}

/// 2 区間の正規化相互相関（無音・ゼロエネルギー時は `0.0`）。
fn norm_corr(a: &[f64], b: &[f64]) -> f64 {
    let mut dot = 0.0;
    let mut na = 0.0;
    let mut nb = 0.0;
    for (&x, &y) in a.iter().zip(b) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na <= 1e-18 || nb <= 1e-18 {
        return 0.0;
    }
    let denom = (na * nb).sqrt();
    if !denom.is_finite() || denom <= 0.0 {
        return 0.0;
    }
    (dot / denom).clamp(-1.0, 1.0)
}

/// 読み込み済み窓 `s_planes` (`[s_lo, s_hi)`)・`e_planes` (`[e_lo, e_hi)`) から最適ループ点を探索する純粋関数。
#[allow(clippy::too_many_arguments)]
pub fn find_loop_points_in_windows(
    s_planes: &[Vec<f32>],
    s_lo: u64,
    e_planes: &[Vec<f32>],
    e_lo: u64,
    frames: u64,
    start: u64,
    end: u64,
    radius: u64,
    corr_win: u64,
) -> (u64, u64, f64) {
    let s_mono = mix_mono(s_planes);
    let e_mono = mix_mono(e_planes);
    if s_mono.is_empty() || e_mono.is_empty() || frames < 2 || start >= end {
        return (start, end, 0.0);
    }
    let s_hi = s_lo + s_mono.len() as u64;
    let e_hi = e_lo + e_mono.len() as u64;
    let s_cands = collect_candidates(&s_mono, s_lo, start, 0, frames - 1, radius);
    let e_cands = collect_candidates(&e_mono, e_lo, end, 1, frames, radius);
    let min_loop_len = ((end - start) / 2).max(1);
    let w = corr_win as usize;
    let r_norm = (2.0 * radius.max(1) as f64).max(1.0);

    let mut best: Option<(u64, u64, f64, f64)> = None;
    for &(s, s_slope) in &s_cands {
        if s < s_lo || s >= s_hi {
            continue;
        }
        for &(e, e_slope) in &e_cands {
            if e <= s || e - s < min_loop_len || e <= e_lo || e > e_hi {
                continue;
            }
            let mut corr_sum = 0.0;
            let mut corr_n = 0u32;
            if s >= corr_win && e >= corr_win && s - corr_win >= s_lo && e - corr_win >= e_lo {
                let sa = (s - corr_win - s_lo) as usize;
                let ea = (e - corr_win - e_lo) as usize;
                corr_sum += norm_corr(&e_mono[ea..ea + w], &s_mono[sa..sa + w]);
                corr_n += 1;
            }
            if s + corr_win <= s_hi && e + corr_win <= e_hi {
                let sa = (s - s_lo) as usize;
                let ea = (e - e_lo) as usize;
                corr_sum += norm_corr(&e_mono[ea..ea + w], &s_mono[sa..sa + w]);
                corr_n += 1;
            }
            let corr = if corr_n > 0 {
                corr_sum / f64::from(corr_n)
            } else {
                0.0
            };
            let wrap_jump = (e_mono[(e - 1 - e_lo) as usize] - s_mono[(s - s_lo) as usize]).abs();
            let slope_bonus = if s_slope != 0 && e_slope != 0 {
                if s_slope == e_slope { 0.02 } else { -0.02 }
            } else {
                0.0
            };
            let dist_penalty = 1e-4 * (s.abs_diff(start) + e.abs_diff(end)) as f64 / r_norm;
            let score = corr - 0.1 * wrap_jump + slope_bonus - dist_penalty;
            if best.is_none_or(|b| {
                score > b.3 + 1e-12
                    || ((score - b.3).abs() <= 1e-12
                        && (s.abs_diff(start) + e.abs_diff(end)
                            < b.0.abs_diff(start) + b.1.abs_diff(end)))
            }) {
                best = Some((s, e, corr, score));
            }
        }
    }
    match best {
        Some((s, e, corr, _)) => (s, e, if corr.is_finite() { corr } else { 0.0 }),
        None => (start, end, 0.0),
    }
}

/// 確定済み出力から相互相関＋ゼロ交差でシームレスなループ点を探索する（完全ロック外・有界窓）。
pub fn find_seamless_loop_points(
    env: &EditorEnv<'_>,
    session: &str,
    start: u64,
    end: u64,
    radius_frames: Option<u64>,
) -> Result<FoundLoopPoints, EditorError> {
    let editor = editor_of(env, session)?;
    enum SourceData {
        Ready {
            s_planes: Vec<Vec<f32>>,
            e_planes: Vec<Vec<f32>>,
        },
        Render {
            plan: kura_engine::render::Plan,
            inputs: std::collections::BTreeMap<
                kura_engine::doc::InputId,
                kura_engine::render::cache::FingerprintedInput,
            >,
            local_cache: Box<NodeCache>,
            output: kura_engine::doc::OutputId,
            area: Area,
        },
    }

    let (head_rev, channels, frames, s_lo, s_hi, e_lo, e_hi, r, w, data) = {
        let guard = editor.lock_state();
        let st = guard.as_ref().ok_or(EditorError::NoSession)?;
        if st.needs_reopen {
            return Err(EditorError::Conflict(
                "版に戻したので、エディタを開き直してください".into(),
            ));
        }
        if st.audio.is_none() {
            return Err(EditorError::Invalid {
                message: "音声エディタでのみループ点探索を使えます".into(),
                issues: Vec::new(),
            });
        }
        let head_rev = st.session.head_rev();
        if st.session.is_provisional() || st.session.rev() != head_rev || st.plan_rev != head_rev {
            return Err(EditorError::Busy(
                "編集中またはプレビュー中のため、確定してからループ点を探索してください".into(),
            ));
        }
        let Some(Shape::Audio {
            rate,
            channels,
            frames,
        }) = st
            .plan
            .output_shapes()
            .into_iter()
            .find(|(id, _)| *id == st.output)
            .map(|(_, s)| s)
        else {
            return Err(EditorError::Invalid {
                message: "音声ではありません".into(),
                issues: Vec::new(),
            });
        };
        let frames = frames.max();
        if frames < 2 || start >= end || end > frames {
            return Err(EditorError::Invalid {
                message: "ループの区間が空か、音声の長さを超えています".into(),
                issues: Vec::new(),
            });
        }
        let loop_len = end - start;
        let default_r = u64::from(rate / 4).min(loop_len / 4);
        let r = radius_frames.unwrap_or(default_r).min(LOOP_SNAP_MAX_RADIUS);
        let raw_w = (loop_len / 4).min(LOOP_CORR_MAX_WIN);
        let w = if frames >= LOOP_CORR_MIN_WIN {
            raw_w.max(LOOP_CORR_MIN_WIN).min(frames)
        } else {
            raw_w.max(1).min(frames)
        };
        let pad = r.saturating_add(w).saturating_add(1);
        let s_lo = start.saturating_sub(pad);
        let s_hi = start.saturating_add(pad).min(frames);
        let e_lo = end.saturating_sub(pad);
        let e_hi = end.saturating_add(pad).min(frames);
        let area = Area::span(s_lo, s_hi).union(&Area::span(e_lo, e_hi));
        let channels = usize::from(channels);

        let data = match editor.published_audio_covering(head_rev.0, &area) {
            Some((value, _)) => SourceData::Ready {
                s_planes: read(&value, channels, s_lo, s_hi)?,
                e_planes: read(&value, channels, e_lo, e_hi)?,
            },
            None => {
                let plan = st.plan.clone();
                let p_inputs = st.plan_inputs(&plan);
                let missing = editor
                    .runtime
                    .preview(|e| e.missing_solves(&plan, &p_inputs, &st.cache, st.output))
                    .map_err(|e| EditorError::from_engine("上流の解析状態を確認できません", e))?;
                if missing.unstreamable || !missing.tasks.is_empty() {
                    return Err(EditorError::Busy(
                        "上流の解析が完了してからループ点を探索してください".into(),
                    ));
                }
                let mut local_cache = NodeCache::new(0);
                for (key, bytes) in &missing.needed {
                    let Some(out) = st.cache.peek_analysis(key) else {
                        return Err(EditorError::Busy(
                            "上流の解析が完了してからループ点を探索してください".into(),
                        ));
                    };
                    local_cache.register_external_analysis(*key, out, *bytes);
                }
                SourceData::Render {
                    plan,
                    inputs: p_inputs,
                    local_cache: Box::new(local_cache),
                    output: st.output,
                    area,
                }
            }
        };
        (
            head_rev, channels, frames, s_lo, s_hi, e_lo, e_hi, r, w, data,
        )
    };

    let (s_planes, e_planes) = match data {
        SourceData::Ready { s_planes, e_planes } => (s_planes, e_planes),
        SourceData::Render {
            plan,
            inputs,
            mut local_cache,
            output,
            area,
        } => {
            let budget = editor.runtime.budget().clone();
            let spec = EstimateSpec::new(0)
                .all_inputs(&plan, Source::Held)
                .area(output, area.clone());
            let est = editor
                .runtime
                .preview(|e| {
                    e.estimate(
                        &plan,
                        &spec,
                        Some(CacheProbe {
                            cache: &local_cache,
                            inputs: &inputs,
                        }),
                    )
                })
                .map_err(|e| {
                    EditorError::from_engine("ループ点探索のメモリ見積もりに失敗しました", e)
                })?;
            if est.peak > budget.total() {
                return Err(EditorError::TooLarge(format!(
                    "ループ点探索がメモリ予算を超えます（見積もり {} B）",
                    est.peak
                )));
            }
            let _lease = if est.peak > 0 {
                match budget.try_acquire(est.peak, Class::Interactive) {
                    Ok(Some(l)) => Some(l),
                    Ok(None) => {
                        return Err(EditorError::Busy(
                            "メモリが空くのを待ってからループ点探索を再試行してください".into(),
                        ));
                    }
                    Err(e) => return Err(EditorError::Busy(e.to_string())),
                }
            } else {
                None
            };
            let req = AreaRequest { output, area };
            let drawn = editor
                .runtime
                .preview(|e| {
                    e.render_area(
                        &plan,
                        &inputs,
                        &mut local_cache,
                        &req,
                        None,
                        editor.cancel.as_ref(),
                    )
                })
                .map_err(|e| EditorError::from_engine("ループ点探索の区間を描けません", e))?;
            (
                read(&drawn.value, channels, s_lo, s_hi)?,
                read(&drawn.value, channels, e_lo, e_hi)?,
            )
        }
    };
    let _ = (s_hi, e_hi);

    let (best_start, best_end, correlation) =
        find_loop_points_in_windows(&s_planes, s_lo, &e_planes, e_lo, frames, start, end, r, w);

    {
        let guard = editor.lock_state();
        let st = guard.as_ref().ok_or(EditorError::NoSession)?;
        if st.needs_reopen
            || st.audio.is_none()
            || st.session.is_provisional()
            || st.session.head_rev() != head_rev
            || st.session.rev() != head_rev
            || st.plan_rev != head_rev
        {
            return Err(EditorError::Conflict(
                "ループ点の探索中に編集状態が変わりました".into(),
            ));
        }
    }

    Ok(FoundLoopPoints {
        start: best_start,
        end: best_end,
        correlation,
        head_rev: head_rev.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_crossings() {
        // 和：[0.5, 0.2, -0.1, -0.3, 0.0, 0.4]
        let l = [0.25f32, 0.1, -0.05, -0.2, 0.0, 0.2];
        let r = [0.25f32, 0.1, -0.05, -0.1, 0.0, 0.2];
        let p: Vec<&[f32]> = vec![&l, &r];
        // 交差：2（+→−）・4（0）・5 は 4 が 0 なので符号の比べには入らない（0 は正でも負でもない）
        assert_eq!(nearest_zero_crossing(&p, 100, 100, 9), Some(102));
        assert_eq!(
            nearest_zero_crossing(&p, 100, 103, 9),
            Some(102),
            "同じ距離なら小さい g"
        );
        assert_eq!(nearest_zero_crossing(&p, 100, 105, 9), Some(104));
        let flat = [0.5f32; 8];
        assert_eq!(nearest_zero_crossing(&[&flat], 0, 3, 9), None);
        assert_eq!(nearest_zero_crossing(&[], 0, 3, 9), None);
    }

    /// 半径の外は返さない：読む区間の左端（f − r − 1）は前の標本との比べのためだけに読む。半径 0・左端の 0 も。
    #[test]
    fn crossings_stay_within_the_radius() {
        // 半径 2・f = 3：読む区間は [0, 6)。g = 0 は |g − f| = 3 なので返さない
        let edge = [0.0f32, 0.5, 0.5, 0.5, 0.5, 0.5];
        assert_eq!(nearest_zero_crossing(&[&edge], 0, 3, 2), None);
        // 符号の比べは左端の標本と g = f − r の間でもよい（[−, +] の + の位置 1 は半径 2 の内）
        let flip = [-0.5f32, 0.5, 0.5, 0.5, 0.5, 0.5];
        assert_eq!(nearest_zero_crossing(&[&flip], 0, 3, 2), Some(1));
        // 半径 0：f の標本が 0 のときだけ
        let pair = [0.0f32, 0.5];
        assert_eq!(nearest_zero_crossing(&[&pair], 2, 3, 0), None);
        let zero = [0.5f32, 0.0];
        assert_eq!(nearest_zero_crossing(&[&zero], 2, 3, 0), Some(3));
        // 左端（f ≤ r なら読む区間は 0 から）：g = 0 の 0 は半径の内
        let start = [0.0f32, 0.5, 0.5];
        assert_eq!(nearest_zero_crossing(&[&start], 0, 1, 2), Some(0));
        assert_eq!(nearest_zero_crossing(&[&start], 0, 2, 1), None);
    }

    #[test]
    fn loop_snap_aligns_periodic_sine_with_high_correlation() {
        let rate = 48_000u32;
        let frames = 24_000u64;
        // 200 Hz → 周期 240 サンプル
        let sig: Vec<f32> = (0..frames)
            .map(|i| {
                (0.7 * (2.0 * std::f64::consts::PI * 200.0 * i as f64 / f64::from(rate)).sin())
                    as f32
            })
            .collect();
        // あえて位相をずらした (start, end)
        let start = 4_817u64;
        let end = 16_913u64;
        let r = 400u64;
        let w = 1_024u64;
        let pad = r + w + 1;
        let (s_lo, s_hi) = (start - pad, start + pad);
        let (e_lo, e_hi) = (end - pad, end + pad);
        let s_p = vec![sig[s_lo as usize..s_hi as usize].to_vec()];
        let e_p = vec![sig[e_lo as usize..e_hi as usize].to_vec()];
        let (gs, ge, corr) =
            find_loop_points_in_windows(&s_p, s_lo, &e_p, e_lo, frames, start, end, r, w);
        assert!(gs < ge);
        assert!(corr > 0.99, "expected correlation > 0.99, got {corr}");
        assert_eq!(
            (ge - gs) % 240,
            0,
            "expected integer period: gs={gs} ge={ge}"
        );
    }

    #[test]
    fn loop_snap_handles_boundaries_short_and_silent_clips() {
        // 無音
        let silent = vec![vec![0.0f32; 200]];
        let (s, e, corr) =
            find_loop_points_in_windows(&silent, 0, &silent, 0, 200, 0, 200, 100, 64);
        assert!(s < e && e <= 200);
        assert!(corr.is_finite() && corr == 0.0);

        // 極短クリップ
        let short = vec![vec![0.1f32, -0.1, 0.2, -0.2]];
        let (s, e, corr) = find_loop_points_in_windows(&short, 0, &short, 0, 4, 0, 4, 2, 1);
        assert!(s < e && e <= 4);
        assert!(corr.is_finite());

        // DC オフセット（ゼロ交差なし）でも候補補完により有効区間を返す
        let dc = vec![vec![0.4f32; 500]];
        let (s, e, corr) = find_loop_points_in_windows(&dc, 0, &dc, 0, 500, 100, 400, 50, 64);
        assert!(s < e && e <= 500);
        assert!(corr.is_finite());
    }

    #[test]
    fn editor_find_seamless_loop_points_rejects_provisional_and_works_out_of_lock() {
        use super::super::session_tests::*;
        use crate::edit::editor::{CommitMode, Edit, Step, Viewport};
        let env = Env::new();
        let rate = 8_000u32;
        let frames = 8_000u64;
        // 100 Hz → 周期 80 サンプル
        let wav_bytes = {
            let sig: Vec<f32> = (0..frames)
                .map(|i| {
                    (0.6 * (2.0 * std::f64::consts::PI * 100.0 * i as f64 / f64::from(rate)).sin())
                        as f32
                })
                .collect();
            let a = kura_engine::value::Audio::new(
                rate,
                vec![std::sync::Arc::new(sig)],
                kura_engine::value::AudioMeta::default(),
            )
            .unwrap();
            kura_engine::codec::CodecSet::pinned()
                .encode_bytes(
                    &kura_engine::Value::Audio(std::sync::Arc::new(a)),
                    "wav",
                    &serde_json::json!({ "bits": 16 }),
                    &kura_engine::NoMonitor,
                )
                .unwrap()
                .0
        };
        let id = add_audio(&env.lib, &wav_bytes, "wav");
        let opened = env.open(id);
        let s = opened.session.clone();
        let editor_env = env.env();
        let found = find_seamless_loop_points(&editor_env, &s, 1_623, 6_459, Some(200)).unwrap();
        assert!(found.start < found.end && found.end <= frames);
        assert!(found.correlation > 0.99, "corr={}", found.correlation);
        assert_eq!((found.end - found.start) % 80, 0);

        // provisional 状態では Busy で拒否する
        let vp = Viewport::audio_idle();
        env.step(
            &s,
            vec![Step::Preview {
                edit: Edit::AddNode {
                    at: 0,
                    op: "audio.gain".into(),
                    v: 1,
                    params: serde_json::json!({ "db": -3.0 }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
            }],
            &vp,
        );
        let busy = find_seamless_loop_points(&editor_env, &s, 1_600, 6_400, Some(200));
        assert!(matches!(busy, Err(EditorError::Busy(_))), "{busy:?}");
        env.step(
            &s,
            vec![Step::CommitPreview {
                mode: CommitMode::Step,
            }],
            &vp,
        );
    }
}
