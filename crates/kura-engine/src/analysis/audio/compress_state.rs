//! `audio.compress_state` v1（内部用）：コンプレッサー（`audio.compress` v1）の状態の表（M18 段 2。docs/editing.md §18.1・
//! §18.8）。
//!
//! - 引数は状態に効くものだけ（mix・出力の利得は入れないので、それらを動かしても表を解き直さない）。パンチの先読みは 0 に、
//!   サイドチェーンは段を作らないバンド（オフ・0 dB）を除いてチャンネルの指定を「すべて」にそろえる（効かない違いで表を
//!   分けない）。
//! - 結果は状態の表（`audio::state::StateTable`。正規の形 `kura-state` 版 1、格子 `STATE_GRID`）。表は頭から順に流して
//!   作る（`run` と `stream` が同じ実装）。操作が申告するので凍結する（`goldens-analysis/audio.compress_state/`）。

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::analysis::{Analysis, AnalysisExample, AnalyzeCx, AudioStream, Estimate};
use crate::audio::dynamics::Detection;
use crate::audio::state::{
    STATE_GRID, StateTable, Stateful, TableBuilder, table_estimate, table_stream,
};
use crate::error::EngineError;
use crate::op::{Numeric, OpParams, ParamSchema};
use crate::ops::audio::compress::{CompressParams, Ratio, Style, machine, sidechain_sections};
use crate::ops::audio::eq::{Band, BandChannel};
use crate::shape::{Shape, ValueKind};
use crate::value::Value;

/// 表を解く手間の見積もりのスタイルの係数（クリーン・パンチ・オプト。段 2 の実測から。パンチは帰還で標本ごとの計算が直列に
/// つながるので約 2.5 倍）。
pub const SOLVE_STYLE_FACTOR: [f64; 3] = [1.15, 2.9, 1.4];

/// 引数（状態に効くもの。意味は `CompressParams` と同じ）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompressStateParams {
    pub style: Style,
    pub detection: Detection,
    pub threshold_db: f64,
    pub ratio: Ratio,
    pub knee_db: f64,
    pub range_db: f64,
    pub attack_ms: f64,
    pub release_ms: f64,
    pub hold_ms: f64,
    pub lookahead_ms: f64,
    pub link: f64,
    pub mid_side: bool,
    pub sidechain: Vec<Band>,
}

impl CompressStateParams {
    /// 操作の引数から（mix・出力の利得を除き、パンチの先読みを 0 に、サイドチェーンの効かない違いをそろえる）。
    pub fn of(p: &CompressParams) -> Self {
        Self {
            style: p.style,
            detection: p.detection,
            threshold_db: p.threshold_db,
            ratio: p.ratio,
            knee_db: p.knee_db,
            range_db: p.range_db,
            attack_ms: p.attack_ms,
            release_ms: p.release_ms,
            hold_ms: p.hold_ms,
            lookahead_ms: if p.style == Style::Punch {
                0.0
            } else {
                p.lookahead_ms
            },
            link: p.link,
            mid_side: p.mid_side,
            sidechain: p
                .sidechain
                .iter()
                .filter(|b| !b.is_inert())
                .map(|b| Band {
                    channel: BandChannel::All,
                    ..b.clone()
                })
                .collect(),
        }
    }
}

impl OpParams for CompressStateParams {
    fn schema() -> ParamSchema {
        // 操作の記述から、状態に効かない引数（mix・出力の利得）を除いたもの
        let mut s = CompressParams::schema();
        s.params.retain(|p| p.key != "mix" && p.key != "gainDb");
        for p in &mut s.params {
            p.visible = None;
        }
        s
    }
}

/// コンプレッサーの状態の表（内部用）。
pub struct CompressState;

impl Analysis for CompressState {
    const ID: &'static str = "audio.compress_state";
    const VERSION: u16 = 1;
    const ACCEPTS: &'static [ValueKind] = &[ValueKind::Audio];
    const NUMERIC: Numeric = Numeric::Float;
    const INTERNAL: bool = true;
    type Params = CompressStateParams;
    type Output = StateTable;

    fn run(
        p: &CompressStateParams,
        v: &Value,
        cx: &AnalyzeCx<'_>,
    ) -> Result<StateTable, EngineError> {
        let Value::Audio(a) = v else {
            return Err(EngineError::Internal(format!(
                "{} の入力が音声ではありません",
                Self::ID
            )));
        };
        let m = machine(p, a.rate(), a.channels(), 1.0, 1.0)?;
        TableBuilder::solve(Arc::new(m), STATE_GRID, v, cx)
    }

    fn stream(p: &CompressStateParams, input: &Shape) -> Option<Box<dyn AudioStream>> {
        let Shape::Audio { rate, channels, .. } = *input else {
            return None;
        };
        let m = machine(p, rate, usize::from(channels), 1.0, 1.0).ok()?;
        table_stream(Arc::new(m), STATE_GRID, input)
    }

    fn examples() -> Vec<AnalysisExample<CompressStateParams>> {
        crate::ops::audio::compress::examples()
            .into_iter()
            // 表を申告しない例（利得だけ・何も変えない）は除く
            .filter(|e| e.params.plain_factor().is_none())
            .map(|e| AnalysisExample {
                name: e.name,
                params: CompressStateParams::of(&e.params),
                input: e.inputs[0].clone(),
            })
            .collect()
    }

    /// 段 2 の実測（docs/editing.md §18.8。5 分・48 kHz ステレオ・ほぼ全体を圧縮する入力の流し解きで、1 フレームあたり
    /// クリーン 30〜34 ns・オプト 31〜39 ns・パンチ 54〜68 ns（独立〜リンク））を下回らないように：
    /// 12 + C·k·(8 + 組が 2 以上なら 2 + 1.5·S) ns / フレーム（C はチャンネルの数、S はサイドチェーンの 2 次の段の数、k は
    /// スタイルの係数 [`SOLVE_STYLE_FACTOR`]）。この値はエディタが手ごとに錠の中で同期に解くかの判定に使う。
    fn solve_ns_per_frame(p: &CompressStateParams, input: &Shape) -> f64 {
        let Shape::Audio { rate, channels, .. } = *input else {
            return crate::analysis::DEFAULT_SOLVE_NS_PER_FRAME;
        };
        let Ok(m) = machine(p, rate, usize::from(channels), 1.0, 1.0) else {
            return crate::analysis::DEFAULT_SOLVE_NS_PER_FRAME;
        };
        let s = sidechain_sections(&p.sidechain, rate).map_or(0, |(s, _)| s.len()) as f64;
        let wide = if m.width() > 1 { 2.0 } else { 0.0 };
        let k = match p.style {
            Style::Clean => SOLVE_STYLE_FACTOR[0],
            Style::Punch => SOLVE_STYLE_FACTOR[1],
            Style::Opto => SOLVE_STYLE_FACTOR[2],
        };
        crate::analysis::DEFAULT_SOLVE_NS_PER_FRAME
            + f64::from(channels) * k * (8.0 + wide + 1.5 * s)
    }

    fn estimate(p: &CompressStateParams, input: &Shape) -> Estimate {
        let Shape::Audio { rate, channels, .. } = *input else {
            return Estimate::default();
        };
        let ch = usize::from(channels);
        match machine(p, rate, ch, 1.0, 1.0) {
            Ok(m) => {
                let w = m.lane_width().max(1);
                table_estimate(
                    STATE_GRID,
                    input,
                    (ch / w) as u64,
                    m.state_len() as u64,
                    m.state_len() as u64,
                )
            }
            Err(_) => Estimate::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::audio::eq::{BandType, band};

    /// 解く手間の見積もりは、段 2 の実測（5 分・48 kHz ステレオの流し解き：クリーン 0.43〜0.49 秒・パンチ 0.77〜0.98 秒・
    /// オプト 0.44〜0.56 秒。独立〜リンク）を 1 フレームあたりに直した値を下回らず、1.3 倍を超えない。
    #[test]
    fn solve_estimates_cover_the_measurements() {
        let frames = 300 * 48_000u64;
        let shape = Shape::Audio {
            rate: 48_000,
            channels: 2,
            frames: crate::shape::Dim::Exact(frames),
        };
        for (style, secs) in [
            (Style::Clean, [0.43, 0.49]),
            (Style::Punch, [0.77, 0.98]),
            (Style::Opto, [0.44, 0.56]),
        ] {
            for (link, s) in [(0.0, secs[0]), (100.0, secs[1])] {
                let p = CompressStateParams::of(&CompressParams {
                    style,
                    link,
                    ..CompressParams::default()
                });
                let measured = s * 1e9 / frames as f64;
                let e = CompressState::solve_ns_per_frame(&p, &shape);
                assert!(
                    e >= measured && e < 1.3 * measured,
                    "{style:?} リンク {link}：見積もり {e} ns・実測 {measured} ns"
                );
            }
        }
    }

    /// mix・出力の利得・パンチの先読み・サイドチェーンの効かない違い（オフ・0 dB のバンド、チャンネルの指定）は表の引数に
    /// 入らない（それを動かしても表を解き直さない）。
    #[test]
    fn ineffective_params_do_not_reach_the_table() {
        let mut off = band(BandType::Bell, 500.0, 6.0, 1.0);
        off.enabled = false;
        let mut side = band(BandType::HighShelf, 6_000.0, 3.0, 0.7);
        let p = |mix: f64, gain: f64, look: f64, side: &Band| CompressParams {
            style: Style::Punch,
            mix,
            gain_db: gain,
            lookahead_ms: look,
            sidechain: vec![
                off.clone(),
                band(BandType::Bell, 2_000.0, 0.0, 2.0),
                side.clone(),
            ],
            ..CompressParams::default()
        };
        let a = CompressStateParams::of(&p(100.0, 0.0, 0.0, &side));
        side.channel = BandChannel::Side;
        assert_eq!(a, CompressStateParams::of(&p(30.0, 6.0, 12.0, &side)));
        assert_eq!(a.lookahead_ms, 0.0);
        assert_eq!(a.sidechain.len(), 1);
        assert_eq!(a.sidechain[0].channel, BandChannel::All);
        // クリーンでは先読みが効く
        let clean = |look| CompressParams {
            lookahead_ms: look,
            ..CompressParams::default()
        };
        assert_ne!(
            CompressStateParams::of(&clean(0.0)),
            CompressStateParams::of(&clean(5.0))
        );
    }
}
