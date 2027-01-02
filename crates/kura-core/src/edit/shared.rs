//! 一括加工（`batch`）とエディタ実行層（`kura-editor-runtime`）が共有する
//! `kura-core` 側ヘルパ（無音ストリーム走査・ML 色空間解決・RGBA8 変換。ADR-301）。

use kura_edit_contract::{MEASURE_WINDOW_CHUNKS, TrimDecision, decide_trim};
use kura_engine::analysis::audio::silence::{SilenceAnalysis, SilenceReport};
use kura_engine::analysis::output::json_from_canonical;
use kura_engine::analysis::stream::AnalysisFan;
use kura_engine::analysis::{Analysis, AnalysisRequest};
use kura_engine::audio::source::read_through;
use kura_engine::audio::stream::{AudioSink, StreamEnd, StreamInfo};
use kura_engine::doc::WorkingColorSpace;
use kura_engine::imaging::convert::for_each_rgba8_key;
use kura_engine::imaging::icc;
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::{Area, Spans};
use kura_engine::value::{AUDIO_CHUNK, AudioMeta, Image};
use kura_engine::{EngineError, Monitor};

use crate::edit::EngineRuntime;
use crate::edit::error::EditorError;
use crate::ml_worker::MlColorSpace;

/// 窓ごとの `stream_audio` 出力を `AnalysisFan` へ流し込むシンク。
pub struct SilenceFanFeed<'a> {
    pub fan: &'a mut AnalysisFan,
    pub meta: &'a mut Option<AudioMeta>,
}

impl AudioSink for SilenceFanFeed<'_> {
    fn begin(&mut self, info: &StreamInfo) -> Result<(), EngineError> {
        if self.meta.is_none() {
            *self.meta = Some(info.meta.clone());
        }
        Ok(())
    }

    fn feed(
        &mut self,
        start: u64,
        planes: &[&[f32]],
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        self.fan.feed(start, planes, mon)
    }

    fn finish(&mut self) -> Result<(), EngineError> {
        Ok(())
    }
}

/// 一括加工などの非対話経路向けに、`audio.silence` v1 を有界な窓（[`MEASURE_WINDOW_CHUNKS`] チャンク）で
/// 流し走査して [`TrimDecision`] を返す（M32a。`Class::Bulk` 予算・`read_through`・`mon` 中断対応）。
#[allow(clippy::too_many_arguments)]
pub fn scan_silence_bulk(
    runtime: &EngineRuntime,
    plan: &kura_engine::render::Plan,
    inputs: &std::collections::BTreeMap<
        kura_engine::doc::InputId,
        kura_engine::render::cache::FingerprintedInput,
    >,
    cache: &mut kura_engine::render::cache::NodeCache,
    output: kura_engine::doc::OutputId,
    full: &kura_engine::Shape,
    rate: u32,
    total_frames: u64,
    threshold_db: f64,
    min_ms: u32,
    pad_ms: u32,
    resident_bytes: u64,
    mon: &dyn Monitor,
) -> std::result::Result<TrimDecision, EngineError> {
    if total_frames == 0 {
        return Ok(TrimDecision::AllSilent);
    }
    let req = AnalysisRequest {
        id: SilenceAnalysis::ID.into(),
        v: Some(SilenceAnalysis::VERSION),
        params: serde_json::json!({ "thresholdDb": threshold_db }),
    };
    let mut fan = runtime.bulk(|e| e.analyze_stream(std::slice::from_ref(&req), full));
    let c = AUDIO_CHUNK as u64;
    let window_frames = MEASURE_WINDOW_CHUNKS.saturating_mul(c);
    let mut pos = 0u64;
    let mut meta: Option<AudioMeta> = None;
    while pos < total_frames {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let next = pos.saturating_add(window_frames).min(total_frames);
        let spans = Spans::one(pos, next);
        let spec = EstimateSpec::new(runtime.bulk_threads() as u64)
            .all_inputs(
                plan,
                Source::Lazy {
                    resident: resident_bytes,
                },
            )
            .area(output, Area::samples(spans.clone()));
        let est = runtime.bulk(|e| e.estimate(plan, &spec, None))?;
        let need = est.peak.max(resident_bytes);
        let _lease = runtime
            .budget()
            .acquire(need, kura_engine::budget::Class::Bulk, mon)?;
        let mut feed = SilenceFanFeed {
            fan: &mut fan,
            meta: &mut meta,
        };
        read_through(|| {
            runtime
                .bulk(|e| e.stream_audio(plan, inputs, cache, output, Some(&spans), &mut feed, mon))
        })?;
        pos = next;
    }
    fan.set_end(&StreamEnd {
        frames: total_frames,
        meta: meta.unwrap_or_default(),
    });
    let report = runtime
        .bulk(|_| fan.finish(mon))
        .into_iter()
        .next()
        .ok_or_else(|| EngineError::Internal("無音の解析結果がありません".into()))?
        .and_then(|analyzed| json_from_canonical::<SilenceReport>(&analyzed.output))?;
    Ok(decide_trim(&report, rate, min_ms, pad_ms))
}

/// 作業色空間と画像の ICC からワーカーへ渡す [`MlColorSpace`] を決める（docs/editing.md §26.1）。
pub fn resolve_ml_color_space(working: Option<WorkingColorSpace>, img: &Image) -> MlColorSpace {
    match working {
        Some(WorkingColorSpace::DisplayP3) => MlColorSpace::DisplayP3,
        Some(WorkingColorSpace::Srgb) => MlColorSpace::Srgb,
        None => {
            if img
                .meta
                .icc
                .as_deref()
                .is_some_and(|b| icc::is_display_p3(b))
            {
                MlColorSpace::DisplayP3
            } else {
                MlColorSpace::Srgb
            }
        }
    }
}

/// 任意の 9 画素形式 [`Image`] を、Core ML LaMa512 受け渡し用のストレート `Rgba8`
/// （行詰め `w * h * 4` バイト、`a == 0` は `[0, 0, 0, 0]`）へ変換する。
pub fn image_to_straight_rgba8(img: &Image) -> Result<Vec<u8>, EditorError> {
    let w = img.px.width();
    let h = img.px.height();
    let total = usize::try_from(u64::from(w) * u64::from(h) * 4)
        .map_err(|_| EditorError::TooLarge("入力画像が大きすぎます".into()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| EditorError::TooLarge("入力画像用のメモリを確保できません".into()))?;
    out.resize(total, 0);
    let fmt = img.px.format();
    let palette = img.px.palette().map(|p| p.colors.as_slice());
    let w_usize = w as usize;
    for ty in 0..img.px.tiles_y() {
        for tx in 0..img.px.tiles_x() {
            let rect = img.px.tile_rect(tx, ty);
            let bytes = img.px.tile(tx, ty);
            let tw = rect.w as usize;
            let ox = rect.x as usize;
            let oy = rect.y as usize;
            let mut idx = 0usize;
            for_each_rgba8_key(fmt, palette, bytes, |key| {
                let [r, g, b, a] = key.to_be_bytes();
                let lx = idx % tw;
                let ly = idx / tw;
                idx += 1;
                if a > 0 {
                    let dst = ((oy + ly) * w_usize + (ox + lx)) * 4;
                    out[dst] = r;
                    out[dst + 1] = g;
                    out[dst + 2] = b;
                    out[dst + 3] = a;
                }
                true
            })
            .map_err(|e| EditorError::from_engine("入力画像を RGBA8 へ変換できません", e))?;
        }
    }
    Ok(out)
}
