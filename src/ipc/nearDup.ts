import {
  commands,
  type NearDupCleanupResultDto,
  type NearDupCreditDto,
  type NearDupGroupDto,
  type NearDupGroupsDto,
  type NearDupItemDto,
  type NearDupStatusDto,
} from './bindings';
import { unwrap } from './result';

export type {
  NearDupCleanupResultDto,
  NearDupCreditDto,
  NearDupGroupDto,
  NearDupGroupsDto,
  NearDupItemDto,
  NearDupStatusDto,
};

/** 類似解析バックフィルの状況を返す。 */
export function getNearDupStatus(sessionId: number | null = null): Promise<NearDupStatusDto> {
  return unwrap(commands.nearDupStatus(sessionId));
}

/** 知覚ハッシュ計算のバックフィルジョブを開始する（待機中・実行中なら false）。 */
export function startNearDupBackfill(sessionId: number | null = null): Promise<boolean> {
  return unwrap(commands.nearDupStartBackfill(sessionId));
}

/** 類似画像・完全一致グループを検索する。 */
export function getNearDupGroups(
  threshold: number,
  includeLowVar: boolean,
  limit = 100,
  sessionId: number | null = null,
): Promise<NearDupGroupsDto> {
  return unwrap(commands.nearDupGroups(threshold, includeLowVar, limit, sessionId));
}

/** グループ内の blob ペアを「類似ではない」として記録する。 */
export function dismissNearDupGroup(
  blobIds: number[],
  sessionId: number | null = null,
): Promise<number> {
  return unwrap(commands.nearDupDismiss(blobIds, sessionId));
}

/** 最良の 1 件を残して残りをゴミ箱へ移す（タグ・フォルダ非破壊統合、クレジット競合時は明示選択必須）。 */
export function keepBestTrashRest(
  keepItemId: number,
  trashItemIds: number[],
  creditSourceItemId: number | null,
  sessionId: number | null = null,
): Promise<NearDupCleanupResultDto> {
  return unwrap(
    commands.nearDupKeepBestTrashRest(keepItemId, trashItemIds, creditSourceItemId, sessionId),
  );
}
