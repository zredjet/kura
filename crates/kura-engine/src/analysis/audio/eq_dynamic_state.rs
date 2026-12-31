//! `audio.eq_dynamic_state` v1（内部用）：動くバンドを持つイコライザ（`audio.eq` v2）の状態の表（M18 段 4。docs/editing.md
//! §18.1・§18.8、ADR-246）。動くバンドがなければ、操作は今の `audio.eq_state` v1 を申告する（引数も値も v1 と同じ）。
//!
//! - 引数は段を作るバンドの列だけ（動きを含む。出力の利得と、段を作らないバンドは入れない。幅 0 の動きは外す）。推論の扱いは
//!   操作と同じ `ops::audio::eq::resolve` を入力の形で適用する。
//! - 結果は状態の表（`audio::state::StateTable`。正規の形 `kura-state` バージョン 1、格子 `STATE_GRID`。状態は段・検出のフィルタ・
//!   平滑・段 k・格子の中の最大。`ops::audio::eq_dynamic`）。表は先頭から順に流して作る（`run` と `stream` が同じ実装）。操作が申告するので
//!   凍結する（`goldens-analysis/audio.eq_dynamic_state/`）。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::analysis::{Analysis, AnalysisExample, AnalyzeCx, AudioStream, Estimate};
use crate::audio::state::{STATE_GRID, StateTable, TableBuilder, table_estimate, table_stream};
use crate::error::EngineError;
use crate::op::{Numeric, OpParams, ParamKind, ParamSchema, Unit, spec};
use crate::ops::audio::eq::{Band, EqParams, Phase, resolve};
use crate::ops::audio::eq_dynamic::DynEqMachine;
use crate::shape::{Shape, ValueKind};
use crate::value::Value;

/// 引数（バンドの列）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EqDynamicStateParams {
    pub bands: Vec<Band>,
}

impl EqDynamicStateParams {
    /// 操作の引数から（出力の利得・位相と、段を作らないバンドを除き、動かないバンドの動きを外す。順は保つ）。
    pub fn of(p: &EqParams) -> Self {
        Self {
            bands: p
                .bands
                .iter()
                .filter(|b| !b.is_inert())
                .map(|b| {
                    let mut b = b.clone();
                    if !b.is_dynamic() {
                        b.dynamic = None;
                    }
                    b
                })
                .collect(),
        }
    }

    fn eq(&self) -> EqParams {
        EqParams {
            bands: self.bands.clone(),
            phase: Phase::Minimum,
            gain_db: 0.0,
        }
    }
}

impl OpParams for EqDynamicStateParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "bands",
                ParamKind::EqBands { dynamic: true },
                Unit::None,
                json!([]),
            )],
        }
    }
}

/// 処理を作る（推論で拒否する引数・音声でない形はエラー）。
fn machine(
    p: &EqDynamicStateParams,
    rate: u32,
    channels: usize,
) -> Result<DynEqMachine, EngineError> {
    let r = resolve(&p.eq(), rate, channels).map_err(EngineError::Invalid)?;
    DynEqMachine::new(&r, channels, 1.0, rate)
}

/// 動く段 1 つ（検出のフィルタ・格子ごとの曲線と平滑）の解き直しの計算コストの見込み（ns / フレーム。組の幅の 2 乗を掛ける）。
/// 段 4 のストリーミング求解の実測（M4 Max・8 バンドのうち 4 つ動く・5 分）は独立 26.4 ns・M/S 69.4 ns / フレーム。M18 段 6 で編集操作の
/// 時間に合わせた（編集操作の中では表を解いたあと、動く EQ で出力の全体を描く。段 6 の実測で独立の編集操作は 12 秒（trim のあと 11 秒）の
/// p95 28.6 ms ＝ 54.2 ns / フレームで、ストリーミング求解の約 2.05 倍。M/S も同じ割合と見込む。利用者の決定。ADR-248）。
pub const SOLVE_NS_PER_MOVING: f64 = 7.5;

/// 動くバンドを持つイコライザの状態の表（内部用）。
pub struct EqDynamicState;

impl Analysis for EqDynamicState {
    const ID: &'static str = "audio.eq_dynamic_state";
    const VERSION: u16 = 1;
    const ACCEPTS: &'static [ValueKind] = &[ValueKind::Audio];
    const NUMERIC: Numeric = Numeric::Float;
    const INTERNAL: bool = true;
    type Params = EqDynamicStateParams;
    type Output = StateTable;

    fn run(
        p: &EqDynamicStateParams,
        v: &Value,
        cx: &AnalyzeCx<'_>,
    ) -> Result<StateTable, EngineError> {
        let Value::Audio(a) = v else {
            return Err(EngineError::Internal(format!(
                "{} の入力が音声ではありません",
                Self::ID
            )));
        };
        let m = machine(p, a.rate(), a.channels())?;
        TableBuilder::solve(Arc::new(m), STATE_GRID, v, cx)
    }

    fn stream(p: &EqDynamicStateParams, input: &Shape) -> Option<Box<dyn AudioStream>> {
        let Shape::Audio { rate, channels, .. } = *input else {
            return None;
        };
        let m = machine(p, rate, usize::from(channels)).ok()?;
        table_stream(Arc::new(m), STATE_GRID, input)
    }

    fn examples() -> Vec<AnalysisExample<EqDynamicStateParams>> {
        use crate::op::Op;
        crate::ops::audio::eq::Eq::examples()
            .into_iter()
            // 動くバンドが残る例だけ（ほかは `audio.eq_state` v1 の例）
            .filter(|e| e.params.bands.iter().any(Band::is_dynamic))
            .map(|e| AnalysisExample {
                name: e.name,
                params: EqDynamicStateParams::of(&e.params),
                input: e.inputs[0].clone(),
            })
            .collect()
    }

    /// 静的な段の式（`audio.eq_state` v1 と同じ 12 + S·(1.5 + S/16)）に、動く段ごとに [`SOLVE_NS_PER_MOVING`] × 組の幅の 2 乗
    /// を足す（M/S の組（幅 2）は 4 倍に数える：ストリーミング求解の実測で M/S は独立の 2.6 倍、編集操作はその約 2 倍）。
    fn solve_ns_per_frame(p: &EqDynamicStateParams, input: &Shape) -> f64 {
        let Shape::Audio { rate, channels, .. } = *input else {
            return crate::analysis::DEFAULT_SOLVE_NS_PER_FRAME;
        };
        let Ok(r) = resolve(&p.eq(), rate, usize::from(channels)) else {
            return crate::analysis::DEFAULT_SOLVE_NS_PER_FRAME;
        };
        let sections: usize = r.bands.iter().map(|b| b.sections.len()).sum();
        let moving = r.bands.iter().filter(|b| b.dynamic.is_some()).count();
        let width = if r.has_ms() && channels == 2 {
            2.0
        } else {
            1.0
        };
        let s = sections as f64 * width;
        crate::analysis::DEFAULT_SOLVE_NS_PER_FRAME
            + s * (1.5 + s / 16.0)
            + moving as f64 * width * width * SOLVE_NS_PER_MOVING
    }

    fn estimate(p: &EqDynamicStateParams, input: &Shape) -> Estimate {
        let Shape::Audio { rate, channels, .. } = *input else {
            return Estimate::default();
        };
        let ch = usize::from(channels);
        match machine(p, rate, ch) {
            Ok(m) => {
                use crate::audio::state::Stateful;
                let w = m.lane_width().max(1);
                table_estimate(
                    STATE_GRID,
                    input,
                    (ch / w) as u64,
                    m.state_len() as u64,
                    (m.state_len() as u64).max(1),
                )
            }
            Err(_) => Estimate::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::audio::eq::{BandChannel, BandType, band, moving};

    /// 段 4 の計測の 8 バンド（`tests/dynamics.rs` の `eq8_dynamic`）。
    fn eq8(ms: bool) -> EqParams {
        let mut bands = vec![
            moving(
                band(BandType::LowShelf, 80.0, 3.0, 0.707),
                -30.0,
                -6.0,
                10.0,
                150.0,
                4.0,
            ),
            band(BandType::Bell, 160.0, -2.0, 1.0),
            moving(
                band(BandType::Bell, 320.0, 3.0, 1.0),
                -24.0,
                4.0,
                5.0,
                100.0,
                2.0,
            ),
            band(BandType::Bell, 640.0, -2.0, 1.0),
            moving(
                band(BandType::Bell, 1_280.0, 3.0, 1.0),
                -30.0,
                -8.0,
                1.0,
                80.0,
                4.0,
            ),
            band(BandType::Bell, 2_560.0, -2.0, 1.0),
            band(BandType::Bell, 5_120.0, 3.0, 1.0),
            moving(
                band(BandType::HighShelf, 10_240.0, -2.0, 0.707),
                -36.0,
                -6.0,
                0.5,
                50.0,
                8.0,
            ),
        ];
        if ms {
            bands[2].channel = BandChannel::Mid;
            bands[4].channel = BandChannel::Side;
        }
        EqParams {
            bands,
            phase: Phase::Minimum,
            gain_db: 0.0,
        }
    }

    /// 解き直しの計算コストの見積もりは編集操作の中で同期して行う処理の時間を見込む：段 6 の独立の編集操作の実測（54.2 ns / フレーム）と、M/S のストリーミング求解の
    /// 実測（段 4。1.00 秒 / 5 分）× 独立の編集操作の割合 2.05 を下回らず、その 1.3 倍を超えない。
    #[test]
    fn solve_estimates_cover_the_measurements() {
        let frames = 300 * 48_000u64;
        let shape = Shape::Audio {
            rate: 48_000,
            channels: 2,
            frames: crate::shape::Dim::Exact(frames),
        };
        let hand = 28.6e6 / (11.0 * 48_000.0);
        let ms_hand = 1.00e9 / frames as f64 * (hand / (0.38e9 / frames as f64));
        for (ms, measured) in [(false, hand), (true, ms_hand)] {
            let p = EqDynamicStateParams::of(&eq8(ms));
            let e = EqDynamicState::solve_ns_per_frame(&p, &shape);
            assert!(
                e >= measured && e < 1.3 * measured,
                "M/S {ms}：見積もり {e} ns・編集操作の見込み {measured} ns"
            );
        }
    }
}
