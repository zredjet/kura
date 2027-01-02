import {
  commands,
  type DynamicLoadWarningDto,
  type DynamicRootAssetDto,
  type EngineDto,
  type ExportPresetDto,
  type ItemProjectDto,
  type ProjectDto,
  type ProjectSyncApplyQueuedDto,
  type ProjectSyncApplyRequestDto,
  type ProjectSyncApplySummaryDto,
  type ProjectSyncApplyTargetDto,
  type ProjectSyncLinkDto,
  type ProjectSyncLinkStatusDto,
  type ProjectSyncStatusDto,
  type ProjectSyncTargetDetailDto,
  type ProjectSyncTargetOutcomeDto,
  type ProjectSyncTargetPolicyDto,
  type ProjectUnownedMatchDto,
  type ProjectUnusedReportDto,
  type ScanCoverageDto,
  type SyncDriftStateDto,
  type SyncOwnershipDto,
  type SyncSummaryDto,
  type UnresolvedAssetDto,
  type UnusedCandidateDto,
  type UnusedScanStatusDto,
} from './generated/projects';
import { unwrap } from './result';

export type {
  DynamicLoadWarningDto,
  DynamicRootAssetDto,
  EngineDto,
  ExportPresetDto,
  ItemProjectDto,
  ProjectDto,
  ProjectSyncApplyQueuedDto,
  ProjectSyncApplyRequestDto,
  ProjectSyncApplySummaryDto,
  ProjectSyncApplyTargetDto,
  ProjectSyncLinkDto,
  ProjectSyncLinkStatusDto,
  ProjectSyncStatusDto,
  ProjectSyncTargetDetailDto,
  ProjectSyncTargetOutcomeDto,
  ProjectSyncTargetPolicyDto,
  ProjectUnownedMatchDto,
  ProjectUnusedReportDto,
  ScanCoverageDto,
  SyncDriftStateDto,
  SyncOwnershipDto,
  SyncSummaryDto,
  UnresolvedAssetDto,
  UnusedCandidateDto,
  UnusedScanStatusDto,
};

/** `path`（書き出し先などのフォルダ）を中に含むプロジェクト（なければ null。M15 段 6）。 */
export function projectForDest(path: string): Promise<ProjectDto | null> {
  return unwrap(commands.projectForDest(path));
}

/** 登録したプロジェクトの一覧（並びの順）。 */
export function listProjects(): Promise<ProjectDto[]> {
  return unwrap(commands.projectsList());
}

/**
 * フォルダをプロジェクトとして登録し、再照合を投入する（`name` が null ならフォルダの名前）。
 * ほかのプロジェクトと重なれば `Conflict`、ライブラリの中・外側は `Invalid`。
 */
export function addProject(path: string, name: string | null = null): Promise<ProjectDto> {
  return unwrap(commands.projectAdd(path, name));
}

/** 名前を変える。 */
export function renameProject(id: number, name: string): Promise<null> {
  return unwrap(commands.projectRename(id, name));
}

/** 場所を選び直し（使った記録は残す）、再照合を投入する。 */
export function relocateProject(id: number, path: string): Promise<ProjectDto> {
  return unwrap(commands.projectRelocate(id, path));
}

/** 登録を外す（使った記録も消える。フォルダには触れない）。 */
export function removeProject(id: number): Promise<null> {
  return unwrap(commands.projectRemove(id));
}

/** 登録したプロジェクト全部の再照合を投入する（待っているものがあれば null）。 */
export function scanProjects(): Promise<number | null> {
  return unwrap(commands.projectsScan());
}

/** プロジェクトで使っているアイテム（ID の順）。 */
export function projectItems(id: number): Promise<number[]> {
  return unwrap(commands.projectItems(id));
}

/** アイテムを使っているプロジェクト（一致したファイルのパスつき）。 */
export function itemProjects(item: number): Promise<ItemProjectDto[]> {
  return unwrap(commands.itemProjects(item));
}

/** プロジェクトの持ち出しの既定（命名・形式・JSON。まだ決めていなければエンジンごとの既定）。 */
export function projectSettings(id: number): Promise<ExportPresetDto> {
  return unwrap(commands.projectSettings(id));
}

/** プロジェクトの持ち出しの既定を書く。 */
export function setProjectSettings(id: number, preset: ExportPresetDto): Promise<null> {
  return unwrap(commands.projectSettingsSet(id, preset));
}

/** プロジェクトの同期所有権とドリフト状態を読み取り専用で評価する（M31a）。 */
export function projectSyncStatus(
  projectId: number,
  sessionId: number | null = null,
): Promise<ProjectSyncStatusDto> {
  return unwrap(commands.projectSyncStatus(projectId, sessionId));
}

/** 未管理の一致ファイルを同期所有権へ DB のみで明示採用する（M31a）。 */
export function projectSyncAdopt(
  projectId: number,
  relPath: string,
  itemId: number,
  sessionId: number | null = null,
): Promise<ProjectSyncLinkDto> {
  return unwrap(commands.projectSyncAdopt(projectId, relPath, itemId, sessionId));
}

/** 同期所有権リンクを DB から解除する（ファイルには触れない。M31a）。 */
export function projectSyncUnlink(
  projectId: number,
  relPath: string,
  sessionId: number | null = null,
): Promise<boolean> {
  return unwrap(commands.projectSyncUnlink(projectId, relPath, sessionId));
}

/** 所有済み同期リンクに対して原子的再同期ジョブ（`JobKind::Project`）を投入する（M31b）。 */
export function projectSyncApply(
  request: ProjectSyncApplyRequestDto,
  sessionId: number | null = null,
): Promise<ProjectSyncApplyQueuedDto> {
  return unwrap(commands.projectSyncApply(request, sessionId));
}

/** 完了・中断したプロジェクト再同期ジョブの構造化サマリーを取得する（M31b）。 */
export function projectSyncLastResult(
  projectId: number,
  jobId: number,
  sessionId: number | null = null,
): Promise<ProjectSyncApplySummaryDto | null> {
  return unwrap(commands.projectSyncLastResult(projectId, jobId, sessionId));
}

/** プロジェクト内の未使用素材参照スキャンをオンデマンド実行する（読み取り専用・有界・中断可能。M31a）。 */
export function projectUnusedScan(
  projectId: number,
  sessionId: number | null = null,
  scanToken: number | null = null,
): Promise<ProjectUnusedReportDto> {
  return unwrap(commands.projectUnusedScan(projectId, sessionId, scanToken));
}

/** 実行中の未使用素材参照スキャンへ即座に中断フラグを立てる（`sessionId`＋`scanToken` でスコープ隔離。M31a）。 */
export function projectUnusedCancel(
  sessionId: number | null = null,
  scanToken: number | null = null,
): Promise<null> {
  return unwrap(commands.projectUnusedCancel(sessionId, scanToken));
}
