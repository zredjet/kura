/**
 * 画像エディタのセッション（M12。docs/editing.md §12.8・§12.12・§12.13、docs/architecture.md §3）。
 *
 * - 開く（`openEdit`）→ 編集操作（`stepEdit`）・表示だけ（`viewEdit`）→ 閉じる（`closeEdit`）。表示のタイルは IPC で送らず、
 *   `src/ipc/media.ts` の `editTileUrl` で kura:// から読む（変わったタイルだけを、結果の今の rev・レベルで）。
 * - レベルは Rust が決める（フロントは表示する範囲・倍率 × DPR を送るだけ）。
 * - 操作のカタログは bindings の定数 `EDIT_OPS`（表示の条件は `schema.params[].visible`・`hidden`）。
 */

import {
  commands,
  EDIT_OPS,
  EQ_LIMITS,
  type CommitMode,
  type EditAudioAutoTrimSilenceOutcomeDto_Serialize,
  type EditAudioAutoTrimSilenceRequestDto,
  type EditAudioLengthDto,
  type EditAudioMarksDto,
  type EditAudioNodeDto,
  type EditAudioSourceDto,
  type EditAudioViewDto,
  type EditAudioViewportDto,
  type EditChainTargetDto,
  type EditChangedDto,
  type EditColorSpaceDto,
  type EditCompareMappingDto,
  type EditCompareViewResultDto,
  type EditDocDeltaDto_Serialize,
  type EditDraftDto,
  type EditEqCurveDto,
  type EditEqFirDto,
  type EditEqMatchReferenceDto,
  type EditEqMatchRequestDto,
  type EditEqMatchResultDto,
  type EditFixedRectDto,
  type EditFormatsDto,
  type EditFrameDto,
  type EditHandleDto,
  type EditHandleModeDto,
  type EditHistogramDto,
  type EditHistogramTargetDto,
  type EditHorizonDto,
  type EditImageCompareDto,
  type EditImageCompareViewDto,
  type EditImageNodeInfoDto,
  type EditImageViewDto,
  type EditImageViewportDto,
  type EditLayerImportWarningDto,
  type EditLayerInterpolationDto,
  type EditLayerKindDto,
  type EditLayerMaskInitDto,
  type EditLayerModeDto,
  type EditLayerResizeSpecDto,
  type EditLayerSummaryDto,
  type EditLayerThumbDto,
  type EditLayerThumbResultDto,
  type EditLayerTreeDto,
  type EditLiquifyEdgeDto,
  type EditLoopSnapDto,
  type EditLoudnessDto,
  type EditLoudnessStateDto,
  type EditLutExportCheckDto,
  type EditLutExportedDto,
  type EditMaskFillBlendDto,
  type EditMaskViewDto,
  type EditMaskViewResultDto,
  type EditMeasureTargetDto,
  type EditMarkerDto,
  type EditMlGeneratorDto,
  type EditMlRemoveBgTargetDto,
  type EditMlSelectOutcomeDto,
  type EditMlStepOutcomeDto_Serialize,
  type EditNodeDto,
  type EditOpenedDto_Serialize,
  type EditOutsideFillDto,
  type EditPaintTargetDto,
  type EditPeaksInfoDto,
  type EditPerspectiveModeDto,
  type EditPointDto,
  type EditProblemDto,
  type EditPsdExportedDto,
  type EditRectDto,
  type EditRotateCanvasDto,
  type EditSamPointDto,
  type EditSampleDto,
  type EditSaveModeDto,
  type EditSaveStartedDto_Serialize,
  type EditSelectionCombineDto,
  type EditSelectionConnectivityDto,
  type EditSelectionDto,
  type EditSelectionFillRuleDto,
  type EditSelectionOpDto,
  type EditSelectionRefineDto,
  type EditSelectionResultDto,
  type EditSelectionShapeKindDto,
  type EditSnapDto,
  type EditSourceDto,
  type EditSourcePieceDto,
  type EditSpanDto,
  type EditSpansChangeDto,
  type EditSpecAverageDto,
  type EditSpecAveragePhaseDto,
  type EditSpecAverageRequestDto,
  type EditSpecAverageStatusDto,
  type EditSpecChannelDto,
  type EditSpecPortDto,
  type EditSpecRequestDto,
  type EditSpecSideDto,
  type EditSpectroChannelsDto,
  type EditDbRangeDto,
  type EditDynamicsDto,
  type EditDynamicsRequestDto,
  type EditSeriesSignalDto,
  type EditSeriesSlotDto,
  type EditSpectroDto,
  type EditSpectroRequestDto,
  type EditStatusDto,
  type EditStepDto_Deserialize,
  type EditStepResultDto_Serialize,
  type EditTransformCanvasDto,
  type EditUnmanagedColorProfileDto,
  type EditVersionDto,
  type EditPendingSaveDto,
  type EditViewDto,
  type EditViewOutcomeDto,
  type EditViewportDto,
  type EditWarpFilterDto,
  type EditWritableFormatDto,
  type Edit_Deserialize,
  type FormatChoice,
  type Issue,
  type IssueCode,
  type JsonValue,
  type OpDescriptor,
  type OutputSpec_Serialize,
  type ParamKind,
  type ParamSpec,
  type PortRef,
  type Unit,
  type ValueKind,
} from './bindings';
import { unwrap } from './result';

export { EDIT_OPS, EQ_LIMITS };

/**
 * 操作のカタログ（`EDIT_OPS` を型の付いた配列として読む。`as const` の定数は読み取り専用の字面の型なので、引数パネルが
 * 汎用に扱えるよう記述の型にする）。
 */
export const EDIT_CATALOG: readonly OpDescriptor[] = EDIT_OPS as unknown as readonly OpDescriptor[];

export type {
  CommitMode,
  EditAudioAutoTrimSilenceRequestDto,
  EditEqCurveDto,
  EditEqFirDto,
  EditEqMatchReferenceDto,
  EditEqMatchRequestDto,
  EditEqMatchResultDto,
  EditFixedRectDto,
  EditAudioLengthDto,
  EditAudioMarksDto,
  EditAudioNodeDto,
  EditAudioSourceDto,
  EditAudioViewDto,
  EditAudioViewportDto,
  EditChainTargetDto,
  EditChangedDto,
  EditColorSpaceDto,
  EditCompareMappingDto,
  EditCompareViewResultDto,
  EditDraftDto,
  EditFormatsDto,
  EditFrameDto,
  EditHandleDto,
  EditHandleModeDto,
  EditHistogramDto,
  EditHistogramTargetDto,
  EditHorizonDto,
  EditImageCompareDto,
  EditImageCompareViewDto,
  EditImageNodeInfoDto,
  EditImageViewDto,
  EditImageViewportDto,
  EditLayerImportWarningDto,
  EditLayerInterpolationDto,
  EditLayerKindDto,
  EditLayerMaskInitDto,
  EditLayerModeDto,
  EditLayerResizeSpecDto,
  EditLayerSummaryDto,
  EditLayerThumbDto,
  EditLayerThumbResultDto,
  EditLayerTreeDto,
  EditLiquifyEdgeDto,
  EditLoudnessDto,
  EditLoudnessStateDto,
  EditLutExportCheckDto,
  EditLutExportedDto,
  EditMaskFillBlendDto,
  EditMaskViewDto,
  EditMaskViewResultDto,
  EditMeasureTargetDto,
  EditMarkerDto,
  EditMlGeneratorDto,
  EditMlRemoveBgTargetDto,
  EditMlSelectOutcomeDto,
  EditNodeDto,
  EditOutsideFillDto,
  EditPaintTargetDto,
  EditPeaksInfoDto,
  EditPerspectiveModeDto,
  EditPointDto,
  EditProblemDto,
  EditPsdExportedDto,
  EditRectDto,
  EditRotateCanvasDto,
  EditSamPointDto,
  EditSampleDto,
  EditSaveModeDto,
  EditSelectionCombineDto,
  EditSelectionConnectivityDto,
  EditSelectionDto,
  EditSelectionFillRuleDto,
  EditSelectionOpDto,
  EditSelectionRefineDto,
  EditSelectionResultDto,
  EditSelectionShapeKindDto,
  EditSnapDto,
  EditSourceDto,
  EditSourcePieceDto,
  EditSpanDto,
  EditSpansChangeDto,
  EditSpecAverageDto,
  EditSpecAveragePhaseDto,
  EditSpecAverageRequestDto,
  EditSpecAverageStatusDto,
  EditSpecChannelDto,
  EditSpecPortDto,
  EditSpecRequestDto,
  EditSpecSideDto,
  EditSpectroChannelsDto,
  EditDbRangeDto,
  EditDynamicsDto,
  EditDynamicsRequestDto,
  EditSeriesSignalDto,
  EditSeriesSlotDto,
  EditSpectroDto,
  EditSpectroRequestDto,
  EditStatusDto,
  EditTransformCanvasDto,
  EditUnmanagedColorProfileDto,
  EditVersionDto,
  EditPendingSaveDto,
  EditViewDto,
  EditViewOutcomeDto,
  EditViewportDto,
  EditWarpFilterDto,
  EditWritableFormatDto,
  FormatChoice,
  Issue,
  IssueCode,
  JsonValue,
  OpDescriptor,
  ParamKind,
  ParamSpec,
  PortRef,
  Unit,
  ValueKind,
};

/** 画像の表示の要求（`type: 'image'`）。 */
export type EditImageViewport = Extract<EditViewportDto, { type: 'image' }>;
/** 音声の表示の要求（`type: 'audio'`）。 */
export type EditAudioViewport = Extract<EditViewportDto, { type: 'audio' }>;
/** 画像の表示した結果（`type: 'image'`）。 */
export type EditImageView = Extract<EditViewDto, { type: 'image' }>;
/** 音声の表示した結果（`type: 'audio'`）。 */
export type EditAudioView = Extract<EditViewDto, { type: 'audio' }>;

/** 文書の出力（Rust が返す形）。 */
export type OutputSpec = OutputSpec_Serialize;
/** 文書への変更 1 つ（フロントが送る形）。 */
export type EditDto = Edit_Deserialize;

/** 開いた結果（Rust が返す形）。 */
export type EditOpenedDto = EditOpenedDto_Serialize;
/** 編集操作と表示の結果（Rust が返す形）。 */
export type EditStepResultDto = EditStepResultDto_Serialize;
/** 音声無音自動トリムの結果（Rust が返す形。M27 段 3）。 */
export type EditAudioAutoTrimSilenceOutcomeDto = EditAudioAutoTrimSilenceOutcomeDto_Serialize;
/** ML 非破壊背景削除／マスク作り直しの結果（Rust が返す形。M26 段 3）。 */
export type EditMlStepOutcomeDto = EditMlStepOutcomeDto_Serialize;
/** 文書の差分（Rust が返す形）。 */
export type EditDocDeltaDto = EditDocDeltaDto_Serialize;
/** 保存を投入した結果（Rust が返す形）。 */
export type EditSaveStartedDto = EditSaveStartedDto_Serialize;
/** 編集操作 1 つ（フロントが送る形）。 */
export type EditStepDto = EditStepDto_Deserialize;
/** 出力の形式の指定（保存）。 */
export type EditFormatChoice = Parameters<typeof commands.editSave>[2];

/**
 * エディタを開く（前のエディタは閉じる）。`fromDraft` が真で下書きがあれば下書きの文書で開く。
 * `flattenLayers` が真なら PSD / 1 コマ Aseprite をレイヤー展開せず合成済み 1 枚画像として開く（M22 段 3）。
 */
export function openEdit(
  itemId: number,
  viewport: EditViewportDto,
  fromDraft: boolean | null = null,
  flattenLayers: boolean | null = null,
): Promise<EditOpenedDto> {
  return unwrap(commands.editOpen(itemId, viewport, fromDraft, flattenLayers));
}

/**
 * レシピ `recipe` の見本のモードでアイテムを開く（M14 段 7）：見本の元にレシピを末尾に連結して開き、下書きは置かず、アイテムには
 * 保存しない（内容は `replaceRecipe` でレシピへ）。
 */
export function openEditRecipe(
  itemId: number,
  viewport: EditViewportDto,
  recipe: number,
): Promise<EditOpenedDto> {
  return unwrap(commands.editOpenRecipe(itemId, viewport, recipe));
}

/** 編集操作をまとめて適用して表示する（描くのは最後に 1 回）。 */
export function stepEdit(
  session: string,
  steps: EditStepDto[],
  viewport: EditViewportDto,
): Promise<EditStepResultDto> {
  return unwrap(commands.editStep(session, steps, viewport));
}

/** 表示だけ（パン・ズーム・フレームの切り替え。保存のジョブのあとの状態の取り直し）。 */
export function viewEdit(session: string, viewport: EditViewportDto): Promise<EditStepResultDto> {
  return unwrap(commands.editView(session, viewport));
}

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

/**
 * 機械学習で被写体・人物を選択範囲として生成する（M26 段 3。`EditSession` は変更しない）。
 */
export function mlSelectEdit(
  session: string,
  generator: EditMlGeneratorDto,
  combine: EditSelectionCombineDto,
  viewport: EditImageViewportDto,
  opId?: number,
): Promise<EditMlSelectOutcomeDto> {
  return unwrap(commands.editMlSelect(session, generator, combine, viewport, opId ?? null));
}

/**
 * Core ML SAM 2.1 tiny によるクリック選択を実行して画面選択範囲へ合成する（M32b-3。`EditSession` は変更しない）。
 */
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

/**
 * 機械学習で背景を非破壊マスクとして 1 操作で削除する（M26 段 3）。
 */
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

/**
 * 上流変更で古くなった ML 由来マスクを同じ生成器で 1 操作で作り直す（M26 段 3）。
 */
export function mlRegenerateMaskEdit(
  session: string,
  layer: number,
  viewport: EditImageViewportDto,
  opId?: number,
): Promise<EditMlStepOutcomeDto> {
  return unwrap(commands.editMlRegenerateMask(session, layer, viewport, opId ?? null));
}

/**
 * 選択範囲を Core ML LaMa512 で内容に応じて修復し、非破壊パッチレイヤーとして 1 操作で重ねる（M32b-2）。
 */
export function mlInpaintEdit(
  session: string,
  viewport: EditImageViewportDto,
  opId?: number,
): Promise<EditMlStepOutcomeDto> {
  return unwrap(commands.editMlInpaint(session, viewport, opId ?? null));
}

/**
 * 上流変更で古くなった Core ML LaMa512 修復パッチを同じ領域から 1 操作で作り直す（M32b-2）。
 */
export function mlRegeneratePatchEdit(
  session: string,
  layer: number,
  viewport: EditImageViewportDto,
  opId?: number,
): Promise<EditMlStepOutcomeDto> {
  return unwrap(commands.editMlRegeneratePatch(session, layer, viewport, opId ?? null));
}

/**
 * 実行中の機械学習マスク生成を中止する（実行中でなければ false。M26 段 3）。
 * `opId` 指定時は一致する操作のみ中止する。
 */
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

/**
 * 相互相関とゼロ交差でシームレスなループ点を探索する（M34b）。
 */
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
 * ナイキスト）のバンドごと・合成の利得（dB）と係数。式は Rust だけにあり、ここは返った点を描くのに使う。描かず、セッションも
 * 待たない（ドラッグの間に毎回の描画で追う）。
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
 * 音声のラウドネスを計測する（M13）：今の rev の出力（量子化のあと）の積分ラウドネス・LRA・トゥルーピーク。保持していれば
 * それを返す。長い音声はバックグラウンド処理で計測する（`measuring`）。
 */
export function measureEdit(
  session: string,
  target: EditMeasureTargetDto | null = null,
): Promise<EditLoudnessStateDto> {
  return unwrap(commands.editMeasure(session, target));
}

/**
 * スペクトルの区間の平均と最大（M17 段 4。`kura-spec/1`）：今の rev の出力の区間（出力のフレーム）の帯域ごとの平均（パワーの
 * 領域）と最大（dB）。求めるチャンクが少なければその場で `ready`、多ければ予約して `measuring`（`work: true` の表示を要求し続け、
 * 表示の結果の `specAverage` が `ready` になったら再要求する）。
 */
export function specAverageEdit(
  session: string,
  request: EditSpecAverageRequestDto,
): Promise<EditSpecAverageDto> {
  return unwrap(commands.editSpecAverage(session, request));
}

/** エディタを閉じる（キャッシュ・予算の予約枠を外す）。今のセッションでなければ Rust は何もしない。 */
export function closeEdit(session: string): Promise<null> {
  return unwrap(commands.editClose(session));
}

/**
 * 開く途中のエディタを止める（`openEdit` が返る前に閉じたとき。セッションはまだ分からないのでアイテムで指す）。止められた
 * `openEdit` は `Conflict` で返る。開き終えたエディタ・別のアイテムには何もしない。
 */
export function cancelOpenEdit(itemId: number): Promise<null> {
  return unwrap(commands.editCancelOpen(itemId));
}

/** 保存のジョブを投入する（保存が待っている間は Busy）。 */
export function saveEdit(
  session: string,
  mode: EditSaveModeDto,
  format: EditFormatChoice = null,
): Promise<EditSaveStartedDto> {
  return unwrap(commands.editSave(session, mode, format));
}

/**
 * 開いているエディタの確定頭（未保存編集含む）をレイヤー付き PSD として `path` へ書き出す（M22 段 4）。
 * セッションの rev・dirty・履歴・下書きは変更しない。ライブラリ内部へのパスは Invalid で拒否される。
 */
export function exportEditPsd(session: string, path: string): Promise<EditPsdExportedDto> {
  return unwrap(commands.editExportPsd(session, path));
}

/** 実行中のエディタ PSD 書き出しを中止する（実行中でなければ false）。 */
export function cancelExportEditPsd(session: string): Promise<boolean> {
  return unwrap(commands.editCancelExportPsd(session));
}

/** `.cube` 3D LUT を文書添付の一時固定資源として読み込み、`adjust.lut_3d` を 1 Undo 単位で追加する（M33b）。 */
export function attachEditLut3d(
  session: string,
  path: string,
  colorSpace: string | null,
  viewport: EditViewportDto,
): Promise<EditStepResultDto> {
  return unwrap(commands.editAttachLut3d(session, path, colorSpace, viewport));
}

/** 現在の確定頭を `.cube` 3D LUT として書き出せるか検査する（M33b）。 */
export function checkEditLutExportable(session: string): Promise<EditLutExportCheckDto> {
  return unwrap(commands.editCheckLutExportable(session));
}

/** 現在の確定頭を `.cube` 3D LUT ファイルへ書き出す（M33b）。 */
export function exportEditLutCube(
  session: string,
  path: string,
  size: number,
  title: string | null,
): Promise<EditLutExportedDto> {
  return unwrap(commands.editExportLutCube(session, path, size, title));
}

/**
 * 書ける形式の一覧（M13）：確定したヘッドの出力の形を、保存のジョブと同じ今のコーデックセットで書けるか（形式の表の順で、
 * アイテムの種類の行すべて）と、今の出力の形式に書けないときの代わり（`fallback`）。保存が `FormatUnavailable` で
 * 拒否されたときの形式を選ぶシートに使う。
 */
export function listEditFormats(session: string): Promise<EditFormatsDto> {
  return unwrap(commands.editFormats(session));
}

/** アイテムのバージョンの一覧（まだ保存していなければ空）。 */
export function listEditVersions(itemId: number): Promise<EditVersionDto[]> {
  return unwrap(commands.editVersions(itemId));
}

/**
 * 終わっていない保存のジョブ（古い順。エディタを閉じたあとのカプセル・開き直したエディタの保存のボタン・アプリを開き直した
 * あとの再開が読む）。
 */
export function listPendingSaves(): Promise<EditPendingSaveDto[]> {
  return unwrap(commands.editPendingSaves());
}

/** アイテムの下書きを捨てる（あったら真）。 */
export function discardEditDraft(itemId: number): Promise<boolean> {
  return unwrap(commands.editDraftDiscard(itemId));
}
