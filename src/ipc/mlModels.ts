/**
 * Core ML モデルの管理（M32b-1。ADR-288）：
 * 一覧取得・利用者操作によるダウンロード／中止・オフラインローカル読込・削除・進捗イベント購読。
 */

import { events, type MlModelProgressEvent } from './generated/events';
import {
  type BuiltinVisionStatusDto,
  commands,
  type MlModelActionKindDto,
  type MlModelEntryDto,
  type MlModelErrorDto,
  type MlModelProgressPhaseDto,
  type MlModelsSnapshotDto,
  type MlModelStatusDto,
} from './generated/mlModels';
import { unwrap } from './result';

export type {
  BuiltinVisionStatusDto,
  MlModelActionKindDto,
  MlModelEntryDto,
  MlModelErrorDto,
  MlModelProgressEvent,
  MlModelProgressPhaseDto,
  MlModelsSnapshotDto,
  MlModelStatusDto,
};

/** ビルトイン Vision と全 Core ML モデルの一覧・導入状態・合計容量を取得する。 */
export function listMlModels(): Promise<MlModelsSnapshotDto> {
  return unwrap(commands.mlModelsList());
}

/** 指定 Core ML モデルのダウンロードをバックグラウンドで開始し、割り当てた `runId` を返す。 */
export function downloadMlModel(modelId: string): Promise<number> {
  return unwrap(commands.mlModelsDownload(modelId));
}

/** 進行中の Core ML モデル操作を中止する。実際に進行中の操作があれば `true`。 */
export function cancelMlModel(modelId: string): Promise<boolean> {
  return unwrap(commands.mlModelsCancel(modelId));
}

/** オフラインのローカルフォルダから Core ML モデルを厳密 SHA-256 検証・導入する。 */
export function importLocalMlModel(modelId: string, path: string): Promise<MlModelEntryDto> {
  return unwrap(commands.mlModelsImportLocal(modelId, path));
}

/** 導入済み Core ML モデルを削除する。 */
export function deleteMlModel(modelId: string): Promise<null> {
  return unwrap(commands.mlModelsDelete(modelId));
}

/** Core ML モデルのダウンロード／ローカル読込／削除の進捗・終端イベント（`ml-model-progress`）を購読する。 */
export function onMlModelProgress(
  handler: (event: MlModelProgressEvent) => void,
): Promise<() => void> {
  return events.mlModelProgress.listen((e) => handler(e.payload));
}
