//! メモリの見積もりの煙のテスト（docs/editing.md §12・NFR-17。段 10）。固定の小さな入力で、読む・描く・書くの通しを
//! 子プロセスで回し、`/usr/bin/time -l` の peak memory footprint から基準（同じ子で、ファイルに触れる前に終えるもの）を引いた量が、
//! エンジンの見積もり（`Engine::estimate`）× 1.25 ＋ 4 MiB 以下であることを確認する。読む段だけの量も、読む段の見積もりと
//! 照合する。コーデック・操作の作業領域の倍率が実装の変更で通知なしに足りなくなるのを、macOS の CI で捕まえる（倍率そのものの
//! 実測と大きな入力は bench edit）。
//!
//! M13 段 1 のケース `audio-60min-step`（60 分の合成のソースの音声に 1 操作。E41 の実測）は重いので、別のテスト
//! `audio_60min_step_stays_within_n`（`#[ignore]`。`--release` で回す）にした。判定は N（ソースの LRU の上限 ＋ 64 MiB）と、範囲の
//! 描画の見積もり（＋ キャッシュが数えるソースの LRU）× 1.25 ＋ 4 MiB。
//!
//! M13 段 2 のケース `audio-60min-analyze`（60 分・48 kHz ステレオの 16 ビットの WAV をストリーミングで解析する。値を持たない）も重いので、
//! 別のテスト `audio_60min_analyze_stays_within_n`（`#[ignore]`。`--release` で回す）にした。判定は N（96 MiB）と、解析のジョブの
//! 見積もり（`kura_core::analysis::job::estimate_stream`）× 1.25 ＋ 4 MiB。
//!
//! M13 段 3 のケース `audio-60min-save`（60 分の合成のソースの音声を FLAC・ogg q5・WAV にストリーミングで書く。値も書いたバイト列も持たない）も
//! 重いので、別のテスト `audio_60min_save_stays_within_n`（`#[ignore]`。`--release` で回す）にした。判定は N（ソースの LRU の上限 ＋
//! 128 MiB）と、保存の見積もり（`EstimateSpec::stream`）× 1.25 ＋ 4 MiB。
//!
//! M13 段 4C のケース `audio-editor-60min`（60 分・48 kHz ステレオの 16 ビットの WAV をアプリの取り込みのジョブでライブラリに
//! 入れ、kura-core のエディタで区間の表示で開いて gain・fade・trim の終わり・ループ点の編集操作を適用し、バックグラウンド処理を済ませる）も重いので、
//! 別のテスト `audio_editor_60min_stays_within_n`（`#[ignore]`。`--release` で回す）にした。判定は N（保存の N ＋ 保持量の
//! 上限 70 MiB）と、エディタの見積もり（キャッシュ ＋ 確保の見積もりのピーク ＋ 保持量）× 1.25 ＋ 4 MiB。
//!
//! M17 段 9：小さいケースに最小位相のイコライザ（状態の表の経路）の `wav-eq-minimum-flac` を足した。重いケースは、60 分の保存の
//! 文書の正規化の前に 8 段のイコライザ（最小位相・直線位相）を挟んだ `audio_60min_eq_save_stays_within_n`（判定は保存と同じ）と、
//! 60 分のエディタの通しのあとにイコライザを足してストリーミングで求解し、アナライザのタイルとスペクトログラムの全体をすべて要求し終える
//! `audio_editor_60min_eq_stays_within_n`（判定はエディタと同じで、N と保持量の上限にスペクトルのストア 16 MiB を足す。
//! 保持量は 86 MiB 以下。ADR-241）。どれも `#[ignore]`。`--release` で回す。
//!
//! M18 段 3：小さいケースにリミッター（状態の表の経路と、確認して修正する段の列）の `wav-limit-flac` を足した。
//! M18 段 4：動く EQ（係数のキャッシュ。`audio.eq` v2）の `wav-eq-dynamic-flac` を足した。
//! M18 段 6：コンプ（パンチ・M/S・サイドチェーン）の `wav-compress-flac` を足した。重いケースは、60 分のエディタの通しのあとに
//! コンプを足して圧縮量のレベルをすべて要求し終える `audio-editor-60min-dyn` と、10 秒の WAV 1,000 件にレシピ「コンプ → リミッター」を
//! かける一括の `batch_audio_1000_stays_within_the_budget`（ふだんは回さない）。
//!
//! 子プロセスは、このテストのバイナリ自身を `--exact mem_smoke::tests::child --ignored` で起こす（環境変数でケースと段を
//! 渡す）。`/usr/bin/time -l` がない・peak memory footprint を出さない環境（Linux）では確認せずに通す（CI の Linux の job は
//! kura-devtools を回さない）。

#[cfg(test)]
mod audio;
#[cfg(test)]
mod batch;
#[cfg(test)]
mod harness;
#[cfg(test)]
mod image_basic;
#[cfg(test)]
mod image_mask_color;
#[cfg(test)]
mod m23_paint;
#[cfg(test)]
mod m24_transform;
#[cfg(test)]
mod m25_text_shapes;
#[cfg(test)]
mod m26_ml;
#[cfg(test)]
mod psd;

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "peak_stays_within_the_estimate が子プロセスとして起動する"]
    fn child() {
        super::harness::child();
    }

    #[test]
    fn peak_stays_within_the_estimate() {
        super::image_basic::peak_stays_within_the_estimate();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_blur250_stays_within_the_estimate() {
        super::image_basic::photo_24mp_blur250_stays_within_the_estimate();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_rotate_stays_within_the_estimate() {
        super::image_basic::photo_24mp_rotate_stays_within_the_estimate();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_multilayer_stays_within_the_estimate() {
        super::image_basic::photo_24mp_multilayer_stays_within_the_estimate();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_mask_stage1_stays_within_the_estimate() {
        super::image_mask_color::photo_24mp_mask_stage1_stays_within_the_estimate();
    }

    #[test]
    #[ignore = "photo_24mp_multilayer_color_fixed_stays_within_the_estimate が子プロセスとして起動する"]
    fn multilayer_color_fixed_child() {
        super::image_mask_color::multilayer_color_fixed_child();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_multilayer_color_fixed_stays_within_the_estimate() {
        super::image_mask_color::photo_24mp_multilayer_color_fixed_stays_within_the_estimate();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_multilayer_editor_reserved_check() {
        super::image_mask_color::photo_24mp_multilayer_editor_reserved_check();
    }

    #[test]
    #[ignore = "audio_60min_step_stays_within_n が子プロセスとして起動する"]
    fn audio_child() {
        super::audio::audio_child();
    }

    #[test]
    #[ignore = "audio_60min_analyze_stays_within_n・held_pictures_analyze_within_estimate が子プロセスとして起動する"]
    fn analyze_child() {
        super::audio::analyze_child();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_60min_analyze_stays_within_n() {
        super::audio::audio_60min_analyze_stays_within_n();
    }

    #[test]
    fn held_pictures_analyze_within_estimate() {
        super::audio::held_pictures_analyze_within_estimate();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_60min_step_stays_within_n() {
        super::audio::audio_60min_step_stays_within_n();
    }

    #[test]
    #[ignore = "audio_60min_save_stays_within_n が子プロセスとして起動する"]
    fn save_child() {
        super::audio::save_child();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_60min_save_stays_within_n() {
        super::audio::audio_60min_save_stays_within_n();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_60min_eq_save_stays_within_n() {
        super::audio::audio_60min_eq_save_stays_within_n();
    }

    #[test]
    #[ignore = "audio_60min_loop_crossfade_save_stays_within_n が子プロセスとして起動する"]
    fn loop_crossfade_child() {
        super::audio::loop_crossfade_child();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_60min_loop_crossfade_save_stays_within_n() {
        super::audio::audio_60min_loop_crossfade_save_stays_within_n();
    }

    #[test]
    #[ignore = "audio_editor_60min_stays_within_n・audio_editor_60min_eq_stays_within_n・audio_editor_60min_dyn_stays_within_n が子プロセスとして起動する"]
    fn editor_child() {
        super::audio::editor_child();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_editor_60min_stays_within_n() {
        super::audio::audio_editor_60min_stays_within_n();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_editor_60min_eq_stays_within_n() {
        super::audio::audio_editor_60min_eq_stays_within_n();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_editor_60min_dyn_stays_within_n() {
        super::audio::audio_editor_60min_dyn_stays_within_n();
    }

    #[test]
    #[ignore = "batch_1000_stays_within_the_budget・batch_audio_1000_stays_within_the_budget が子プロセスとして起動する"]
    fn batch_child() {
        super::batch::batch_child();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn batch_1000_stays_within_the_budget() {
        super::batch::batch_1000_stays_within_the_budget();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn batch_audio_1000_stays_within_the_budget() {
        super::batch::batch_audio_1000_stays_within_the_budget();
    }

    #[test]
    fn psd_export_small_smoke() {
        super::psd::psd_export_small_smoke();
    }

    #[test]
    #[ignore = "psd_export_24mp_multilayer_stays_within_budget が子プロセスとして起動する"]
    fn psd_export_child() {
        super::psd::psd_export_child();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn psd_export_24mp_multilayer_stays_within_budget() {
        super::psd::psd_export_24mp_multilayer_stays_within_budget();
    }

    #[test]
    fn psd_read_small_smoke() {
        super::psd::psd_read_small_smoke();
    }

    #[test]
    #[ignore = "psd_read_24mp_multilayer_stays_within_budget が子プロセスとして起動する"]
    fn psd_read_child() {
        super::psd::psd_read_child();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn psd_read_24mp_multilayer_stays_within_budget() {
        super::psd::psd_read_24mp_multilayer_stays_within_budget();
    }

    #[test]
    #[ignore = "利用者目視確認用サンプル PSD 出力（notes.local/m22-verify-sample/）"]
    fn generate_m22_verify_sample() {
        super::psd::generate_m22_verify_sample();
    }

    #[test]
    fn m23_brush_heal_editor_small_smoke() {
        super::m23_paint::m23_brush_heal_editor_small_smoke();
    }

    #[test]
    #[ignore = "photo_24mp_m23_brush_and_heal_stays_within_budget が子プロセスとして起動する"]
    fn m23_brush_heal_child() {
        super::m23_paint::m23_brush_heal_child();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_m23_brush_and_heal_stays_within_budget() {
        super::m23_paint::photo_24mp_m23_brush_and_heal_stays_within_budget();
    }

    #[test]
    fn m24_transform_small_smoke() {
        super::m24_transform::m24_transform_small_smoke();
    }

    #[test]
    #[ignore = "photo_24mp_m24_transform_stays_within_budget が子プロセスとして起動する"]
    fn m24_transform_child() {
        super::m24_transform::m24_transform_child();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_m24_transform_stays_within_budget() {
        super::m24_transform::photo_24mp_m24_transform_stays_within_budget();
    }

    #[test]
    fn m25_text_shapes_small_smoke() {
        super::m25_text_shapes::m25_text_shapes_small_smoke();
    }

    #[test]
    #[ignore = "photo_24mp_m25_text_shapes_stays_within_budget が子プロセスとして起動する"]
    fn m25_text_shapes_child() {
        super::m25_text_shapes::m25_text_shapes_child();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_m25_text_shapes_stays_within_budget() {
        super::m25_text_shapes::photo_24mp_m25_text_shapes_stays_within_budget();
    }

    #[test]
    fn m26_ml_subject_small_smoke() {
        super::m26_ml::m26_ml_subject_small_smoke();
    }

    #[test]
    #[ignore = "photo_24mp_m26_ml_subject_stays_within_budget が子プロセスとして起動する"]
    fn m26_ml_subject_child() {
        super::m26_ml::m26_ml_subject_child();
    }

    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_m26_ml_subject_stays_within_budget() {
        super::m26_ml::photo_24mp_m26_ml_subject_stays_within_budget();
    }
}
