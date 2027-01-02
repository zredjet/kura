import { jaApp } from '../../i18n/ja/app';
import { exporting, savingJob } from '../../i18n/ja/workflows/export';
import { parseExportResult } from '../../ipc/export';
import { parseImportResult } from '../../ipc/import';
import type { JobProgress } from '../../ipc/jobs';
import { formatCount } from '../../lib/format';
import type { SaveJob } from '../../stores/jobsStore';

const t = jaApp.progress;

export type ProgressAction = 'pause' | 'resume' | 'cancel' | 'close' | 'reveal' | 'result';

/** 進捗カプセルに出す内容。 */
export interface ProgressView {
  title: string;
  detail: string | null;
  /** 進捗バー。undefined なら出さない、null なら動き続ける表示。 */
  progress: number | null | undefined;
  actions: ProgressAction[];
  /** 終わった（完了・失敗・中止）か。 */
  finished: boolean;
}

/** 取り込み・書き出しのジョブの状態から、カプセルに出す内容を決める。 */
export function progressView(job: JobProgress): ProgressView {
  if (job.kind === 'export') {
    return exportView(job);
  }
  const result = parseImportResult(job.resultJson);
  switch (job.state) {
    case 'queued':
      return {
        title: t.queued,
        detail: null,
        progress: null,
        actions: ['cancel'],
        finished: false,
      };
    case 'running':
      return {
        title: t.running,
        detail: job.message,
        progress: job.progress,
        actions: ['pause', 'cancel'],
        finished: false,
      };
    case 'paused':
      return {
        title: t.paused,
        detail: job.message,
        progress: job.progress ?? 0,
        actions: ['resume', 'cancel'],
        finished: false,
      };
    case 'done': {
      const parts: string[] = [];
      if (result && result.duplicates > 0) {
        parts.push(t.duplicates(formatCount(result.duplicates)));
      }
      if (result && result.failed > 0) {
        parts.push(t.failures(formatCount(result.failed)));
      }
      // 拡張子は対応しているが内容が違うもの（Aseprite でない .ase など。M11 より前の結果にはない）
      if (result?.rejected && result.rejected.length > 0) {
        parts.push(t.rejected(formatCount(result.rejected.length)));
      }
      return {
        title: t.done(formatCount(result?.added ?? 0)),
        detail: parts.length > 0 ? parts.join('・') : null,
        progress: undefined,
        actions: ['close'],
        finished: true,
      };
    }
    case 'failed':
      return {
        title: t.failed,
        detail: job.message,
        progress: undefined,
        actions: ['close'],
        finished: true,
      };
    case 'canceled':
      return {
        title: t.canceled,
        detail: result && result.added > 0 ? t.canceledDetail(formatCount(result.added)) : null,
        progress: undefined,
        actions: ['close'],
        finished: true,
      };
  }
}

/**
 * 保存のジョブ（`kind = 'edit'`）。終わったらカプセルから消すので、終わった状態は持たない（通知はエディタの保存の流れ）。待っている
 * 間も止められる（待ちのジョブは一時停止の指示でそのまま一時停止になる）。
 */
export function saveProgressView(job: SaveJob): ProgressView {
  const s = savingJob;
  const name = (job.mode === 'saveAs' ? job.newTitle : null) ?? job.itemTitle ?? s.unnamed;
  const revert = job.mode === 'revert';
  switch (job.state) {
    case 'paused':
      return {
        title: revert ? s.revertPaused(name) : s.paused(name),
        detail: s.resumeNote,
        progress: job.progress ?? 0,
        actions: ['resume', 'cancel'],
        finished: false,
      };
    case 'queued':
      return {
        title: revert ? s.revertQueued(name) : s.queued(name),
        detail: null,
        progress: null,
        actions: ['pause', 'cancel'],
        finished: false,
      };
    default:
      return {
        title: revert ? s.revertRunning(name) : s.running(name),
        detail: job.message,
        progress: job.progress,
        actions: ['pause', 'cancel'],
        finished: false,
      };
  }
}

/** 書き出しのジョブ。終わったら「Finder で表示」。 */
function exportView(job: JobProgress): ProgressView {
  const e = exporting;
  const result = parseExportResult(job.resultJson);
  switch (job.state) {
    case 'queued':
      return {
        title: e.queued,
        detail: null,
        progress: null,
        actions: ['cancel'],
        finished: false,
      };
    case 'running':
      return {
        title: e.running,
        detail: job.message,
        progress: job.progress,
        actions: ['pause', 'cancel'],
        finished: false,
      };
    case 'paused':
      return {
        title: t.paused,
        detail: job.message,
        progress: job.progress ?? 0,
        actions: ['resume', 'cancel'],
        finished: false,
      };
    case 'done':
      return {
        title: e.done(formatCount(result?.exported ?? 0)),
        detail: result && result.failed > 0 ? t.failures(formatCount(result.failed)) : null,
        progress: undefined,
        actions: result ? ['reveal', 'close'] : ['close'],
        finished: true,
      };
    case 'failed':
      return {
        title: e.failed,
        detail: job.message,
        progress: undefined,
        actions: ['close'],
        finished: true,
      };
    case 'canceled':
      return {
        title: e.canceled,
        detail:
          result && result.exported > 0 ? e.canceledDetail(formatCount(result.exported)) : null,
        progress: undefined,
        actions: result && result.exported > 0 ? ['reveal', 'close'] : ['close'],
        finished: true,
      };
  }
}
