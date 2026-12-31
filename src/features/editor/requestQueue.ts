/**
 * エディタの要求の振り分け（React の外。docs/editing.md §12.8）。
 *
 * - 要求は 1 つだけ出す。出している間に来た編集操作はためておき、表示の範囲（ビューポート）は最新の 1 つだけを残す。応答が
 *   来たら、ためた編集操作をまとめて最新のビューポートで 1 回の `edit_step` にする（編集操作がなければ `edit_view`）。
 * - 要求には通し番号を振る。閉じたあとの応答は捨てる（仮のストロークはどの要求の結果で外すかを通し番号で決める）。
 * - 編集操作のない表示の要求は、前に送ったビューポートと同じなら送らない（`force` で送る：表示が新しい要求に取って代わられた
 *   あとなど）。
 * - 編集操作をためるたびに番号（`pushed`）を進め、要求にはそこまでの番号（`upto`）を付ける（引数の欄が、送った編集操作の結果が
 *   届いたかを知る）。応答の来ていない編集操作があるか（`holds`）と、それがなくなるのを待つ関数（`settled`）を持つ（閉じる・
 *   保存する前に）。
 */

import type { EditStepDto, EditStepResultDto, EditViewportDto } from '../../ipc/edit';

/** ためる編集操作（`tag` は呼び出し側の識別子：仮のストロークなど）。 */
export interface QueuedStep<T> {
  step: EditStepDto;
  tag?: T;
}

/** 送った要求。 */
export interface SentRequest<T> {
  seq: number;
  steps: QueuedStep<T>[];
  viewport: EditViewportDto;
  /** この要求に入れた編集操作の番号の上限（`push` の回数。編集操作のない要求は前の要求と同じ）。 */
  upto: number;
}

/** 要求を出す関数（`step` は編集操作があるとき、`view` は表示だけ）。 */
export interface QueueIpc {
  step(steps: EditStepDto[], viewport: EditViewportDto): Promise<EditStepResultDto>;
  view(viewport: EditViewportDto): Promise<EditStepResultDto>;
}

export interface QueueHandlers<T> {
  /** 送るとき（仮のストロークに通し番号を付ける）。 */
  sent?(req: SentRequest<T>): void;
  done(req: SentRequest<T>, result: EditStepResultDto): void;
  error(req: SentRequest<T>, error: unknown): void;
}

function sameViewport(a: EditViewportDto | null, b: EditViewportDto | null): boolean {
  return a !== null && b !== null && JSON.stringify(a) === JSON.stringify(b);
}

export class RequestQueue<T = unknown> {
  private steps: QueuedStep<T>[] = [];
  private viewport: EditViewportDto | null = null;
  private viewWanted = false;
  private forced = false;
  private lastSent: EditViewportDto | null = null;
  private flying: SentRequest<T> | null = null;
  private seq = 0;
  private pushed = 0;
  private closed = false;
  private waiters: (() => void)[] = [];

  constructor(
    private readonly ipc: QueueIpc,
    private readonly handlers: QueueHandlers<T>,
  ) {}

  /** 要求を出しているか。 */
  get busy(): boolean {
    return this.flying !== null;
  }

  /** ためている編集操作の数。 */
  get waiting(): number {
    return this.steps.length;
  }

  /** 最後に振った通し番号。 */
  get lastSeq(): number {
    return this.seq;
  }

  /** 最後にためた編集操作の番号（`push` の回数）。 */
  get pushedCount(): number {
    return this.pushed;
  }

  /** 応答の来ていない編集操作（ためた編集操作・送った要求の編集操作）のうち、`pred` に合うものがあるか。 */
  holds(pred: (step: EditStepDto) => boolean = () => true): boolean {
    return (
      this.steps.some((s) => pred(s.step)) ||
      (this.flying?.steps.some((s) => pred(s.step)) ?? false)
    );
  }

  /** 応答の来ていない編集操作がなくなったら（閉じたときも）解ける。 */
  settled(): Promise<void> {
    if (this.closed || !this.holds()) return Promise.resolve();
    return new Promise((resolve) => this.waiters.push(resolve));
  }

  /** 編集操作をためて送る（ビューポートは最新に替える）。 */
  push(steps: QueuedStep<T>[], viewport: EditViewportDto): void {
    if (this.closed) return;
    if (steps.length > 0) this.pushed++;
    this.steps.push(...steps);
    this.viewport = viewport;
    this.flush();
  }

  /** 表示だけを要求する（前に送ったものと同じなら送らない。`force` で送る）。 */
  view(viewport: EditViewportDto, force = false): void {
    if (this.closed) return;
    this.viewport = viewport;
    this.viewWanted = true;
    this.forced ||= force;
    this.flush();
  }

  /** このビューポートはもう送ったことにする（開いたときの要求。同じなら再要求しない）。 */
  assumeSent(viewport: EditViewportDto): void {
    this.lastSent = viewport;
  }

  /** キュー外の外部ステップ適用（ML 背景削除・マスク作り直し）に単調増加の通し番号を払い出す。 */
  nextExternalSeq(): number {
    return ++this.seq;
  }

  /** 閉じる（ためた編集操作を捨て、出している要求の応答も捨てる）。 */
  close(): void {
    this.closed = true;
    this.steps = [];
    this.flying = null;
    this.wake();
  }

  /** 応答の来ていない編集操作がなければ、待っている呼び出し側を起動する。 */
  private wake(): void {
    if (this.waiters.length === 0 || (!this.closed && this.holds())) return;
    const waiters = this.waiters;
    this.waiters = [];
    for (const resolve of waiters) resolve();
  }

  private flush(): void {
    if (this.closed || this.flying || !this.viewport) return;
    if (this.steps.length === 0) {
      if (!this.viewWanted) return;
      if (!this.forced && sameViewport(this.viewport, this.lastSent)) {
        this.viewWanted = false;
        return;
      }
    }
    const req: SentRequest<T> = {
      seq: ++this.seq,
      steps: this.steps,
      viewport: this.viewport,
      upto: this.pushed,
    };
    this.steps = [];
    this.viewWanted = false;
    this.forced = false;
    this.lastSent = req.viewport;
    this.flying = req;
    this.handlers.sent?.(req);
    const call =
      req.steps.length > 0
        ? this.ipc.step(
            req.steps.map((s) => s.step),
            req.viewport,
          )
        : this.ipc.view(req.viewport);
    call.then(
      (result) => {
        if (this.closed || this.flying !== req) return;
        this.flying = null;
        this.handlers.done(req, result);
        this.flush();
        this.wake();
      },
      (error: unknown) => {
        if (this.closed || this.flying !== req) return;
        this.flying = null;
        this.handlers.error(req, error);
        this.flush();
        this.wake();
      },
    );
  }
}
