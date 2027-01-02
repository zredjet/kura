//! イコライザ（`audio.eq` v2）の素朴な参照（M17 段 2・M18 段 4。docs/editing.md §18.5・§18.8）：全体を先頭から 1 サンプルずつ
//! 順に流す（状態の表・カーネル・係数のキャッシュを使わない）。動くバンドは、格子 `DYN_GRID` の先頭ごとに、前の格子の水準の最大で平滑を
//! 1 歩進めて段 k を決め、その場で係数を設計する。検出は EQ の入力（M/S のバンドは入力の M・S）を帯域のフィルタに通した
//! ピーク。部品の式（`biquad` の設計・`audio::dynamics` の曲線と平滑）は共有の定義をそのまま使う。

use kura_engine::audio::biquad::Section;
use kura_engine::audio::dynamics::{Curve, Smoother};
use kura_engine::error::EngineError;
use kura_engine::ops::audio::eq::{EqParams, ResolvedBand, Target, resolve};
use kura_engine::ops::audio::eq_dynamic as dynq;

/// 動くバンドの（バンド, 信号）ごとの状態：検出のフィルタ [x1, x2, y1, y2]・平滑・今の係数・格子の中の最大・今の段。
#[derive(Clone, Copy)]
struct Moving {
    det: [f64; 4],
    y: [f64; 2],
    cur: Section,
    peak: f64,
    k: usize,
}

/// 素朴な参照：全体を 1 サンプルずつ流す。動くバンド（M18 段 4）は、格子 `DYN_GRID` の先頭ごとに、前の格子の水準の最大で平滑を
/// 1 歩進めて段 k を決め、その場で係数を設計する（キャッシュを使わない）。検出は EQ の入力（M/S のバンドは入力の M・S）を帯域の
/// フィルタに通したピーク。
pub fn reference(
    p: &EqParams,
    planes: &[Vec<f32>],
    rate: u32,
) -> Result<Vec<Vec<f32>>, EngineError> {
    run(p, planes, rate).map(|(out, _)| out)
}

/// 素朴な参照の表示だけの系列（M18 段 5。`DynEqMachine::series` の並び：組 k の系列 k·s + b × 幅 ＋ 信号。s は動くバンドの
/// 数 × 幅。幅 1 なら組はチャンネル、幅 2（M/S のバンドのあるステレオ）なら組は 1 つで信号は L/R か M/S）。値は適用している
/// 段 k の利得の差（dB）で、組にない（バンド, 信号）は 0。
pub fn reference_series(
    p: &EqParams,
    planes: &[Vec<f32>],
    rate: u32,
) -> Result<Vec<Vec<f32>>, EngineError> {
    run(p, planes, rate).map(|(_, series)| series)
}

fn run(
    p: &EqParams,
    planes: &[Vec<f32>],
    rate: u32,
) -> Result<(kura_engine::audio::Planes, kura_engine::audio::Planes), EngineError> {
    let channels = planes.len();
    let r = resolve(p, rate, channels).map_err(EngineError::Invalid)?;
    let gain = kura_engine::math::db_to_gain(p.gain_db);
    let n = planes.first().map_or(0, Vec::len);
    let ms_lane = r.has_ms() && channels == 2;
    // 状態：（バンド, 信号, 段）ごとの [x1, x2, y1, y2]
    let mut states: Vec<Vec<Vec<[f64; 4]>>> = r
        .bands
        .iter()
        .map(|b| vec![vec![[0.0; 4]; b.sections.len()]; channels.max(2)])
        .collect();
    // 動くバンドの（バンド, 信号）ごとの状態
    let mut moving: Vec<Vec<Moving>> = r
        .bands
        .iter()
        .map(|b| {
            let base = b.sections.first().copied().unwrap_or(Section::IDENTITY);
            vec![
                Moving {
                    det: [0.0; 4],
                    y: [0.0; 2],
                    cur: base,
                    peak: 0.0,
                    k: 0,
                };
                channels.max(2)
            ]
        })
        .collect();
    let grid = dynq::DYN_GRID;
    let signals_of = |b: &ResolvedBand| -> Vec<usize> {
        match b.target {
            Target::All => (0..channels).collect(),
            Target::Channel(c) => vec![c],
            Target::Mid => vec![0],
            Target::Side => vec![1],
        }
    };
    // 系列の番号：動くバンドの順の番号 ord と信号 sig から（組にないものは None）
    let ords: Vec<Option<usize>> = r
        .bands
        .iter()
        .scan(0usize, |next, b| {
            Some(b.dynamic.as_ref().map(|_| {
                *next += 1;
                *next - 1
            }))
        })
        .collect();
    let n_dyn = ords.iter().flatten().count();
    let series_of = |bi: usize, sig: usize| -> Option<usize> {
        let ord = ords.get(bi).copied().flatten()?;
        let b = r.bands.get(bi)?;
        if ms_lane {
            Some(ord * 2 + sig)
        } else if matches!(b.target, Target::All | Target::Channel(_)) {
            Some(sig * n_dyn + ord)
        } else {
            None
        }
    };
    let mut series = vec![vec![0f32; n]; n_dyn * channels];
    let mut out = vec![vec![0f32; n]; channels];
    for t in 0..n {
        let mut v: Vec<f64> = planes
            .iter()
            .map(|p| {
                if p[t].is_finite() {
                    f64::from(p[t])
                } else {
                    0.0
                }
            })
            .collect();
        for (bi, b) in r.bands.iter().enumerate() {
            let Some(d) = &b.dynamic else { continue };
            let top = dynq::top_step(d, dynq::DYN_STEP_DB);
            let curve = Curve::new(
                d.dynamic.threshold_db,
                d.dynamic.ratio,
                dynq::DYN_KNEE_DB,
                d.dynamic.range_db.abs(),
            );
            // 格子 1 つで 1 歩の平滑（時定数を G で割る）
            let sm = Smoother::new(
                d.dynamic.attack_ms / 1_000.0 / grid as f64,
                d.dynamic.release_ms / 1_000.0 / grid as f64,
                0,
                rate,
            );
            let side = dynq::side_sections(d)
                .first()
                .copied()
                .unwrap_or(Section::IDENTITY);
            for sig in signals_of(b) {
                let Moving {
                    det,
                    y,
                    cur,
                    peak,
                    k,
                } = &mut moving[bi][sig];
                if (t as u64).is_multiple_of(grid) {
                    sm.step(y, curve.reduction_of(*peak));
                    *peak = 0.0;
                    *k = dynq::step_of(y[0], top, dynq::DYN_STEP_DB);
                    *cur = dynq::design(d, dynq::gain_of(d, *k, dynq::DYN_STEP_DB));
                }
                if let Some(plane) = series_of(bi, sig).and_then(|i| series.get_mut(i)) {
                    plane[t] = (dynq::gain_of(d, *k, dynq::DYN_STEP_DB) - d.gain_db) as f32;
                }
                let x = match b.target {
                    Target::Mid => (v[0] + v[1]) * 0.5,
                    Target::Side => (v[0] - v[1]) * 0.5,
                    _ => v[sig],
                };
                let s = side.b0 * x + side.b1 * det[0] + side.b2 * det[1]
                    - side.a1 * det[2]
                    - side.a2 * det[3];
                *det = [x, det[0], s, det[2]];
                *peak = kura_engine::math::max(*peak, s.abs());
            }
        }
        let mut ms = false;
        for (bi, b) in r.bands.iter().enumerate() {
            if ms_lane && b.target.ms() != ms {
                let (x0, x1) = (v[0], v[1]);
                if b.target.ms() {
                    v[0] = (x0 + x1) * 0.5;
                    v[1] = (x0 - x1) * 0.5;
                } else {
                    v[0] = x0 + x1;
                    v[1] = x0 - x1;
                }
                ms = b.target.ms();
            }
            let signals: Vec<usize> = match b.target {
                Target::All => (0..channels).collect(),
                Target::Channel(c) => vec![c],
                Target::Mid => vec![0],
                Target::Side => vec![1],
            };
            for sig in signals {
                for (si, s) in b.sections.iter().enumerate() {
                    let s = if b.dynamic.is_some() {
                        &moving[bi][sig].cur
                    } else {
                        s
                    };
                    let st = &mut states[bi][sig][si];
                    let x = v[sig];
                    let y = s.b0 * x + s.b1 * st[0] + s.b2 * st[1] - s.a1 * st[2] - s.a2 * st[3];
                    *st = [x, st[0], y, st[2]];
                    v[sig] = y;
                }
            }
        }
        if ms {
            let (x0, x1) = (v[0], v[1]);
            v[0] = x0 + x1;
            v[1] = x0 - x1;
        }
        for c in 0..channels {
            out[c][t] = if planes[c][t].is_finite() {
                (v[c] * gain) as f32
            } else {
                planes[c][t]
            };
        }
    }
    Ok((out, series))
}
