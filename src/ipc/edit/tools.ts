/**
 * エディタの比較表示・選択・ML・マスク・解析・音声ツール IPC ラッパー。
 */

import { commands } from '../generated/edit';
import { unwrap } from '../result';
import type {
  EditAudioAutoTrimSilenceOutcomeDto,
  EditAudioAutoTrimSilenceRequestDto,
  EditCompareViewResultDto,
  EditEqCurveDto,
  EditEqMatchRequestDto,
  EditEqMatchResultDto,
  EditHistogramDto,
  EditHistogramTargetDto,
  EditHorizonDto,
  EditImageCompareDto,
  EditImageViewportDto,
  EditLayerThumbResultDto,
  EditLoopSnapDto,
  EditLoudnessStateDto,
  EditMaskViewResultDto,
  EditMeasureTargetDto,
  EditMlGeneratorDto,
  EditMlRemoveBgTargetDto,
  EditMlSelectOutcomeDto,
  EditMlStepOutcomeDto,
  EditSamPointDto,
  EditSampleDto,
  EditSelectionCombineDto,
  EditSelectionDto,
  EditSelectionOpDto,
  EditSelectionResultDto,
  EditSnapDto,
  EditSpecAverageDto,
  EditSpecAverageRequestDto,
  EditViewportDto,
  JsonValue,
} from './types';

/**
 * 画像エディタの比較表示（M19 段 7。通常 `viewEdit` / `EditSession` とは完全に独立した読み取り専用経路）。
 * タイルは `src/ipc/media.ts` の `editCompareTileUrl` で取得する。
 */
export function compareViewEdit(
  session: string,
  viewport: EditImageViewportDto,
  target: EditImageCompareDto,
): Promise<EditCompareViewResultDto> {
  return unwrap(commands.editCompareView(session, viewport, target));
}

/**
 * 画像エディタの選択範囲を操作する（M21 段 4。`EditSession` は一切変更しない）。
 * タイルは `src/ipc/media.ts` の `editSelectionTileUrl` で取得する。
 */
export function selectionOpEdit(
  session: string,
  op: EditSelectionOpDto,
  viewport: EditImageViewportDto,
): Promise<EditSelectionResultDto> {
  return unwrap(commands.editSelectionOp(session, op, viewport));
}

/** 機械学習で被写体・人物を選択範囲として生成する（M26 段 3。`EditSession` は変更しない）。 */
export function mlSelectEdit(
  session: string,
  generator: EditMlGeneratorDto,
  combine: EditSelectionCombineDto,
  viewport: EditImageViewportDto,
  opId?: number,
): Promise<EditMlSelectOutcomeDto> {
  return unwrap(commands.editMlSelect(session, generator, combine, viewport, opId ?? null));
}

/** Core ML SAM 2.1 tiny によるクリック選択を実行して画面選択範囲へ合成する（M32b-3。`EditSession` は変更しない）。 */
export function mlSamSelectEdit(
  session: string,
  points: EditSamPointDto[],
  combine: EditSelectionCombineDto,
  viewport: EditImageViewportDto,
  opId?: number,
): Promise<EditMlSelectOutcomeDto> {
  return unwrap(commands.editMlSamSelect(session, points, combine, viewport, opId ?? null));
}

/**
 * 進行中の SAM 2.1 クリック選択プロンプトセッションを終了する（M32b-3 H1）。
 * `restoreBase === true` で開始前の基準選択 `S0` へ復元し、`false` で確定済み選択を保ったまま閉じる。
 */
export function mlSamEndEdit(
  session: string,
  restoreBase: boolean,
  viewport: EditImageViewportDto,
): Promise<EditSelectionDto> {
  return unwrap(commands.editMlSamEnd(session, restoreBase, viewport));
}

/** 機械学習で背景を非破壊マスクとして 1 操作で削除する（M26 段 3）。 */
export function mlRemoveBackgroundEdit(
  session: string,
  target: EditMlRemoveBgTargetDto,
  viewport: EditImageViewportDto,
  generator?: EditMlGeneratorDto,
  opId?: number,
): Promise<EditMlStepOutcomeDto> {
  return unwrap(
    commands.editMlRemoveBackground(session, target, viewport, generator ?? null, opId ?? null),
  );
}

/** 上流変更で古くなった ML 由来マスクを同じ生成器で 1 操作で作り直す（M26 段 3）。 */
export function mlRegenerateMaskEdit(
  session: string,
  layer: number,
  viewport: EditImageViewportDto,
  opId?: number,
): Promise<EditMlStepOutcomeDto> {
  return unwrap(commands.editMlRegenerateMask(session, layer, viewport, opId ?? null));
}

/** 選択範囲を Core ML LaMa512 で内容に応じて修復し、非破壊パッチレイヤーとして 1 操作で重ねる（M32b-2）。 */
export function mlInpaintEdit(
  session: string,
  viewport: EditImageViewportDto,
  opId?: number,
): Promise<EditMlStepOutcomeDto> {
  return unwrap(commands.editMlInpaint(session, viewport, opId ?? null));
}

/** 上流変更で古くなった Core ML LaMa512 修復パッチを同じ領域から 1 操作で作り直す（M32b-2）。 */
export function mlRegeneratePatchEdit(
  session: string,
  layer: number,
  viewport: EditImageViewportDto,
  opId?: number,
): Promise<EditMlStepOutcomeDto> {
  return unwrap(commands.editMlRegeneratePatch(session, layer, viewport, opId ?? null));
}

/** 実行中の機械学習マスク生成を中止する（実行中でなければ false。M26 段 3）。`opId` 指定時は一致する操作のみ中止する。 */
export function cancelMlEdit(session: string, opId?: number): Promise<boolean> {
  return unwrap(commands.editCancelMl(session, opId ?? null));
}

/**
 * 確定済みマスク付き操作のマスクブランチプレビューを用意する（M21 段 4・段 6）。
 * タイルは `src/ipc/media.ts` の `editMaskTileUrl` で取得する。
 */
export function maskViewEdit(
  session: string,
  node: number,
  viewport: EditImageViewportDto,
): Promise<EditMaskViewResultDto> {
  return unwrap(commands.editMaskView(session, node, viewport));
}

/**
 * レイヤーサムネイル（長辺 96 px 目標の最も粗いレベル）を用意する（M22 段 2）。
 * タイルは `src/ipc/media.ts` の `editLayerTileUrl` で取得する。
 */
export function layerThumbEdit(session: string, node: number): Promise<EditLayerThumbResultDto> {
  return unwrap(commands.editLayerThumb(session, node));
}

/** スポイト：今の rev の等倍の 1 画素（キャンバスの座標）。画像の外は null。 */
export function sampleEdit(
  session: string,
  frame: number,
  x: number,
  y: number,
): Promise<EditSampleDto | null> {
  return unwrap(commands.editSample(session, frame, x, y));
}

/**
 * 表示用ヒストグラム（M19 段 5・段 7）：今の rev の出力全体（または指定ノードの入力 0 全体）を長辺 ≥ 512 px の最も粗いレベルで
 * 描いて数える。進行中の表示は止めず、新しい要求に取って代わられたら null。
 */
export function histogramEdit(
  session: string,
  frame = 0,
  target: EditHistogramTargetDto | null = null,
): Promise<EditHistogramDto | null> {
  return unwrap(commands.editHistogram(session, frame, target));
}

/**
 * `image.rotate` ノードの入力 0 から水平線の補正角（時計回り正の度）を提案する（M19 段 7。Vision `VNDetectHorizonRequest`）。
 * 見つからなければ null。文書自体は変更しない。
 */
export function detectHorizonEdit(
  session: string,
  node: number,
  frame = 0,
): Promise<EditHorizonDto | null> {
  return unwrap(commands.editDetectHorizon(session, node, frame));
}

/**
 * 音声のゼロ交差に寄せる（M13）：今の rev の出力のフレーム `frame` から `radius` フレームの中で、いちばん近いゼロ交差。
 * 見つからなければ要求した位置（`found` が偽）。
 */
export function snapEdit(session: string, frame: number, radius: number): Promise<EditSnapDto> {
  return unwrap(commands.editSnap(session, frame, radius));
}

/** 相互相関とゼロ交差でシームレスなループ点を探索する（M34b）。 */
export function findLoopPointsEdit(
  session: string,
  start: number,
  end: number,
  radiusFrames: number | null = null,
): Promise<EditLoopSnapDto> {
  return unwrap(commands.editFindLoopPoints(session, start, end, radiusFrames));
}

/**
 * 音声エディタの 1 クリック無音自動トリム（M27 段 3）：現在の出力へストリームの `audio.silence` v1 を流し、
 * 前後の無音を `Dim::Exact` な `audio.trim` 1 操作として確定する。
 */
export function autoTrimAudioSilenceEdit(
  session: string,
  viewport: EditViewportDto,
  request: EditAudioAutoTrimSilenceRequestDto | null = null,
): Promise<EditAudioAutoTrimSilenceOutcomeDto> {
  return unwrap(commands.editAudioAutoTrimSilence(session, request, viewport));
}

/**
 * イコライザの曲線（M17 段 2）：`audio.eq` の引数とレート・チャンネルの数で、`points` 点（2〜2,048）の対数の格子（20 Hz〜
 * ナイキスト）のバンドごと・合成の利得（dB）と係数。
 */
export function eqCurve(
  params: JsonValue,
  rate: number,
  channels: number,
  points: number,
): Promise<EditEqCurveDto> {
  return unwrap(commands.editEqCurve({ params, rate, channels, points }));
}

/**
 * EQ マッチ（M34a）：現在の音声（または指定 `audio.eq` ノードの入力）とリファレンス音声から、
 * 1/3 オクターブ平滑化差分と `audio.eq` v2 に適用可能なバンド列・プレビュー曲線を計算する。
 */
export function computeEqMatch(
  session: string,
  request: EditEqMatchRequestDto,
): Promise<EditEqMatchResultDto> {
  return unwrap(commands.editEqMatchCompute(session, request));
}

/** 進行中の EQ マッチ計算を即時中止する（ダイアログ閉鎖・アンマウント時。M34a）。 */
export function cancelEqMatch(session: string): Promise<boolean> {
  return unwrap(commands.editEqMatchCancel(session));
}

/**
 * 音声のラウドネスを計測する（M13）：今の rev の出力（量子化のあと）の積分ラウドネス・LRA・トゥルーピーク。
 * 長い音声はバックグラウンド処理で計測する（`measuring`）。
 */
export function measureEdit(
  session: string,
  target: EditMeasureTargetDto | null = null,
): Promise<EditLoudnessStateDto> {
  return unwrap(commands.editMeasure(session, target));
}

/**
 * スペクトルの区間の平均と最大（M17 段 4。`kura-spec/1`）：今の rev の出力の区間（出力のフレーム）の帯域ごとの平均（パワーの
 * 領域）と最大（dB）。
 */
export function specAverageEdit(
  session: string,
  request: EditSpecAverageRequestDto,
): Promise<EditSpecAverageDto> {
  return unwrap(commands.editSpecAverage(session, request));
}
