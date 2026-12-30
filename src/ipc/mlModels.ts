/**
 * Core ML モデルの管理（M32b-1。ADR-288）：
 * 一覧取得・利用者操作によるダウンロード／中止・オフラインローカル読込・削除・進捗イベント購読。
 */

import {
  type BuiltinVisionStatusDto,
  commands,
  events,
  type MlModelEntryDto,
  type MlModelProgressEvent,
  type MlModelProgressPhaseDto,
  type MlModelsSnapshotDto,
  type MlModelStatusDto,
} from './bindings';
import { unwrap } from './result';

export type {
  BuiltinVisionStatusDto,
  MlModelEntryDto,
  MlModelProgressEvent,
  MlModelProgressPhaseDto,
  MlModelsSnapshotDto,
  MlModelStatusDto,
};

/** ビルトイン Vision と全 Core ML モデルの一覧・導入状態・合計容量を取得する。 */
export function listMlModels(): Promise<MlModelsSnapshotDto> {
  return unwrap(commands.mlModelsList());
}

/** 指定 Core ML モデルのダウンロードをバックグラウンドで開始する（進捗は `onMlModelProgress`）。 */
export function downloadMlModel(modelId: string): Promise<null> {
  return unwrap(commands.mlModelsDownload(modelId));
}

/** 進行中の Core ML モデルダウンロードを中止する。 */
export function cancelMlModel(modelId: string): Promise<null> {
  return unwrap(commands.mlModelsCancel(modelId));
}

/** オフラインのローカルフォルダから Core ML モデルを検証・導入する。 */
export function importLocalMlModel(modelId: string, path: string): Promise<MlModelEntryDto> {
  return unwrap(commands.mlModelsImportLocal(modelId, path));
}

/** 導入済み Core ML モデルを削除する。 */
export function deleteMlModel(modelId: string): Promise<null> {
  return unwrap(commands.mlModelsDelete(modelId));
}

/** Core ML モデルのダウンロード／検証／コンパイル進捗イベント（`ml-model-progress`）を購読する。 */
export function onMlModelProgress(
  handler: (event: MlModelProgressEvent) => void,
): Promise<() => void> {
  return events.mlModelProgress.listen((e) => handler(e.payload));
}
