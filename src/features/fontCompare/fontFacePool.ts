/**
 * フォント比較ビュー用の `FontFace` LRU プール（M29-1。NFR-07 / ADR-281）。
 *
 * - `document.fonts` 登録済み件数と未完了の `face.load()` 同時実行数の **合計** を
 *   厳格に `MAX_ACTIVE_FONT_FACES`（40 件）以内に抑える。
 * - 上限超過時は非表示（`visible` 外）かつ最古の登録済み `FontFace` を優先的に追い出し、
 *   `document.fonts.delete(face)` を呼んでから新規ロードを開始する。全枠が未完了 `load()` で
 *   埋まっている場合は `pending` キューで待機させ、1 件完了・失敗するごとに順次起動する。
 * - `new FontFace(family, url, { weight: '100 900' })` を指定し、WebKit の二重ボールド／
 *   疑似ボールドを抑止する（CSS 側でも `font-synthesis: none` を併用）。
 * - 追い出し・閉鎖・ライブラリ切替の世代トークンで、遅延解決／失敗した古い `load()` は
 *   絶対に `document.fonts` へ残さない。
 * - URL は `fileUrl(hash)`（`kura://localhost/file/{hash}`）のみを許可し、`blob:` / `data:` を拒否する。
 */

import { fileUrl } from '../../ipc/media';

export const MAX_ACTIVE_FONT_FACES = 40;

export type FontFaceStatus = 'idle' | 'loading' | 'ready' | 'error';

export interface FontFaceEntryState {
  status: FontFaceStatus;
  family: string | null;
  error: string | null;
}

export interface FontFaceHandle {
  load(): Promise<void>;
  add(): void;
  remove(): void;
}

export interface FontFaceBackend {
  create(family: string, url: string, descriptors?: FontFaceDescriptors): FontFaceHandle;
}

const IDLE_STATE: FontFaceEntryState = Object.freeze({
  status: 'idle',
  family: null,
  error: null,
});

const FONT_FACE_DESCRIPTORS: FontFaceDescriptors = {
  weight: '100 900',
};

/** セッション連番とアイテム ID から衝突しない CSS `font-family` 名を生成する。 */
export function compareFontFamily(sessionSeq: number, itemId: number): string {
  const safeSeq = Math.max(0, Math.floor(sessionSeq));
  const safeId = Math.max(0, Math.floor(itemId));
  return `kura-fc-${safeSeq}-${safeId}`;
}

/** ブラウザ既定の `FontFace` + `document.fonts` バックエンド。 */
export const browserFontFaceBackend: FontFaceBackend = {
  create(family, url, descriptors) {
    if (typeof FontFace === 'undefined' || typeof document === 'undefined' || !document.fonts) {
      throw new Error('FontFace API is unavailable');
    }
    const face = new FontFace(family, `url("${url}")`, descriptors);
    let added = false;
    return {
      async load() {
        await face.load();
      },
      add() {
        if (!added) {
          document.fonts.add(face);
          added = true;
        }
      },
      remove() {
        if (added) {
          document.fonts.delete(face);
          added = false;
        }
      },
    };
  },
};

function isAllowedFontUrl(url: string): boolean {
  const lower = url.trim().toLowerCase();
  return !lower.startsWith('blob:') && !lower.startsWith('data:') && lower.startsWith('kura:');
}

interface PoolRecord {
  itemId: number;
  hash: string;
  family: string;
  token: number;
  handle: FontFaceHandle | null;
  status: Exclude<FontFaceStatus, 'idle'>;
  added: boolean;
  error: string | null;
}

interface PendingEntry {
  itemId: number;
  hash: string;
  sessionSeq: number;
}

type Listener = () => void;

export interface FontFacePoolOptions {
  maxFaces?: number;
  backend?: FontFaceBackend;
  urlForHash?: (hash: string) => string;
}

/**
 * 厳格な上限 40 件（登録済み＋未完了 `load()` 同時実行数）の LRU `FontFace` プール。
 * JS の `Map` 挿入順を LRU 順（先頭＝最古、末尾＝最新）として利用する。
 */
export class FontFacePool {
  readonly maxFaces: number;
  private readonly backend: FontFaceBackend;
  private readonly urlForHash: (hash: string) => string;
  private readonly active = new Map<number, PoolRecord>();
  private readonly failed = new Map<number, PoolRecord>();
  private readonly pending = new Map<number, PendingEntry>();
  private readonly visible = new Set<number>();
  private readonly listeners = new Set<Listener>();
  private inflightCount = 0;
  private generation = 0;
  private nextToken = 0;
  private sessionSeq = 0;
  private snapshot: Readonly<Record<number, FontFaceEntryState>> = {};

  constructor(options: FontFacePoolOptions = {}) {
    this.maxFaces = options.maxFaces ?? MAX_ACTIVE_FONT_FACES;
    this.backend = options.backend ?? browserFontFaceBackend;
    this.urlForHash = options.urlForHash ?? fileUrl;
  }

  /** プールが紐付くライブラリセッション連番を更新し、既存フェイスを全破棄する。 */
  setSession(sessionSeq: number): void {
    if (this.sessionSeq !== sessionSeq) {
      this.disposeAll();
      this.sessionSeq = sessionSeq;
    }
  }

  subscribe = (listener: Listener): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  getSnapshot = (): Readonly<Record<number, FontFaceEntryState>> => {
    return this.snapshot;
  };

  getState(itemId: number): FontFaceEntryState {
    return this.snapshot[itemId] ?? IDLE_STATE;
  }

  /** 現在 `document.fonts` に登録済み（`added === true`）の `FontFace` 件数。 */
  getActiveCount(): number {
    let count = 0;
    for (const rec of this.active.values()) {
      if (rec.added) {
        count += 1;
      }
    }
    return count;
  }

  /** 現在未完了の `face.load()` 同時実行数（追い出し後の遅延完了待ちを含む）。 */
  getInflightCount(): number {
    return this.inflightCount;
  }

  /** 追跡中（`loading` + `ready`）の件数。常に `<= maxFaces`。 */
  getTrackedCount(): number {
    return this.active.size;
  }

  setVisible(itemId: number, isVisible: boolean): void {
    if (isVisible) {
      this.visible.add(itemId);
      const rec = this.active.get(itemId);
      if (rec) {
        this.touch(rec);
      }
      const queued = this.pending.get(itemId);
      if (queued) {
        this.pending.delete(itemId);
        this.pending.set(itemId, queued);
      }
    } else {
      this.visible.delete(itemId);
      this.pending.delete(itemId);
      if (this.pending.size > 0) {
        this.drainPending();
      }
    }
  }

  /** 書体の読み込みを要求する（既に読込済・読込中なら LRU を更新するだけ）。 */
  request(itemId: number, hash: string, sessionSeq: number = this.sessionSeq): void {
    if (!hash) {
      return;
    }
    if (this.sessionSeq !== sessionSeq) {
      this.disposeAll();
      this.sessionSeq = sessionSeq;
    }

    const existing = this.active.get(itemId);
    if (existing) {
      if (existing.hash === hash) {
        this.touch(existing);
        return;
      }
      this.deleteActiveRecord(existing);
    }

    const prevFailed = this.failed.get(itemId);
    if (prevFailed && prevFailed.hash === hash) {
      return;
    }
    this.failed.delete(itemId);

    const url = this.urlForHash(hash);
    if (!isAllowedFontUrl(url)) {
      this.failed.set(itemId, {
        itemId,
        hash,
        family: compareFontFamily(sessionSeq, itemId),
        token: ++this.nextToken,
        handle: null,
        status: 'error',
        added: false,
        error: 'Unsupported font URL scheme',
      });
      this.emit();
      return;
    }

    if (!this.ensureBudgetForNewLoad()) {
      this.enqueuePending(itemId, hash, sessionSeq);
      return;
    }

    this.startLoad(itemId, hash, sessionSeq, url);
  }

  /** 読み込み失敗状態の書体を再試行する。 */
  retry(itemId: number, hash: string, sessionSeq: number = this.sessionSeq): void {
    this.failed.delete(itemId);
    this.pending.delete(itemId);
    this.emit();
    this.request(itemId, hash, sessionSeq);
  }

  /** 指定アイテムをプール・`document.fonts` から即座に取り除く。 */
  remove(itemId: number): void {
    this.visible.delete(itemId);
    this.pending.delete(itemId);
    let changed = this.failed.delete(itemId);
    const rec = this.active.get(itemId);
    const freedActive = rec !== undefined;
    if (rec) {
      this.deleteActiveRecord(rec);
      changed = true;
    }
    if (changed) {
      this.emit();
    }
    if (freedActive && this.pending.size > 0) {
      this.drainPending();
    }
  }

  /** 管理下の全 `FontFace` を同期的に `document.fonts` から削除し、進行中ロードも無効化する。 */
  disposeAll(): void {
    this.generation += 1;
    const hadAny =
      this.active.size > 0 ||
      this.failed.size > 0 ||
      this.pending.size > 0 ||
      this.visible.size > 0;
    for (const rec of this.active.values()) {
      this.safeRemove(rec.handle);
      rec.added = false;
    }
    this.active.clear();
    this.failed.clear();
    this.pending.clear();
    this.visible.clear();
    if (hadAny) {
      this.emit();
    }
  }

  /** 登録済み＋未完了 `load()` が上限未満になるよう、登録済み LRU のみ追い出して空きを作る。 */
  private ensureBudgetForNewLoad(): boolean {
    const budgetUsed = () => this.getActiveCount() + this.inflightCount;
    while (budgetUsed() >= this.maxFaces || this.active.size >= this.maxFaces) {
      const victim = this.pickEvictionVictim(true);
      if (!victim) {
        return false;
      }
      this.deleteActiveRecord(victim);
    }
    return true;
  }

  /** 待機キューの自動起動では非表示の登録済みのみ追い出す（表示中同士の無限スラッシング防止）。 */
  private ensureBudgetForPendingLoad(): boolean {
    const budgetUsed = () => this.getActiveCount() + this.inflightCount;
    while (budgetUsed() >= this.maxFaces || this.active.size >= this.maxFaces) {
      const victim = this.pickNonVisibleReadyVictim();
      if (!victim) {
        return false;
      }
      this.deleteActiveRecord(victim);
    }
    return true;
  }

  private enqueuePending(itemId: number, hash: string, sessionSeq: number): void {
    this.pending.delete(itemId);
    this.pending.set(itemId, { itemId, hash, sessionSeq });
    while (this.pending.size > this.maxFaces) {
      let victimId: number | null = null;
      for (const id of this.pending.keys()) {
        if (!this.visible.has(id)) {
          victimId = id;
          break;
        }
      }
      if (victimId === null) {
        victimId = this.pending.keys().next().value ?? null;
      }
      if (victimId === null) break;
      this.pending.delete(victimId);
    }
  }

  private drainPending(): void {
    while (this.pending.size > 0) {
      if (!this.ensureBudgetForPendingLoad()) {
        return;
      }
      // 可視中を優先し、なければ最新の待機エントリを起動する
      let nextId: number | null = null;
      const keys = Array.from(this.pending.keys());
      for (let i = keys.length - 1; i >= 0; i -= 1) {
        const id = keys[i];
        if (id !== undefined && this.visible.has(id)) {
          nextId = id;
          break;
        }
      }
      if (nextId === null) {
        nextId = keys[keys.length - 1] ?? null;
      }
      if (nextId === null) {
        return;
      }
      const entry = this.pending.get(nextId);
      this.pending.delete(nextId);
      if (!entry || entry.sessionSeq !== this.sessionSeq) {
        continue;
      }
      if (this.active.has(entry.itemId) || this.failed.has(entry.itemId)) {
        continue;
      }
      const url = this.urlForHash(entry.hash);
      if (!isAllowedFontUrl(url)) {
        this.failed.set(entry.itemId, {
          itemId: entry.itemId,
          hash: entry.hash,
          family: compareFontFamily(entry.sessionSeq, entry.itemId),
          token: ++this.nextToken,
          handle: null,
          status: 'error',
          added: false,
          error: 'Unsupported font URL scheme',
        });
        this.emit();
        continue;
      }
      this.startLoad(entry.itemId, entry.hash, entry.sessionSeq, url);
    }
  }

  private startLoad(itemId: number, hash: string, sessionSeq: number, url: string): void {
    this.pending.delete(itemId);
    const family = compareFontFamily(sessionSeq, itemId);
    const token = ++this.nextToken;
    const reqGen = this.generation;
    let handle: FontFaceHandle;
    try {
      handle = this.backend.create(family, url, FONT_FACE_DESCRIPTORS);
    } catch (error: unknown) {
      this.failed.set(itemId, {
        itemId,
        hash,
        family,
        token,
        handle: null,
        status: 'error',
        added: false,
        error: error instanceof Error ? error.message : String(error),
      });
      this.emit();
      if (this.pending.size > 0) {
        this.drainPending();
      }
      return;
    }

    const rec: PoolRecord = {
      itemId,
      hash,
      family,
      token,
      handle,
      status: 'loading',
      added: false,
      error: null,
    };
    this.active.set(itemId, rec);
    this.inflightCount += 1;
    this.emit();

    let loadPromise: Promise<void>;
    try {
      loadPromise = handle.load();
    } catch (error: unknown) {
      this.inflightCount = Math.max(0, this.inflightCount - 1);
      this.active.delete(itemId);
      this.safeRemove(handle);
      this.failed.set(itemId, {
        ...rec,
        handle: null,
        status: 'error',
        added: false,
        error: error instanceof Error ? error.message : String(error),
      });
      this.emit();
      this.drainPending();
      return;
    }

    loadPromise.then(
      () => {
        this.inflightCount = Math.max(0, this.inflightCount - 1);
        const current = this.active.get(itemId);
        if (this.generation !== reqGen || !current || current.token !== token) {
          this.safeRemove(handle);
          this.drainPending();
          return;
        }
        // document.fonts 登録直前にも必ず上限を厳守する
        this.evictReadyToFit(this.maxFaces - 1, itemId);
        try {
          handle.add();
        } catch (error: unknown) {
          this.active.delete(itemId);
          this.safeRemove(handle);
          this.failed.set(itemId, {
            ...current,
            handle: null,
            status: 'error',
            added: false,
            error: error instanceof Error ? error.message : String(error),
          });
          this.emit();
          this.drainPending();
          return;
        }
        current.added = true;
        current.status = 'ready';
        this.touch(current);
        this.emit();
        this.drainPending();
      },
      (error: unknown) => {
        this.inflightCount = Math.max(0, this.inflightCount - 1);
        const current = this.active.get(itemId);
        this.safeRemove(handle);
        if (this.generation !== reqGen || !current || current.token !== token) {
          this.drainPending();
          return;
        }
        this.active.delete(itemId);
        this.failed.set(itemId, {
          ...current,
          handle: null,
          status: 'error',
          added: false,
          error: error instanceof Error ? error.message : String(error),
        });
        this.emit();
        this.drainPending();
      },
    );
  }

  private touch(rec: PoolRecord): void {
    if (this.active.get(rec.itemId) !== rec) {
      return;
    }
    this.active.delete(rec.itemId);
    this.active.set(rec.itemId, rec);
  }

  private deleteActiveRecord(rec: PoolRecord): void {
    this.active.delete(rec.itemId);
    this.safeRemove(rec.handle);
    rec.added = false;
  }

  private safeRemove(handle: FontFaceHandle | null): void {
    if (!handle) return;
    try {
      handle.remove();
    } catch {
      // 破棄時の例外は他のフェイスの解放を妨げない
    }
  }

  private pickNonVisibleReadyVictim(skipItemId?: number): PoolRecord | null {
    for (const rec of this.active.values()) {
      if (rec.itemId === skipItemId || !rec.added) continue;
      if (!this.visible.has(rec.itemId)) {
        return rec;
      }
    }
    return null;
  }

  private pickEvictionVictim(readyOnly: boolean, skipItemId?: number): PoolRecord | null {
    // 第 1 優先：非表示かつ最古（LRU）
    if (readyOnly) {
      const nonVisible = this.pickNonVisibleReadyVictim(skipItemId);
      if (nonVisible) return nonVisible;
    } else {
      for (const rec of this.active.values()) {
        if (rec.itemId === skipItemId) continue;
        if (!this.visible.has(rec.itemId)) {
          return rec;
        }
      }
    }
    // 第 2 優先：全て表示中なら最古（LRU）を強制追い出しして上限を死守
    for (const rec of this.active.values()) {
      if (rec.itemId === skipItemId) continue;
      if (readyOnly && !rec.added) continue;
      return rec;
    }
    return null;
  }

  private evictReadyToFit(targetMax: number, skipItemId?: number): void {
    while (this.getActiveCount() > Math.max(0, targetMax)) {
      const victim = this.pickEvictionVictim(true, skipItemId);
      if (!victim) {
        break;
      }
      this.deleteActiveRecord(victim);
    }
  }

  private emit(): void {
    const next: Record<number, FontFaceEntryState> = {};
    for (const rec of this.active.values()) {
      next[rec.itemId] = {
        status: rec.status,
        family: rec.status === 'ready' ? rec.family : null,
        error: null,
      };
    }
    for (const rec of this.failed.values()) {
      next[rec.itemId] = {
        status: 'error',
        family: null,
        error: rec.error,
      };
    }
    this.snapshot = next;
    for (const listener of this.listeners) {
      listener();
    }
  }
}
