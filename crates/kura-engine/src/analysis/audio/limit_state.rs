//! `audio.limit_state` v1（内部用）：リミッター（`audio.limit` v1）の主の段の状態の表（M18 段 3。docs/editing.md §18.1・
//! §18.8、ADR-245）。
//!
//! - 引数は状態に効くものだけ：しきい値（上限 − 入力の利得）・先読み・release・リンク。しきい値が同じなら（上限と入力の利得を
//!   同じだけ動かしたときなど）表を解き直さない（修正する段の上限・出力の倍率は表に入らない）。
//! - 結果は状態の表（`audio::state::StateTable`。正規の形 `kura-state` バージョン 1、格子 `STATE_GRID`。状態は検出の信号ごとに
//!   圧縮量 y の 1 語）。表は先頭から順に流して作る（`run` と `stream` が同じ実装）。操作が申告するので凍結する
//!   （`goldens-analysis/audio.limit_state/`）。

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::analysis::{Analysis, AnalysisExample, AnalyzeCx, AudioStream, Estimate};
use crate::audio::state::{
    STATE_GRID, StateTable, Stateful, TableBuilder, table_estimate, table_stream,
};
use crate::error::EngineError;
use crate::op::{Numeric, OpParams, ParamKind, ParamSchema, Unit, spec};
use crate::ops::audio::limit::{LimitParams, machine};
use crate::shape::{Shape, ValueKind};
use crate::value::Value;

/// 表を解く計算コスト（組の 1 チャンネル・1 フレームあたりの ns。先読み 0 ms のとき）。段 3 の実測（5 分・48 kHz ステレオ・ほぼ全体が
/// 上限を超える入力のストリーミング求解：独立 0.51 秒・リンク 1.06 秒・リンクで先読み 20 ms 1.14 秒）を下回らないように決めた。
pub const SOLVE_NS_PER_SAMPLE: f64 = 31.0;
/// 先読み 1 ms あたりに足す計算コスト（ns。`run` は呼ぶたびに先読みの 2 倍ほどの窓を数え直す）。
pub const SOLVE_NS_PER_LOOKAHEAD_MS: f64 = 0.2;

/// 引数（状態に効くもの）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LimitStateParams {
    /// しきい値（dB。上限 − 入力の利得）。
    pub threshold_db: f64,
    pub lookahead_ms: f64,
    pub release_ms: f64,
    /// リンク（%）。
    pub link: f64,
}

impl LimitStateParams {
    /// 操作の引数から（しきい値は上限 − 入力の利得）。
    pub fn of(p: &LimitParams) -> Self {
        Self {
            threshold_db: p.ceiling_db - p.input_gain_db,
            lookahead_ms: p.lookahead_ms,
            release_ms: p.release_ms,
            link: p.link,
        }
    }
}

impl OpParams for LimitStateParams {
    fn schema() -> ParamSchema {
        // 操作の記述から上限・入力の利得を除き、しきい値を足したもの
        let mut s = LimitParams::schema();
        s.params
            .retain(|p| p.key != "ceilingDb" && p.key != "inputGainDb");
        for p in &mut s.params {
            p.visible = None;
            p.advanced = false;
        }
        s.params.insert(
            0,
            spec(
                "thresholdDb",
                ParamKind::Float {
                    min: -54.0,
                    max: 0.0,
                    step: 0.1,
                },
                Unit::Db,
                serde_json::json!(-1.0),
            ),
        );
        s
    }
}

/// リミッターの主の段の状態の表（内部用）。
pub struct LimitState;

impl Analysis for LimitState {
    const ID: &'static str = "audio.limit_state";
    const VERSION: u16 = 1;
    const ACCEPTS: &'static [ValueKind] = &[ValueKind::Audio];
    const NUMERIC: Numeric = Numeric::Float;
    const INTERNAL: bool = true;
    type Params = LimitStateParams;
    type Output = StateTable;

    fn run(p: &LimitStateParams, v: &Value, cx: &AnalyzeCx<'_>) -> Result<StateTable, EngineError> {
        let Value::Audio(a) = v else {
            return Err(EngineError::Internal(format!(
                "{} の入力が音声ではありません",
                Self::ID
            )));
        };
        let m = machine(p, a.rate(), a.channels(), 1.0)?;
        TableBuilder::solve(Arc::new(m), STATE_GRID, v, cx)
    }

    fn stream(p: &LimitStateParams, input: &Shape) -> Option<Box<dyn AudioStream>> {
        let Shape::Audio { rate, channels, .. } = *input else {
            return None;
        };
        let m = machine(p, rate, usize::from(channels), 1.0).ok()?;
        table_stream(Arc::new(m), STATE_GRID, input)
    }

    fn examples() -> Vec<AnalysisExample<LimitStateParams>> {
        crate::ops::audio::limit::examples()
            .into_iter()
            .map(|e| AnalysisExample {
                name: e.name,
                params: LimitStateParams::of(&e.params),
                input: e.inputs[0].clone(),
            })
            .collect()
    }

    /// 1 フレームあたり 12 + W·(k + d·先読みの ms) ns（W は組の幅：リンクならチャンネルの数、独立なら 1。組ごとに並べて解く
    /// ので、1 フレームの時間は組の幅に比例する。k は [`SOLVE_NS_PER_SAMPLE`]、d は [`SOLVE_NS_PER_LOOKAHEAD_MS`]）。この値は
    /// エディタが編集操作ごとにロックの中で同期に解くかの判定に使う。
    fn solve_ns_per_frame(p: &LimitStateParams, input: &Shape) -> f64 {
        let Shape::Audio { rate, channels, .. } = *input else {
            return crate::analysis::DEFAULT_SOLVE_NS_PER_FRAME;
        };
        let Ok(m) = machine(p, rate, usize::from(channels), 1.0) else {
            return crate::analysis::DEFAULT_SOLVE_NS_PER_FRAME;
        };
        crate::analysis::DEFAULT_SOLVE_NS_PER_FRAME
            + m.lane_width() as f64
                * (SOLVE_NS_PER_SAMPLE
                    + SOLVE_NS_PER_LOOKAHEAD_MS * crate::math::max(p.lookahead_ms, 0.0))
    }

    fn estimate(p: &LimitStateParams, input: &Shape) -> Estimate {
        let Shape::Audio { rate, channels, .. } = *input else {
            return Estimate::default();
        };
        let ch = usize::from(channels);
        match machine(p, rate, ch, 1.0) {
            Ok(m) => {
                let w = m.lane_width().max(1);
                table_estimate(STATE_GRID, input, (ch / w) as u64, m.state_len() as u64, 48)
            }
            Err(_) => Estimate::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 解く計算コストの見積もりは、段 3 の実測（5 分・48 kHz ステレオ・ほぼ全体が上限を超える入力のストリーミング求解：独立 0.51 秒・リンク
    /// 1.06 秒・リンクで先読み 20 ms 1.14 秒。docs/editing.md §18.8）を 1 フレームあたりに変換した値を下回らず、1.3 倍を超えない。
    #[test]
    fn solve_estimates_cover_the_measurements() {
        let frames = 300 * 48_000u64;
        let shape = Shape::Audio {
            rate: 48_000,
            channels: 2,
            frames: crate::shape::Dim::Exact(frames),
        };
        for (link, lookahead_ms, secs) in
            [(0.0, 5.0, 0.51), (100.0, 5.0, 1.06), (100.0, 20.0, 1.14)]
        {
            let p = LimitStateParams::of(&LimitParams {
                input_gain_db: 6.0,
                lookahead_ms,
                link,
                ..LimitParams::default()
            });
            let measured = secs * 1e9 / frames as f64;
            let e = LimitState::solve_ns_per_frame(&p, &shape);
            assert!(
                e >= measured && e < 1.3 * measured,
                "リンク {link}・先読み {lookahead_ms}：見積もり {e} ns・実測 {measured} ns"
            );
        }
    }
}
