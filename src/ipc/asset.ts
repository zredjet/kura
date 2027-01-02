/** 素材の欄・アニメのストリップ・解析の関数（M11。docs/architecture.md §3）。 */

import { commands as analysisCommands } from './generated/analysis';
import {
  type AnimDto,
  type AnimTagDto,
  type AssetAlphaDto,
  type AssetAudioFactsDto,
  type AssetChoiceDto,
  type AssetDto,
  type AssetFactsDto,
  type AssetFontDto,
  type AssetGridDto,
  type AssetGridEstimateDto,
  type AssetImageFactsDto,
  type AssetModelDto,
  type AssetSettingsPatchDto,
  type ModelAnimationDetailDto,
  type ModelDetailsDto,
  type ModelMaterialDetailDto,
  type ModelMeshDetailDto,
  commands,
} from './generated/asset';
import { ANALYSIS_ERROR_CODES } from './generated/constants';
import { unwrap } from './result';

/**
 * 解析の失敗の理由（`AssetFactsDto.errorCode`。Rust の `analysis::store::error_code::ALL`）。文言は
 * `ja.asset.failureReasons` に 1 つずつ置く（describe.test.ts が照合する）。
 */
export { ANALYSIS_ERROR_CODES };
export type AnalysisErrorCode = (typeof ANALYSIS_ERROR_CODES)[number];

export type {
  AnimDto,
  AnimTagDto,
  AssetAlphaDto,
  AssetAudioFactsDto,
  AssetChoiceDto,
  AssetDto,
  AssetFactsDto,
  AssetFontDto,
  AssetGridDto,
  AssetGridEstimateDto,
  AssetImageFactsDto,
  AssetModelDto,
  AssetSettingsPatchDto,
  ModelAnimationDetailDto,
  ModelDetailsDto,
  ModelMaterialDetailDto,
  ModelMeshDetailDto,
};

/** 素材の欄の内容（解析の事実・設定・実効値・フォントと 3D の情報。DB だけを読む）。 */
export function getAsset(itemId: number): Promise<AssetDto> {
  return unwrap(commands.itemAssetGet(itemId));
}

/**
 * 素材の設定を変える（素材の欄・格子のシート・試聴のループのシート・アニメのタグ選択・右クリックの「ドット絵として表示 ▸」から。
 * 画像の欄は画像だけ、試聴のループ（`loopRange`）は音声だけに付く。変えた数を返す。格子が合わない・試聴のループが始め ≥ 終わりか
 * 長さを超えるときは `Invalid` で何も変えない）。`sessionId` 指定時は別ライブラリへの誤書込を `Conflict` で拒否する。
 */
export function setAssetSettings(
  ids: number[],
  patch: AssetSettingsPatchDto,
  sessionId: number | null = null,
): Promise<number> {
  return unwrap(commands.itemAssetSettingsSet(ids, patch, sessionId));
}

/** アニメのストリップの情報（その場でストリップを作る。大きすぎれば `TooLarge`、混んでいれば `Busy`）。 */
export function getAnim(itemId: number): Promise<AnimDto> {
  return unwrap(commands.itemAnimGet(itemId));
}

/** 3D モデル（glb）のメッシュ・材質・アニメーション・拡張機能の詳細（オンデマンド取得）。 */
export function getModelDetails(
  itemId: number,
  sessionId: number | null = null,
): Promise<ModelDetailsDto> {
  return unwrap(commands.itemModelDetailsGet(itemId, sessionId));
}

/** まだ解析していないものを先に解析する（待つものがあれば true）。 */
export function requestAnalysis(ids: number[]): Promise<boolean> {
  return unwrap(analysisCommands.requestAnalysis(ids));
}

/** 解析できなかったものを、もう一度解析する（解き直すことにした数）。 */
export function retryAnalysis(ids: number[]): Promise<number> {
  return unwrap(analysisCommands.retryAnalysis(ids));
}
