//! リミッター（`audio.limit` v1）の素朴な参照（M18 段 3。docs/editing.md §18.8、ADR-245）：主の段は全体を先頭から 1 サンプルずつ
//! 順に流し、最大値の保持・ボックス平均を出力ごとに数え直す（両端キュー・続けて足す和を使わない）。修正する段は全体を順に修正してから、ブロックごとに
//! まとめて下げる（全部の窓を計測する。ブロックごとの重なりを使わない）。部品 `audio::limiter` は使わない（補間の窓の関数・近似の
//! 対数と利得・時定数の係数の式は共有の定義をそのまま使う）。

use kura_engine::analysis::loudness::{interpolated_peak, true_peak_coefficients};
use kura_engine::audio::dynamics::{SNAP_DB, frames_of_ms, level_db, reduction_gain};
use kura_engine::error::EngineError;
use kura_engine::math;
use kura_engine::ops::audio::limit::LimitParams;
use kura_engine::value::Audio;

/// 参照の結果：出力・系列（−y。検出の信号ごと）・修正した回数・まとめて下げたブロックの数。
#[derive(Debug, Clone)]
pub struct Reference {
    pub audio: Vec<Vec<f32>>,
    pub series: Vec<Vec<f32>>,
    pub passes: usize,
    pub lowered: u64,
}

/// 全体を順に流した値（`block`・`passes` は修正する段のブロックの長さと回数の上限。凍結した値は `audio::limiter::Fix::FROZEN`）。
pub fn reference(
    p: &LimitParams,
    a: &Audio,
    block: u64,
    passes: usize,
) -> Result<Reference, EngineError> {
    let (z, series) = main_stage(p, a)?;
    let (out, most, lowered) = fix(p, &z, block, passes, 1.0 - 1.0 / 8_192.0);
    Ok(Reference {
        audio: out,
        series,
        passes: most,
        lowered,
    })
}

/// 主の段：出力 z（修正する前）と系列（−y）。
#[allow(clippy::type_complexity)]
pub fn main_stage(
    p: &LimitParams,
    a: &Audio,
) -> Result<(Vec<Vec<f32>>, Vec<Vec<f32>>), EngineError> {
    let (channels, n, rate) = (a.channels(), a.frames(), a.rate());
    let mut raw = vec![vec![0f32; n]; channels];
    for (ch, plane) in raw.iter_mut().enumerate() {
        a.read(ch, 0, plane)?;
    }
    let x: Vec<Vec<f64>> = raw
        .iter()
        .map(|c| {
            c.iter()
                .map(|v| if v.is_finite() { f64::from(*v) } else { 0.0 })
                .collect()
        })
        .collect();
    let lb = frames_of_ms(p.lookahead_ms, rate).max(1) as i64;
    let after = lb + 10;
    // 主の段のしきい値は上限 − 入力の利得 − 0.005 dB（`MAIN_MARGIN_DB`）
    let t_db = p.ceiling_db - p.input_gain_db - 0.005;
    let theta = math::db_to_gain(t_db);
    let g_in = math::db_to_gain(p.input_gain_db);
    let lambda = p.link / 100.0;
    let width = if lambda > 0.0 && channels > 1 {
        channels
    } else {
        1
    };
    let fs = f64::from(rate.max(1));
    let k = p.release_ms / 1_000.0 * fs;
    let alpha = if k.is_finite() && k > 0.0 {
        math::exp(-1.0 / k)
    } else {
        0.0
    };
    let coef = true_peak_coefficients();
    let at = |c: usize, i: i64| -> f64 {
        if i < 0 || i >= n as i64 {
            0.0
        } else {
            x[c][i as usize]
        }
    };
    let level = |c: usize, m: i64| -> f64 {
        let mut win = [0f64; 12];
        for (j, w) in win.iter_mut().enumerate() {
            *w = at(c, m - 11 + j as i64);
        }
        math::max(interpolated_peak(&win, &coef), win[11].abs())
    };
    let need = |e: f64| -> i64 {
        if e <= theta {
            return 0;
        }
        let v = level_db(e) - t_db;
        if v > 0.0 {
            (math::min(v, 1_000.0) * 16_777_216.0).ceil() as i64
        } else {
            0
        }
    };
    // q(m)、m ∈ [m0, m1)
    let m0 = -after - lb + 1;
    let m1 = n as i64 + lb + 11;
    let span = (m1 - m0) as usize;
    let mut q = vec![vec![0i64; span]; channels];
    for (i, m) in (m0..m1).enumerate() {
        for g in 0..channels / width {
            let mut e: Vec<f64> = (0..width).map(|c| level(g * width + c, m)).collect();
            if width > 1 {
                let mut top = 0f64;
                for v in &e {
                    top = math::max(top, *v);
                }
                for v in &mut e {
                    *v = (1.0 - lambda) * *v + lambda * top;
                }
            }
            for (c, v) in e.iter().enumerate() {
                q[g * width + c][i] = need(*v);
            }
        }
    }
    // H(k) = max q[k, k + lb + 11)、k ∈ [m0, n)
    let hold = (lb + 11) as usize;
    let hn = (n as i64 - m0) as usize;
    let h: Vec<Vec<i64>> = q
        .iter()
        .map(|qc| {
            (0..hn)
                .map(|i| {
                    qc[i..(i + hold).min(span)]
                        .iter()
                        .copied()
                        .max()
                        .unwrap_or(0)
                })
                .collect()
        })
        .collect();
    let mut z = vec![vec![0f32; n]; channels];
    let mut series = vec![vec![0f32; n]; channels];
    for c in 0..channels {
        let mut y = 0f64;
        for t in -after..n as i64 {
            // B(t) = Σ H[t − lb + 1 ..= t]
            let lo = (t - lb + 1 - m0) as usize;
            let sum: i64 = h[c][lo..lo + lb as usize].iter().sum();
            let b = (sum as f64 / lb as f64) / 16_777_216.0;
            let v = alpha * y + (1.0 - alpha) * b;
            y = if b >= v {
                b
            } else if b == 0.0 && v < SNAP_DB {
                0.0
            } else {
                v
            };
            if t >= 0 {
                let i = t as usize;
                z[c][i] = if raw[c][i].is_finite() {
                    (x[c][i] * g_in * reduction_gain(y)) as f32
                } else {
                    raw[c][i]
                };
                series[c][i] = (0.0 - y) as f32;
            }
        }
    }
    Ok((z, series))
}

/// 修正する段（全体を順に修正してから、ブロックごとにまとめて下げる）。`aim` は狙う値の c_t に対する比（凍結した式は
/// 1 − 2^−13）。
/// 戻り値は出力・修正した回数の最大・まとめて下げたブロックの数。
pub fn fix(
    p: &LimitParams,
    z: &[Vec<f32>],
    block: u64,
    passes: usize,
    aim: f64,
) -> (Vec<Vec<f32>>, usize, u64) {
    let channels = z.len();
    let n = z.first().map_or(0, Vec::len);
    let coef = true_peak_coefficients();
    let target = math::db_to_gain(p.ceiling_db) * (1.0 - 1.0 / 1_048_576.0);
    let goal = target * aim;
    let mut out = vec![vec![0f32; n]; channels];
    let mut most = 0usize;
    let mut lowered = 0u64;
    for c in 0..channels {
        let zc = &z[c];
        let mut s = vec![1f64; n];
        let mut o: Vec<f32> = zc
            .iter()
            .map(|v| if v.is_finite() { *v } else { 0.0 })
            .collect();
        let value = |o: &[f32], m: i64| -> f64 {
            let mut win = [0f64; 12];
            for (j, w) in win.iter_mut().enumerate() {
                let i = m - 11 + j as i64;
                *w = if i < 0 || i >= n as i64 {
                    0.0
                } else {
                    f64::from(o[i as usize])
                };
            }
            math::max(interpolated_peak(&win, &coef), win[11].abs())
        };
        let mut done = 0;
        for _ in 0..passes {
            let mut f = vec![1f64; n];
            let mut any = false;
            for m in 0..n as i64 + 11 {
                let v = value(&o, m);
                if v > target {
                    any = true;
                    for i in (m - 11).max(0)..=m.min(n as i64 - 1) {
                        f[i as usize] = math::min(f[i as usize], goal / v);
                    }
                }
            }
            if !any {
                break;
            }
            done += 1;
            for i in 0..n {
                s[i] *= f[i];
                if zc[i].is_finite() {
                    o[i] = (f64::from(zc[i]) * s[i]) as f32;
                }
            }
        }
        most = most.max(done);
        let mut v_end = vec![0f64; n + 11];
        for (m, v) in v_end.iter_mut().enumerate() {
            *v = value(&o, m as i64);
        }
        let blocks = (n as u64).div_ceil(block.max(1));
        for j in 0..blocks {
            let b0 = (j * block) as usize;
            let b1 = (((j + 1) * block) as usize).min(n);
            let mut top = 0f64;
            for v in &v_end[b0..(b1 + 11).min(n + 11)] {
                if *v > target {
                    top = math::max(top, *v);
                }
            }
            let sigma = (top > 0.0).then(|| goal / top);
            if sigma.is_some() {
                lowered += 1;
            }
            for i in b0..b1 {
                out[c][i] = if !zc[i].is_finite() {
                    zc[i]
                } else if let Some(sg) = sigma {
                    ((f64::from(zc[i]) * s[i]) * sg) as f32
                } else {
                    o[i]
                };
            }
        }
    }
    (out, most, lowered)
}
